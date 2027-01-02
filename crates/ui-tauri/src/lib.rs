//! Tauri 桌面外壳的过渡兼容层（L5，不对外承诺兼容，见 D-20 / D-21）。
//!
//! 可复用的 sidecar 生命周期、启动与路径解析已抽到 `openape-desktop-shell`。
//! 这里重导出旧模块路径，现有 Tauri 入口与外部调用无需同步改名。

pub use openape_desktop_shell::{launch, paths, supervisor};

pub mod page;
