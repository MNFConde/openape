//! 构建脚本：Windows 上生成 Tauri 的资源与配置上下文。
fn main() {
    // 只有 Windows 才构造 Tauri 的壳；其它平台不生成图标、配置与资源脚本，
    // 仍可编译 ui-tauri 的纯 Rust 库与测试。
    #[cfg(windows)]
    tauri_build::build();
}
