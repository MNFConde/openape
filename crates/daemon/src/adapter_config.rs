//! 配置驱动接入的服务编排（M9-02）。
//!
//! 这一层只做编排：解析与校验调 `config`，判定与记账调 `session::config_tx`，
//! 设备侧走既有的 `Exclusive::reconfigure_daq` 与装配层的打开入口。判定逻辑
//! 一处不写两遍——守卫、变更类别与摘要都是纯函数或 `session` 里的类型。
//!
//! 四条口径：
//!
//! - **一次发布**：配置、字段映射、摘要与新代次在同一把配置写锁内一起落地，
//!   读者看不到半发布的状态；已经出队的事件仍持有旧映射（`Arc`）。
//! - **软件侧与设备侧分开报**：未下发、已确认、已恢复、未知四态；未知一律不
//!   发布并要求重新建链。
//! - **先落盘再下发**：快照原子写入并同步，再追加意图，任一步失败零下发。
//! - **守卫是唯一入口**：`Apply`、`Rollback` 与旧的 `SetConfig` 都走
//!   [`crate::adapter_config::review`] 那一次复核，M9-04 在同一入口扩展。

use std::time::{Duration, Instant};

use openape_cal_core::Timestamp;
use openape_cal_core::adapter::{ConfigRevision, ConnectionEpoch, DaemonInstanceId};
use openape_diag::{Domain, Fault, FaultCode, Severity};
use openape_proto as proto;
use openape_session::{
    ChangeClass, CommitGate, CommitPermit, CommitRefusal, CommitRequest, ConfigLedger,
    ConfigOperation, ConfigSnapshot, DeviceState, IntentKind, JournalRecord, LayoutOdt, LayoutRef,
    OpenIntent, OperationId, PolicyRule, ReviewInput, SnapshotStore, TxOutcome,
};
use tonic::{Request, Response, Status};

use crate::config::{BootConfig, ConnectionConfig};
use crate::service::{AppState, ConfigTxState, OpenApeService, to_status};

/// 提交入口的形态。`Apply`、`Rollback` 与旧 `SetConfig` 三个入口按它决定怎么报拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    /// 新线上入口（`Apply` / `Rollback`）：守卫拒绝按稳定码报。
    AdapterConfig,
    /// 旧 `Configuration/SetConfig`：拒绝按 gRPC 状态码报，且任何变更都要求先断开。
    Legacy,
}

/// 一次提交的内部形态。
struct Submission {
    /// 候选配置文档。回滚时为 `None`。
    toml: Option<String>,
    /// 操作标识。
    operation: OperationId,
    /// 主体。
    actor: String,
    /// 请求方认为的实例标识。
    instance: DaemonInstanceId,
    /// 请求方基于的代次。
    expected_revision: ConfigRevision,
    /// 请求方认为的建链代次。不给就只按代次与摘要复核。
    expected_epoch: Option<ConnectionEpoch>,
    /// 操作类别。
    operation_kind: ConfigOperation,
    /// 入口。
    entry: Entry,
}

/// 提交结果与落地后的有效配置。旧入口还要用后者拼它的返回形状。
pub(crate) struct Submitted {
    pub(crate) result: proto::ConfigCommitResult,
    pub(crate) config: BootConfig,
}

/// 提交被拒时的结论。
struct Conclusion {
    committed: bool,
    code: &'static str,
    message: String,
    next_action: String,
    class: ChangeClass,
    device: DeviceState,
}

impl Conclusion {
    fn refused(refusal: &CommitRefusal, class: ChangeClass) -> Self {
        // 权限与模式限制逐条给自己的稳定码：调用方按码决定退让还是放弃。
        let code = match refusal {
            CommitRefusal::Policy { rule } => rule.label(),
            other => other.code(),
        };
        Self {
            committed: false,
            code,
            message: refusal.to_string(),
            next_action: refusal.next_action().to_owned(),
            class,
            device: DeviceState::NotDispatched,
        }
    }

    fn local(
        code: &'static str,
        message: impl Into<String>,
        next_action: &str,
        class: ChangeClass,
    ) -> Self {
        Self {
            committed: false,
            code,
            message: message.into(),
            next_action: next_action.to_owned(),
            class,
            device: DeviceState::NotDispatched,
        }
    }
}

/// 自动编号的配置操作标识：旧入口按进程内序号生成，便于账本对账。
fn auto_operation_id() -> OperationId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
    OperationId::auto(std::process::id(), serial)
}

/// 一次提交的全部输入。参数多，捆成一个结构。
pub(crate) struct CommitArgs<'a> {
    /// 候选配置文档。回滚时为 `None`。
    pub(crate) toml: Option<String>,
    /// 操作标识。
    pub(crate) operation_id: &'a str,
    /// 主体。
    pub(crate) actor: &'a str,
    /// 请求方认为的实例标识。空表示用当前实例。
    pub(crate) instance: &'a str,
    /// 请求方基于的代次。
    pub(crate) expected_revision: u64,
    /// 请求方认为的建链代次。
    pub(crate) expected_epoch: Option<u64>,
    /// 操作类别。
    pub(crate) operation_kind: ConfigOperation,
    /// 入口。
    pub(crate) entry: Entry,
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn tx_fault(message: impl Into<String>) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, openape_session::seq::CONFIG_TX),
        Severity::Error,
        message,
    )
    .with_hint("确认状态目录可写、磁盘未满")
}

/// 启动扫描：未闭合的意图按规则处置，返回仍需核查的那些。
///
/// 纯软件变更随重启失效，补记结果后结案；涉及设备的不猜——冻结来源，等独立
/// 读回与授权核查。**不**按启动配置推断旧结果，也不重放任何命令。
pub(crate) fn scan_on_startup(
    snapshots: &SnapshotStore,
    ledger: &ConfigLedger,
) -> Result<Vec<OpenIntent>, Fault> {
    let now = Timestamp::from_unix_ms(now_unix_ms());
    let open = ledger.scan_open()?;
    let mut pending = Vec::new();
    for intent in open {
        let operation = OperationId::new(&intent.operation_id)
            .map_err(|err| tx_fault(format!("账本里的操作标识不合法：{err}")))?;
        if intent.kind == IntentKind::Software {
            ledger.append_result(
                &operation,
                TxOutcome::ExpiredOnRestart,
                DeviceState::NotDispatched,
                None,
                "纯软件变更随重启失效：没有设备状态需要确认",
                now,
            )?;
            continue;
        }
        // 涉及设备：快照缺损或不一致只能核查、停机与授权恢复。
        if snapshots.read(&operation).is_err() {
            tracing::warn!(
                operation = %intent.operation_id,
                "未闭合意图的快照缺失或不一致：只允许核查、停机与授权恢复"
            );
        }
        pending.push(intent);
    }
    Ok(pending)
}

impl OpenApeService {
    /// 一次提交的入口。入口、状态码映射与旧文档清空检查都在这一层。
    pub(crate) async fn submit_toml(&self, args: CommitArgs<'_>) -> Submitted {
        let gate_instance = {
            let tx = self.state.config_tx.lock().await;
            tx.gate.instance().clone()
        };
        let instance = if args.instance.is_empty() {
            gate_instance
        } else {
            match DaemonInstanceId::new(args.instance) {
                Ok(instance) => instance,
                Err(err) => {
                    return self.refuse_without_lock(
                        args.operation_id,
                        "bad_instance",
                        err.to_string(),
                        "重新查询能力与有效配置后再提交",
                    );
                }
            }
        };
        let operation = match OperationId::new(args.operation_id) {
            Ok(operation) => operation,
            Err(_) if args.entry == Entry::Legacy => auto_operation_id(),
            Err(err) => {
                return self.refuse_without_lock(
                    args.operation_id,
                    "bad_operation_id",
                    err.to_string(),
                    "操作标识只含字母、数字、下划线与连字符，不超过 64 字节",
                );
            }
        };
        let submission = Submission {
            toml: args.toml,
            operation,
            actor: args.actor.to_owned(),
            instance,
            expected_revision: ConfigRevision::new(args.expected_revision),
            expected_epoch: args.expected_epoch.map(ConnectionEpoch::new),
            operation_kind: args.operation_kind,
            entry: args.entry,
        };
        // 客户端取消等待时仍需完成设备恢复、发布和账本收尾。
        let service = self.clone();
        let id = submission.operation.to_string();
        tokio::spawn(async move { service.submit(submission).await })
            .await
            .unwrap_or_else(|_| {
                self.refuse_without_lock(
                    &id,
                    "transaction_interrupted",
                    "配置任务异常终止，结果未知".to_owned(),
                    "核查事务账本和设备状态，切勿直接重试",
                )
            })
    }

    /// 请求本身不合法（操作标识、实例标识）时的拒绝：没有拿到任何锁，什么都没动。
    fn refuse_without_lock(
        &self,
        operation_id: &str,
        code: &'static str,
        message: String,
        next_action: &str,
    ) -> Submitted {
        Submitted {
            result: bad_request_result(operation_id, code, message, next_action),
            config: crate::config::BootConfig::default(),
        }
    }

    /// 提交一条配置变更。所有入口共用这一条路径。
    async fn submit(&self, submission: Submission) -> Submitted {
        // 1. 候选：解析、校验、CLI 覆盖。这一步不碰设备、不写文件。
        let parsed = submission.toml.as_deref().map(|text| {
            BootConfig::from_toml(text)
                .and_then(|parsed| parsed.with_overrides(&self.state.overrides))
        });
        // 回滚目标和当下配置必须来自同一临界区。所有入口先配置、后事务。
        let mut current = self.state.config.write().await;
        let mut tx = self.state.config_tx.lock().await;
        let candidate = match parsed {
            Some(Ok(parsed)) => parsed,
            Some(Err(err)) => {
                return self.finish(
                    &current,
                    &tx,
                    &submission,
                    Conclusion::local(
                        "invalid_config",
                        err.to_string(),
                        "按提示改配置后再提交",
                        ChangeClass::Unchanged,
                    ),
                );
            }
            None => {
                let Some(previous) = tx.rollback.clone() else {
                    return self.finish(
                        &current,
                        &tx,
                        &submission,
                        Conclusion::local(
                            "no_snapshot",
                            "没有可回滚的有效快照：只有本进程内成功切换过的配置才留快照".to_owned(),
                            "先成功应用过一份配置，或按文件与命令行重启进程",
                            ChangeClass::Unchanged,
                        ),
                    );
                };
                previous
            }
        };
        let previous = current.clone();
        // 旧入口的限制：v1 文档不带 `[adapter]`，不能用它抹掉当前的 v2 专有字段。
        if submission.entry == Entry::Legacy && clears_v2_fields(&previous, &candidate) {
            return self.finish(
                &current,
                &tx,
                &submission,
                Conclusion::local(
                    "v2_fields_cleared",
                    "v1 文档不带 [adapter]，不能用它清空当前的 v2 专有字段；请改用 schema_version = 2",
                    "把 schema_version 改成 2 并带上 [adapter]，或按启动文件重启进程",
                    ChangeClass::Unchanged,
                ),
            );
        }
        let class = previous.classify(&candidate);
        let violations = policy_violations(&self.state, &current, &candidate);
        let permit = match review(&tx.gate, &submission, &candidate, class, &violations) {
            Ok(permit) => permit,
            Err(conclusion) => return self.finish(&current, &tx, &submission, conclusion),
        };

        // 2. 先原子落盘并同步快照，再持久追加意图。任一步失败零下发。
        let (snapshots, ledger) = match (&tx.snapshots, &tx.ledger) {
            (Some(snapshots), Some(ledger)) => (snapshots.clone(), ledger.clone()),
            _ => {
                tx.gate.freeze("状态目录不可用：配置事务无法记账");
                return self.finish(
                    &current,
                    &tx,
                    &submission,
                    Conclusion::local(
                        "no_state_dir",
                        "状态目录不可用：配置事务必须有快照与账本",
                        "给 daemon 一个可写的 --state-dir 后重启",
                        class,
                    ),
                );
            }
        };
        let now = Timestamp::from_unix_ms(now_unix_ms());
        let revision_after = permit.revision();
        let before = layout_refs(&self.state).await;
        if let Err(status) = self.state.interaction.check() {
            return self.finish(
                &current,
                &tx,
                &submission,
                Conclusion::local(
                    "takeover_pending",
                    status.message(),
                    "核清接管后重新读取配置",
                    class,
                ),
            );
        }
        let changing_daq = previous.daq_options() != candidate.daq_options();
        let after = before
            .iter()
            .map(|list| {
                let event = if list.event == previous.daq_options().event {
                    candidate.daq_options().event
                } else {
                    list.event
                };
                LayoutRef::new(event, list.prescaler, list.odts.clone())
            })
            .collect();
        let kind = if changing_daq && !before.is_empty() {
            IntentKind::Device
        } else {
            IntentKind::Software
        };
        let snapshot = match ConfigSnapshot::new(
            &submission.operation,
            submission.actor.clone(),
            tx.gate.instance(),
            &candidate.adapter().source_id().clone(),
            device_of(&candidate),
            tx.gate.revision(),
            (revision_after != tx.gate.revision()).then_some(revision_after),
            previous.canonical_text(),
            candidate.canonical_text(),
            before,
            after,
            now,
        ) {
            Ok(snapshot) => snapshot,
            Err(err) => {
                return self.finish(
                    &current,
                    &tx,
                    &submission,
                    Conclusion::local(
                        "snapshot_rejected",
                        err.to_string(),
                        "去掉凭据类字段并修好布局引用后重试",
                        class,
                    ),
                );
            }
        };
        if let Err(err) = snapshots.write(&snapshot) {
            return self.finish(
                &current,
                &tx,
                &submission,
                Conclusion::local(
                    "snapshot_failed",
                    err.to_string(),
                    "确认状态目录可写、磁盘未满后重试；本次没有下发也没有发布",
                    class,
                ),
            );
        }
        tx.gate.open_transaction(submission.operation.clone());
        if let Err(err) = ledger.append_intent(
            &submission.operation,
            &submission.actor,
            kind,
            &candidate.digest(),
            class == ChangeClass::Reconnect,
            now,
        ) {
            tx.gate.freeze("配置意图追加失败：账本不可写，事务无法收尾");
            tx.gate.close_transaction();
            return self.finish(
                &current,
                &tx,
                &submission,
                Conclusion::local(
                    "ledger_failed",
                    err.to_string(),
                    "修复账本可写性后重试；本次没有下发也没有发布",
                    class,
                ),
            );
        }

        // 3. 设备侧：只在建链且要换 DAQ 装配参数时下发；映射切换不发设备命令。
        let device = match self.dispatch(&previous, &candidate, class).await {
            Ok(state) => state,
            Err(err) => {
                let unknown = err.context("capture") == Some("stopped");
                let (device, outcome, code, next_action) = if unknown {
                    (
                        DeviceState::Unknown,
                        TxOutcome::Unknown,
                        "device_unknown",
                        "断开并重新建链；新配置没有发布，别把旧快照当成设备已恢复",
                    )
                } else {
                    (
                        DeviceState::Restored,
                        TxOutcome::Restored,
                        "device_restored",
                        "设备已恢复原装配，调整配置后重试",
                    )
                };
                let _ = ledger.append_result(
                    &submission.operation,
                    outcome,
                    device,
                    None,
                    &err.to_string(),
                    now,
                );
                if unknown {
                    tx.gate.freeze("设备侧状态未知：停流并要求重新建链后再提交");
                }
                tx.gate.close_transaction();
                return self.finish(
                    &current,
                    &tx,
                    &submission,
                    Conclusion {
                        committed: false,
                        code,
                        message: err.to_string(),
                        next_action: next_action.to_owned(),
                        class,
                        device,
                    },
                );
            }
        };
        // 没有下发时仍可安全放弃。已确认的设备变更必须完成事务收尾。
        if matches!(device, DeviceState::NotDispatched)
            && let Err(status) = self.state.interaction.check()
        {
            if ledger
                .append_result(
                    &submission.operation,
                    TxOutcome::Aborted,
                    device,
                    None,
                    status.message(),
                    now,
                )
                .is_err()
            {
                tx.gate.freeze("接管中止配置的结果未落盘，请核查账本");
            }
            tx.gate.close_transaction();
            return self.finish(
                &current,
                &tx,
                &submission,
                Conclusion::local(
                    "takeover_pending",
                    status.message(),
                    "核清接管后重新读取配置",
                    class,
                ),
            );
        }
        if !device.allows_publish() {
            // 保底：不可发布的设备状态一律不发布。上面已按四态返回，这里防将来分支。
            let _ = ledger.append_result(
                &submission.operation,
                TxOutcome::Unknown,
                device,
                None,
                "设备侧状态不允许发布",
                now,
            );
            tx.gate.close_transaction();
            return self.finish(
                &current,
                &tx,
                &submission,
                Conclusion {
                    committed: false,
                    code: "device_unknown",
                    message: "设备侧状态不允许发布新配置".to_owned(),
                    next_action: "断开并重新建链".to_owned(),
                    class,
                    device,
                },
            );
        }

        // 4. 一次发布：配置、字段映射、摘要与新代次一起落地。
        let revision = match tx.gate.commit(permit) {
            Ok(revision) => revision,
            Err(refusal) => {
                let _ = ledger.append_result(
                    &submission.operation,
                    TxOutcome::Aborted,
                    device,
                    None,
                    &refusal.to_string(),
                    now,
                );
                tx.gate.close_transaction();
                return self.finish(
                    &current,
                    &tx,
                    &submission,
                    Conclusion::refused(&refusal, class),
                );
            }
        };
        self.state.sources.legacy_default().publish_fields(
            revision,
            std::sync::Arc::new(candidate.adapter().fields().clone()),
        );
        *current = candidate.clone();
        if class != ChangeClass::Unchanged {
            tx.rollback = Some(previous);
        }
        tx.gate.close_transaction();
        if let Err(err) = ledger.append_result(
            &submission.operation,
            TxOutcome::Applied,
            device,
            Some(revision),
            "已发布",
            now,
        ) {
            // 结果追加失败：如实报告"已生效但未落账"，并冻结该来源。
            tx.gate.freeze("结果追加失败：已生效但账上没有结案记录");
            return self.finish(
                &current,
                &tx,
                &submission,
                Conclusion {
                    committed: true,
                    code: "result_not_recorded",
                    message: format!("配置已生效，但结果没有落账：{err}"),
                    next_action: "核查账本与快照后补记实际结果与核查人".to_owned(),
                    class,
                    device,
                },
            );
        }
        self.finish(
            &current,
            &tx,
            &submission,
            Conclusion {
                committed: true,
                code: "",
                message: "已发布".to_owned(),
                next_action: String::new(),
                class,
                device,
            },
        )
    }

    /// 设备侧：只有在建链且换 DAQ 装配参数时才下发。映射切换不发设备命令。
    async fn dispatch(
        &self,
        previous: &BootConfig,
        candidate: &BootConfig,
        class: ChangeClass,
    ) -> Result<DeviceState, Fault> {
        if class != ChangeClass::Mapping {
            return Ok(DeviceState::NotDispatched);
        }
        let link = self.state.link().await;
        if link.info().is_none() || link.session().is_none() {
            return Ok(DeviceState::NotDispatched);
        }
        if previous.daq_options() == candidate.daq_options() {
            // 只换了字段映射：没有设备命令，切换发生在样本边界。
            return Ok(DeviceState::NotDispatched);
        }
        let options = candidate.daq_options();
        let lists = {
            let session = link.session().map(|session| session.lock());
            match session {
                Some(guard) => {
                    let guard = guard.await;
                    guard.active_lists().map(<[_]>::to_vec).unwrap_or_default()
                }
                None => Vec::new(),
            }
        };
        if lists.is_empty() {
            return Ok(DeviceState::NotDispatched);
        }
        let rebuilt: Vec<_> = lists
            .into_iter()
            .filter_map(|list| {
                let event = if list.event == previous.daq_options().event {
                    options.event
                } else {
                    list.event
                };
                openape_xcp::DaqListSpec::new(event, list.prescaler, list.signals)
                    .map(|spec| spec.with_address_extension(options.address_extension))
                    .map(|spec| {
                        if options.timestamp {
                            spec.with_timestamp()
                        } else {
                            spec
                        }
                    })
            })
            .collect();
        if rebuilt.is_empty() {
            return Ok(DeviceState::NotDispatched);
        }
        let mut exclusive = link.exclusive().await.map_err(|_| {
            Fault::new(
                FaultCode::from_const(Domain::Session, openape_session::seq::DAQ_RECONFIGURE),
                Severity::Error,
                "采集泵未确认暂停，DAQ 装配没有下发",
            )
            .with_context("capture", "stopped")
        })?;
        if self.state.interaction.check().is_err() {
            return Ok(DeviceState::NotDispatched);
        }
        exclusive.reconfigure_daq(&rebuilt).await?;
        Ok(DeviceState::Confirmed)
    }

    /// 把结论翻成线上结果。有效配置与代次在**发布之后**读，避免前后不一致。
    fn finish(
        &self,
        current: &BootConfig,
        tx: &ConfigTxState,
        submission: &Submission,
        conclusion: Conclusion,
    ) -> Submitted {
        let revision = tx.gate.revision();
        let digest = tx.gate.digest().to_owned();
        let mut view = effective_view(current, revision, &digest);
        view.backend = self.state.backend.label().to_owned();
        view.channel = match current.connection() {
            ConnectionConfig::Channel { channel } => channel.clone(),
            _ => String::new(),
        };
        Submitted {
            result: proto::ConfigCommitResult {
                committed: conclusion.committed,
                code: conclusion.code.to_owned(),
                message: conclusion.message,
                next_action: conclusion.next_action,
                change_class: conclusion.class.label().to_owned(),
                device_state: conclusion.device.label().to_owned(),
                operation_id: submission.operation.to_string(),
                revision: revision.get(),
                digest,
                config: Some(view),
            },
            config: current.clone(),
        }
    }
}

/// 守卫复核。旧入口的额外限制也在这里落，不另起一条分支。
fn review(
    gate: &CommitGate,
    submission: &Submission,
    candidate: &BootConfig,
    class: ChangeClass,
    violations: &[PolicyRule],
) -> Result<CommitPermit, Conclusion> {
    let request = CommitRequest {
        operation: submission.operation.clone(),
        class: submission.operation_kind,
        actor: submission.actor.clone(),
        instance: submission.instance.clone(),
        expected_epoch: submission.expected_epoch,
        expected_revision: submission.expected_revision,
        candidate_digest: candidate.digest(),
    };
    // 旧入口的语义是"任何变更都先断开"：按最严那一类报，守卫据此拒绝。
    let reported = if submission.entry == Entry::Legacy && class != ChangeClass::Unchanged {
        ChangeClass::Reconnect
    } else {
        class
    };
    let input = ReviewInput {
        class: reported,
        violations: violations.to_vec(),
    };
    gate.review(&request, &input)
        .map_err(|refusal| Conclusion::refused(&refusal, class))
}

/// 沿用 `configuration` 已有的权限与模式限制。
fn policy_violations(
    state: &AppState,
    current: &BootConfig,
    candidate: &BootConfig,
) -> Vec<PolicyRule> {
    let mut rules = Vec::new();
    if state.demo {
        rules.push(PolicyRule::DemoFixed);
    }
    if state.dbc.is_some() && matches!(candidate.connection(), ConnectionConfig::XcpUdp { .. }) {
        rules.push(PolicyRule::DbcUdpConflict);
    }
    if matches!(candidate.connection(), ConnectionConfig::Replay { .. })
        && candidate.connection() != current.connection()
    {
        rules.push(PolicyRule::ReplayPathLocked);
    }
    if state.backend_explicit
        && !matches!(
            candidate.connection(),
            ConnectionConfig::Idle | ConnectionConfig::Channel { .. }
        )
    {
        rules.push(PolicyRule::ExplicitBackend);
    }
    rules
}

/// 关联设备标识：连接来源的可读摘要，核查时用它对上"是哪台设备"。
fn device_of(config: &BootConfig) -> String {
    match config.connection() {
        ConnectionConfig::Idle => "idle".to_owned(),
        ConnectionConfig::Channel { channel } => format!("channel:{channel}"),
        ConnectionConfig::Replay { path } => format!("replay:{}", path.display()),
        ConnectionConfig::XcpUdp { peer, .. } => format!("xcp_udp:{peer}"),
        ConnectionConfig::Socketcand { address, channel } => {
            format!("socketcand:{address}/{channel}")
        }
    }
}

/// 当前活动 DAQ 的布局引用。没有活动布局就是空表。
async fn layout_refs(state: &AppState) -> Vec<LayoutRef> {
    let link = state.link().await;
    let Some(session) = link.session() else {
        return Vec::new();
    };
    let session = session.lock().await;
    let (Some(lists), Some(layout)) = (session.active_lists(), session.active_daq()) else {
        return Vec::new();
    };
    let mut groups = vec![Vec::new(); lists.len()];
    let starts: Vec<_> = (0..lists.len())
        .filter_map(|i| {
            layout
                .absolute_pid(u16::try_from(i).ok()?, 0)
                .map(|first| (first, i))
        })
        .collect();
    for (pid, signal_lens) in layout.odts() {
        let index = starts
            .iter()
            .filter(|(first, _)| *first <= pid)
            .max_by_key(|(first, _)| *first)
            .map_or(0, |(_, i)| *i);
        if let Some(group) = groups.get_mut(index) {
            group.push(LayoutOdt { pid, signal_lens });
        }
    }
    lists
        .iter()
        .zip(groups)
        .map(|(list, odts)| LayoutRef::new(list.event, list.prescaler, odts))
        .collect()
}

/// 有效配置的线上视图。
fn effective_view(
    config: &BootConfig,
    revision: ConfigRevision,
    digest: &str,
) -> proto::EffectiveAdapterConfig {
    let adapter = config.adapter();
    proto::EffectiveAdapterConfig {
        schema_version: config.schema_version(),
        toml: config.to_toml(),
        config_revision: revision.get(),
        digest: digest.to_owned(),
        source_id: adapter.source_id().to_string(),
        timeout_ms: adapter.timeout_ms(),
        reconnect_attempts: u32::from(adapter.reconnect().attempts()),
        reconnect_delay_ms: adapter.reconnect().delay_ms(),
        fields: adapter
            .fields()
            .fields()
            .iter()
            .map(|field| proto::AdapterField {
                id: field.id().to_string(),
                can_id: field.can_id(),
                extended: field.extended(),
                frame_len: u32::from(field.frame_len()),
                start_bit: u32::from(field.start_bit()),
                width: u32::from(field.width()),
                endian: match field.endian() {
                    openape_cal_core::ByteOrder::Little => "little",
                    openape_cal_core::ByteOrder::Big => "big",
                }
                .to_owned(),
                signed: field.signed(),
                scale: field.scale(),
                offset: field.offset(),
                mux_id: field.mux().map(|mux| mux.id().to_string()),
                mux_value: field.mux().map(|mux| mux.value()),
            })
            .collect(),
        backend: String::new(),
        channel: String::new(),
    }
}

fn bad_request_result(
    operation_id: &str,
    code: &str,
    message: String,
    next_action: &str,
) -> proto::ConfigCommitResult {
    proto::ConfigCommitResult {
        committed: false,
        code: code.to_owned(),
        message,
        next_action: next_action.to_owned(),
        change_class: ChangeClass::Unchanged.label().to_owned(),
        device_state: DeviceState::NotDispatched.label().to_owned(),
        operation_id: operation_id.to_owned(),
        ..Default::default()
    }
}

/// 旧入口用的状态码映射：沿用 `configuration.rs` 原有的那几类。
fn legacy_status(error: &proto::ConfigCommitResult) -> Status {
    match error.code.as_str() {
        "invalid_config" | "dbc_udp_conflict" | "explicit_backend" | "v2_fields_cleared" => {
            Status::invalid_argument(error.message.clone())
        }
        "replay_path_locked" => Status::permission_denied(error.message.clone()),
        // 演示固定、需要断开与其余前置条件不满足：不是参数错，是当前状态不允许。
        _ => Status::failed_precondition(error.message.clone()),
    }
}

/// 旧入口的提交：任何变更都要求先断开，且不允许用 v1 文档清空 v2 专有字段。
pub(crate) async fn legacy_set_config(
    service: &OpenApeService,
    toml: String,
) -> Result<Submitted, Status> {
    // 先用现有规则给出精确的 gRPC 状态码（解析与权限），守卫在配置锁内再复核。
    let (gate_revision, gate_epoch, gate_instance) = {
        let tx = service.state.config_tx.lock().await;
        (
            tx.gate.revision().get(),
            tx.gate.epoch().get(),
            tx.gate.instance().clone(),
        )
    };
    let submitted = service
        .submit_toml(CommitArgs {
            toml: Some(toml),
            operation_id: "",
            actor: "daemon:set-config",
            instance: gate_instance.as_str(),
            expected_revision: gate_revision,
            expected_epoch: Some(gate_epoch),
            operation_kind: ConfigOperation::Apply,
            entry: Entry::Legacy,
        })
        .await;
    if !submitted.result.committed {
        return Err(legacy_status(&submitted.result));
    }
    Ok(submitted)
}

/// 清空 v2 专有字段的检查：v1 文档不带 `[adapter]`，不能用它抹掉当前适配配置。
pub(crate) fn clears_v2_fields(current: &BootConfig, incoming: &BootConfig) -> bool {
    incoming.schema_version() < crate::config::SCHEMA_VERSION
        && current.adapter() != &openape_cal_core::adapter::AdapterProfile::default()
        && incoming.adapter() == &openape_cal_core::adapter::AdapterProfile::default()
}

/// 运行时校验（dry-run）：不开设备、不写文件、不换代次。
pub(crate) fn check_document(
    service: &OpenApeService,
    text: &str,
    current: &BootConfig,
) -> proto::ConfigCheck {
    let parsed = match BootConfig::load_with_origins(text).and_then(|resolved| {
        let origins = resolved.origins().clone();
        let config = resolved
            .into_config()
            .with_overrides(&service.state.overrides)?;
        Ok((config, origins))
    }) {
        Ok(pair) => pair,
        Err(err) => {
            return proto::ConfigCheck {
                valid: false,
                message: err.to_string(),
                notes: vec!["没有打开设备，也没有改动有效配置与代次".to_owned()],
                ..Default::default()
            };
        }
    };
    let (candidate, origins) = parsed;
    let class = current.classify(&candidate);
    let mut notes = Vec::new();
    if clears_v2_fields(current, &candidate) {
        notes.push(
            "v1 文档不带 [adapter]：提交时不会清空当前的 v2 专有字段，请用 schema_version = 2"
                .to_owned(),
        );
    }
    for rule in policy_violations(&service.state, current, &candidate) {
        notes.push(format!("权限或模式限制：{rule}"));
    }
    if candidate.schema_version() < crate::config::SCHEMA_VERSION {
        notes.push("文档是 v1：旧程序会忽略手写的 v1 新键，启动成功不等于适配配置生效".to_owned());
    }
    proto::ConfigCheck {
        valid: true,
        message: format!("校验通过，变更类别 {}", class.label()),
        change_class: class.label().to_owned(),
        digest: candidate.digest(),
        origins: origins
            .iter()
            .map(|(key, origin)| format!("{key}={origin}"))
            .collect(),
        notes,
    }
}

/// 同步驱动不在 Tokio 线程上打开。超时或取消时，驱动返回前不复用探测槽。
pub(crate) async fn probe_document(service: &OpenApeService, text: &str) -> proto::ConfigProbe {
    let backend = service.state.backend;
    probe_with(service, text, move |target| {
        let bus = openape_assembly::backend::open(backend, target).map_err(|e| e.to_string())?;
        Ok(bus.backend().to_owned())
    })
    .await
}

async fn probe_with(
    service: &OpenApeService,
    text: &str,
    open: impl FnOnce(&str) -> Result<String, String> + Send + 'static,
) -> proto::ConfigProbe {
    let candidate = match BootConfig::from_toml(text)
        .and_then(|parsed| parsed.with_overrides(&service.state.overrides))
    {
        Ok(candidate) => candidate,
        Err(err) => {
            return proto::ConfigProbe {
                ok: false,
                message: err.to_string(),
                device_lock: "released".to_owned(),
                ..Default::default()
            };
        }
    };
    let ConnectionConfig::Channel { channel } = candidate.connection().clone() else {
        return proto::ConfigProbe {
            ok: false,
            message: "只对本地硬件通道做只读探测：其余来源由启动参数决定".to_owned(),
            device_lock: "released".to_owned(),
            ..Default::default()
        };
    };
    let budget = Duration::from_millis(
        candidate
            .adapter()
            .timeout_ms()
            .map(u64::from)
            .unwrap_or(2_000),
    );
    let started = Instant::now();
    let failed = |message: String, lock: &str| proto::ConfigProbe {
        channel: channel.clone(),
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        message,
        device_lock: lock.to_owned(),
        ..Default::default()
    };
    let Ok(slot) = service.state.probe_slot.clone().try_acquire_owned() else {
        return failed("已有探测未结束，禁止重复打开设备".into(), "busy");
    };
    let target = channel.clone();
    let state = service.state.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    // 使用有界的独立线程，使阻塞的厂商调用不会拖住运行时退出。
    let launch = std::thread::Builder::new()
        .name("openape-probe".into())
        .spawn(move || {
            let result = (|| {
                let link = state
                    .link
                    .try_read()
                    .map_err(|_| ("连接切换中，探测不抢占活动连接".to_owned(), "busy"))?;
                if link.info().is_some() || link.session().is_some() {
                    return Err(("本进程正在接管设备：探测不抢占活动连接".to_owned(), "busy"));
                }
                drop(link);
                state
                    .interaction
                    .check()
                    .map_err(|status| (status.message().to_owned(), "released"))?;
                if tx.is_closed() || started.elapsed() >= budget {
                    return Err(("探测发送前已取消或超时".to_owned(), "released"));
                }
                open(&target).map_err(|reason| (reason, "released"))
            })();
            drop(slot);
            let _ = tx.send(result);
        });
    if let Err(error) = launch {
        return failed(format!("无法启动探测：{error}"), "released");
    }
    let remaining = budget.saturating_sub(started.elapsed());
    match tokio::time::timeout(remaining, rx).await {
        Ok(Ok(Ok(backend))) if started.elapsed() < budget => proto::ConfigProbe {
            ok: true,
            message: "通道探测成功，设备锁已释放".to_owned(),
            channel,
            backend,
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            device_lock: "released".to_owned(),
        },
        Ok(Ok(Err((reason, lock)))) => failed(reason, lock),
        Ok(Err(_)) => failed("探测线程异常退出，请核查设备状态".into(), "busy"),
        _ => failed(
            format!(
                "探测超过 {} ms，驱动可能仍在收尾，请核查后再试",
                budget.as_millis()
            ),
            "busy",
        ),
    }
}

/// 配置事务列表：账本记录加未闭合标记。
pub(crate) fn transactions_view(
    tx: &ConfigTxState,
) -> Result<proto::ConfigTransactionList, Status> {
    let mut list = proto::ConfigTransactionList {
        config_revision: tx.gate.revision().get(),
        digest: tx.gate.digest().to_owned(),
        frozen: tx.gate.is_frozen(),
        frozen_reason: tx.gate.frozen_reason().unwrap_or_default().to_owned(),
        ..Default::default()
    };
    let (Some(ledger), Some(_snapshots)) = (&tx.ledger, &tx.snapshots) else {
        return Ok(list);
    };
    let open = ledger.scan_open().map_err(to_status)?;
    let mut entries: Vec<proto::ConfigTransaction> = Vec::new();
    for record in ledger.records().map_err(to_status)? {
        match record {
            JournalRecord::Intent {
                operation_id,
                actor,
                kind,
                snapshot,
                snapshot_digest,
                disconnect_required,
                ..
            } => entries.push(proto::ConfigTransaction {
                operation_id,
                actor,
                kind: kind.label().to_owned(),
                snapshot,
                snapshot_digest,
                disconnect_required,
                ..Default::default()
            }),
            JournalRecord::Result {
                operation_id,
                outcome,
                device,
                ..
            } => {
                if let Some(entry) = entries
                    .iter_mut()
                    .find(|entry| entry.operation_id == operation_id)
                {
                    entry.outcome = outcome.label().to_owned();
                    entry.device_state = device.label().to_owned();
                }
            }
            JournalRecord::Review {
                operation_id,
                reviewer,
                outcome,
                ..
            } => {
                if let Some(entry) = entries
                    .iter_mut()
                    .find(|entry| entry.operation_id == operation_id)
                {
                    entry.reviewed = true;
                    entry.outcome = outcome.label().to_owned();
                    entry.actor = reviewer;
                }
            }
        }
    }
    for intent in &open {
        if let Some(entry) = entries
            .iter_mut()
            .find(|entry| entry.operation_id == intent.operation_id)
        {
            entry.open = true;
        }
    }
    list.transactions = entries;
    Ok(list)
}

#[tonic::async_trait]
impl proto::adapter_config_server::AdapterConfig for OpenApeService {
    async fn check(
        &self,
        request: Request<proto::ConfigDocument>,
    ) -> Result<Response<proto::ConfigCheck>, Status> {
        let text = request.into_inner().toml;
        let current = self.state.config.read().await.clone();
        Ok(Response::new(check_document(self, &text, &current)))
    }

    async fn apply(
        &self,
        request: Request<proto::ConfigCommitRequest>,
    ) -> Result<Response<proto::ConfigCommitResult>, Status> {
        let mut request = request;
        if let Some(label) = self.state.interaction.actor_label(&request).await? {
            request.get_mut().actor = label;
        }
        self.state
            .interaction
            .once("apply", request, |request| async move {
                let inner = request.into_inner();
                let submitted = self
                    .submit_toml(CommitArgs {
                        toml: Some(inner.toml),
                        operation_id: &inner.operation_id,
                        actor: &inner.actor,
                        instance: &inner.instance_id,
                        expected_revision: inner.expected_revision,
                        expected_epoch: inner.expected_epoch,
                        operation_kind: ConfigOperation::Apply,
                        entry: Entry::AdapterConfig,
                    })
                    .await;
                Ok(Response::new(submitted.result))
            })
            .await
    }

    async fn rollback(
        &self,
        request: Request<proto::ConfigCommitRequest>,
    ) -> Result<Response<proto::ConfigCommitResult>, Status> {
        let mut request = request;
        if let Some(label) = self.state.interaction.actor_label(&request).await? {
            request.get_mut().actor = label;
        }
        self.state
            .interaction
            .once("rollback", request, |request| async move {
                let inner = request.into_inner();
                let submitted = self
                    .submit_toml(CommitArgs {
                        toml: None,
                        operation_id: &inner.operation_id,
                        actor: &inner.actor,
                        instance: &inner.instance_id,
                        expected_revision: inner.expected_revision,
                        expected_epoch: inner.expected_epoch,
                        operation_kind: ConfigOperation::Rollback,
                        entry: Entry::AdapterConfig,
                    })
                    .await;
                Ok(Response::new(submitted.result))
            })
            .await
    }

    async fn probe(
        &self,
        request: Request<proto::ConfigDocument>,
    ) -> Result<Response<proto::ConfigProbe>, Status> {
        let text = request.into_inner().toml;
        Ok(Response::new(probe_document(self, &text).await))
    }

    async fn effective(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::EffectiveAdapterConfig>, Status> {
        let current = self.state.config.read().await;
        let tx = self.state.config_tx.lock().await;
        let mut view = effective_view(&current, tx.gate.revision(), tx.gate.digest());
        view.backend = self.state.backend.label().to_owned();
        view.channel = match current.connection() {
            ConnectionConfig::Channel { channel } => channel.clone(),
            _ => String::new(),
        };
        Ok(Response::new(view))
    }

    async fn export(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::ConfigDocument>, Status> {
        let current = self.state.config.read().await;
        Ok(Response::new(proto::ConfigDocument {
            toml: current.to_toml(),
        }))
    }

    async fn transactions(
        &self,
        _: Request<proto::Empty>,
    ) -> Result<Response<proto::ConfigTransactionList>, Status> {
        let tx = self.state.config_tx.lock().await;
        Ok(Response::new(transactions_view(&tx)?))
    }
}

#[cfg(test)]
mod probe_tests {
    use super::{AppState, OpenApeService, probe_with};
    use openape_assembly::DeviceLock;
    use openape_diag::Metrics;
    use std::{sync::Arc, time::Duration};

    #[tokio::test]
    async fn slow_open_times_out_without_releasing_the_slot_or_blocking_runtime()
    -> Result<(), Box<dyn std::error::Error>> {
        let service = OpenApeService::new(Arc::new(AppState::idle(Arc::new(Metrics::new()))));
        let text = "schema_version = 2\nchannel = \"probe0\"\n[adapter]\ntimeout_ms = 200\n";
        let channel = format!("probe-timeout-{}", std::process::id());
        let name = channel.clone();
        let (finish, wait) = std::sync::mpsc::channel::<()>();
        let (started, ready) = tokio::sync::oneshot::channel();
        let slow = probe_with(&service, text, move |_| {
            let _held = DeviceLock::acquire("test", &name).map_err(|e| e.to_string())?;
            let _ = started.send(());
            wait.recv_timeout(Duration::from_secs(4))
                .map_err(|e| e.to_string())?;
            Ok("late".into())
        });
        tokio::pin!(slow);
        tokio::select! {
            result=&mut slow => return Err(format!("驱动等待前已结束：{}",result.message).into()),
            done=ready=>done?,
        }
        let result = slow.await;
        assert!(
            !result.ok && result.message.contains("200 ms"),
            "{}",
            result.message
        );
        assert_eq!(result.device_lock, "busy");
        assert!(DeviceLock::acquire("test", &channel).is_err());
        let duplicate = probe_with(&service, text, |_| panic!("重复打开设备")).await;
        assert!(!duplicate.ok && duplicate.message.contains("已有探测"));
        finish.send(())?;
        let slot = tokio::time::timeout(Duration::from_secs(2), service.state.probe_slot.acquire())
            .await??;
        let _held = DeviceLock::acquire("test", &channel).map_err(|e| e.to_string())?;
        drop(slot);
        Ok(())
    }
}
