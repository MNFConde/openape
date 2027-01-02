//! 复位与核查分开。新急停使旧复位票失效，运行中急停必须先有该运行的签收记录。
use super::*;
const FILE: &str = "workflow.emergency";

/// 读取失败也按闭锁处理。
pub fn latched(dir: &Path) -> bool {
    !matches!(fs::symlink_metadata(dir.join(FILE)),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct StopRecord {
    nonce: String,
    task: Option<String>,
}

fn read(dir: &Path) -> Result<StopRecord, Error> {
    let bytes = read_limited(&dir.join(FILE), 1024, "急停").map_err(|_| Error::Storage)?;
    let record: StopRecord = serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
    require(serde_json::to_vec(&record).map_err(|_| Error::Storage)? == bytes)?;
    require(
        record
            .task
            .as_deref()
            .is_none_or(openape_proto::valid_task_id),
    )?;
    require(record.nonce.len() == 32 && record.nonce.bytes().all(|b| b.is_ascii_hexdigit()))?;
    Ok(record)
}

pub(super) fn held_task(dir: &Path) -> Result<Option<String>, Error> {
    if latched(dir) {
        Ok(read(dir)?.task)
    } else {
        Ok(None)
    }
}

fn persist(dir: &Path, record: &StopRecord) -> Result<(), Error> {
    let bytes = serde_json::to_vec(record).map_err(|_| Error::Storage)?;
    let path = dir.join(FILE);
    let mut f = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|_| Error::Storage)?;
    f.write_all(&bytes)
        .and_then(|()| f.sync_all())
        .map_err(|_| Error::Storage)
}

pub(super) fn reviewed(dir: &Path, task: &str) -> Result<(), Error> {
    if latched(dir) {
        let mut r = read(dir)?;
        if let Some(id) = r.task.take() {
            require(id == task)?;
            persist(dir, &r)?;
        }
    }
    Ok(())
}

/// 一次性、仅限本地人工的复位确认。不得通过协作请求构造。
pub struct Emergency {
    dir: PathBuf,
    record: StopRecord,
    at: Instant,
}

impl Emergency {
    /// 调用者必须先中止本机发起和正在进行的审批。落盘失败仍须维持内存闭锁。
    pub fn trip(dir: &Path, active: Option<&RunWatch>) -> Result<(), Error> {
        fs::create_dir_all(dir).map_err(|_| Error::Storage)?;
        let _lock = lock(dir)?;
        let prior = held_task(dir)?;
        let task = prior.or_else(|| active.map(RunWatch::run_id));
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| Error::Storage)?;
        persist(
            dir,
            &StopRecord {
                nonce: openape_cal_core::hex::encode(&bytes),
                task,
            },
        )
    }

    /// 不准用复位代替人工对账。
    pub fn preview(dir: &Path) -> Result<Self, Error> {
        let record = read(dir)?;
        require(record.task.is_none() && !pending(dir))?;
        Ok(Self {
            dir: dir.into(),
            record,
            at: Instant::now(),
        })
    }

    /// 只移除同一急停闩。既不获取租约也不恢复任何授权。
    pub fn confirm(self) -> Result<(), Error> {
        let dir = &self.dir;
        let _guard = lock(dir)?;
        require(
            self.at.elapsed() < Duration::from_secs(30)
                && !pending(dir)
                && read(dir)? == self.record,
        )?;
        append(
            dir,
            json!({"action":"manual_reset","stop":self.record.nonce}),
        )?;
        fs::remove_file(dir.join(FILE)).map_err(|_| Error::Storage)
    }
}

pub(super) fn stamp(dir: &Path) -> Result<Option<String>, Error> {
    if latched(dir) {
        Ok(Some(read(dir)?.nonce))
    } else {
        Ok(None)
    }
}
