//! 标定批量写事务账本与重启扫描（P3.03）。
//!
//! 批量写期间进程被强杀时，内存里的原值与未恢复项都会丢。这里在整批下发前
//! 追加一条意图（含事务标识、开始时间与逐项目标），整批返回后追加一条结果。
//! 重启扫描把没有结果的意图与审计记录、写前快照对账：能从回滚审计确认恢复
//! 的项不再上报，其余可能已改动或结果未知的项逐项上报。
//!
//! 重启扫描只读，绝不自动重放整批，也不在无写权时自动回写 ECU。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use openape_cal_core::{SourceMode, Timestamp};
use openape_diag::{Domain, Fault, FaultCode, Severity};
use openape_session::{AuditLog, read_snapshot};
use serde_json::{Value, json};

const SCHEMA_VERSION: u32 = 1;
/// 标定写事务账本文件名。与写入审计、配置事务账本分开。
const WRITE_TX_FILE: &str = "write-tx.jsonl";

/// 批次中的一项目标。账本不复制写入值，避免大 Map 把意图记录撑大。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItemIntent {
    pub(crate) symbol: String,
    pub(crate) address: u32,
    pub(crate) len: usize,
}

/// 未闭合批次中无法确认恢复的一项。
#[derive(Debug, Clone)]
pub(crate) struct UnrestoredItem {
    pub(crate) symbol: String,
    pub(crate) address: u32,
    pub(crate) len: usize,
    pub(crate) reason: String,
    pub(crate) snapshot: Option<PathBuf>,
}

/// 重启时发现的一笔未闭合写事务。
#[derive(Debug, Clone)]
pub(crate) struct PendingWrite {
    pub(crate) tx_id: String,
    pub(crate) actor: String,
    pub(crate) unrestored: Vec<UnrestoredItem>,
}

impl PendingWrite {
    /// 逐项转成现有故障结构，不另造线上协议或错误类型。
    pub(crate) fn faults(&self) -> Vec<Fault> {
        let hint = "写事务未闭合：禁止自动重放整批；请按写前快照与设备独立读回逐项核查恢复";
        let code = FaultCode::from_const(Domain::Session, openape_session::seq::RESTORE);
        if self.unrestored.is_empty() {
            return vec![
                Fault::new(
                    code,
                    Severity::Error,
                    format!(
                        "标定写事务 {} 在进程退出时未闭合：未发现可确认的已写入项；禁止自动重放整批",
                        self.tx_id
                    ),
                )
                .with_hint(hint),
            ];
        }
        self.unrestored
            .iter()
            .map(|item| {
                let snapshot = item
                    .snapshot
                    .as_ref()
                    .map(|_| "；写前快照已保留")
                    .unwrap_or_default();
                Fault::new(
                    code,
                    Severity::Error,
                    format!(
                        "标定写事务 {} 未闭合：{} @ {:#010x}（{} 字节）——{}{}",
                        self.tx_id, item.symbol, item.address, item.len, item.reason, snapshot
                    ),
                )
                .with_hint(hint)
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
enum JournalEntry {
    Intent {
        tx_id: String,
        actor: String,
        mode: SourceMode,
        started_at_ms: u64,
        items: Vec<ItemIntent>,
    },
    Result {
        tx_id: String,
        committed: bool,
        failure: String,
        unrestored: Vec<String>,
        at_unix_ms: u64,
    },
}

impl JournalEntry {
    fn to_json(&self) -> Value {
        match self {
            Self::Intent {
                tx_id,
                actor,
                mode,
                started_at_ms,
                items,
            } => json!({
                "kind": "intent",
                "schema_version": SCHEMA_VERSION,
                "tx_id": tx_id,
                "actor": actor,
                "mode": match mode {
                    SourceMode::ElfOnly => "elf_only",
                    SourceMode::WithA2l => "with_a2l",
                },
                "started_at_ms": started_at_ms,
                "items": items.iter().map(|item| json!({
                    "symbol": item.symbol,
                    "address": item.address,
                    "len": item.len,
                })).collect::<Vec<_>>(),
            }),
            Self::Result {
                tx_id,
                committed,
                failure,
                unrestored,
                at_unix_ms,
            } => json!({
                "kind": "result",
                "schema_version": SCHEMA_VERSION,
                "tx_id": tx_id,
                "committed": committed,
                "failure": failure,
                "unrestored": unrestored,
                "at_unix_ms": at_unix_ms,
            }),
        }
    }

    fn from_json(value: Value) -> Option<Self> {
        if value["schema_version"].as_u64()? != u64::from(SCHEMA_VERSION) {
            return None;
        }
        let tx_id = value["tx_id"].as_str()?.to_owned();
        match value["kind"].as_str()? {
            "intent" => Self::intent_from_json(tx_id, &value),
            "result" => Self::result_from_json(tx_id, &value),
            _ => None,
        }
    }

    fn intent_from_json(tx_id: String, value: &Value) -> Option<Self> {
        let mode = match value["mode"].as_str()? {
            "elf_only" => SourceMode::ElfOnly,
            "with_a2l" => SourceMode::WithA2l,
            _ => return None,
        };
        Some(Self::Intent {
            tx_id,
            actor: value["actor"].as_str()?.to_owned(),
            mode,
            started_at_ms: value["started_at_ms"].as_u64()?,
            items: value["items"]
                .as_array()?
                .iter()
                .map(ItemIntent::from_json)
                .collect::<Option<_>>()?,
        })
    }

    fn result_from_json(tx_id: String, value: &Value) -> Option<Self> {
        Some(Self::Result {
            tx_id,
            committed: value["committed"].as_bool()?,
            failure: value["failure"].as_str()?.to_owned(),
            unrestored: value["unrestored"]
                .as_array()?
                .iter()
                .map(|entry| entry.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
            at_unix_ms: value["at_unix_ms"].as_u64()?,
        })
    }
}

impl ItemIntent {
    fn from_json(item: &Value) -> Option<Self> {
        Some(Self {
            symbol: item["symbol"].as_str()?.to_owned(),
            address: u32::try_from(item["address"].as_u64()?).ok()?,
            len: usize::try_from(item["len"].as_u64()?).ok()?,
        })
    }
}

/// 只追加的标定写事务账本。
#[derive(Debug, Clone)]
pub(crate) struct WriteTxJournal {
    path: PathBuf,
}

impl WriteTxJournal {
    /// 打开（或创建）状态目录下的账本文件路径。文件在首次写入时才创建。
    pub(crate) fn open(state_dir: &Path) -> Result<Self, Fault> {
        std::fs::create_dir_all(state_dir).map_err(|err| io_fault(state_dir, &err))?;
        Ok(Self {
            path: state_dir.join(WRITE_TX_FILE),
        })
    }

    /// 在任何设备写入前登记整批意图。同步落盘失败即拒绝下发。
    pub(crate) fn begin(
        &self,
        actor: &str,
        mode: SourceMode,
        items: Vec<ItemIntent>,
        reference: Option<&str>,
    ) -> Result<String, Fault> {
        let started_at_ms = Timestamp::now().unix_ms();
        let mut tx_id = next_tx_id(started_at_ms);
        if let Some(reference) = reference {
            tx_id.push_str("-ref-");
            tx_id.push_str(reference);
        }
        if tx_id.len() > 96 {
            return Err(tx_fault("批次核查码过长"));
        }
        self.append(&JournalEntry::Intent {
            tx_id: tx_id.clone(),
            actor: actor.to_owned(),
            mode,
            started_at_ms,
            items,
        })?;
        Ok(tx_id)
    }

    /// 批次完成后登记结果。只有成功追加结果才能让下次启动不再按未闭合处理。
    pub(crate) fn finish(
        &self,
        tx_id: &str,
        committed: bool,
        failure: &str,
        unrestored: &[String],
    ) -> Result<(), Fault> {
        self.append(&JournalEntry::Result {
            tx_id: tx_id.to_owned(),
            committed,
            failure: failure.to_owned(),
            unrestored: unrestored.to_vec(),
            at_unix_ms: Timestamp::now().unix_ms(),
        })
    }

    fn append(&self, entry: &JournalEntry) -> Result<(), Fault> {
        let line = serde_json::to_string(&entry.to_json())
            .map_err(|err| tx_fault(format!("写事务账本序列化失败：{err}")))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|err| io_fault(&self.path, &err))?;
        writeln!(file, "{line}").map_err(|err| io_fault(&self.path, &err))?;
        file.sync_data().map_err(|err| io_fault(&self.path, &err))
    }

    fn records(&self) -> Result<Vec<JournalEntry>, Fault> {
        let file = match std::fs::File::open(&self.path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_fault(&self.path, &err)),
        };
        let mut entries = Vec::new();
        for line in BufReader::new(file).lines() {
            let line = line.map_err(|err| io_fault(&self.path, &err))?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(&line)
                && let Some(entry) = JournalEntry::from_json(value)
            {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    /// 启动扫描：只读核对没有结果记录的批次，返回仍需人工核查的未恢复项。
    pub(crate) fn scan_pending(
        &self,
        snapshot_dir: &Path,
        audit: &AuditLog,
    ) -> Result<Vec<PendingWrite>, Fault> {
        let mut intents = Vec::new();
        let mut finished = BTreeSet::new();
        for entry in self.records()? {
            match entry {
                JournalEntry::Intent {
                    tx_id,
                    actor,
                    items,
                    ..
                } => intents.push((tx_id, actor, items)),
                JournalEntry::Result { tx_id, .. } => {
                    finished.insert(tx_id);
                }
            }
        }
        intents.retain(|(id, _, _)| !finished.contains(id));
        if intents.is_empty() {
            return Ok(Vec::new());
        }
        let mut audits = BTreeMap::new();
        for (id, record) in audit.tagged_records()? {
            if let Some(id) = id
                && !finished.contains(&id)
            {
                audits.insert((id, record.address.get()), record);
            }
        }
        let mut pending = Vec::new();
        for (tx_id, actor, items) in intents {
            let snapshots = load_snapshots(snapshot_dir, &tx_id)?;
            let rollback_actor = format!("{actor} (回滚)");
            let mut unrestored = Vec::new();
            for item in &items {
                let snapshot = snapshots.get(&item.address).cloned();
                if let Some(last) = audits.get(&(tx_id.clone(), item.address)) {
                    if last.actor == rollback_actor {
                        continue;
                    }
                    unrestored.push(UnrestoredItem {
                        symbol: item.symbol.clone(),
                        address: item.address,
                        len: item.len,
                        reason: format!("已写入但未确认恢复到原值（最后审计主体 {}）", last.actor),
                        snapshot,
                    });
                } else if snapshot.is_some() {
                    unrestored.push(UnrestoredItem {
                        symbol: item.symbol.clone(),
                        address: item.address,
                        len: item.len,
                        reason: "写入进行中，结果未知（仅有写前快照，无完成审计）".to_owned(),
                        snapshot,
                    });
                }
            }
            pending.push(PendingWrite {
                tx_id,
                actor,
                unrestored,
            });
        }
        Ok(pending)
    }
}

fn load_snapshots(dir: &Path, id: &str) -> Result<BTreeMap<u32, PathBuf>, Fault> {
    let prefix = format!("{id}_");
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(io_fault(dir, &err)),
    };
    let mut snapshots = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|err| io_fault(dir, &err))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name
            .split_once('-')
            .is_some_and(|(_, tail)| tail.starts_with(&prefix))
        {
            continue;
        };
        let path = entry.path();
        let Ok(dataset) = read_snapshot(&path) else {
            continue;
        };
        for snapshot in dataset.entries() {
            snapshots.insert(snapshot.address().get(), path.clone());
        }
    }
    Ok(snapshots)
}

fn next_tx_id(now_ms: u64) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    format!("write-{}-{now_ms}-{serial}", std::process::id())
}

fn tx_fault(message: impl Into<String>) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, openape_session::seq::RESTORE),
        Severity::Error,
        message,
    )
}

fn io_fault(path: &Path, err: &std::io::Error) -> Fault {
    tx_fault(format!("写事务账本 {} 读写失败：{err}", path.display()))
        .with_hint("确认状态目录可写、磁盘未满")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transactions_in_the_same_millisecond_have_distinct_snapshot_ids() {
        let first = next_tx_id(100);
        let second = next_tx_id(100);
        assert_ne!(first, second);
    }

    #[test]
    fn both_journal_records_round_trip_and_require_all_fields() {
        for row in [
            json!({"schema_version":SCHEMA_VERSION,"kind":"intent","tx_id":"id","actor":"local",
                 "mode":"elf_only","started_at_ms":1,"items":[{"symbol":"a","address":u32::MAX,"len":4}]}),
            json!({"schema_version":SCHEMA_VERSION,"kind":"intent","tx_id":"id","actor":"local",
                 "mode":"with_a2l","started_at_ms":0,"items":[]}),
            json!({"schema_version":SCHEMA_VERSION,"kind":"result","tx_id":"id","committed":false,
                "failure":"mismatch","unrestored":["a","b"],"at_unix_ms":2}),
        ] {
            let entry = JournalEntry::from_json(row.clone()).expect("旧格式完整记录");
            assert_eq!(entry.to_json(), row);
            for field in row.as_object().expect("记录").keys() {
                let mut incomplete = row.clone();
                incomplete.as_object_mut().expect("记录").remove(field);
                assert!(JournalEntry::from_json(incomplete).is_none(), "{field}");
            }
        }
    }

    #[test]
    fn malformed_journal_never_returns_a_partial_batch() {
        let valid = json!({"symbol":"a","address":0,"len":4});
        let mut row = json!({"schema_version":SCHEMA_VERSION,"kind":"intent","tx_id":"id","actor":"local",
              "mode":"elf_only","started_at_ms":1,"items":[valid,valid]});
        for (field, bad) in [
            ("symbol", json!(null)),
            ("address", json!(4294967296_u64)),
            ("len", json!(-1)),
        ] {
            let mut broken = row.clone();
            broken["items"][1][field] = bad;
            assert!(JournalEntry::from_json(broken).is_none());
        }
        row["mode"] = json!("unrecognized");
        assert!(JournalEntry::from_json(row).is_none());
        let result = json!({"schema_version":SCHEMA_VERSION,"kind":"result","tx_id":"id","committed":true,
            "failure":"","unrestored":["a",1],"at_unix_ms":2});
        assert!(JournalEntry::from_json(result).is_none());
    }

    #[test]
    fn pending_fault_omits_snapshot_path() {
        let pending = PendingWrite {
            tx_id: "tx-7".to_owned(),
            actor: "operator".to_owned(),
            unrestored: vec![UnrestoredItem {
                symbol: "gain".to_owned(),
                address: 0x1000,
                len: 4,
                reason: "写入进行中，结果未知".to_owned(),
                snapshot: Some(PathBuf::from("/home/private/snapshot.mf4")),
            }],
        };
        let faults = pending.faults();
        assert_eq!(faults.len(), 1);
        assert!(faults[0].message().contains("写前快照已保留"));
        assert!(!faults[0].message().contains("/home/private"));
        assert!(
            !faults[0]
                .hint()
                .unwrap_or_default()
                .contains("/home/private")
        );
    }
}
