//! SQLite 只在工作线程上使用。保留最近约五万步，按整任务淘汰已结束的归档。
//! 未闭合任务不自动清理。超过硬上限时报告历史不完整，不能代替写审计。
use openape_proto as proto;
use rusqlite::{Connection, Result, params};
use std::path::Path;

pub(super) struct Store(Connection);

impl Store {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF;
             PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA wal_autocheckpoint=256;
             PRAGMA journal_size_limit=4194304;
             PRAGMA max_page_count=16384;
             CREATE TABLE IF NOT EXISTS events(
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                task TEXT NOT NULL, step INTEGER NOT NULL,
                phase TEXT NOT NULL, payload TEXT NOT NULL,
                UNIQUE(task,step));
             CREATE TRIGGER IF NOT EXISTS ordered_steps BEFORE INSERT ON events
             WHEN NEW.step != 1 + coalesce((SELECT max(step) FROM events WHERE task=NEW.task),0)
             OR (SELECT phase FROM events WHERE task=NEW.task ORDER BY step DESC LIMIT 1)
                 IN ('done','failed','denied','unknown')
             BEGIN SELECT raise(ABORT, 'invalid task step'); END;",
        )?;
        Ok(Self(db))
    }

    pub(super) fn append(&mut self, event: &proto::TaskEvent) -> Result<u64> {
        // 传输来源只作检索提示。外部传入的标识只有在本库确有对应审批时才保留。
        let mut sanitized;
        let event = if !event.parent.is_empty() && !self.0.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM events WHERE task=? AND step=1 AND phase='intent_shown')"
        )?.query_row([&event.parent], |row| row.get::<_, bool>(0))? {
            sanitized = event.clone();
            sanitized.parent.clear();
            &sanitized
        } else {
            event
        };
        let payload = serde_json::to_string(event)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        self.0
            .prepare_cached("INSERT INTO events(task,step,phase,payload) VALUES (?,?,?,?)")?
            .execute(params![
                event.task,
                i64::try_from(event.step).map_err(|_| rusqlite::Error::InvalidQuery)?,
                event.phase,
                payload
            ])?;
        let seq = self.0.last_insert_rowid();
        if seq % 512 == 0 && seq > 50_000 {
            self.prune(seq - 50_000)?;
        }
        u64::try_from(seq).map_err(|_| rusqlite::Error::InvalidQuery)
    }

    pub(super) fn prune(&self, through: i64) -> Result<()> {
        self.0.execute("DELETE FROM events WHERE task IN (
            SELECT task FROM events WHERE seq<=? AND phase IN ('done','failed','denied','unknown'))",[through])?;
        Ok(())
    }

    pub(super) fn page(&self, q: &proto::TaskQuery) -> Result<Vec<proto::TaskEvent>> {
        let end = if q.before == 0 {
            i64::MAX
        } else {
            i64::try_from(q.before).unwrap_or(i64::MAX)
        };
        let sql = if q.task.is_empty() {
            "SELECT seq,payload,task FROM events WHERE seq<?1 ORDER BY seq DESC LIMIT 32"
        } else {
            "SELECT seq,payload,task FROM events WHERE seq<?1 AND task=?2 ORDER BY seq DESC LIMIT 32"
        };
        let mut statement = self.0.prepare_cached(sql)?;
        let mut rows = if q.task.is_empty() {
            statement.query([end])?
        } else {
            statement.query(params![end, q.task])?
        };
        let mut page = Vec::new();
        let mut complete = self.0.prepare_cached(
            "SELECT count(*)=max(step) AND min(step)=1 AND
             sum(phase IN ('done','failed','denied','unknown'))=1 FROM events WHERE task=?",
        )?;
        while let Some(row) = rows.next()? {
            let payload: String = row.get(1)?;
            let mut event: proto::TaskEvent = serde_json::from_str(&payload).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    1,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            event.seq =
                u64::try_from(row.get::<_, i64>(0)?).map_err(|_| rusqlite::Error::InvalidQuery)?;
            event.incomplete =
                !complete.query_row([row.get::<_, String>(2)?], |r| r.get::<_, bool>(0))?;
            page.push(event);
        }
        Ok(page)
    }
}

#[test]
fn full_database_cannot_publish_a_false_terminal() {
    let mut db = Store::open(Path::new(":memory:")).unwrap();
    let event = proto::TaskEvent {
        task: "crash".into(),
        step: 1,
        phase: "execute".into(),
        ..Default::default()
    };
    db.append(&event).unwrap();
    db.0.execute_batch("PRAGMA max_page_count=6;").unwrap();
    let err = db
        .append(&proto::TaskEvent {
            step: 2,
            phase: "done".into(),
            summary: "a".repeat(65536),
            ..event
        })
        .unwrap_err();
    assert_eq!(err.sqlite_error_code(), Some(rusqlite::ErrorCode::DiskFull));
    let rows = db.page(&proto::TaskQuery::default()).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].incomplete);
}
