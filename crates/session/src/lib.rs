//! 编排引擎：只接收抽象总线，设备选择与打开由装配层完成。

#![forbid(unsafe_code)]

pub mod audit;
pub mod can_signal_stream;
pub mod capture;
mod command_bus;
pub mod config_tx;
pub mod daq_stream;
pub mod dbc_observer;
pub mod engine;
pub mod event;
pub mod lease;
pub mod pages;
pub mod recorder;
pub mod seq;
pub mod source;
pub mod trigger;
pub mod tx;
pub mod write;

pub use audit::{AUDIT_FILE, AuditLog, AuditRecord};
pub use can_signal_stream::{CanSignalReader, CanSignalSample, CanSignalStats, CanSignalStream};
pub use capture::{CaptureConfig, DaqCapture};
pub use config_tx::{
    BadOperationId, ChangeClass, CommitGate, CommitPermit, CommitRefusal, CommitRequest,
    ConfigLedger, ConfigOperation, ConfigSnapshot, DeviceState, IntentKind, JournalRecord,
    LayoutOdt, LayoutRef, OpenIntent, OperationId, PolicyRule, ReviewInput, SnapshotError,
    SnapshotStore, TxOutcome, digest,
};
pub use daq_stream::{DaqSample, DaqStats, DaqStream, DaqStreamReader};
pub use dbc_observer::{
    BindingError, BoundSignal, BoundSignalId, CanObserver, DbcBinding, DecodedFrame, DecodedSignal,
    MappedSignal, MappingError, SignalSelector,
};
pub use engine::{ChannelProbe, Session, SessionConfig};
pub use event::{
    EventReader, EventRecord, EventSequencer, EventSink, EventStream, EventStreamStats,
    SourceRegistry, fresh_instance_id, identity_fault,
};
pub use lease::{
    Actor, ActorKind, DEFAULT_LEASE_TTL, LeaseError, LeaseErrorCode, LeaseGrant, LeaseNextAction,
    LeaseOwner, LeaseSessionId, LeaseState, LeaseToken, LeaseView, WriteLeaseBook,
};
pub use pages::calibration_variables;
pub use recorder::{
    DEFAULT_QUEUE_CAPACITY, Recorder, RecorderChannel, RecorderConfig, RecorderStats,
};
pub use source::{CaptureSource, Captured, FrameChannel, FrameSource, NativeDto, Received};
pub use trigger::{
    Compare, Condition, TriggerConfig, TriggerHandle, TriggerRecorder, TriggerWindow, WindowExport,
    spawn_trigger,
};
pub use write::{RangeVerdict, WriteContext, Written, persist_snapshot, read_snapshot};
