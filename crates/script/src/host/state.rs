//! 状态迁移与快照准入。
use std::collections::BTreeSet;

use crate::abi::{Code, Phase, StateEntry, StateSnapshot, state_payload_bytes};
use crate::error::ScriptError;
use crate::wire;

/// 有状态迁移：状态版本一致、快照能原样往返，才算兼容。
pub(super) fn migrate(
    previous: &StateSnapshot,
    fresh: StateSnapshot,
    max_state_bytes: usize,
) -> Result<StateSnapshot, ScriptError> {
    let fresh = validate_state_snapshot(&fresh, max_state_bytes, Phase::Host)?;
    if previous.version != fresh.version {
        return Err(ScriptError::new(
            Phase::Host,
            Code::StateTooLarge,
            format!(
                "状态版本不兼容：旧 {}，新 {}",
                previous.version, fresh.version
            ),
        )
        .advice("升级脚本时保持 state_version 不变，或显式重新初始化并接受空洞"));
    }
    validate_state_snapshot(previous, max_state_bytes, Phase::Host)
}

pub(super) fn check_state_budget(
    entries: &[StateEntry],
    max_state_bytes: usize,
    phase: Phase,
) -> Result<(), ScriptError> {
    if entries.len() > crate::abi::limits::STATE_ENTRIES {
        return Err(ScriptError::new(
            phase,
            Code::StateTooLarge,
            "候选状态条目数超限",
        ));
    }
    let total = state_payload_bytes(entries);
    if total > max_state_bytes {
        return Err(ScriptError::new(
            phase,
            Code::StateTooLarge,
            format!("状态字节总量 {total} 超过上限 {max_state_bytes}"),
        ));
    }
    Ok(())
}

/// 状态快照准入：键唯一、预算内、有限浮点且线格式往返一致。
pub(super) fn validate_state_snapshot(
    snapshot: &StateSnapshot,
    max_state_bytes: usize,
    phase: Phase,
) -> Result<StateSnapshot, ScriptError> {
    check_state_budget(&snapshot.entries, max_state_bytes, phase)?;
    let mut keys = BTreeSet::new();
    for entry in &snapshot.entries {
        if !keys.insert(entry.key.as_str()) {
            return Err(ScriptError::new(
                Phase::Host,
                Code::DuplicateKey,
                format!("状态快照键重复：{}", entry.key),
            ));
        }
    }
    let encoded = wire::encode_state(snapshot)?;
    let decoded = wire::decode_state(&encoded)?;
    if decoded != *snapshot {
        return Err(ScriptError::new(
            Phase::Host,
            Code::StateTooLarge,
            "状态快照往返不一致",
        ));
    }
    Ok(decoded)
}
