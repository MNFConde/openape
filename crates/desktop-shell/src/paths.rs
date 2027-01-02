//! 桌面壳要在两种布局下找到两个东西：daemon 可执行文件与前端产物。
//!
//! 打包态：安装目录里 `openape-desktop.exe` 与 `openaped.exe`、`ui/` 并排。
//! 开发态：`target/debug/` 里只有 exe，前端在仓库根的 `ui/dist`，所以往上找。
//! 两条都不改配置——配置项留给"用户想指别处"的情形（环境变量，见 `main.rs`）。

use std::path::{Path, PathBuf};

/// 往上找几层。开发态是 `crates/ui-tauri/target/debug` 这种深度，四层够。
const MAX_UP: usize = 4;

/// daemon 可执行文件名（带平台后缀）。
pub fn daemon_file_name() -> String {
    executable_name("openaped", std::env::consts::EXE_SUFFIX)
}

fn executable_name(stem: &str, suffix: &str) -> String {
    format!("{stem}{suffix}")
}

/// 从 `exe_dir` 找 daemon：并排优先，其次开发态的 `target/{debug,release}`。
pub fn find_daemon(exe_dir: &Path) -> Option<PathBuf> {
    find_daemon_named(exe_dir, &daemon_file_name())
}

fn find_daemon_named(exe_dir: &Path, daemon_name: &str) -> Option<PathBuf> {
    let mut dir = Some(exe_dir);
    let mut up = 0;
    while let Some(current) = dir {
        let beside = current.join(daemon_name);
        if beside.is_file() {
            return Some(beside);
        }
        if up < MAX_UP {
            let target = current.join("target");
            for profile in ["debug", "release"] {
                let candidate = target.join(profile).join(daemon_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        dir = current.parent();
        up += 1;
    }
    None
}

/// 某一层里的前端产物：`ui/` 或 `ui/dist/`，认含 `index.html` 的那层。
fn ui_here(base: &Path) -> Option<PathBuf> {
    [base.join("ui"), base.join("ui").join("dist")]
        .into_iter()
        .find(|candidate| candidate.join("index.html").is_file())
}

/// 从 `exe_dir` 找前端产物目录（含 `index.html` 的那一层）。
///
/// 往上找时只认仓库根（含 `Cargo.toml` 的那层），免得一路走到
/// `C:/` 或临时目录，撞上一个碰巧叫 `ui/index.html` 的东西。
pub fn find_ui_dir(exe_dir: &Path) -> Option<PathBuf> {
    if let Some(found) = ui_here(exe_dir) {
        return Some(found);
    }
    let mut dir = exe_dir.parent();
    let mut up = 1;
    while let Some(current) = dir {
        if up > MAX_UP {
            return None;
        }
        if current.join("Cargo.toml").is_file()
            && let Some(found) = ui_here(current)
        {
            return Some(found);
        }
        dir = current.parent();
        up += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// 每个用例一个独立目录，跑完就删。
    struct Sandbox {
        root: PathBuf,
        fixture: PathBuf,
    }

    impl Sandbox {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("openape-shell-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            // TMPDIR 可能就在仓库里。让向上搜索始终停在沙箱内。
            let mut fixture = dir.clone();
            for _ in 0..MAX_UP {
                fixture.push("d");
            }
            fs::create_dir_all(&fixture).expect("建沙箱");
            Self { root: dir, fixture }
        }

        fn touch(&self, relative: &str) -> PathBuf {
            let path = self.fixture.join(relative);
            fs::create_dir_all(path.parent().expect("有父目录")).expect("建父目录");
            fs::write(&path, b"").expect("写文件");
            path
        }

        fn path(&self) -> &Path {
            &self.fixture
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_packaged_layout_finds_both_beside_the_exe() {
        let sandbox = Sandbox::new("packaged");
        let exe = sandbox.touch(&format!(
            "bin/openape-desktop{}",
            std::env::consts::EXE_SUFFIX
        ));
        let daemon = sandbox.touch(&format!("bin/{}", daemon_file_name()));
        sandbox.touch("bin/ui/index.html");

        let exe_dir = exe.parent().expect("有父目录");
        assert_eq!(find_daemon(exe_dir), Some(daemon));
        assert_eq!(
            find_ui_dir(exe_dir),
            Some(sandbox.path().join("bin").join("ui"))
        );
    }

    #[test]
    fn a_dev_layout_walks_up_to_target_and_ui_dist() {
        let sandbox = Sandbox::new("dev");
        sandbox.touch("Cargo.toml");
        let exe = sandbox.touch(&format!(
            "target/debug/openape-desktop{}",
            std::env::consts::EXE_SUFFIX
        ));
        let daemon = sandbox.touch(&format!("target/debug/{}", daemon_file_name()));
        let ui = sandbox.touch("ui/dist/index.html");

        let exe_dir = exe.parent().expect("有父目录");
        assert_eq!(find_daemon(exe_dir), Some(daemon));
        assert_eq!(
            find_ui_dir(exe_dir),
            Some(ui.parent().expect("有父目录").to_path_buf())
        );
    }

    #[test]
    fn executable_suffix_selects_the_platform_name() {
        assert_eq!(executable_name("openaped", ".exe"), "openaped.exe");
        assert_eq!(executable_name("openaped", ""), "openaped");
        assert_eq!(
            daemon_file_name(),
            executable_name("openaped", std::env::consts::EXE_SUFFIX)
        );
    }

    #[test]
    fn a_windows_packaged_layout_finds_sidecar_and_dist_beside_the_shell() {
        let sandbox = Sandbox::new("windows-packaged");
        let exe = sandbox.touch("app/openape-desktop.exe");
        let daemon = sandbox.touch("app/openaped.exe");
        let ui = sandbox.touch("app/ui/dist/index.html");
        let exe_dir = exe.parent().expect("有父目录");

        assert_eq!(
            find_daemon_named(exe_dir, "openaped.exe"),
            Some(daemon),
            "Windows 打包态要认 .exe"
        );
        assert_eq!(
            find_ui_dir(exe_dir),
            Some(ui.parent().expect("有父目录").to_path_buf()),
            "打包态不依赖仓库根，并排 ui/dist 也要认"
        );
    }

    #[test]
    fn a_packaged_ui_dir_wins_over_a_nested_dist_directory() {
        let sandbox = Sandbox::new("ui-priority");
        let exe = sandbox.touch("app/openape-desktop.exe");
        sandbox.touch("app/ui/index.html");
        sandbox.touch("app/ui/dist/index.html");
        let exe_dir = exe.parent().expect("有父目录");

        assert_eq!(
            find_ui_dir(exe_dir),
            Some(exe_dir.join("ui")),
            "同层 ui 与 ui/dist 都能用时，保持现有优先级"
        );
    }

    #[test]
    fn find_daemon_named_requires_the_exact_platform_file_name() {
        let sandbox = Sandbox::new("exe-name");
        let exe = sandbox.touch("app/openape-desktop.exe");
        sandbox.touch("app/openaped");
        let exe_dir = exe.parent().expect("有父目录");

        assert_eq!(
            find_daemon_named(exe_dir, "openaped.exe"),
            None,
            "无后缀文件不能冒充 Windows sidecar"
        );
        let daemon = sandbox.touch("app/openaped.exe");
        assert_eq!(find_daemon_named(exe_dir, "openaped.exe"), Some(daemon));
    }

    #[test]
    fn a_sidecar_beside_the_shell_wins_over_a_workspace_build() {
        let sandbox = Sandbox::new("beside-priority");
        sandbox.touch("Cargo.toml");
        let exe = sandbox.touch("dist/openape-desktop.exe");
        let beside = sandbox.touch("dist/openaped.exe");
        sandbox.touch("target/debug/openaped.exe");

        assert_eq!(
            find_daemon_named(exe.parent().expect("有父目录"), "openaped.exe"),
            Some(beside),
            "安装目录里并排的 sidecar 优先于开发态 target"
        );
    }

    #[test]
    fn dev_daemon_search_falls_back_to_the_release_profile() {
        let sandbox = Sandbox::new("release-fallback");
        sandbox.touch("Cargo.toml");
        let exe = sandbox.touch("openape-desktop.exe");
        let daemon = sandbox.touch("target/release/openaped");

        assert_eq!(
            find_daemon_named(exe.parent().expect("有父目录"), "openaped"),
            Some(daemon)
        );
    }

    #[test]
    fn ui_walk_up_requires_a_repository_marker() {
        let sandbox = Sandbox::new("repo-marker");
        let exe = sandbox.touch("app/bin/openape-desktop.exe");
        let ui = sandbox.touch("ui/dist/index.html");
        let exe_dir = exe.parent().expect("有父目录");

        assert_eq!(
            find_ui_dir(exe_dir),
            None,
            "没有 Cargo.toml 时不能把任意祖先目录当仓库根"
        );
        sandbox.touch("Cargo.toml");
        assert_eq!(
            find_ui_dir(exe_dir),
            Some(ui.parent().expect("有父目录").to_path_buf())
        );
    }

    #[test]
    fn development_targets_stop_one_level_before_ui_search() {
        let sandbox = Sandbox::new("target-depth");
        let daemon = sandbox.touch("target/debug/test-sidecar");
        sandbox.touch("Cargo.toml");
        let ui = sandbox.touch("ui/dist/index.html");
        let inside = sandbox.path().join("a/b/c");
        let limit = inside.join("d");
        fs::create_dir_all(&limit).expect("建边界目录");

        assert_eq!(find_daemon_named(&inside, "test-sidecar"), Some(daemon));
        assert_eq!(find_daemon_named(&limit, "test-sidecar"), None);
        assert_eq!(find_ui_dir(&limit).as_deref(), ui.parent());
    }

    #[test]
    fn ui_walk_up_stops_at_the_depth_limit() {
        let sandbox = Sandbox::new("depth-limit");
        sandbox.touch("Cargo.toml");
        sandbox.touch("ui/dist/index.html");
        let exe = sandbox.touch("a/b/c/d/e/openape-desktop.exe");

        assert_eq!(
            find_ui_dir(exe.parent().expect("有父目录")),
            None,
            "超过 MAX_UP 后不能继续向盘根扫描"
        );
    }

    #[test]
    fn sandbox_hides_an_enclosing_checkout_even_when_temp_dir_is_inside_it() {
        let sandbox = Sandbox::new("nested-checkout");
        let outer_ui = sandbox.root.join("ui");
        fs::create_dir_all(&outer_ui).expect("建外层 UI");
        fs::write(outer_ui.join("index.html"), b"").expect("写外层入口");
        fs::write(sandbox.root.join("Cargo.toml"), b"").expect("写外层仓库标记");
        let bin = sandbox.path().join("bin");
        fs::create_dir_all(&bin).expect("建内层程序目录");
        assert_eq!(find_ui_dir(sandbox.path()), Some(outer_ui));
        assert_eq!(find_ui_dir(&bin), None);
    }

    #[test]
    fn nothing_found_is_none_not_a_guess() {
        let sandbox = Sandbox::new("empty");
        let exe = sandbox.touch(&format!("openape-desktop{}", std::env::consts::EXE_SUFFIX));
        let exe_dir = exe.parent().expect("有父目录");
        assert_eq!(find_daemon(exe_dir), None);
        assert_eq!(find_ui_dir(exe_dir), None);
    }
}
