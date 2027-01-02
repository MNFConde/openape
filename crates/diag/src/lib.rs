//! 维测日志、故障与指标的统一出口。
//!
//! 所有 crate 都依赖本 crate，因此它不得依赖任何业务 crate——见
//! `docs/11-architecture-layers.md` 的 L0 硬约束。

#![forbid(unsafe_code)]

pub mod approval;
pub mod blackbox;
pub mod diagnostic;
mod diagnostic_wire;
mod presets;
pub use diagnostic_wire::{
    DIAGNOSTIC_CODE_HEADER, DIAGNOSTIC_DETAIL_LEVEL_HEADER, DIAGNOSTIC_EXECUTION_HEADER,
    DIAGNOSTIC_PAYLOAD_HEADER, DIAGNOSTIC_RECOVERY_HEADER, DIAGNOSTIC_RETRY_HEADER,
    DIAGNOSTIC_SEVERITY_HEADER, EncodedDiagnostic, ExecutionSummary, MAX_DIAGNOSTIC_METADATA_BYTES,
    MAX_DIAGNOSTIC_WIRE_BYTES, decode_diagnostic, encode_diagnostic, encode_diagnostic_with_limit,
    execution_summary,
};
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
