use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) struct TestDir(PathBuf);

impl TestDir {
    pub(super) fn create(suite: &str) -> Self {
        // Windows 可能仍在删除上一用例的目录。进程内不复用名字，跨进程仍靠原子创建。
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        for _ in 0..1024 {
            let index = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("openape-{suite}-{}-{index}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("创建临时目录失败：{err}"),
            }
        }
        panic!("临时目录候选均已被占用")
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn cleanup(mut self) -> std::io::Result<()> {
        // 显式清理成功后，Drop 不能再次删除该路径。
        std::fs::remove_dir_all(&self.0)?;
        self.0.clear();
        Ok(())
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
