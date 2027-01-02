//! 仅允许无写入令牌的已启动宿主接收内联候选。控制租约不会移交给 Lua。
use super::*;
mod workflow;
use openape_proto as p;
use openape_script::engine::Engine;
use tonic::{Request, Response, Status};
pub(super) use workflow::Latest;

fn version(state: &AppState, id: &InlineScriptIdentity) -> p::ScriptVersion {
    p::ScriptVersion {
        instance: state.sources.instance().to_string(),
        generation: id.script_generation,
        revision: id.config_generation,
        epoch: id.epoch,
        source_digest: id.source_digest.clone(),
        artifact_digest: id.artifact_digest.clone(),
        mapping_digest: id.mapping_digest.clone(),
    }
}

fn runtime(state: &AppState) -> Result<&Arc<ScriptHandle>, Status> {
    state
        .script
        .get()
        .ok_or_else(|| Status::failed_precondition("没有运行中的脚本"))
}

async fn identity(handle: &ScriptHandle) -> Result<InlineScriptIdentity, Status> {
    handle
        .inline_identity()
        .await
        .map_err(|_| Status::failed_precondition("协作需已启动且未授写权的脚本"))
}

#[tonic::async_trait]
impl p::script_runtime_server::ScriptRuntime for OpenApeService {
    async fn inspect(
        &self,
        request: Request<p::Empty>,
    ) -> Result<Response<p::ScriptVersion>, Status> {
        if let Some(key) = request.metadata().get(p::workflow_request::OUTPUT_KEY) {
            return workflow::inspect(
                &self.state,
                key.to_str()
                    .map_err(|_| Status::invalid_argument("输出标识无效"))?,
            )
            .await;
        }
        let id = identity(runtime(&self.state)?).await?;
        Ok(Response::new(version(&self.state, &id)))
    }
    async fn change(
        &self,
        request: Request<p::ScriptChange>,
    ) -> Result<Response<p::ScriptReceipt>, Status> {
        let token = crate::lease::token(&request)?;
        let input = request.into_inner();
        let op = input.operation.as_str();
        let source = input.source;
        match op {
            "deploy" | "trial"
                if !source.trim().is_empty() && source.len() <= 65536 && !source.contains('\0') => {
            }
            "rollback" if source.is_empty() => {}
            _ => return Err(Status::invalid_argument("脚本动作或内联源码无效")),
        }
        let handle = runtime(&self.state)?;
        let id = identity(handle).await?;
        if input.expected.as_ref() != Some(&version(&self.state, &id)) {
            return Err(Status::aborted("脚本审批已失效"));
        }
        let lease = self.authorize(token).await?;
        let actor = lease.actor();
        let journal = |event: &str| {
            self.state
                .interaction
                .record(event, &actor, op, Some(id.script_generation))
        };
        journal("script_begin")?;
        let mut receipt = p::ScriptReceipt::default();
        let result = match op {
            "trial" => {
                let options = handle.inner.lock().await.options.clone();
                let program = options
                    .worker
                    .clone()
                    .ok_or_else(|| Status::failed_precondition("脚本工作进程未配置"))?;
                let config = InitConfig {
                    config_digest: id.mapping_digest.clone(),
                    generation: id.script_generation,
                    fields: 0,
                    limits: host_config(&options).limits,
                };
                let sample =
                    BatchIn::empty(1, id.script_generation, id.epoch.unwrap_or_default(), 1);
                let outcome = tokio::task::spawn_blocking(move || {
                    let mut worker =
                        WorkerEngine::new(WorkerConfig::new(program).with_watchdog(WATCHDOG));
                    let compiled = worker.load(&source, &LoadOptions::default())?;
                    let state = worker.init(&compiled, &config)?;
                    worker.step(&compiled, &state, &sample)
                })
                .await
                .map_err(|_| Status::internal("试运行线程异常"))?;
                if let Ok(output) = outcome {
                    receipt.trial_outputs = output.outputs.len() as u64;
                    receipt.trial_intents = output.intents.len() as u64;
                    if let [intent] = output.intents.as_slice() {
                        receipt.trial_intent_digest = sha256_hex(
                            &[
                                intent.address.to_be_bytes().as_slice(),
                                intent.data.as_slice(),
                            ]
                            .concat(),
                        );
                    }
                    true
                } else {
                    false
                }
            }
            // 必测样例和本机预算由内联换版入口统一注入，RPC 不接受客户端覆盖。
            "deploy" => match handle
                .swap_inline_checked(&id, &source, &WarmupPlan::default())
                .await
            {
                SwapOutcome::Switched { .. } => true,
                SwapOutcome::Rejected { error } => {
                    journal("script_failed")?;
                    // 只透出宿主配置提示与稳定码，避免把 Lua 错误正文带到协作端。
                    let hint = handle
                        .inner
                        .lock()
                        .await
                        .deploy_budget
                        .err()
                        .unwrap_or("候选未通过，核对运行报告后重新审批");
                    return Err(Status::failed_precondition(format!(
                        "{}：{hint}",
                        error.code().as_str()
                    )));
                }
                _ => false,
            },
            _ => matches!(
                handle.rollback_checked(&id).await,
                SwapOutcome::RolledBack { .. }
            ),
        };
        if !result {
            journal("script_failed")?;
            return Err(Status::failed_precondition(
                "脚本未通过，核对运行报告后重新审批",
            ));
        }
        let current = identity(handle).await?;
        if (op == "trial" && current != id)
            || (op != "trial"
                && current.script_generation != id.script_generation.saturating_add(1))
        {
            return Err(Status::internal("操作后脚本代次不符"));
        }
        let report = handle.report().await;
        receipt.current = Some(version(&self.state, &current));
        receipt.batches = report.batches;
        receipt.rejected_intents = report.intents_rejected;
        journal("script_verified")?;
        Ok(Response::new(receipt))
    }
}
