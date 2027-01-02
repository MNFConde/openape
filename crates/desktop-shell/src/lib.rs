//! 桌面外壳共用的 daemon 进程管理。
//!
//! 这里只依赖标准库，Tauri 与 GPUI 外壳都可以复用同一套生命周期逻辑：
//! [`supervisor`] 管起停、退避重试与健康探测，[`launch`] 管命令参数与子进程
//! 启动，[`paths`] 管打包态和开发态的 sidecar、前端产物定位。

pub mod launch;
pub mod paths;
pub mod supervisor;
