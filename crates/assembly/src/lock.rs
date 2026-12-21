//! 进程级设备锁。
//!
//! CAN 硬件通常不允许两个进程同时打开同一条通道，CLI 与 daemon 若各开一次
//! 就会互相打死（D-18）。锁文件按（后端, 通道）落在系统临时目录，占用者
//! 持有系统排他锁直到句柄关闭。文件持续保留，避免删除后产生两个锁对象。

use std::fs;
use std::path::{Path, PathBuf};

use openape_diag::{Domain, Fault, FaultCode, Severity};

/// 一把设备锁。丢弃即释放。
#[derive(Debug)]
pub struct DeviceLock {
    path: PathBuf,
    _file: fs::File,
}

impl DeviceLock {
    /// 占用（后端, 通道）。已被活进程占用时返回 [`Domain::Session`] 故障。
    pub fn acquire(backend: &str, channel: &str) -> Result<Self, Fault> {
        let dir = lock_dir();
        fs::create_dir_all(&dir).map_err(|err| io_fault(&dir, err))?;
        let path = dir.join(file_name(backend, channel));

        // 只锁句柄，不改写临时目录中可能预先存在的文件。
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|err| io_fault(&path, err))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(Fault::new(
                    FaultCode::from_const(Domain::Session, 1),
                    Severity::Error,
                    format!("{channel} 已被占用"),
                )
                .with_context("channel", channel.to_owned())
                .with_context("backend", backend.to_owned())
                .with_hint("停掉占用者，或用 `--via-daemon` 复用它的会话"));
            }
            Err(fs::TryLockError::Error(err)) => return Err(io_fault(&path, err)),
        }
        Ok(Self { path, _file: file })
    }

    /// 锁文件路径，便于日志与排障。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn lock_dir() -> PathBuf {
    std::env::temp_dir().join("openape-locks")
}

fn file_name(backend: &str, channel: &str) -> String {
    // 全字节编码，避免分隔符、非 ASCII 字符和大小写不敏感文件系统上的冲突。
    let encode = |s: &str| {
        s.as_bytes().iter().fold(String::new(), |mut out, byte| {
            use std::fmt::Write;
            let _ = write!(out, "{byte:02x}");
            out
        })
    };
    format!("{}-{}.lock", encode(backend), encode(channel))
}

fn io_fault(path: &Path, err: std::io::Error) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, 2),
        Severity::Error,
        format!("锁文件 {} 操作失败：{err}", path.display()),
    )
    .with_hint("检查临时目录是否可写")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_channel(tag: &str) -> String {
        format!("t{}{}", std::process::id(), tag)
    }

    #[test]
    fn second_acquire_on_same_channel_is_refused() {
        let channel = unique_channel("a");
        let first = DeviceLock::acquire("socketcan", &channel).expect("首次能拿到");
        let err = DeviceLock::acquire("socketcan", &channel).expect_err("第二次应被拒");
        assert_eq!(err.code().domain(), Domain::Session);
        assert!(err.message().contains(&channel), "故障要说明是哪个通道");
        drop(first);
    }

    #[test]
    fn dropping_the_lock_releases_the_channel() {
        let channel = unique_channel("b");
        {
            let _lock = DeviceLock::acquire("socketcan", &channel).expect("首次能拿到");
        }
        DeviceLock::acquire("socketcan", &channel).expect("释放后能再拿");
    }

    #[test]
    fn stale_lock_from_dead_process_is_reclaimed() {
        let channel = unique_channel("c");
        let dir = lock_dir();
        fs::create_dir_all(&dir).expect("建目录");
        let path = dir.join(file_name("socketcan", &channel));
        // 遗留内容不参与互斥判定。
        fs::write(&path, u32::MAX.to_string()).expect("写陈旧锁");
        let lock = DeviceLock::acquire("socketcan", &channel).expect("应接管陈旧锁");
        assert_eq!(lock.path(), path);
        // Windows 的独占锁会阻止另一个句柄读取文件。
        drop(lock);
        assert_eq!(
            fs::read_to_string(&path).expect("旧内容应保留"),
            u32::MAX.to_string()
        );
    }

    #[test]
    fn different_channels_do_not_collide() {
        let a = unique_channel("d");
        let b = unique_channel("e");
        let _first = DeviceLock::acquire("socketcan", &a).expect("能拿");
        DeviceLock::acquire("socketcan", &b).expect("不同通道互不影响");
    }

    #[test]
    fn distinct_keys_have_distinct_paths() {
        assert_ne!(file_name("a", "b:c"), file_name("a", "b/c"));
        assert_ne!(file_name("a-b", "c"), file_name("a", "b-c"));
        assert_ne!(file_name("a", "B"), file_name("a", "b"));
    }

    #[test]
    fn directory_at_lock_path_is_an_io_error() {
        let channel = unique_channel("io");
        let path = lock_dir().join(file_name("test", &channel));
        fs::create_dir_all(&path).unwrap();
        let err = DeviceLock::acquire("test", &channel).unwrap_err();
        fs::remove_dir(&path).unwrap();
        assert!(err.message().contains("操作失败"));
    }
}
