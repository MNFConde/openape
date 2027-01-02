use super::evidence::now_ms;
use super::{
    Actor, Binding, Editor, Error, Intent, LiveInputs, OperationId, Phase, Run, Source, Stop,
    Template, WriteState,
};
use openape_diag::{ExecutionState, RecoveryState};
use openape_workbench::{
    identity::{DataKey, Kind},
    takeover::{
        Block, OperationClass, Parameter, Phase as SafetyPhase, Safety, Step, StepKind,
        StepOutcome, Target, TaskId,
    },
};
use std::time::Duration;
use tokio::time::Instant;

pub(super) fn intent(
    template: &Template,
    fingerprint: &str,
    actor: Actor,
    binding: Binding,
    operation: OperationId,
) -> Intent {
    Intent {
        task: TaskId::new(operation.get()),
        operation,
        actor,
        binding,
        capability: "calibration.workflow".into(),
        class: OperationClass::Write,
        channel: template.channel.clone(),
        summary: format!(
            "{} v{} · {} = {} → {}",
            template.id, template.revision, template.symbol, template.expected, template.target
        ),
        parameters: vec![
            Parameter::new("template_sha256", fingerprint),
            Parameter::new("signal", &template.signal),
            Parameter::new("samples", template.samples.to_string()),
            Parameter::new("stable_us", template.stable_us.to_string()),
            Parameter::new("trigger_low", template.trigger.low.to_string()),
            Parameter::new("trigger_high", template.trigger.high.to_string()),
            Parameter::new("accept_low", template.acceptance.low.to_string()),
            Parameter::new("accept_high", template.acceptance.high.to_string()),
        ],
        targets: vec![Target::write(
            DataKey {
                project: template.project_version.clone(),
                source: "workflow".into(),
                channel: template.channel.clone(),
                kind: Kind::Calibration,
                object: template.symbol.clone(),
            },
            template.expected.to_string(),
            template.target.to_string(),
        )],
        steps: vec![Step::new("批准本次标量写入并核对回执", StepKind::Write)],
    }
}

impl Run<'_> {
    /// 只展示完整意图。外部 UI 须通过同一 Safety.confirm 人工确认，MCP 不能用模板批准。
    pub fn propose(&mut self) -> Result<&Intent, Error> {
        if self.poll()? != Phase::Approval || self.proposed {
            return Err(Error::Phase);
        }
        let mean = self.means().0.ok_or(Error::Phase)?;
        self.intent
            .parameters
            .push(Parameter::new("before_mean", mean.to_string()));
        self.intent
            .parameters
            .push(Parameter::new("run", &self.task));
        let result = self
            .safety
            .lock()
            .map_err(|_| Error::Storage)?
            .propose(self.intent.clone(), now_ms());
        if result.is_err() {
            return Err(self.halt(Stop::Denied));
        }
        self.proposed = true;
        self.record("intent_shown");
        Ok(&self.intent)
    }

    pub(super) fn cancel_proposal(&mut self) {
        if self.proposed
            && self.write == WriteState::NotSent
            && let Ok(mut safety) = self.safety.lock()
        {
            let _ = safety.cancel(&Actor::system("workflow"), self.intent.operation, now_ms());
        }
    }

    fn check_approval(&self, safety: &Safety) -> Result<(), Stop> {
        // Safety 允许人工在接管后直接操作，但旧流程即使来自人工也必须停止。
        match safety.block() {
            Some(Block::TakenOver | Block::EmergencyStop) => return Err(Stop::Takeover),
            Some(Block::Disconnected | Block::AwaitingSync | Block::EventGap) => {
                return Err(Stop::Disconnected);
            }
            Some(Block::NotAuthorized) if self.intent.actor.source.is_human() => {}
            Some(_) => return Err(Stop::Denied),
            None => {}
        }
        let approved = self.proposed
            && safety.current().is_some_and(|op| {
                op.intent() == &self.intent
                    && op.phase() == SafetyPhase::Running
                    && op.confirmed_by().is_some_and(|a| a.source == Source::Human)
                    && !op.stop_requested()
                    && !op.device_write_started()
            });
        approved.then_some(()).ok_or(Stop::Denied)
    }

    // 持久占位先于最后一次检查；持锁期间不访问文件系统、不 await。
    fn dispatch(&mut self) -> Result<(), Error> {
        let pending = self.pending();
        if let Err(e) = self.store.reserve(&pending) {
            self.halt(Stop::Failed);
            return Err(e);
        }
        if let Err(reason) = self.begin_step() {
            if self.store.clear(&pending).is_err() {
                return Err(self.halt(Stop::Unknown));
            }
            return Err(self.halt(reason));
        }
        self.phase = Phase::InFlight;
        self.control
            .sent
            .store(true, std::sync::atomic::Ordering::Release);
        self.write = WriteState::InFlight;
        self.record("execute");
        Ok(())
    }

    fn begin_step(&self) -> Result<(), Stop> {
        let mut safety = self.safety.lock().map_err(|_| Stop::Unknown)?;
        let stop = self.control.reason.lock().map_err(|_| Stop::Unknown)?;
        if let Some(reason) = *stop {
            return Err(reason);
        }
        if Instant::now() >= self.deadline {
            return Err(Stop::Timeout);
        }
        if !super::runner::connected(self.control.peer.as_ref()) {
            return Err(Stop::Disconnected);
        }
        self.check_approval(&safety)?;
        safety
            .begin_step(self.intent.operation, now_ms())
            .map_err(|_| Stop::Denied)?;
        Ok(())
    }

    /// 在编辑器完成基线、量程和写权预检后再次检查连接和实时绑定。
    /// 调用方在 recheck 内完成 peer 往返并读取当前输入。断开返回 None，版本由流程复核。
    /// 成功文本仅供本地核查，不写入共享历史。接管不取消已发请求。
    pub async fn execute<F>(&mut self, recheck: F) -> Result<WriteState, Error>
    where
        F: Future<Output = Option<LiveInputs>>,
    {
        if self.poll()? != Phase::Approval {
            return Err(Error::Phase);
        }
        let approval = self
            .safety
            .lock()
            .map_err(|_| Stop::Failed)
            .and_then(|s| self.check_approval(&s));
        if let Err(reason) = approval {
            return Err(self.halt(reason));
        }
        self.record("authorized");
        let editor = self.editor.take().ok_or(Error::Phase)?;
        let mut attempt = Attempt { run: self, editor };
        if attempt.run.intent.actor.source == Source::Ai {
            let id = attempt.run.intent.operation.get();
            crate::history::approved(id, attempt.send(recheck)).await
        } else {
            attempt.send(recheck).await
        }
    }

    fn settle(&mut self, write: WriteState) -> Result<(), Error> {
        self.write = write;
        let outcome = match write {
            WriteState::Committed => StepOutcome::Succeeded,
            WriteState::Rejected => StepOutcome::Failed {
                detail: "写入明确被拒绝".into(),
            },
            _ => StepOutcome::Unknown {
                detail: "请核对任务、独立审计和设备读回，禁止自动重试".into(),
            },
        };
        let id = self.intent.operation;
        let finished = self.safety.lock().ok().and_then(|mut safety| {
            safety.finish_step(id, outcome, now_ms()).ok()?;
            if matches!(
                safety.block(),
                Some(Block::TakenOver | Block::EmergencyStop)
            ) {
                return Some(SafetyPhase::Stopped);
            }
            safety.operation(id).map(|op| op.phase())
        });
        if write == WriteState::Unknown || finished.is_none() {
            return Err(self.halt(Stop::Unknown));
        }
        if self.store.clear(&self.pending()).is_err() {
            return Err(self.halt(Stop::Unknown));
        }
        if write == WriteState::Rejected {
            self.record("rejected");
            return Err(self.halt(Stop::Failed));
        }
        self.record("readback");
        if let Some(reason) = self.control.reason() {
            return Err(self.halt(reason));
        }
        if finished != Some(SafetyPhase::Succeeded) {
            return Err(self.halt(Stop::Takeover));
        }
        self.advance(Phase::Judge, "measure_after");
        Ok(())
    }
}

// Drop 必须区分预检期间的取消与已越过发送点的取消，不能在析构时重发。
struct Attempt<'b, 'a> {
    run: &'b mut Run<'a>,
    editor: &'a mut Editor,
}

impl Attempt<'_, '_> {
    async fn send(
        &mut self,
        recheck: impl Future<Output = Option<LiveInputs>>,
    ) -> Result<WriteState, Error> {
        let run = &mut *self.run;
        let edit = run.template.edit();
        let reference = run.task.clone();
        let mut guard_error = None;
        let before_send = async {
            let checked = tokio::time::timeout_at(run.deadline, recheck).await;
            let result = match checked {
                Ok(Some(live))
                    if live.binding == run.intent.binding
                        && live.project_version == run.template.project_version
                        && live.script == run.script =>
                {
                    run.dispatch()
                }
                Ok(Some(_)) => Err(run.halt(Stop::InvalidInput)),
                Ok(None) => Err(run.halt(Stop::Disconnected)),
                Err(_) => Err(run.halt(Stop::Timeout)),
            };
            result.map_err(|error| {
                guard_error = Some(error);
                "流程审批已失效".to_owned()
            })
        };
        let write = self.editor.commit_referenced(reference, edit, before_send);
        let result = tokio::time::timeout(Duration::from_secs(10), write)
            .await
            .unwrap_or_else(|_| Err(self.editor.take_timeout_error()));
        if let Some(error) = guard_error {
            return Err(error);
        }
        match result {
            Ok(receipt) => {
                run.local_receipt = Some(receipt);
                run.settle(WriteState::Committed)?;
                Ok(run.write)
            }
            Err(error) => {
                run.diagnostic = error.diagnostic().map(|d| d.code());
                run.local_receipt = Some(error.text().to_owned());
                if run.write == WriteState::InFlight {
                    let rejected = error.diagnostic().is_some_and(definite_rejection);
                    let _ = run.settle(if rejected {
                        WriteState::Rejected
                    } else {
                        WriteState::Unknown
                    });
                } else {
                    let _ = run.poll();
                    run.halt(Stop::Failed);
                }
                Err(Error::Editor(Box::new(error)))
            }
        }
    }
}

impl Drop for Attempt<'_, '_> {
    fn drop(&mut self) {
        if self.run.write == WriteState::InFlight {
            let error = self.editor.take_timeout_error();
            self.run.diagnostic = error.diagnostic().map(|d| d.code());
            self.run.local_receipt = Some(error.into_text());
            let _ = self.run.settle(WriteState::Unknown);
        } else if self.run.phase == Phase::Approval {
            self.run.halt(Stop::Disconnected);
        }
    }
}

fn definite_rejection(d: &openape_diag::Diagnostic) -> bool {
    d.execution() == ExecutionState::Rejected && d.recovery() == RecoveryState::NotRequired
}

#[test]
fn only_explicit_rejection_without_recovery_is_final() {
    use openape_diag::{Diagnostic, Domain, FaultCode, Severity};
    let d = Diagnostic::new(
        FaultCode::from_const(Domain::Session, 33),
        Severity::Error,
        "明确拒绝，未下发",
    )
    .with_execution(ExecutionState::Rejected)
    .with_recovery(RecoveryState::NotRequired);
    assert!(definite_rejection(&d));
    assert!(!definite_rejection(
        &d.clone().with_execution(ExecutionState::Unknown)
    ));
    for state in [
        RecoveryState::Unknown,
        RecoveryState::Pending,
        RecoveryState::Failed,
        RecoveryState::Completed,
    ] {
        assert!(!definite_rejection(&d.clone().with_recovery(state)));
    }
}
