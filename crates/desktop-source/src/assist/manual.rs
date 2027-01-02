use super::{AssistedAction, Effect, summary::local_summary};
use crate::{assist::assist_intent, history};
use openape_workbench::takeover::{Actor, OperationClass, OperationId, Safety, StepOutcome};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// MCP 的生命周期由外层审批管线记录。人工按钮仅记录固定操作类别，绝不记录路径与值。
pub(crate) fn local<T, E: Copy + std::fmt::Display>(
    dir: &Path,
    action: AssistedAction,
    unavailable: E,
    unconfirmed: E,
    run: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let entry = action.definition();
    if entry.effect != Effect::Local {
        return Err(unavailable);
    }
    let mut safety = Safety::new();
    safety.connect(now());
    safety.sync_local(now()).map_err(|_| unavailable)?;
    // 新建状态机时的连接/同步没有操作号，不能把同一序号写进共享任务库。
    history::observe_method(&mut safety, dir, entry.id).map_err(|_| unavailable)?;
    let id = getrandom::u64().map_err(|_| unavailable)? | (1 << 63);
    let op = OperationId::new(id);
    let mut intent = assist_intent(id, entry.id, true, local_summary(&action), vec![], None);
    intent.actor = Actor::human("desktop");
    intent.class = OperationClass::Query;
    safety.propose(intent, now()).map_err(|_| unavailable)?;
    safety.begin_step(op, now()).map_err(|_| unavailable)?;
    let result = run();
    let outcome = match &result {
        Ok(_) => StepOutcome::Succeeded,
        Err(e) => StepOutcome::Failed {
            detail: e.to_string(),
        },
    };
    safety
        .finish_step(op, outcome, now())
        .map_err(|_| unconfirmed)?;
    result
}
