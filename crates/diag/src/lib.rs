//! 维测日志、故障与指标的统一出口。
//!
//! 所有 crate 都依赖本 crate，因此它不得依赖任何业务 crate——见
//! `docs/11-architecture-layers.md` 的 L0 硬约束。

#![forbid(unsafe_code)]

pub mod blackbox;
pub mod diagnostic;
mod diagnostic_wire;
pub use diagnostic_wire::decode_diagnostic;
pub mod fault;
pub mod log;
pub mod metrics;

pub use blackbox::{BlackBox, Entry, EntryBody};
pub use diagnostic::{
    Cause, DetailLevel, Diagnostic, DiagnosticValue, ExecutionState, ObjectKind, RecoveryState,
    RetryCondition, SourceLocation, Target,
};
pub use fault::{Domain, Fault, FaultCode, Severity};
pub use log::{Direction, Verbosity};
pub use metrics::{Metrics, Snapshot};
