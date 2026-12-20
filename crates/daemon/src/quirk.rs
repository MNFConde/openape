//! 真机 quirk 档案的只读加载。
//!
//! 归属与供给规则见 [D-30](../../../docs/decisions.md#d-30-真机怪癖档案的归属与只读供给)：
//! 档案由目标 ECU 的负责人维护，daemon 只经 `--quirk-file` 读取并校验，
//! 不写回、不推断、不在运行中改写。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use openape_cal_core::quirk::{QuirkProfile, QuirkStatus, Quirks};
use openape_diag::{Domain, Fault, FaultCode, Severity};

/// 已只读加载的 quirk 档案。保留路径与证据状态，便于启动日志如实转述。
#[derive(Debug, Clone)]
pub struct LoadedQuirks {
    path: PathBuf,
    profile: QuirkProfile,
}

impl LoadedQuirks {
    /// 档案路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 解析后的档案。
    pub fn profile(&self) -> &QuirkProfile {
        &self.profile
    }

    /// 证据状态。
    pub fn status(&self) -> QuirkStatus {
        self.profile.status()
    }

    /// 把档案转成协议层消费的 trait 对象。
    pub fn quirks(&self) -> Arc<dyn Quirks> {
        Arc::new(self.profile.config().clone().quirks())
    }
}

/// 只读加载一份 quirk 档案。
///
/// 文件不存在、不可读、字段拼错或状态非法都直接返回带下一步提示的故障，
/// 不在启动后静默退回默认——半套怪癖比不启动更难排查。
pub fn load(path: &Path) -> Result<LoadedQuirks, Fault> {
    let text = std::fs::read_to_string(path).map_err(|err| {
        quirk_fault(format!("怪癖档案 {} 读不了：{err}", path.display()))
            .with_context("path", path.display().to_string())
            .with_hint("确认 --quirk-file 指向可读的 TOML 文件；daemon 只读加载，不会修改原文件")
    })?;
    let profile = QuirkProfile::from_toml(&text).map_err(|err| {
        quirk_fault(format!("怪癖档案 {} 解析失败：{err}", path.display()))
            .with_context("path", path.display().to_string())
            .with_hint("修正该 TOML 后重启 daemon；未知字段与非法状态会在启动时拒绝")
    })?;
    Ok(LoadedQuirks {
        path: path.to_path_buf(),
        profile,
    })
}

/// 可选的只读加载入口：没给路径时返回 `None`，调用方走规范默认。
pub fn load_optional(path: Option<&Path>) -> Result<Option<LoadedQuirks>, Fault> {
    path.map(load).transpose()
}

fn quirk_fault(message: String) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Internal, 1),
        Severity::Error,
        message,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use openape_cal_core::quirk::PageEcho;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openape-daemon-quirk-{}-{:?}-{name}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    #[test]
    fn a_profile_is_loaded_without_modifying_the_file() {
        let dir = tempdir("read-only");
        let path = dir.join("ecu.toml");
        let before = "\
status = \"guessed\"
source = \"bench-sheet-7\"
page_echo = \"short\"
";
        std::fs::write(&path, before).expect("写测试档案");

        let loaded = load(&path).expect("只读加载应成功");
        assert_eq!(loaded.path(), path.as_path());
        assert_eq!(loaded.status(), QuirkStatus::Guessed);
        assert_eq!(loaded.profile().source(), Some("bench-sheet-7"));
        assert_eq!(loaded.quirks().page_echo(), PageEcho::Short);
        assert_eq!(
            std::fs::read_to_string(&path).expect("读回原文件"),
            before,
            "加载路径不得改写档案"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_path_means_standard_behavior() {
        assert!(load_optional(None).expect("未指定档案不是错误").is_none());
    }

    #[test]
    fn missing_or_bad_files_fail_with_actionable_messages() {
        let missing = Path::new("/definitely/not/here/ecu.toml");
        let err = load(missing).expect_err("缺文件必须报");
        assert!(err.message().contains("读不了"), "{err}");
        assert!(
            err.hint().is_some_and(|hint| hint.contains("--quirk-file")),
            "{err}"
        );

        let dir = tempdir("bad");
        let path = dir.join("bad.toml");
        std::fs::write(&path, "page_echo = \"sideways\"\n").expect("写坏档案");
        let err = load(&path).expect_err("非法值必须报");
        assert!(err.message().contains("解析失败"), "{err}");
        assert!(err.message().contains("page_echo"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
