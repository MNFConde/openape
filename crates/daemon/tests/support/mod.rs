use std::path::{Path, PathBuf};

pub(super) struct TestDir(PathBuf);

impl TestDir {
    pub(super) fn create(suite: &str) -> Self {
        // Windows 并发启动时可能读到相同墙钟值。只有原子创建成功才能拥有目录。
        for index in 0..1024 {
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
        // 删除成功后其他测试可以立刻复用这个名字，Drop 不能再删一次。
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
