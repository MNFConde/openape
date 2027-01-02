//! Windows 观测与标定工作台入口。原有 Tauri 壳暂时独立保留。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
extern crate gpui_kit as gpui;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod host;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port = std::env::var("OPENAPE_PORT")
        .unwrap_or_else(|_| "47711".into())
        .parse()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let _guard = runtime.enter();
    let host = host::Host::start(port)?;
    desktop::run(host.clone());
    host.stop();
    Ok(())
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("此工作台仅支持 Windows");
    std::process::ExitCode::FAILURE
}
