//! `openaped` 的可复用部分：服务实现与路由组装。
//!
//! 二进制只做参数解析与启动，把这两块留给库，测试才能不经子进程直接验证
//! grpc-web、静态托管与样本流。

#![forbid(unsafe_code)]

pub mod adapter;
mod adapter_config;
pub mod boot;
// 保留 daemon 公开类型的定义路径，同时与工程导入共用同一份解析源码。
// 两个 crate 之间仅交换配置文本，不交换这些名义类型。
#[path = "../../assembly/src/config.rs"]
pub mod config;
mod configuration;
mod control;
mod daq_events;
mod editor;
mod history;
mod interaction;
mod lease;
mod observation;
mod project;
pub mod quirk;
pub mod script;
pub mod server;
pub mod service;
mod telemetry;
mod write_tx;

#[cfg(test)]
mod recovery_boundaries;
