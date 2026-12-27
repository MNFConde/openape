//! 单个交互会话的变更回执。高水位独立于缓存，已淘汰的写请求不能重新执行。
use super::*;
use prost::Message;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use tokio::sync::watch;

const CAPACITY: usize = 256;
const BUDGET: usize = 1024 * 1024;
const BASE: usize = 128;
type Outcome = Result<Vec<u8>, Status>;
#[derive(Debug)]
struct Entry {
    digest: [u8; 32],
    bytes: usize,
    reply: watch::Sender<Option<Outcome>>,
}
#[derive(Default, Debug)]
pub(super) struct Receipts {
    highest: Option<u64>,
    entries: BTreeMap<u64, Entry>,
    used: usize,
}
enum Ticket {
    Run,
    Follow(watch::Receiver<Option<Outcome>>),
}

impl Receipts {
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
            return Ok(Ticket::Follow(entry.reply.subscribe()));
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
            Err(err) => err.message().len(),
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
        let actor = self
            .book
            .lock()
            .await
            .authorize(
                &LeaseToken::parse_wire(token).map_err(error)?,
                Instant::now(),
            )
            .map_err(error)?
            .audit_label();
        let digest = Sha256::new()
            .chain_update(method.as_bytes())
            .chain_update([0])
            .chain_update(req.get_ref().encode_to_vec())
            .finalize()
            .into();
        let ticket = self.receipts.lock().await.start(id, digest)?;
        if let Ticket::Follow(mut rx) = ticket {
            let outcome = rx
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
            .map_err(|e| Status::new(e.code(), e.message()));
        self.receipts.lock().await.finish(id, stored);
        tracing::info!(%actor,method,id,ok=result.is_ok(),"交互请求收尾");
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn concurrent_duplicates_share_a_receipt_and_eviction_never_replays() {
        let mut receipts = Receipts::default();
        assert!(matches!(receipts.start(1, [1; 32]), Ok(Ticket::Run)));
        let Ok(Ticket::Follow(mut follower)) = receipts.start(1, [1; 32]) else {
            panic!("应合并")
        };
        assert!(receipts.start(1, [2; 32]).is_err());
        receipts.finish(1, Ok(vec![7]));
        follower.changed().await.expect("收到回执");
        assert_eq!(
            follower
                .borrow()
                .as_ref()
                .expect("已完成")
                .as_ref()
                .expect("成功"),
            &[7]
        );
        for id in 2..=257 {
            receipts.start(id, [0; 32]).expect("准入");
        }
        assert!(receipts.start(1, [1; 32]).is_err());
        assert!(receipts.start(258, [0; 32]).is_err());
        receipts.finish(2, Ok(vec![0; BUDGET + 1]));
        assert!(receipts.start(258, [0; 32]).is_ok());
        assert!(receipts.used <= BUDGET);
    }

    #[test]
    fn capacity_counts_in_flight_and_evicts_oldest_completed_first() {
        let mut receipts = Receipts::default();
        for id in 1..=CAPACITY as u64 {
            assert!(matches!(receipts.start(id, [1; 32]), Ok(Ticket::Run)));
        }
        assert_eq!(receipts.entries.len(), CAPACITY);
        assert_eq!(receipts.used, CAPACITY * BASE);

        let full = receipts
            .start(CAPACITY as u64 + 1, [1; 32])
            .err()
            .expect("在途请求占满容量时不可淘汰");
        assert_eq!(full.code(), tonic::Code::ResourceExhausted);

        receipts.finish(1, Ok(vec![9]));
        assert!(matches!(
            receipts.start(CAPACITY as u64 + 1, [1; 32]),
            Ok(Ticket::Run)
        ));
        assert!(!receipts.entries.contains_key(&1));
        assert_eq!(receipts.entries.len(), CAPACITY);

        let evicted = receipts
            .start(1, [1; 32])
            .err()
            .expect("已淘汰编号不得重跑");
        assert_eq!(evicted.code(), tonic::Code::OutOfRange);
        assert_eq!(receipts.entries.len(), CAPACITY);

        for id in 2..=CAPACITY as u64 + 1 {
            receipts.finish(id, Ok(vec![0]));
        }
        assert!(matches!(
            receipts.start(CAPACITY as u64 + 2, [1; 32]),
            Ok(Ticket::Run)
        ));
        assert!(!receipts.entries.contains_key(&2));
        assert!(receipts.entries.contains_key(&(CAPACITY as u64 + 2)));
        assert_eq!(receipts.entries.len(), CAPACITY);
        assert!(receipts.used <= BUDGET);
    }

    #[test]
    fn byte_budget_evicts_completed_entries_and_quarantines_oversized_replies() {
        let mut receipts = Receipts::default();
        let max_reply = BUDGET - BASE;
        assert!(matches!(receipts.start(1, [1; 32]), Ok(Ticket::Run)));
        receipts.finish(1, Ok(vec![0; max_reply]));
        assert_eq!(receipts.used, BUDGET);
        {
            let entry = receipts.entries.get(&1).expect("保留回执");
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

        assert!(matches!(receipts.start(2, [2; 32]), Ok(Ticket::Run)));
        assert!(!receipts.entries.contains_key(&1));
        assert_eq!(receipts.used, BASE);
        receipts.finish(2, Ok(vec![1; 64]));
        assert_eq!(receipts.used, BASE + 64);

        let mut oversized = Receipts::default();
        assert!(matches!(oversized.start(1, [1; 32]), Ok(Ticket::Run)));
        oversized.finish(1, Ok(vec![0; max_reply + 1]));
        {
            let entry = oversized.entries.get(&1).expect("超限状态仍保留");
            assert_eq!(entry.bytes, BASE);
            let stored = entry.reply.borrow();
            let error = stored
                .as_ref()
                .expect("已完成")
                .as_ref()
                .expect_err("超限转错误");
            assert_eq!(error.code(), tonic::Code::OutOfRange);
        }
        assert_eq!(oversized.used, BASE);
        assert!(matches!(oversized.start(2, [2; 32]), Ok(Ticket::Run)));
        assert_eq!(oversized.entries.len(), 2);
        assert!(matches!(oversized.start(1, [1; 32]), Ok(Ticket::Follow(_))));

        let mut occupied = Receipts::default();
        assert!(matches!(occupied.start(1, [1; 32]), Ok(Ticket::Run)));
        assert!(matches!(occupied.start(2, [2; 32]), Ok(Ticket::Run)));
        occupied.finish(1, Ok(vec![0; max_reply]));
        {
            let entry = occupied.entries.get(&1).expect("在途占用下超限");
            assert_eq!(entry.bytes, BASE);
            let stored = entry.reply.borrow();
            let error = stored
                .as_ref()
                .expect("已完成")
                .as_ref()
                .expect_err("无法腾挪时转错误");
            assert_eq!(error.code(), tonic::Code::OutOfRange);
        }
        assert!(occupied.used <= BUDGET);
    }
}
