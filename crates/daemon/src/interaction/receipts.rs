//! 单个交互会话的变更回执。高水位独立于缓存，已淘汰的写请求不能重新执行。
use super::*;
use prost::Message;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use tokio::sync::watch;

const CAPACITY: usize = 256;
const BUDGET: usize = 1024 * 1024;
const BASE: usize = 128;
// 仅缓存诊断与重试头。请求凭据、扩展对象和底层错误源不得进入回执。
fn cached_failure(error: &Status) -> Status {
    use openape_diag as diag;
    let mut cached = Status::new(error.code(), error.message());
    for key in [
        diag::DIAGNOSTIC_CODE_HEADER,
        diag::DIAGNOSTIC_SEVERITY_HEADER,
        diag::DIAGNOSTIC_EXECUTION_HEADER,
        diag::DIAGNOSTIC_RECOVERY_HEADER,
        diag::DIAGNOSTIC_RETRY_HEADER,
        diag::DIAGNOSTIC_DETAIL_LEVEL_HEADER,
        "x-openape-reason",
        "x-openape-action",
    ] {
        if let Some(value) = error.metadata().get(key) {
            cached.metadata_mut().insert(key, value.clone());
        }
    }
    if let Some(payload) = error.metadata().get_bin(diag::DIAGNOSTIC_PAYLOAD_HEADER) {
        cached
            .metadata_mut()
            .insert_bin(diag::DIAGNOSTIC_PAYLOAD_HEADER, payload.clone());
    }
    cached
}

fn error_size(error: &Status) -> usize {
    use tonic::metadata::KeyAndValueRef;
    error.message().len()
        + error
            .metadata()
            .iter()
            .map(|item| match item {
                KeyAndValueRef::Ascii(key, value) => {
                    key.as_str().len() + value.as_encoded_bytes().len()
                }
                KeyAndValueRef::Binary(key, value) => {
                    key.as_str().len() + value.as_encoded_bytes().len()
                }
            })
            .sum::<usize>()
}

type Outcome = Result<Vec<u8>, Status>;
#[derive(Debug)]
struct Entry {
    digest: [u8; 32],
    bytes: usize,
    reply: watch::Sender<Option<Outcome>>,
}
/// 已由交互令牌验证的会话与审计主体，作为回执缓存隔离键。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Scope {
    session: String,
    actor: String,
}

impl Scope {
    /// 创建回执缓存隔离键。
    pub(super) fn new(session: impl Into<String>, actor: impl Into<String>) -> Self {
        Self {
            session: session.into(),
            actor: actor.into(),
        }
    }
}

#[derive(Default, Debug)]
struct SessionReceipts {
    highest: Option<u64>,
    entries: BTreeMap<u64, Entry>,
    used: usize,
}

#[derive(Default, Debug)]
pub(super) struct Receipts {
    sessions: BTreeMap<Scope, SessionReceipts>,
}
enum Ticket {
    Run,
    Follow {
        reply: watch::Receiver<Option<Outcome>>,
        in_flight: bool,
    },
}

impl SessionReceipts {
    fn reserve(&mut self, bytes: usize, adding: bool) -> Result<(), Status> {
        while self.used + bytes > BUDGET || (adding && self.entries.len() >= CAPACITY) {
            let Some(id) = self
                .entries
                .iter()
                .find(|(_, e)| e.reply.borrow().is_some())
                .map(|(&id, _)| id)
            else {
                return Err(Status::resource_exhausted(
                    "回执队列已满，请等待在途操作完成",
                ));
            };
            if let Some(entry) = self.entries.remove(&id) {
                self.used -= entry.bytes;
            }
        }
        Ok(())
    }

    fn start(&mut self, id: u64, digest: [u8; 32]) -> Result<Ticket, Status> {
        if let Some(entry) = self.entries.get(&id) {
            if entry.digest != digest {
                return Err(Status::already_exists("同一请求编号的参数不同"));
            }
            let in_flight = entry.reply.borrow().is_none();
            return Ok(Ticket::Follow {
                reply: entry.reply.subscribe(),
                in_flight,
            });
        }
        if self.highest.is_some_and(|last| id <= last) {
            return Err(Status::out_of_range("旧回执已淘汰，请查询审计并读回"));
        }
        self.reserve(BASE, true)?;
        self.highest = Some(id);
        self.used += BASE;
        self.entries.insert(
            id,
            Entry {
                digest,
                bytes: BASE,
                reply: watch::channel(None).0,
            },
        );
        Ok(Ticket::Run)
    }

    fn finish(&mut self, id: u64, value: Outcome) {
        let bytes = match &value {
            Ok(data) => data.len(),
            Err(err) => error_size(err),
        };
        let (size, stored) = if bytes > BUDGET - BASE || self.reserve(bytes, false).is_err() {
            (
                0,
                Err(Status::out_of_range(format!(
                    "请求 {id} 已结束，回执过大，请查询审计并读回，禁止重放"
                ))),
            )
        } else {
            (bytes, value)
        };
        if let Some(entry) = self.entries.get_mut(&id) {
            self.used += size;
            entry.bytes += size;
            entry.reply.send_replace(Some(stored));
        }
    }
}

impl Receipts {
    fn start(&mut self, scope: &Scope, id: u64, digest: [u8; 32]) -> Result<Ticket, Status> {
        self.sessions
            .entry(scope.clone())
            .or_default()
            .start(id, digest)
    }

    fn finish(&mut self, scope: &Scope, id: u64, value: Outcome) {
        if let Some(session) = self.sessions.get_mut(scope) {
            session.finish(id, value);
        }
    }
}

impl InteractionState {
    pub(crate) async fn once<I, O, F, Fut>(
        &self,
        method: &str,
        req: Request<I>,
        run: F,
    ) -> Result<Response<O>, Status>
    where
        I: Message,
        O: Message + Default,
        F: FnOnce(Request<I>) -> Fut,
        Fut: Future<Output = Result<Response<O>, Status>>,
    {
        crate::history::step("input", format!("bytes={}", req.get_ref().encoded_len()));
        let Some(raw) = req.metadata().get("x-openape-request-id") else {
            return run(req).await;
        };
        let id = raw
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| Status::invalid_argument("请求编号必须是无符号整数"))?;
        let token = req
            .metadata()
            .get(HEADER)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| Status::permission_denied("带编号的操作必须持有交互权"))?;
        let view = self
            .book
            .lock()
            .await
            .authorize(
                &LeaseToken::parse_wire(token).map_err(error)?,
                Instant::now(),
            )
            .map_err(error)?;
        let actor = view.audit_label();
        let scope = Scope::new(view.owner().session_id().to_wire(), actor.clone());
        let digest = Sha256::new()
            .chain_update(scope.session.as_bytes())
            .chain_update([0])
            .chain_update(scope.actor.as_bytes())
            .chain_update([0])
            .chain_update(method.as_bytes())
            .chain_update([0])
            .chain_update(req.get_ref().encode_to_vec())
            .finalize()
            .into();
        let ticket = self.receipts.lock().await.start(&scope, id, digest)?;
        if let Ticket::Follow {
            mut reply,
            in_flight,
        } = ticket
        {
            self.record_replay(&actor, method, id, in_flight)?;
            crate::history::step("retry", if in_flight { "following" } else { "cached" });
            let outcome = reply
                .wait_for(Option::is_some)
                .await
                .map_err(|_| Status::aborted("会话已结束"))?
                .clone()
                .ok_or_else(|| Status::internal("回执丢失"))??;
            return O::decode(outcome.as_slice())
                .map(Response::new)
                .map_err(|_| Status::internal("回执无法解析"));
        }
        let result = match self.record("accepted", &actor, method, Some(id)) {
            Ok(()) => run(req).await,
            Err(status) => Err(status),
        };
        let completion = if result.is_ok() {
            "rpc_ok"
        } else {
            "rpc_error"
        };
        let result = match self.record(completion, &actor, method, Some(id)) {
            Ok(()) => result,
            Err(_) => Err(Status::unknown(
                "回执审计失败，须查询设备与事务记录，禁止重放",
            )),
        };
        let stored = result
            .as_ref()
            .map(|r| r.get_ref().encode_to_vec())
            .map_err(cached_failure);
        self.receipts.lock().await.finish(&scope, id, stored);
        tracing::info!(%actor,method,id,ok=result.is_ok(),"交互请求收尾");
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_failure_keeps_public_diagnosis_and_budgets_binary_metadata() {
        let mut failure = Status::invalid_argument("拒绝");
        failure
            .metadata_mut()
            .insert("x-openape-code", "4033".parse().unwrap());
        failure
            .metadata_mut()
            .insert("x-openape-lease", "private".parse().unwrap());
        failure.metadata_mut().insert_bin(
            openape_diag::DIAGNOSTIC_PAYLOAD_HEADER,
            tonic::metadata::MetadataValue::from_bytes(b"public"),
        );
        let cached = cached_failure(&failure);
        assert_eq!(cached.metadata().get("x-openape-code").unwrap(), "4033");
        assert!(cached.metadata().get("x-openape-lease").is_none());
        assert!(
            cached
                .metadata()
                .get_bin(openape_diag::DIAGNOSTIC_PAYLOAD_HEADER)
                .is_some()
        );
        assert!(error_size(&cached) > cached.message().len() + 10);
    }

    fn test_scope(name: &str) -> Scope {
        Scope::new(name, format!("cli:tester@{name}"))
    }

    #[tokio::test]
    async fn concurrent_duplicates_share_a_receipt_and_eviction_never_replays() {
        let mut receipts = Receipts::default();
        let scope = test_scope("concurrent");
        assert!(matches!(
            receipts.start(&scope, 1, [1; 32]),
            Ok(Ticket::Run)
        ));
        let Ok(Ticket::Follow {
            mut reply,
            in_flight,
        }) = receipts.start(&scope, 1, [1; 32])
        else {
            panic!("应合并")
        };
        assert!(in_flight);
        assert!(receipts.start(&scope, 1, [2; 32]).is_err());
        receipts.finish(&scope, 1, Ok(vec![7]));
        reply.changed().await.expect("收到回执");
        assert_eq!(
            reply
                .borrow()
                .as_ref()
                .expect("已完成")
                .as_ref()
                .expect("成功"),
            &[7]
        );
        for id in 2..=257 {
            receipts.start(&scope, id, [0; 32]).expect("准入");
        }
        assert!(receipts.start(&scope, 1, [1; 32]).is_err());
        assert!(receipts.start(&scope, 258, [0; 32]).is_err());
        receipts.finish(&scope, 2, Ok(vec![0; BUDGET + 1]));
        assert!(receipts.start(&scope, 258, [0; 32]).is_ok());
        assert!(receipts.sessions.get(&scope).expect("会话").used <= BUDGET);
    }

    #[test]
    fn session_scopes_isolate_receipts_watermarks_and_digests() {
        let mut receipts = Receipts::default();
        let first = test_scope("first");
        let second = test_scope("second");
        let third = test_scope("third");
        assert!(matches!(
            receipts.start(&first, 1, [1; 32]),
            Ok(Ticket::Run)
        ));
        receipts.finish(&first, 1, Ok(vec![1]));
        let Ok(Ticket::Follow { in_flight, .. }) = receipts.start(&first, 1, [1; 32]) else {
            panic!("同会话应命中回执")
        };
        assert!(!in_flight, "已完成回执重放不应标记为在途合并");
        assert!(receipts.start(&first, 1, [2; 32]).is_err());

        assert!(matches!(
            receipts.start(&second, 1, [1; 32]),
            Ok(Ticket::Run)
        ));
        receipts.finish(&second, 1, Ok(vec![2]));
        assert!(
            matches!(receipts.start(&third, 1, [9; 32]), Ok(Ticket::Run)),
            "新会话不得继承旧会话的高水位或摘要"
        );
    }

    #[test]
    fn capacity_counts_in_flight_and_evicts_oldest_completed_first() {
        let mut receipts = Receipts::default();
        let scope = test_scope("capacity");
        for id in 1..=CAPACITY as u64 {
            assert!(matches!(
                receipts.start(&scope, id, [1; 32]),
                Ok(Ticket::Run)
            ));
        }
        {
            let session = receipts.sessions.get(&scope).expect("会话");
            assert_eq!(session.entries.len(), CAPACITY);
            assert_eq!(session.used, CAPACITY * BASE);
        }

        let full = receipts
            .start(&scope, CAPACITY as u64 + 1, [1; 32])
            .err()
            .expect("在途请求占满容量时不可淘汰");
        assert_eq!(full.code(), tonic::Code::ResourceExhausted);

        receipts.finish(&scope, 1, Ok(vec![9]));
        assert!(matches!(
            receipts.start(&scope, CAPACITY as u64 + 1, [1; 32]),
            Ok(Ticket::Run)
        ));
        {
            let session = receipts.sessions.get(&scope).expect("会话");
            assert!(!session.entries.contains_key(&1));
            assert_eq!(session.entries.len(), CAPACITY);
        }

        let evicted = receipts
            .start(&scope, 1, [1; 32])
            .err()
            .expect("已淘汰编号不得重跑");
        assert_eq!(evicted.code(), tonic::Code::OutOfRange);
        assert_eq!(
            receipts.sessions.get(&scope).expect("会话").entries.len(),
            CAPACITY
        );

        for id in 2..=CAPACITY as u64 + 1 {
            receipts.finish(&scope, id, Ok(vec![0]));
        }
        assert!(matches!(
            receipts.start(&scope, CAPACITY as u64 + 2, [1; 32]),
            Ok(Ticket::Run)
        ));
        let session = receipts.sessions.get(&scope).expect("会话");
        assert!(!session.entries.contains_key(&2));
        assert!(session.entries.contains_key(&(CAPACITY as u64 + 2)));
        assert_eq!(session.entries.len(), CAPACITY);
        assert!(session.used <= BUDGET);
    }

    #[test]
    fn byte_budget_evicts_completed_entries_and_quarantines_oversized_replies() {
        let mut receipts = Receipts::default();
        let scope = test_scope("budget");
        let max_reply = BUDGET - BASE;
        assert!(matches!(
            receipts.start(&scope, 1, [1; 32]),
            Ok(Ticket::Run)
        ));
        receipts.finish(&scope, 1, Ok(vec![0; max_reply]));
        assert_eq!(receipts.sessions.get(&scope).expect("会话").used, BUDGET);
        {
            let entry = receipts
                .sessions
                .get(&scope)
                .expect("会话")
                .entries
                .get(&1)
                .expect("保留回执");
            let stored = entry.reply.borrow();
            assert_eq!(
                stored
                    .as_ref()
                    .expect("已完成")
                    .as_ref()
                    .expect("成功")
                    .len(),
                max_reply
            );
        }

        assert!(matches!(
            receipts.start(&scope, 2, [2; 32]),
            Ok(Ticket::Run)
        ));
        {
            let session = receipts.sessions.get(&scope).expect("会话");
            assert!(!session.entries.contains_key(&1));
            assert_eq!(session.used, BASE);
        }
        receipts.finish(&scope, 2, Ok(vec![1; 64]));
        assert_eq!(receipts.sessions.get(&scope).expect("会话").used, BASE + 64);

        let mut oversized = Receipts::default();
        let oversized_scope = test_scope("oversized");
        assert!(matches!(
            oversized.start(&oversized_scope, 1, [1; 32]),
            Ok(Ticket::Run)
        ));
        oversized.finish(&oversized_scope, 1, Ok(vec![0; max_reply + 1]));
        {
            let session = oversized.sessions.get(&oversized_scope).expect("会话");
            let entry = session.entries.get(&1).expect("超限状态仍保留");
            assert_eq!(entry.bytes, BASE);
            let stored = entry.reply.borrow();
            let error = stored
                .as_ref()
                .expect("已完成")
                .as_ref()
                .expect_err("超限转错误");
            assert_eq!(error.code(), tonic::Code::OutOfRange);
        }
        assert_eq!(
            oversized.sessions.get(&oversized_scope).expect("会话").used,
            BASE
        );
        assert!(matches!(
            oversized.start(&oversized_scope, 2, [2; 32]),
            Ok(Ticket::Run)
        ));
        assert_eq!(
            oversized
                .sessions
                .get(&oversized_scope)
                .expect("会话")
                .entries
                .len(),
            2
        );
        assert!(matches!(
            oversized.start(&oversized_scope, 1, [1; 32]),
            Ok(Ticket::Follow {
                in_flight: false,
                ..
            })
        ));

        let mut occupied = Receipts::default();
        let occupied_scope = test_scope("occupied");
        assert!(matches!(
            occupied.start(&occupied_scope, 1, [1; 32]),
            Ok(Ticket::Run)
        ));
        assert!(matches!(
            occupied.start(&occupied_scope, 2, [2; 32]),
            Ok(Ticket::Run)
        ));
        occupied.finish(&occupied_scope, 1, Ok(vec![0; max_reply]));
        {
            let session = occupied.sessions.get(&occupied_scope).expect("会话");
            let entry = session.entries.get(&1).expect("在途占用下超限");
            assert_eq!(entry.bytes, BASE);
            let stored = entry.reply.borrow();
            let error = stored
                .as_ref()
                .expect("已完成")
                .as_ref()
                .expect_err("无法腾挪时转错误");
            assert_eq!(error.code(), tonic::Code::OutOfRange);
        }
        assert!(occupied.sessions.get(&occupied_scope).expect("会话").used <= BUDGET);
    }

    #[test]
    fn recovery_boundaries_evicted_highest_request_never_runs_twice() {
        let mut cache = SessionReceipts::default();
        for id in [41, 42] {
            assert!(matches!(cache.start(id, [5; 32]), Ok(Ticket::Run)));
        }
        // 两个在途请求，编号 42 先完成。保留正在等待的调用方。
        let Ok(Ticket::Follow {
            reply,
            in_flight: true,
        }) = cache.start(42, [5; 32])
        else {
            panic!("重复请求没有跟随原操作");
        };
        cache.finish(42, Ok(vec![7]));
        // 41 的结果恰好可独占预算，须只淘汰已经完成的 42。
        cache.finish(41, Ok(vec![8; BUDGET - BASE]));
        assert_eq!(cache.used, BUDGET);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(reply.borrow().as_ref().unwrap().as_ref().unwrap(), &[7]);
        assert!(matches!(
            cache.start(41, [5; 32]),
            Ok(Ticket::Follow {
                in_flight: false,
                ..
            })
        ));
        let denied = cache
            .start(42, [5; 32])
            .err()
            .expect("被淘汰的最高编号不能再次下发");
        assert_eq!(denied.code(), tonic::Code::OutOfRange);
        assert!(matches!(cache.start(43, [5; 32]), Ok(Ticket::Run)));
        assert_eq!(cache.used, BASE);
    }

    #[test]
    fn recovery_boundaries_inflight_can_complete_at_capacity() {
        let mut cache = SessionReceipts::default();
        assert!(matches!(cache.start(43, [5; 32]), Ok(Ticket::Run)));
        // 条目达到上限时，完成已有操作不应再占一个条目。
        let next = 43 + CAPACITY as u64;
        for id in 44..next {
            assert!(matches!(cache.start(id, [6; 32]), Ok(Ticket::Run)));
        }
        assert!(
            matches!(cache.start(next,[6;32]),Err(e) if e.code()==tonic::Code::ResourceExhausted)
        );
        cache.finish(43, Ok(vec![9]));
        let Ok(Ticket::Follow {
            reply: cached,
            in_flight: false,
        }) = cache.start(43, [5; 32])
        else {
            panic!("满容量时已获准的操作仍应完成");
        };
        assert_eq!(cached.borrow().as_ref().unwrap().as_ref().unwrap(), &[9]);
    }

    #[test]
    fn recovery_boundaries_impossible_reply_never_evicts_a_previous_write_receipt() {
        let mut cache = SessionReceipts::default();
        assert!(matches!(cache.start(1, [1; 32]), Ok(Ticket::Run)));
        cache.finish(1, Ok(vec![4, 2]));
        assert!(matches!(cache.start(2, [2; 32]), Ok(Ticket::Run)));
        cache.finish(2, Ok(vec![0; BUDGET - BASE + 1]));
        let Ok(Ticket::Follow {
            reply: old,
            in_flight: false,
        }) = cache.start(1, [1; 32])
        else {
            panic!("不可能入库的响应不应挤掉另一笔写入凭据");
        };
        assert_eq!(old.borrow().as_ref().unwrap().as_ref().unwrap(), &[4, 2]);
        let Ok(Ticket::Follow {
            reply: large,
            in_flight: false,
        }) = cache.start(2, [2; 32])
        else {
            panic!("过大的操作仍需保留禁止重复执行的终态");
        };
        assert_eq!(
            large
                .borrow()
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .code(),
            tonic::Code::OutOfRange
        );
        assert_eq!(cache.used, 2 * BASE + 2);
    }
}
