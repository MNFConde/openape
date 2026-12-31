//! 桌面本机协作。一次监听只处理一个意图，授权不跨请求复用。
use crate::editor::{Action, CalibrationSnapshot, Editor, EditorLease};
use crate::recording::TimelineEvent;
use openape_diag::{Diagnostic, ExecutionState, RecoveryState};
use openape_proto::AssistedAction;
use openape_workbench::identity::{DataKey, Generation, Kind};
use openape_workbench::takeover::{
    self, Actor, Binding, OperationClass, OperationId, Parameter, Phase, Step, StepKind, Target,
    TaskId,
};
use std::{
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

/// 显式人工批准后复用原回环连接发送脱敏协作事件。
pub mod assist_feed;
pub use crate::calibration_tools::CalibrationApproval;

/// 将审批摘要转换成带来源、权限与差异的协作意图。
pub fn assist_intent(
    id: u64,
    capability: &str,
    report: bool,
    summary: String,
    mut parameters: Vec<Parameter>,
    change: Option<(&str, f64, f64)>,
) -> takeover::Intent {
    let write = matches!(
        capability,
        "calibration.scalar_write"
            | "calibration.batch_write"
            | "calibration.raw_write"
            | "calibration.dataset_restore"
            | "script.intent_write"
    );
    let targets = if let Some((symbol, expected, value)) = change {
        parameters.push(Parameter::new("symbol", symbol));
        parameters.push(Parameter::new("expected", expected.to_string()));
        parameters.push(Parameter::new("value", value.to_string()));
        let key = DataKey {
            project: "desktop".into(),
            source: "mcp".into(),
            channel: "primary".into(),
            kind: Kind::Calibration,
            object: symbol.into(),
        };
        vec![Target::write(key, expected.to_string(), value.to_string())]
    } else {
        Vec::new()
    };
    let steps = if write {
        vec![Step::new("人工确认后执行标定写入", StepKind::Write)]
    } else if capability == "calibration.page_diff" {
        vec![Step::new(
            "切换标定页取样，恢复并回读原页",
            StepKind::PageSwitch,
        )]
    } else if capability == "calibration.selection" {
        vec![Step::new("审批后载入各页标定选量", StepKind::Local)]
    } else if capability == "workbench.marker_preview" {
        vec![Step::new("人工确认后定位当前图表标记", StepKind::Local)]
    } else if matches!(
        capability,
        "recording.live_continuous"
            | "recording.save_window"
            | "recording.multi_track"
            | "recording.playback_open"
    ) {
        vec![Step::new("按审批快照操作本机录制", StepKind::Local)]
    } else if matches!(
        capability,
        "session.connect"
            | "session.disconnect"
            | "project.load"
            | "capture.set"
            | "calibration.page_set"
            | "session.ecu_unlock"
            | "session.write_lease"
            | "session.interactive_lease"
            | "script.host_runtime"
            | "adapter.config_apply"
            | "adapter.config_rollback"
            | "configuration.replace"
            | "daq.events.switch"
    ) {
        vec![Step::new(
            "按审批内容变更主通道，未确认时禁止重试",
            StepKind::Control,
        )]
    } else if matches!(
        capability,
        "workbench.calibration_panels" | "workbench.portable_package"
    ) {
        vec![Step::new(
            "人工确认后操作本机网格或导入工程",
            StepKind::Local,
        )]
    } else if capability == "workbench.group" {
        vec![Step::new("人工确认后调整当前工况视图", StepKind::Local)]
    } else if capability == "project.binding_preview" {
        vec![Step::new("人工确认后共享只读绑定预览", StepKind::Local)]
    } else if capability == "project.a2l_export" {
        vec![Step::new("共享 ELF 符号及地址并导出 A2L", StepKind::Local)]
    } else if capability == "project.descriptor_probe" {
        vec![Step::new(
            "人工确认后探测已选描述文件内存快照",
            StepKind::Local,
        )]
    } else if capability == "workbench.layout_export" {
        vec![Step::new("人工确认后共享布局导出脱敏预览", StepKind::Local)]
    } else if capability == "session.operation_history" {
        vec![Step::new("人工确认后共享协作摘要", StepKind::Local)]
    } else if capability == "replay.analysis" {
        vec![Step::new("人工确认后读取离线分析摘要", StepKind::Local)]
    } else if matches!(
        capability,
        "calibration.stage_preview" | "calibration.dataset_diff"
    ) {
        vec![Step::new("人工确认后只读试算标定结果", StepKind::Local)]
    } else if report {
        vec![Step::new("人工确认后导出文件", StepKind::Local)]
    } else {
        vec![Step::new("人工确认后执行本机查询", StepKind::Read)]
    };
    takeover::Intent {
        task: TaskId::new(id),
        operation: OperationId::new(id),
        capability: capability.to_owned(),
        actor: Actor::ai("mcp"),
        class: if write {
            OperationClass::Write
        } else {
            OperationClass::Gated
        },
        channel: parameters
            .iter()
            .find(|p| p.name == "channel")
            .map_or_else(|| "主通道".into(), |p| p.value.clone()),
        summary,
        parameters,
        targets,
        binding: Binding::new(
            Generation {
                instance: 0,
                epoch: 0,
                revision: 0,
            },
            if write { "human:desktop" } else { "" },
        ),
        steps,
    }
}

impl Intent {
    /// 审批窗口和操作记录共用同一份目标与变更参数，拒绝和接管也保留原操作编号。
    pub fn operation_intent(
        &self,
        id: u64,
        label: String,
        parameters: Vec<Parameter>,
    ) -> takeover::Intent {
        let capability = self.capability();
        // 原始字节按多行显示给审批人。审计摘要仅保留标题，完整差异绑定到 targets。
        let label = if self.raw_change().is_some() {
            label.lines().next().unwrap_or_default().to_owned()
        } else {
            label
        };
        let mut request = assist_intent(
            id,
            capability,
            self.is_report() || matches!(capability, "project.publish" | "experiment.publish"),
            label,
            parameters,
            self.scalar_change(),
        );
        if let Some((expected, target)) = self.raw_change() {
            for before in &expected.entries {
                if let Some(after) = target
                    .entries
                    .iter()
                    .find(|item| item.symbol == before.symbol)
                {
                    let key = DataKey {
                        project: "desktop".into(),
                        source: "mcp".into(),
                        channel: "primary".into(),
                        kind: Kind::Calibration,
                        object: before.symbol.clone(),
                    };
                    request.targets.push(Target::write(
                        key,
                        before.raw_hex.clone(),
                        after.raw_hex.clone(),
                    ));
                }
            }
        }
        for change in self.batch_changes() {
            let key = DataKey {
                project: "desktop".into(),
                source: "mcp".into(),
                channel: "primary".into(),
                kind: Kind::Calibration,
                object: change.symbol.clone(),
            };
            request.targets.push(Target::write(
                key,
                format!("{:?}", change.expected),
                format!("{:?}", change.values),
            ));
            request.parameters.push(Parameter::new(
                format!("{}.shape", change.symbol),
                format!("{:?}", change.shape),
            ));
        }
        request
    }
}

struct PeerControlWatch {
    peer_lost: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl PeerControlWatch {
    fn peer_lost(&self) -> bool {
        self.peer_lost.load(Ordering::Acquire)
    }
}

impl Drop for PeerControlWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn watch_peer_control(
    socket: &std::net::TcpStream,
) -> Result<(oneshot::Receiver<()>, PeerControlWatch), String> {
    let socket = socket
        .try_clone()
        .map_err(|_| "MCP_DISCONNECTED: 无法监视审批连接".to_owned())?;
    let peer =
        TcpStream::from_std(socket).map_err(|_| "MCP_DISCONNECTED: 无法监视审批连接".to_owned())?;
    let peer_lost = Arc::new(AtomicBool::new(false));
    let lost = Arc::clone(&peer_lost);
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        // 保留额外数据，让发送前的同步检查也能发现协议违例。
        let _ = peer.peek(&mut [0]).await;
        lost.store(true, Ordering::Release);
        let _ = stop.send(());
    });
    Ok((stopped, PeerControlWatch { peer_lost, task }))
}

/// 尚未执行的请求。由界面持有，关闭即拒绝。
pub struct Intent {
    action: AssistedAction,
    commits: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    timed_commits: Option<tokio::sync::mpsc::UnboundedSender<(Option<u64>, String)>>,
    non_success_events: Option<tokio::sync::mpsc::UnboundedSender<TimelineEvent>>,
    socket: std::net::TcpStream,
    script: Option<(u16, openape_proto::ScriptVersion)>,
    transaction: Option<(u16, crate::assist_transaction::ConfigTransactionBinding)>,
    received: tokio::time::Instant,
}

impl Intent {
    fn read_kind(&self) -> Option<crate::assist_read::ReadKind> {
        use crate::assist_read::ReadKind;
        match &self.action {
            AssistedAction::DaqEventsQuery {} => Some(ReadKind::DaqEventsQuery),
            AssistedAction::ProjectCatalog {} => Some(ReadKind::ProjectCatalog),
            AssistedAction::DiagnosticsFaults {} => Some(ReadKind::DiagnosticsFaults),
            AssistedAction::DiagnosticsMetrics {} => Some(ReadKind::DiagnosticsMetrics),
            AssistedAction::SessionChannelsList {} => Some(ReadKind::SessionChannelsList),
            AssistedAction::SessionReport {} => Some(ReadKind::SessionReport),
            AssistedAction::CalibrationAuditList {} => Some(ReadKind::CalibrationAuditList),
            AssistedAction::CalibrationPageGet {} => Some(ReadKind::CalibrationPageGet),
            AssistedAction::AdapterCapabilities {} => Some(ReadKind::AdapterCapabilities),
            AssistedAction::ConfigurationRead {} => Some(ReadKind::ConfigurationRead),
            AssistedAction::AdapterConfigEffective {} => Some(ReadKind::AdapterConfigEffective),
            AssistedAction::AdapterConfigTransactions {} => {
                Some(ReadKind::AdapterConfigTransactions)
            }
            AssistedAction::AdapterConfigExport {} => Some(ReadKind::AdapterConfigExport),
            AssistedAction::SessionHealth {} => Some(ReadKind::SessionHealth),
            AssistedAction::RecordingSampleStream {} => Some(ReadKind::RecordingSampleStream),
            AssistedAction::AdapterVersionedSubscription {} => {
                Some(ReadKind::AdapterVersionedSubscription)
            }
            AssistedAction::TelemetryStreamValues {} => Some(ReadKind::TelemetryStreamValues),
            AssistedAction::ObservationStreamMixed {} => Some(ReadKind::ObservationStreamMixed),
            AssistedAction::MemoryRead { address, len } => {
                openape_proto::parse_memory_read_address(address)
                    .map(|address| ReadKind::MemoryRead { address, len: *len })
            }
            _ => None,
        }
    }

    /// 只在回环地址监听，接到第一个请求即撤销监听。
    pub async fn listen(port: u16) -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|e| e.to_string())?;
        Self::accept(listener).await
    }

    /// 消费已绑定的本地监听器，便于使用系统动态端口。
    pub async fn accept(listener: TcpListener) -> Result<Self, String> {
        if !listener
            .local_addr()
            .map_err(|e| e.to_string())?
            .ip()
            .is_loopback()
        {
            return Err("仅允许本机回环".into());
        }
        let (socket, _) = listener.accept().await.map_err(|e| e.to_string())?;
        drop(listener);
        Self::from_loopback(socket).await
    }

    /// 从已接受的本机连接接收一条待审意图，不授予执行权限。
    /// 同时检查两端，外部调用方不得用非回环套接字绕开监听限制。
    pub async fn from_loopback(mut socket: TcpStream) -> Result<Self, String> {
        if !socket
            .local_addr()
            .is_ok_and(|addr| addr.ip().is_loopback())
            || !socket.peer_addr().is_ok_and(|addr| addr.ip().is_loopback())
        {
            return Err("仅允许本机回环".into());
        }
        let mut line = String::new();
        let mut reader =
            BufReader::new((&mut socket).take(openape_proto::ASSIST_LINE_LIMIT as u64));
        timeout(Duration::from_secs(3), reader.read_line(&mut line))
            .await
            .map_err(|_| "请求超时")?
            .map_err(|e| e.to_string())?;
        if !reader.buffer().is_empty() || !line.ends_with('\n') {
            return Err("请求过长或不完整".into());
        }
        let action: AssistedAction = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        openape_proto::validate_view_action(&action)?;
        if let AssistedAction::CalibrationWrite { symbol, .. } = &action
            && (symbol.is_empty()
                || symbol.len() > 64
                || !symbol
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_.".contains(c)))
        {
            return Err("标量名须为 1～64 字节的字母、数字、下划线或点".into());
        }
        if let AssistedAction::ProjectBindingPreview { channels, objects } = &action {
            crate::project::DeviceRemap::parse(channels, objects)
                .map_err(|error| format!("MCP_ARGUMENT: 绑定映射无效：{error}"))?;
        }
        Ok(Self {
            action,
            commits: None,
            timed_commits: None,
            non_success_events: None,
            socket: socket.into_std().map_err(|e| e.to_string())?,
            script: None,
            transaction: None,
            received: tokio::time::Instant::now(),
        })
    }

    /// 仅在本地待确认面板显示，不写入协作历史，也不发送给订阅者。
    pub fn review_detail(&self) -> Option<String> {
        match &self.action {
            AssistedAction::ScriptHostRuntime { source, .. }
            | AssistedAction::ScriptIntentWrite { source, .. }
                if !source.is_empty() =>
            {
                Some(
                    source
                        .lines()
                        .enumerate()
                        .map(|(index, line)| {
                            let visible = line
                                .chars()
                                .flat_map(char::escape_debug)
                                .collect::<String>();
                            format!("{:04}  {visible}", index + 1)
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
            AssistedAction::ProjectA2lExport {
                measurements,
                characteristics,
            } => Some(format!("观测 {measurements:?}\n标定 {characteristics:?}")),
            _ => None,
        }
    }

    /// 只有受控脚本意图写入归入脚本事件。
    pub fn is_script_write(&self) -> bool {
        matches!(self.action, AssistedAction::ScriptIntentWrite { .. })
    }

    /// 供人工审批逐项展示的原始字节差异，未经审批不申请任何写权。
    pub fn raw_change(
        &self,
    ) -> Option<(
        &openape_proto::CalibrationDatasetInput,
        &openape_proto::CalibrationDatasetInput,
    )> {
        match &self.action {
            AssistedAction::CalibrationRawWrite { expected, target }
            | AssistedAction::CalibrationDatasetRestore { expected, target }
            | AssistedAction::ScriptIntentWrite {
                expected, target, ..
            } => Some((expected, target)),
            _ => None,
        }
    }
    /// 是否请求应用本机草稿（true）或者回滚（false）。
    pub fn config_operation(&self) -> Option<bool> {
        match self.action {
            AssistedAction::AdapterConfigApply { .. } => Some(true),
            AssistedAction::AdapterConfigRollback { .. } => Some(false),
            _ => None,
        }
    }

    /// 邀请阶段只读冻结本机实例，不申请租约。
    pub async fn bind_config(mut self, port: u16) -> Result<Self, String> {
        if matches!(
            self.action,
            AssistedAction::ScriptHostRuntime { .. } | AssistedAction::ScriptIntentWrite { .. }
        ) {
            self.script = Some((port, crate::assist_lease::script_version(port).await?));
        }
        if let Some((expected, target)) = self.raw_change() {
            crate::assist_raw::prepare(expected, target)?;
        }
        if self.config_operation().is_some() || self.raw_change().is_some() {
            let binding =
                crate::assist_transaction::ConfigTransactionBinding::capture(port).await?;
            self.transaction = Some((port, binding));
        }
        Ok(self)
    }

    /// 按界面复核过的本地草稿执行一次事务，token 始终由客户端持有。
    pub async fn commit_config(
        self,
        port: u16,
        draft: Option<String>,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        use crate::assist_transaction::{apply_config, rollback_config};
        let result = async {
            let (bound, binding) = self.transaction.as_ref().ok_or("MCP_STOP: 未绑定配置")?;
            let (operation_id, revision) = match &self.action {
                AssistedAction::AdapterConfigApply {
                    operation_id,
                    expected_revision,
                }
                | AssistedAction::AdapterConfigRollback {
                    operation_id,
                    expected_revision,
                } => (operation_id, *expected_revision),
                _ => return Err("MCP_ARGUMENT".to_owned()),
            };
            if *bound != port
                || binding.expected_revision != revision
                || self.config_operation() != Some(draft.is_some())
            {
                return Err("MCP_CONFIG_STALE: 审批绑定已失效".into());
            }
            self.connected(&mut stop)?;
            let peer = &self;
            let guard = move || async move { peer.confirm_peer(&mut stop).await.map(|_| true) };
            match draft {
                Some(text) => {
                    apply_config(port, "ai", "mcp", operation_id, binding, &text, guard).await
                }
                None => rollback_config(port, "ai", "mcp", operation_id, binding, guard).await,
            }
        }
        .await;
        self.reply(result).await
    }

    /// 由已验证的参数生成，不能由调用方指定展示文案。
    pub fn summary(&self) -> String {
        match &self.action {
            AssistedAction::MarkerPreview { number, time_us } => {
                format!("定位标记 #{number} · {time_us} µs")
            }
            AssistedAction::CalibrationSelection { channel } => {
                format!("通道 {channel:?} · 汇总各页标定选量（仅替换输入，不读取设备）")
            }
            AssistedAction::CalibrationReadValues { symbols } => format!(
                "主通道 · 只读重读当前已授权标定值 · {} 项 · {}（不写入设备）",
                symbols.len(),
                symbols.join(" ")
            ),
            AssistedAction::CalibrationPrepare {} => {
                "主通道 · 只读预检当前暂存批次（不写入设备）".into()
            }
            AssistedAction::CalibrationStagePreview { edits } => format!(
                "本地 · 只读试算暂存预览 · {} 项（不修改暂存、不访问设备）",
                edits.len()
            ),
            AssistedAction::CalibrationPageDiff { reference, working } => format!(
                "主通道 · 比较 ECU 标定页 {reference} 与 {working}，完成后恢复原页（不写入标定值）"
            ),
            AssistedAction::CalibrationDatasetDiff { left, right } => format!(
                "本地 · 比较内联数据集 · {} 项 ↔ {} 项（不读文件、不访问设备）",
                left.entries.len(),
                right.entries.len()
            ),
            AssistedAction::WorkbenchGroup {
                page,
                operation,
                group,
                members,
            } => format!("工况 {page:?} · {operation} · 组 {group:?} · {members:?}"),
            AssistedAction::RecordingLiveContinuous { operation } => {
                format!("本机连续录制 · {operation}")
            }
            AssistedAction::RecordingSaveWindow { .. } => {
                "人工批准后保存并重开当前单路窗口，不接受路径。".into()
            }
            AssistedAction::RecordingMultiTrack { .. } => {
                "人工批准后保存并重开当前多路窗口，不接受路径。".into()
            }
            AssistedAction::RecordingPlaybackOpen { .. } => {
                "人工批准后打开录制列表中已选录制的末段，不接受路径。".into()
            }
            AssistedAction::SessionChannelProbe { channel } => {
                format!("人工批准后探测指定本机 CAN 通道，可能短暂打开设备，不解锁。 · {channel}")
            }
            AssistedAction::AdapterConfigProbe { channel } => {
                format!("人工批准后按通道生成候选配置并探测设备锁，不应用配置。 · {channel}")
            }
            AssistedAction::AdapterConfigExport { .. } => {
                "人工批准后共享有效配置 v2 文档，包含连接地址、回放路径和字段映射。".into()
            }
            AssistedAction::SessionConnect { .. } => {
                "人工批准后按当前主通道配置连接 ECU，不重试。".into()
            }
            AssistedAction::SessionDisconnect { .. } => {
                "人工批准后断开主通道，写权随之失效。".into()
            }
            AssistedAction::ProjectLoad { .. } => {
                "人工批准后重载本机启动参数指定的工程，不接受路径。".into()
            }
            AssistedAction::ConfigurationReplace { .. } => {
                "人工批准后整体应用桌面中人工编辑的配置草稿，不接受远程路径或文档。".into()
            }
            AssistedAction::CaptureSet {
                event,
                divider,
                ids,
            } => format!(
                "人工批准后按事件、预分频和完整信号列表替换主通道采集。 · event={event:?} · divider={divider:?} · ids={ids:?}"
            ),
            AssistedAction::DaqEventsSwitch {
                list,
                expected,
                event,
            } => format!(
                "人工批准后切换已查询列表的事件，绑定原事件和目录代次。 · list={list:?} · expected={expected:?} · event={event:?}"
            ),
            AssistedAction::ProjectA2lExport {
                measurements,
                characteristics,
            } => format!(
                "导出含符号和地址的 A2L · 观测 {} 项 · 标定 {} 项",
                measurements.len(),
                characteristics.len()
            ),
            AssistedAction::ProjectDbcImport { .. } => {
                "人工批准后解析内联 DBC 并返回有界消息和信号清单。".into()
            }
            AssistedAction::ProjectCdfImport { .. } => {
                "人工批准后解析内联 CDF 并按明确名称核对匹配项。".into()
            }
            AssistedAction::AdapterConfigApply {
                operation_id,
                expected_revision,
            } => format!(
                "应用人工编辑的适配配置草稿并复读有效配置。 事务 {operation_id} · 版本 {expected_revision}"
            ),
            AssistedAction::AdapterConfigRollback {
                operation_id,
                expected_revision,
            } => format!(
                "回滚最近一次适配配置并复读有效配置。 事务 {operation_id} · 版本 {expected_revision}"
            ),
            AssistedAction::WorkbenchCalibrationPanels {
                operation,
                sheet,
                cells,
            } => {
                if operation == "undo" {
                    "撤销主通道最近一批网格草稿，不写设备".into()
                } else {
                    format!("主通道 · 选中 {sheet} 的零基行列 {cells:?}")
                }
            }
            AssistedAction::WorkbenchPortablePackage { .. } => {
                "将人工选定的便携包导入指定空目录，不加载设备。".into()
            }
            AssistedAction::SessionInteractiveLease { .. } => {
                "人工批准后一次申请、心跳确认并释放交互租约，不接管。".into()
            }
            AssistedAction::SessionWriteLease { .. } => {
                "人工批准后一次申请、复核并释放主通道写权，不接管。".into()
            }
            AssistedAction::SessionDualChannel { .. } => {
                "人工批准后分别查询本机 A/B 通道状态，不传入端口。".into()
            }
            AssistedAction::SessionEcuUnlock { .. } => {
                "人工批准后使用主通道现有授权服务请求 ECU 解锁一次。".into()
            }
            AssistedAction::CalibrationPageSet { expected, target } => {
                format!("主通道 · 切换标定页 {expected} → {target} 并回读")
            }
            AssistedAction::ScriptHostRuntime { operation, source } => format!(
                "无写权 Lua · {operation} · 当前代次 {} · 候选 {} 字节 SHA-256 {}",
                self.script.as_ref().map_or(0, |(_, v)| v.generation),
                source.len(),
                crate::portable::sha256_hex(source.as_bytes())
            ),
            AssistedAction::CalibrationRawWrite {
                expected, target, ..
            } => {
                crate::assist_raw::describe(expected, target).unwrap_or_else(|_| "参数无效".into())
            }
            AssistedAction::CalibrationDatasetRestore {
                expected, target, ..
            } => {
                crate::assist_raw::describe(expected, target).unwrap_or_else(|_| "参数无效".into())
            }
            AssistedAction::ScriptIntentWrite {
                source,
                expected,
                target,
            } => format!(
                "Lua 单拍意图 · SHA-256 {} · {}",
                crate::portable::sha256_hex(source.as_bytes()),
                crate::assist_raw::describe(expected, target).unwrap_or_default()
            ),
            AssistedAction::ExperimentPublish {} => "发布已预览的试验归档".into(),
            AssistedAction::ProjectPublish {} => "发布已预览的工程包".into(),
            AssistedAction::ProjectBindingPreview { .. } => {
                "共享人工生成的绑定预览（只读校验，不导入或写设备）".into()
            }
            AssistedAction::ProjectDescriptorProbe {} => {
                "本地 · 探测已选 ELF/A2L 内存快照并交叉校验（不读取路径、不访问设备）".into()
            }
            AssistedAction::WorkbenchLayoutExport {} => {
                "本地 · 共享人工已选导出预览的脱敏计数（不写文件）".into()
            }
            AssistedAction::ReplayReport {} => "导出当前回放的原始 MF4 和多格式报告到本机".into(),
            AssistedAction::ReplayAnalysis {} => {
                "只读汇总当前回放的离线分析结果（不导出文件）".into()
            }
            AssistedAction::OperationHistory {
                follow_seconds: Some(n),
            } => format!("持续共享协作摘要 {n} 秒 · 最近 32 条及后续事件 · 可随时停止"),
            AssistedAction::OperationHistory {
                follow_seconds: None,
            } => "共享本次会话最近 32 条协作事件摘要（不含参数、路径或设备值）".into(),
            AssistedAction::WorkbenchPages { .. }
            | AssistedAction::WorkbenchSelection { .. }
            | AssistedAction::WorkbenchTimelineCursors { .. } => format!(
                "当前工况 · {} · 返回布局或指定游标读数",
                serde_json::to_string(&self.action).unwrap_or_default()
            ),
            AssistedAction::SessionChannelsList {} => "主通道 · 共享通道列表脱敏摘要".into(),
            AssistedAction::SessionReport {} => "主通道 · 共享会话参数脱敏摘要".into(),
            AssistedAction::MemoryRead { address, len } => {
                let address = openape_proto::parse_memory_read_address(address)
                    .map_or_else(|| "无效地址".to_owned(), |value| format!("0x{value:08x}"));
                format!("主通道 · 只读 ECU 内存 {address} · {len} 字节（不申请写权）")
            }
            AssistedAction::CalibrationAuditList {} => "主通道 · 共享写入审计摘要脱敏摘要".into(),
            AssistedAction::CalibrationPageGet {} => {
                "主通道 · 向 ECU 发送读页命令并共享脱敏摘要".into()
            }
            AssistedAction::AdapterCapabilities {} => "主通道 · 共享适配能力脱敏摘要".into(),
            AssistedAction::ConfigurationRead {} => "主通道 · 共享配置摘要脱敏摘要".into(),
            AssistedAction::AdapterConfigEffective {} => "主通道 · 共享适配有效值脱敏摘要".into(),
            AssistedAction::AdapterConfigTransactions {} => "主通道 · 共享配置事务脱敏摘要".into(),
            AssistedAction::AdapterConfigCheck { .. } => {
                "主通道 · 只读预校验内联配置（不打开设备、不写入、不改变代次）".into()
            }
            AssistedAction::SessionHealth {} => "主通道 · 共享健康状态脱敏摘要".into(),
            AssistedAction::RecordingSampleStream {} => {
                "主通道 · 录制样本，共享DAQ 时间、PID 与帧长度，订阅最多 1 秒、8 帧".into()
            }
            AssistedAction::AdapterVersionedSubscription {} => {
                "主通道 · 版本订阅，共享版本、代次、序号、信号物理值与缺口，订阅最多 1 秒、8 帧"
                    .into()
            }
            AssistedAction::TelemetryStreamValues {} => {
                "主通道 · 桌面观测，共享每帧最多 16 个信号物理值和帧摘要，订阅最多 1 秒、8 帧"
                    .into()
            }
            AssistedAction::ObservationStreamMixed {} => {
                "主通道 · 混合观测，共享DAQ 帧长度和 CAN 物理值，订阅最多 1 秒、8 帧".into()
            }
            AssistedAction::DiagnosticsMetrics {} => "主通道 · 共享运行指标脱敏摘要".into(),
            AssistedAction::DiagnosticsFaults {} => "主通道 · 共享最近故障脱敏摘要".into(),
            AssistedAction::ProjectCatalog {} => "主通道 · 共享工程目录脱敏摘要".into(),
            AssistedAction::DaqEventsQuery {} => "主通道 · 共享DAQ 事件脱敏摘要".into(),
            AssistedAction::SessionStatus {} => "主通道 · 查询写权和标定目录".into(),
            AssistedAction::CalibrationBatchWrite { changes } => {
                let details = changes
                    .iter()
                    .map(|item| {
                        format!(
                            "{} {:?} {:?} → {:?}",
                            item.symbol, item.shape, item.expected, item.values
                        )
                    })
                    .collect::<Vec<_>>();
                format!(
                    "主通道 · 批写 {} 项 · {}",
                    changes.len(),
                    details.join("；")
                )
            }
            AssistedAction::CalibrationWrite {
                symbol,
                expected,
                value,
            } => format!("主通道 · {symbol}  {expected} → {value}"),
        }
    }

    /// 从已校验的写请求中提取稳定对象与差异，不从界面文案反推符号。
    pub fn scalar_change(&self) -> Option<(&str, f64, f64)> {
        match &self.action {
            AssistedAction::CalibrationWrite {
                symbol,
                expected,
                value,
            } => Some((symbol, *expected, *value)),
            _ => None,
        }
    }

    /// 批写审批按原顺序展示全部目标，不能从摘要重新解析。
    pub fn batch_changes(&self) -> &[openape_proto::BatchChange] {
        match &self.action {
            AssistedAction::CalibrationBatchWrite { changes } => changes,
            _ => &[],
        }
    }

    /// 绑定桌面的提交事件接收端。
    pub fn with_commits(mut self, tx: tokio::sync::mpsc::UnboundedSender<String>) -> Self {
        self.commits = Some(tx);
        self
    }

    /// 绑定带回读采集时间的提交事件接收端；旧服务时间为 None。
    pub fn with_timed_commits(
        mut self,
        tx: tokio::sync::mpsc::UnboundedSender<(Option<u64>, String)>,
    ) -> Self {
        self.timed_commits = Some(tx);
        self
    }

    /// 绑定桌面失败及回滚事件接收端。
    pub fn with_non_success_events(
        mut self,
        tx: tokio::sync::mpsc::UnboundedSender<TimelineEvent>,
    ) -> Self {
        self.non_success_events = Some(tx);
        self
    }

    /// 清单中的稳定标识，取自已验证的请求类型。
    pub fn capability(&self) -> &'static str {
        match self.action {
            AssistedAction::MarkerPreview { .. } => "workbench.marker_preview",
            AssistedAction::CalibrationSelection { .. } => "calibration.selection",
            AssistedAction::CalibrationReadValues { .. } => "calibration.read_values",
            AssistedAction::CalibrationPrepare {} => "calibration.prepare",
            AssistedAction::CalibrationStagePreview { .. } => "calibration.stage_preview",
            AssistedAction::CalibrationPageDiff { .. } => "calibration.page_diff",
            AssistedAction::CalibrationDatasetDiff { .. } => "calibration.dataset_diff",
            AssistedAction::WorkbenchGroup { .. } => "workbench.group",
            AssistedAction::RecordingLiveContinuous { .. } => "recording.live_continuous",
            AssistedAction::RecordingSaveWindow { .. } => "recording.save_window",
            AssistedAction::RecordingMultiTrack { .. } => "recording.multi_track",
            AssistedAction::RecordingPlaybackOpen { .. } => "recording.playback_open",
            AssistedAction::SessionChannelProbe { .. } => "session.channel.probe",
            AssistedAction::AdapterConfigProbe { .. } => "adapter.config_probe",
            AssistedAction::AdapterConfigExport { .. } => "adapter.config_export",
            AssistedAction::SessionConnect { .. } => "session.connect",
            AssistedAction::SessionDisconnect { .. } => "session.disconnect",
            AssistedAction::ProjectLoad { .. } => "project.load",
            AssistedAction::ConfigurationReplace { .. } => "configuration.replace",
            AssistedAction::CaptureSet { .. } => "capture.set",
            AssistedAction::DaqEventsSwitch { .. } => "daq.events.switch",
            AssistedAction::ProjectA2lExport { .. } => "project.a2l_export",
            AssistedAction::ProjectDbcImport { .. } => "project.dbc_import",
            AssistedAction::ProjectCdfImport { .. } => "project.cdf_import",
            AssistedAction::AdapterConfigApply { .. } => "adapter.config_apply",
            AssistedAction::AdapterConfigRollback { .. } => "adapter.config_rollback",
            AssistedAction::WorkbenchCalibrationPanels { .. } => "workbench.calibration_panels",
            AssistedAction::WorkbenchPortablePackage { .. } => "workbench.portable_package",
            AssistedAction::SessionInteractiveLease { .. } => "session.interactive_lease",
            AssistedAction::SessionWriteLease { .. } => "session.write_lease",
            AssistedAction::SessionDualChannel { .. } => "session.dual_channel",
            AssistedAction::SessionEcuUnlock { .. } => "session.ecu_unlock",
            AssistedAction::CalibrationPageSet { .. } => "calibration.page_set",
            AssistedAction::ScriptHostRuntime { .. } => "script.host_runtime",
            AssistedAction::CalibrationRawWrite { .. } => "calibration.raw_write",
            AssistedAction::CalibrationDatasetRestore { .. } => "calibration.dataset_restore",
            AssistedAction::ScriptIntentWrite { .. } => "script.intent_write",
            AssistedAction::ExperimentPublish {} => "experiment.publish",
            AssistedAction::ProjectPublish {} => "project.publish",
            AssistedAction::ProjectBindingPreview { .. } => "project.binding_preview",
            AssistedAction::ProjectDescriptorProbe {} => "project.descriptor_probe",
            AssistedAction::WorkbenchLayoutExport {} => "workbench.layout_export",
            AssistedAction::ReplayReport {} => "replay.report",
            AssistedAction::ReplayAnalysis {} => "replay.analysis",
            AssistedAction::OperationHistory { .. } => "session.operation_history",
            AssistedAction::WorkbenchPages { .. } => "workbench.pages",
            AssistedAction::WorkbenchSelection { .. } => "workbench.selection",
            AssistedAction::WorkbenchTimelineCursors { .. } => "workbench.timeline_cursors",
            AssistedAction::SessionChannelsList {} => {
                crate::assist_read::ReadKind::SessionChannelsList.capability()
            }
            AssistedAction::SessionReport {} => {
                crate::assist_read::ReadKind::SessionReport.capability()
            }
            AssistedAction::MemoryRead { .. } => "memory.read",
            AssistedAction::CalibrationAuditList {} => {
                crate::assist_read::ReadKind::CalibrationAuditList.capability()
            }
            AssistedAction::CalibrationPageGet {} => {
                crate::assist_read::ReadKind::CalibrationPageGet.capability()
            }
            AssistedAction::AdapterCapabilities {} => {
                crate::assist_read::ReadKind::AdapterCapabilities.capability()
            }
            AssistedAction::ConfigurationRead {} => {
                crate::assist_read::ReadKind::ConfigurationRead.capability()
            }
            AssistedAction::AdapterConfigEffective {} => {
                crate::assist_read::ReadKind::AdapterConfigEffective.capability()
            }
            AssistedAction::AdapterConfigTransactions {} => {
                crate::assist_read::ReadKind::AdapterConfigTransactions.capability()
            }
            AssistedAction::AdapterConfigCheck { .. } => "adapter.config_check",
            AssistedAction::SessionHealth {} => {
                crate::assist_read::ReadKind::SessionHealth.capability()
            }
            AssistedAction::RecordingSampleStream {} => {
                crate::assist_read::ReadKind::RecordingSampleStream.capability()
            }
            AssistedAction::AdapterVersionedSubscription {} => {
                crate::assist_read::ReadKind::AdapterVersionedSubscription.capability()
            }
            AssistedAction::TelemetryStreamValues {} => {
                crate::assist_read::ReadKind::TelemetryStreamValues.capability()
            }
            AssistedAction::ObservationStreamMixed {} => {
                crate::assist_read::ReadKind::ObservationStreamMixed.capability()
            }
            AssistedAction::DiagnosticsMetrics {} => {
                crate::assist_read::ReadKind::DiagnosticsMetrics.capability()
            }
            AssistedAction::DiagnosticsFaults {} => {
                crate::assist_read::ReadKind::DiagnosticsFaults.capability()
            }
            AssistedAction::ProjectCatalog {} => {
                crate::assist_read::ReadKind::ProjectCatalog.capability()
            }
            AssistedAction::DaqEventsQuery {} => {
                crate::assist_read::ReadKind::DaqEventsQuery.capability()
            }
            AssistedAction::SessionStatus {} => "session.status",
            AssistedAction::CalibrationBatchWrite { .. } => "calibration.batch_write",
            AssistedAction::CalibrationWrite { .. } => "calibration.scalar_write",
        }
    }

    /// 解析请求携带的显式绑定映射；路径不在协议参数中。
    pub fn binding_remap(&self) -> Result<Option<crate::project::DeviceRemap>, String> {
        match &self.action {
            AssistedAction::ProjectBindingPreview { channels, objects } => {
                crate::project::DeviceRemap::parse(channels, objects)
                    .map(Some)
                    .map_err(|error| format!("MCP_ARGUMENT: {error}"))
            }
            _ => Ok(None),
        }
    }

    /// 汇总请求的目标通道，仅支持当前工作台的 A 或 B。
    pub fn selection_channel(&self) -> Option<&str> {
        match &self.action {
            AssistedAction::CalibrationSelection { channel } => Some(channel),
            _ => None,
        }
    }

    /// 是否为五项标定只读工具请求。
    pub fn is_calibration_tool(&self) -> bool {
        matches!(
            self.action,
            AssistedAction::CalibrationReadValues { .. }
                | AssistedAction::CalibrationPrepare {}
                | AssistedAction::CalibrationStagePreview { .. }
                | AssistedAction::CalibrationPageDiff { .. }
                | AssistedAction::CalibrationDatasetDiff { .. }
        )
    }

    /// 是否必须在审批前后比较桌面标定快照。
    pub fn needs_calibration_snapshot(&self) -> bool {
        matches!(
            self.action,
            AssistedAction::CalibrationReadValues { .. }
                | AssistedAction::CalibrationPrepare {}
                | AssistedAction::CalibrationStagePreview { .. }
                | AssistedAction::CalibrationPageDiff { .. }
        )
    }

    /// 是否需要在执行期间独占桌面编辑器以复用其已持写权。
    pub fn needs_calibration_editor(&self) -> bool {
        matches!(
            self.action,
            AssistedAction::CalibrationReadValues { .. }
                | AssistedAction::CalibrationPrepare {}
                | AssistedAction::CalibrationPageDiff { .. }
        )
    }

    /// 是否只允许当前标定编辑器中人工选中的对象。
    pub fn uses_calibration_selection(&self) -> bool {
        matches!(
            self.action,
            AssistedAction::CalibrationReadValues { .. }
                | AssistedAction::CalibrationStagePreview { .. }
        )
    }

    /// 校验当前桌面对象并生成供人工确认的固定摘要与参数。
    pub fn calibration_approval(
        &self,
        snapshot: Option<&CalibrationSnapshot>,
        selected: &[String],
    ) -> Result<(String, Vec<(String, String)>), String> {
        crate::calibration_tools::describe(&self.action, snapshot, selected)
    }

    /// 在桌面人工确认后、步骤开始前生成一次性批准。
    #[allow(clippy::too_many_arguments)]
    pub fn approve_calibration(
        &self,
        safety: &openape_workbench::takeover::Safety,
        operation: OperationId,
        port: u16,
        snapshot: Option<CalibrationSnapshot>,
        selected: Vec<String>,
        restart: tokio::sync::watch::Receiver<()>,
    ) -> Result<CalibrationApproval, String> {
        if !self.is_calibration_tool() {
            return Err("MCP_ARGUMENT: 请求类型错误".into());
        }
        if !matches!(restart.has_changed(), Ok(false)) {
            return Err("MCP_STOP: 连接代次已变化，需重新审批".into());
        }
        if let Some(block) = safety.block() {
            return Err(format!("MCP_STOP: 当前审批状态不可继续（{block}）"));
        }
        let current = safety
            .current()
            .ok_or_else(|| "MCP_STOP: 没有正在执行的人工批准".to_owned())?;
        if current.id() != operation
            || current.intent().capability != self.capability()
            || current.phase() != Phase::Running
            || current.stop_requested()
            || current.progress().in_flight.is_some()
        {
            return Err("MCP_STOP: 标定步骤尚未获准执行、已开始或已经停止".into());
        }
        if current
            .confirmed_by()
            .is_none_or(|actor| !actor.source.is_human())
        {
            return Err("MCP_STOP: 标定工具缺少人工确认".into());
        }
        CalibrationApproval::approve(self.action.clone(), snapshot, selected, port, restart)
    }

    /// 人工确认后执行标定工具；执行前后均核对同一回环连接与接管状态。
    pub async fn apply_calibration(
        self,
        port: u16,
        approval: CalibrationApproval,
        desktop_editor: Option<Editor>,
        mut stop: oneshot::Receiver<()>,
    ) -> (Option<EditorLease>, Result<String, String>) {
        let mut lease = desktop_editor.map(EditorLease::new);
        let result = async {
            if !self.is_calibration_tool() {
                return Err("MCP_ARGUMENT: 请求类型错误".into());
            }
            let (snapshot, selected, mut restart) = approval.into_parts(&self.action, port)?;
            if let Err(error) = self.confirm_peer(&mut stop).await {
                return Err(if !self.pending_peer_open() {
                    format!("MCP_DISCONNECTED: 审批连接已中断；{error}")
                } else {
                    error
                });
            }
            let (mut peer_stop, peer_watch) = watch_peer_control(&self.socket)?;
            let output = crate::calibration_tools::apply(
                port,
                &self.action,
                snapshot,
                selected,
                lease.as_mut().and_then(EditorLease::editor_mut),
                (&mut stop, &mut peer_stop),
                &mut restart,
            )
            .await;
            let output = match output {
                Err(error) if peer_watch.peer_lost() => {
                    return Err(format!("MCP_DISCONNECTED: 审批连接已中断；{error}"));
                }
                output => output,
            }?;
            if !matches!(restart.has_changed(), Ok(false)) {
                return Err("MCP_STOP: 连接代次已变化，需重新审批".into());
            }
            if let Err(error) = self.connection_open(&mut stop) {
                if peer_watch.peer_lost() || !self.pending_peer_open() {
                    return Err(
                        "MCP_DISCONNECTED: 审批连接已中断或收到额外数据，请核对在途结果".to_owned(),
                    );
                }
                return Err(error);
            }
            Ok(output)
        }
        .await;
        let reply = self.reply(result).await;
        (lease, reply)
    }

    /// 确认后同步载入本机选量，再异步发送回执。调用方负责核对编辑框快照。
    pub fn apply_selection(
        self,
        data: &openape_workbench::Workbench,
        snapshot: &crate::project::Layout,
        mut stop: oneshot::Receiver<()>,
        load: impl FnOnce(&str, &[String]) -> Result<(), String>,
    ) -> impl std::future::Future<Output = Result<String, String>> + Send + 'static {
        let result = (|| {
            let channel = self
                .selection_channel()
                .ok_or("MCP_ARGUMENT: 请求类型错误")?;
            if &crate::project::Layout::capture(data) != snapshot {
                return Err("MCP_STOP: 工况或选量已改变，需重新审批".into());
            }
            let symbols = data
                .all_page_calibrations(channel)
                .map_err(|e| format!("MCP_ARGUMENT: {e}"))?;
            if symbols.is_empty() {
                return Err("MCP_ARGUMENT: 各页均无标定选量，保留当前输入".into());
            }
            self.connected(&mut stop)?;
            load(channel, &symbols)?;
            Ok(format!(
                "通道 {channel} · 已载入 {} 项，未读取设备 · {}",
                symbols.len(),
                symbols.join(" ")
            ))
        })();
        async move { self.reply(result).await }
    }

    /// 只在标记预览请求中返回定位键。
    pub fn marker_preview(&self) -> Option<(u64, u64)> {
        match self.action {
            AssistedAction::MarkerPreview { number, time_us } => Some((number, time_us)),
            _ => None,
        }
    }

    /// 桌面预检未通过时明确区分目标失效与人工拒绝。
    pub async fn marker_unavailable(self) -> Result<String, String> {
        if self.marker_preview().is_none() {
            return self.reject().await;
        }
        self.reply(Err(
            "MCP_STOP: 当前图表不可见、标记不唯一或超出数据范围，请核对后重新申请".into(),
        ))
        .await
    }

    /// 人工确认后在桌面线程核对目标并定位，异步返回回执。
    pub async fn apply_marker<F: std::future::Future<Output = Result<(), String>>>(
        self,
        mut stop: oneshot::Receiver<()>,
        show: impl FnOnce(u64, u64) -> F,
    ) -> Result<String, String> {
        let result = async {
            let (number, time_us) = self
                .marker_preview()
                .ok_or("MCP_ARGUMENT: 不是标记预览请求")?;
            self.confirm_peer(&mut stop).await?;
            show(number, time_us).await?;
            Ok(format!("已定位标记 #{number} · {time_us} µs"))
        }
        .await;
        self.reply(result).await
    }

    /// 桌面在请求到达和发出前均核对本机设置，路径与草稿不可由请求指定。
    pub fn settings_request(&self) -> Option<crate::settings::ControlRequest> {
        use crate::settings::{Action, ControlRequest as Control};
        Some(match &self.action {
            AssistedAction::SessionConnect {} => Control::Action(Action::Connect),
            AssistedAction::SessionDisconnect {} => Control::Action(Action::Disconnect),
            AssistedAction::ProjectLoad {} => Control::Action(Action::Load),
            AssistedAction::ConfigurationReplace {} => Control::ApplyDraft,
            AssistedAction::CaptureSet {
                event,
                divider,
                ids,
            } => Control::Action(Action::Capture {
                event: *event,
                divider: *divider,
                ids: ids.clone(),
            }),
            AssistedAction::DaqEventsSwitch {
                list,
                expected,
                event,
            } => Control::Switch {
                list: usize::from(*list),
                expected: u32::from(*expected),
                event: u32::from(*event),
            },
            _ => return None,
        })
    }

    /// 只返回通过协议校验的本机录制动作，不接受目标路径。
    pub fn recording_operation(&self) -> Option<&'static str> {
        match &self.action {
            AssistedAction::RecordingLiveContinuous { operation } => {
                ["start", "pause", "resume", "stop"]
                    .into_iter()
                    .find(|op| *op == operation)
            }
            AssistedAction::RecordingSaveWindow {} => Some("single"),
            AssistedAction::RecordingMultiTrack {} => Some("multi"),
            AssistedAction::RecordingPlaybackOpen {} => Some("open"),
            _ => None,
        }
    }

    /// 在桌面线程最后核对连接和撤销状态，文件操作完成后再回复。
    pub fn dispatch_desktop(
        self,
        mut stop: oneshot::Receiver<()>,
        dispatch: impl FnOnce(oneshot::Sender<Result<String, String>>) -> Result<(), String>,
    ) -> impl std::future::Future<Output = Result<String, String>> + Send + 'static {
        let (tx, rx) = oneshot::channel();
        let started = self.connected(&mut stop).and_then(|()| {
            if self.recording_operation().is_none()
                && self.settings_request().is_none()
                && self.grid_request().is_none()
            {
                return Err("MCP_ARGUMENT: 非桌面请求".into());
            }
            dispatch(tx)
        });
        async move {
            let result = match started {
                Err(e) => Err(e),
                Ok(()) => rx
                    .await
                    .unwrap_or_else(|_| Err("MCP_UNKNOWN: 请核对本机状态，勿重试".into())),
            };
            self.reply(result).await
        }
    }

    /// 当前网格动作，撤销使用空表名和空选区。
    pub fn grid_request(&self) -> Option<(&str, &[(usize, usize)])> {
        match &self.action {
            AssistedAction::WorkbenchCalibrationPanels { sheet, cells, .. } => Some((sheet, cells)),
            _ => None,
        }
    }
    /// 两个端口均来自工作台，调用方不能指定地址。
    pub async fn query_dual(
        self,
        primary: u16,
        secondary: u16,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let result = async {
            if !matches!(self.action, AssistedAction::SessionDualChannel {}) {
                return Err("MCP_ARGUMENT".into());
            }
            self.confirm_peer(&mut stop).await?;
            let reply = crate::assist_dual::run(primary, secondary).await?;
            self.connected(&mut stop)?;
            Ok(reply)
        }
        .await;
        self.reply(result).await
    }

    /// 是否绑定当前工作台视图。
    pub fn is_view(&self) -> bool {
        matches!(
            self.action,
            AssistedAction::WorkbenchPages { .. }
                | AssistedAction::WorkbenchSelection { .. }
                | AssistedAction::WorkbenchTimelineCursors { .. }
        )
    }

    /// 在批准与实际操作之间验证对端，随后在桌面线程同步比对快照。
    pub async fn prepare_view(
        self,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<(Self, oneshot::Receiver<()>), String> {
        if let Err(error) = self.confirm_peer(&mut stop).await {
            return Err(self.reply(Err(error.clone())).await.err().unwrap_or(error));
        }
        Ok((self, stop))
    }

    /// 工作台线程调用，连接检查与变更之间不让出执行权。
    pub fn apply_view(
        self,
        data: &mut openape_workbench::Workbench,
        cursors: &mut [Option<u64>; 2],
        snapshot: &openape_workbench::assisted_view::AssistedViewSnapshot,
        range: Option<(u64, u64)>,
        mut stop: oneshot::Receiver<()>,
    ) -> impl std::future::Future<Output = Result<String, String>> + Send + 'static + use<> {
        let result = self
            .connected(&mut stop)
            .and_then(|()| crate::assist_view::apply(&self.action, data, cursors, snapshot, range));
        async move {
            self.reply(result)
                .await
                .map(|_| "已完成工况视图操作".to_owned())
        }
    }

    /// 本机同步应用，回执异步发送。审批快照变化、断连或接管均阻止变更。
    pub fn apply_group(
        self,
        data: &mut openape_workbench::Workbench,
        snapshot: &crate::project::Layout,
        mut stop: oneshot::Receiver<()>,
    ) -> impl std::future::Future<Output = Result<String, String>> + Send + 'static {
        let result = (|| {
            let AssistedAction::WorkbenchGroup {
                page,
                operation,
                group,
                members,
            } = &self.action
            else {
                return Err("MCP_ARGUMENT: 请求类型错误".into());
            };
            if data.page_names().nth(data.active_page()) != Some(page.as_str())
                || &crate::project::Layout::capture(data) != snapshot
            {
                return Err("MCP_STOP: 工况或选量已改变，需重新审批".into());
            }
            if members.len() > 32
                || (operation != "assign" && !members.is_empty())
                || [group, page].iter().any(|s| {
                    s.trim() != s.as_str()
                        || s.chars().count() > 64
                        || s.chars().any(char::is_control)
                })
            {
                return Err("MCP_ARGUMENT: 分组参数无效".into());
            }
            self.connected(&mut stop)?;
            let changed = match operation.as_str() {
                "create" => data.create_page_group(group),
                "remove" => data.remove_page_group(group),
                "collapse" | "expand" => {
                    data.set_page_group_collapsed(group, operation == "collapse")
                }
                "share" => data
                    .share_page_group(group)
                    .map_err(|e| format!("MCP_ARGUMENT: {e}"))
                    .map(|_| true)?,
                "split" => data
                    .split_page_group(group)
                    .map_err(|e| format!("MCP_ARGUMENT: {e}"))
                    .map(|_| true)?,
                "assign" => data
                    .set_page_group_members(group, members)
                    .map_err(|e| format!("MCP_ARGUMENT: {e}"))
                    .map(|_| true)?,
                "sort" => data.sort_page_group_members(group, false),
                "hide_chart" | "show_chart" if group.is_empty() => {
                    data.set_chart_hidden(operation == "hide_chart")
                }
                _ => return Err("MCP_ARGUMENT: 未知操作或组名不适用".into()),
            };
            if !changed {
                return Err("MCP_ARGUMENT: 分组不存在或状态未改变".into());
            }
            Ok(format!("已执行 · {}", self.summary()))
        })();
        async move { self.reply(result).await }
    }

    /// 本地审批通过后仅导入冻结的便携包，回执不含源、目标路径。
    pub async fn import_package(
        self,
        prepared: crate::assist_package::PreparedPortablePackageImport,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        if !matches!(self.action, AssistedAction::WorkbenchPortablePackage {}) {
            return self.reply(Err("MCP_ARGUMENT".into())).await;
        }
        let runtime = tokio::runtime::Handle::current();
        let (intent, result) = tokio::task::spawn_blocking(move || {
            let result = prepared
                .import_guarded(|| runtime.block_on(self.confirm_peer(&mut stop)))
                .map(|_| {
                    format!(
                        "便携包已导入 · SHA-256 {}",
                        prepared.preview().package_sha256
                    )
                })
                .map_err(|error| {
                    if error.starts_with("MCP_STOP:") {
                        error
                    } else {
                        "MCP_UNKNOWN: 导入未确认，请在桌面核对目标".into()
                    }
                });
            (self, result)
        })
        .await
        .map_err(|_| "MCP_UNKNOWN: 导入线程异常，请核查目标")?;
        intent.reply(result).await
    }

    /// 归档只接受本机冻结快照。材料复核后、发布前再次确认连接和接管状态。
    pub async fn publish_experiment(
        self,
        prepared: crate::archive::PreparedExperimentArchive,
        path: std::path::PathBuf,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        if !matches!(self.action, AssistedAction::ExperimentPublish {}) {
            return self.reply(Err("MCP_ARGUMENT: 操作不匹配".into())).await;
        }
        let runtime = tokio::runtime::Handle::current();
        let (intent, result) = tokio::task::spawn_blocking(move || {
            let result = prepared
                .publish_guarded(&path, || runtime.block_on(self.confirm_peer(&mut stop)))
                .map(|_| {
                    format!(
                        "试验归档已发布并复核 · SHA-256 {}",
                        prepared.preview().archive_sha256
                    )
                });
            (self, result)
        })
        .await
        .map_err(|_| "MCP_UNKNOWN: 发布线程异常，请核查目标")?;
        intent.reply(result).await
    }

    /// 仅发布已逐项预览的本机快照，MCP 不能传入路径、用途或配置。
    pub async fn publish(
        self,
        prepared: crate::project::PreparedExport,
        path: std::path::PathBuf,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let result = async {
            if !matches!(self.action, AssistedAction::ProjectPublish {}) {
                return Err("MCP_ARGUMENT: 操作不匹配".into());
            }
            self.connected(&mut stop)?;
            tokio::task::spawn_blocking(move || prepared.export(&path))
                .await
                .map_err(|e| e.to_string())??;
            Ok("已发布预览清单对应的工程包".into())
        }
        .await;
        self.reply(result).await
    }

    /// 只允许桌面决定回放来源与归档目录。
    pub fn is_report(&self) -> bool {
        matches!(self.action, AssistedAction::ReplayReport {})
    }

    /// 只读汇总当前回放，不创建报告文件。
    pub fn is_analysis(&self) -> bool {
        matches!(self.action, AssistedAction::ReplayAnalysis {})
    }

    /// 是否为人工已生成绑定预览的只读共享请求。
    pub fn is_binding_preview(&self) -> bool {
        matches!(self.action, AssistedAction::ProjectBindingPreview { .. })
    }

    /// 是否为人工已冻结描述文件快照的只读探测请求。
    pub fn is_descriptor_probe(&self) -> bool {
        matches!(
            self.action,
            AssistedAction::ProjectDescriptorProbe {} | AssistedAction::ProjectA2lExport { .. }
        )
    }

    /// 是否为人工已选定导出目标并生成预览后的只读共享请求。
    pub fn is_layout_export(&self) -> bool {
        matches!(self.action, AssistedAction::WorkbenchLayoutExport {})
    }

    /// 人工确认后归档，MCP 回执不泄露本机绝对路径。
    pub async fn export_report(
        self,
        paths: Vec<std::path::PathBuf>,
        root: std::path::PathBuf,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let result = async {
            if !self.is_report() {
                return Err("MCP_ARGUMENT: 意图不匹配".into());
            }
            self.connected(&mut stop)?;
            let dir =
                tokio::task::spawn_blocking(move || crate::report::export_replay(&paths, &root))
                    .await
                    .map_err(|e| e.to_string())??;
            Ok(format!(
                "已核验回放报告 · {}",
                dir.file_name().unwrap_or_default().to_string_lossy()
            ))
        }
        .await;
        self.reply(result).await
    }

    /// 只读汇总当前回放。错误不回传路径或文件内容。
    pub async fn share_analysis(
        self,
        paths: Vec<std::path::PathBuf>,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let result = async {
            if !self.is_analysis() {
                return Err("MCP_ARGUMENT: 意图不匹配".into());
            }
            self.connected(&mut stop)?;
            let summary =
                tokio::task::spawn_blocking(move || crate::report::replay_analysis(&paths))
                    .await
                    .map_err(|_| "MCP_UNKNOWN: 分析线程异常，结果未确认".to_owned())?
                    .map_err(|_| {
                        "MCP_READ_FAILED: 当前回放无法生成分析摘要，请在桌面核对".to_owned()
                    })?;
            self.connected(&mut stop)?;
            Ok(summary)
        }
        .await;
        self.reply(result).await
    }

    /// 人工批准后只探测界面冻结的 ELF/A2L 内存快照；不重新读取路径。
    pub async fn share_descriptor_probe(
        self,
        input: Arc<crate::descriptor::DescriptorProbeInput>,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let result = async {
            if !self.is_descriptor_probe() {
                return Err("MCP_ARGUMENT: 意图不匹配".into());
            }
            self.confirm_peer(&mut stop).await?;
            let action = self.action.clone();
            let summary = tokio::task::spawn_blocking(move || {
                if let AssistedAction::ProjectA2lExport {
                    measurements,
                    characteristics,
                } = action
                {
                    use openape_cal_core::Role;
                    let roles = measurements
                        .into_iter()
                        .map(|s| (s, Role::Measurement))
                        .chain(
                            characteristics
                                .into_iter()
                                .map(|s| (s, Role::Characteristic)),
                        )
                        .collect::<Vec<_>>();
                    return crate::assist_formats::export_a2l_from_elf(
                        input.elf_bytes().ok_or("MCP_ARGUMENT: 需要已冻结的 ELF")?,
                        &roles,
                        None,
                    );
                }
                crate::descriptor::probe_descriptors(input.as_ref())
                    .map_err(|_| "MCP_READ_FAILED: 无法探测描述文件快照".to_owned())
            })
            .await
            .map_err(|_| "MCP_READ_FAILED: 描述文件任务异常退出")??;
            self.connected(&mut stop)?;
            Ok(summary)
        }
        .await;
        self.reply(result).await
    }

    /// 人工批准后仅共享布局导出计数快照；不接收目标路径，不执行导出。
    pub async fn share_layout_export(
        self,
        preview: crate::layout_export::LayoutExportPreview,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let result = async {
            if !self.is_layout_export() {
                return Err("MCP_ARGUMENT: 意图不匹配".into());
            }
            self.confirm_peer(&mut stop).await?;
            let summary = preview.to_json().map_err(|_| {
                "MCP_READ_FAILED: 布局导出预览无法编码，请在桌面重新生成".to_owned()
            })?;
            self.connected(&mut stop)?;
            Ok(summary)
        }
        .await;
        self.reply(result).await
    }

    /// 人工批准后复核同源绑定预览，只返回稳定脱敏 JSON，不写盘或设备。
    pub async fn share_binding_preview(
        self,
        package: std::path::PathBuf,
        local: crate::project::LocalCatalog,
        remap: crate::project::DeviceRemap,
        approved: crate::project::BindingPreview,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let result = async {
            let requested = self
                .binding_remap()?
                .ok_or("MCP_ARGUMENT: 不是绑定预览请求")?;
            if requested != remap {
                return Err("MCP_ARGUMENT: 绑定映射与已批准预览不一致".into());
            }
            self.confirm_peer(&mut stop).await?;
            let current = tokio::task::spawn_blocking(move || {
                crate::project::preview_project_bindings(&package, &local, &remap)
            })
            .await
            .map_err(|_| "MCP_READ_FAILED: 绑定预览任务异常退出，请在桌面重新预览".to_owned())?
            .map_err(|_| {
                "MCP_READ_FAILED: 当前工程包或本机定义无法复核，请在桌面重新预览".to_owned()
            })?;
            if current != approved {
                return Err("MCP_READ_FAILED: 工程包、映射或本机定义已变化，请重新预览".into());
            }
            self.connected(&mut stop)?;
            current
                .to_json()
                .map_err(|_| "MCP_READ_FAILED: 绑定预览无法序列化，请在桌面重新预览".to_owned())
        }
        .await;
        self.reply(result).await
    }

    /// 仅人工明确批准后调用。丢弃停止发送端也会撤销尚未发出的操作。
    pub async fn approve(
        self,
        port: u16,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        if matches!(
            &self.action,
            AssistedAction::AdapterConfigCheck { .. }
                | AssistedAction::AdapterConfigProbe { .. }
                | AssistedAction::SessionChannelProbe { .. }
        ) {
            let result = async {
                self.confirm_peer(&mut stop).await?;
                let json = tokio::select! {
                    _ = &mut stop => return Err("MCP_STOP: 查询已取消".into()),
                    result = async { match &self.action {
                        AssistedAction::AdapterConfigCheck{toml}=>crate::assist_read::check_config(port,toml).await,
                        AssistedAction::SessionChannelProbe{channel}=>crate::assist_probe::probe_channel(port,channel).await,
                        AssistedAction::AdapterConfigProbe{channel}=>crate::assist_probe::probe_config(port,&format!("schema_version = 2\nchannel = {channel:?}\n")).await,
                        _=>Err("MCP_ARGUMENT".to_owned()),
                    }} => result?,
                };
                self.connected(&mut stop)?;
                Ok(json)
            }
            .await;
            let summary = self.summary();
            return self
                .reply(result)
                .await
                .map(|_| format!("已完成 · {summary}"));
        }
        if matches!(
            self.action,
            AssistedAction::ProjectCdfImport { .. } | AssistedAction::ProjectDbcImport { .. }
        ) {
            let result = async {
                self.confirm_peer(&mut stop).await?;
                let action = self.action.clone();
                let output = tokio::task::spawn_blocking(move || match action {
                    AssistedAction::ProjectCdfImport { text, names } => {
                        crate::assist_formats::import_cdf(&text, &names)
                    }
                    AssistedAction::ProjectDbcImport { text } => {
                        crate::assist_formats::import_dbc(&text)
                    }
                    _ => Err("MCP_ARGUMENT".into()),
                })
                .await
                .map_err(|_| "MCP_READ_FAILED")??;
                self.connected(&mut stop)?;
                Ok(output)
            }
            .await;
            return self
                .reply(result)
                .await
                .map(|_| "已完成内联格式解析".into());
        }
        if matches!(
            self.action,
            AssistedAction::SessionInteractiveLease {} | AssistedAction::SessionWriteLease {}
        ) {
            let result = async {
                self.confirm_peer(&mut stop).await?;
                crate::assist_lease::run(
                    port,
                    matches!(self.action, AssistedAction::SessionWriteLease {}),
                    || std::future::ready(self.connected(&mut stop)),
                )
                .await
            }
            .await;
            return self.reply(result).await;
        }
        if matches!(
            self.action,
            AssistedAction::CalibrationPageSet { .. } | AssistedAction::SessionEcuUnlock {}
        ) {
            let result = async {
                self.connected(&mut stop)?;
                crate::assist_lease::device(port, &self.action, self.confirm_peer(&mut stop)).await
            }
            .await;
            return self.reply(result).await;
        }
        if let AssistedAction::ScriptHostRuntime { operation, source } = &self.action {
            let result = async {
                let (bound, version) = self.script.as_ref().ok_or("MCP_STOP: 未冻结脚本身份")?;
                if *bound != port {
                    return Err("MCP_STOP: 主通道已变更".into());
                }
                self.connected(&mut stop)?;
                crate::assist_lease::script_operation(
                    port,
                    version,
                    operation,
                    source,
                    self.confirm_peer(&mut stop),
                )
                .await
            }
            .await;
            return self.reply(result).await;
        }
        if let Some((expected, target)) = self.raw_change() {
            let result = async {
                self.connected(&mut stop)?;
                let (bound, identity) =
                    self.transaction.as_ref().ok_or("MCP_STOP: 缺少审批身份")?;
                if *bound != port {
                    return Err("MCP_STOP: 主通道已变化".into());
                }
                let trial = if let AssistedAction::ScriptIntentWrite { source, .. } = &self.action {
                    Some((
                        &self.script.as_ref().ok_or("MCP_STOP: 未绑定宿主")?.1,
                        source.as_str(),
                    ))
                } else {
                    None
                };
                let (reply, at) = crate::assist_lease::write_raw(
                    port,
                    identity,
                    expected,
                    target,
                    trial,
                    self.confirm_peer(&mut stop),
                )
                .await?;
                if let Some(tx) = &self.commits {
                    let _ = tx.send(reply.clone());
                }
                if let Some(tx) = &self.timed_commits {
                    let _ = tx.send((at, reply.clone()));
                }
                Ok(reply)
            }
            .await;
            return self.reply(result).await;
        }
        if let Some(kind) = self.read_kind() {
            let result = async {
                self.confirm_peer(&mut stop).await?;
                let json = tokio::select! {
                    _ = &mut stop => return Err("MCP_STOP: 查询已取消".into()),
                    result = crate::assist_read::read(port, kind) => result?,
                };
                self.connected(&mut stop)?;
                Ok(json)
            }
            .await;
            let summary = self.summary();
            return self
                .reply(result)
                .await
                .map(|_| format!("已完成 · {summary}"));
        }
        let mut diagnostic = None;
        let result = self.execute(port, &mut stop, &mut diagnostic).await;
        self.reply_with_diagnostic(result, diagnostic).await
    }

    /// 持续授权仅适用于显式订阅请求。
    pub fn history_duration(&self) -> Option<Duration> {
        match self.action {
            AssistedAction::OperationHistory {
                follow_seconds: Some(n),
            } => Some(Duration::from_secs(n.into())),
            _ => None,
        }
    }

    /// 仅在批准后升级原回环连接。断连、撤回和截止时间均终止本次授权。
    pub async fn follow_history(
        self,
        initial: HistorySnapshot,
        updates: tokio::sync::mpsc::Receiver<HistorySnapshot>,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let duration = self.history_duration().ok_or("MCP_ARGUMENT: 非订阅请求")?;
        self.connected(&mut stop)?;
        let mut socket = TcpStream::from_std(self.socket).map_err(|_| "MCP_STOP: 连接失效")?;
        let (_handle, signal) = assist_feed::stop_channel();
        let run = async {
            socket
                .write_all(b"OPENAPE-FEED-1\n")
                .await
                .map_err(|_| "MCP_STOP: 对端断开")?;
            let summary =
                assist_feed::serve_approved(socket, initial, updates, signal, Default::default())
                    .await
                    .map_err(|_| "MCP_STOP: 订阅中断，需重新授权")?;
            if summary.gaps != 0 {
                return Err(format!(
                    "MCP_STOP: 协作事件缺口至 #{}，请核对历史并重新授权",
                    summary.watermark
                ));
            }
            Ok(format!("协作订阅结束 · 水位 {}", summary.watermark))
        };
        tokio::select! {
            biased;
            _ = &mut stop => Err("MCP_STOP: 已停止共享".into()),
            result = timeout(duration + Duration::from_secs(1),run) => result.map_err(|_|"MCP_STOP: 订阅超时")?,
        }
    }

    /// 在人工批准后回复审批前冻结的脱敏摘要。不连接设备。
    pub async fn share_history(
        self,
        history: HistorySnapshot,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let result = self.connected(&mut stop).and_then(|()| {
            if matches!(
                self.action,
                AssistedAction::OperationHistory {
                    follow_seconds: None
                }
            ) {
                Ok(history.0)
            } else {
                Err("MCP_ARGUMENT: 非协作记录请求".into())
            }
        });
        self.reply(result)
            .await
            .map(|_| "已共享本次批准的协作记录摘要".to_owned())
    }

    /// 明确拒绝，不连接 daemon。
    pub async fn reject(self) -> Result<String, String> {
        self.reply(Err("MCP_DENIED: 人工拒绝或授权超时".into()))
            .await
    }

    async fn reply(self, result: Result<String, String>) -> Result<String, String> {
        self.reply_with_diagnostic(result, None).await
    }

    async fn reply_with_diagnostic(
        self,
        mut result: Result<String, String>,
        diagnostic: Option<Diagnostic>,
    ) -> Result<String, String> {
        // 文件系统错误可能带有绝对路径，详细信息只留给本机操作者。
        let wire = match &result {
            Err(error)
                if (self.is_report()
                    || self.is_binding_preview()
                    || self.is_descriptor_probe()
                    || self.is_layout_export()
                    || matches!(
                        self.action,
                        AssistedAction::ProjectPublish {} | AssistedAction::ExperimentPublish {}
                    ))
                    && ![
                        "MCP_DENIED:",
                        "MCP_STOP:",
                        "MCP_EXPIRED:",
                        "MCP_ARGUMENT:",
                        "MCP_READ_FAILED:",
                        "MCP_READ_TOO_LARGE:",
                    ]
                    .iter()
                    .any(|code| error.starts_with(code)) =>
            {
                Err("MCP_UNKNOWN: 文件操作未确认，请在桌面检查结果，禁止自动重试")
            }
            other => other.as_ref().map_err(String::as_str),
        };
        let mut data = if !self.batch_changes().is_empty() && wire.is_err() && diagnostic.is_some()
        {
            let source = diagnostic.as_ref().ok_or("缺少批写诊断")?;
            let approved_symbols = self
                .batch_changes()
                .iter()
                .map(|change| change.symbol.as_str())
                .collect::<Vec<_>>();
            let public = source.for_assisted_batch(&approved_symbols);
            if (matches!(
                source.execution(),
                ExecutionState::Partial | ExecutionState::Unknown
            ) || !matches!(
                source.recovery(),
                RecoveryState::NotRequired | RecoveryState::Completed
            )) && let Err(message) = &mut result
            {
                *message = format!("MCP_UNKNOWN: {message}");
            }
            serde_json::to_vec(&Result::<(), _>::Err(public))
        } else if let (Err(_), Some(diagnostic), Some((symbol, _, _))) =
            (&wire, diagnostic, self.scalar_change())
        {
            let unsafe_to_retry = matches!(
                diagnostic.execution(),
                ExecutionState::Unknown | ExecutionState::Partial
            ) || !matches!(
                diagnostic.recovery(),
                RecoveryState::NotRequired | RecoveryState::Completed
            );
            if unsafe_to_retry && let Err(message) = &mut result {
                *message = format!("MCP_UNKNOWN: {message}");
            }
            // 桌面保留核查码，协作端只获取本次批准的标量和可公开的诊断字段。
            let public = diagnostic.for_assisted_scalar(symbol);
            serde_json::to_vec(&Result::<(), _>::Err(public))
        } else {
            serde_json::to_vec(&wire)
        }
        .map_err(|e| e.to_string())?;
        data.push(b'\n');
        let mut socket = TcpStream::from_std(self.socket)
            .map_err(|_| format!("MCP_DISCONNECTED: 回执未送达，请核对 {result:?}"))?;
        if !matches!(
            timeout(Duration::from_secs(2), socket.write_all(&data)).await,
            Ok(Ok(()))
        ) {
            return Err(format!("MCP_DISCONNECTED: 回执未送达，请核对 {result:?}"));
        }
        result
    }

    /// 仅在等待人工确认时检查。不会读取数据，也不能代替执行前的往返确认。
    pub fn pending_peer_open(&self) -> bool {
        matches!(self.socket.peek(&mut [0]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
    }

    fn connection_open(&self, stop: &mut oneshot::Receiver<()>) -> Result<(), String> {
        // 直接检查非阻塞套接字。异步运行时尚未分发 FIN 时，缓存的就绪位可能仍为假。
        if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty))
            || !self.pending_peer_open()
        {
            return Err("MCP_STOP: 已接管、连接中断或收到额外数据".into());
        }
        Ok(())
    }

    fn connected(&self, stop: &mut oneshot::Receiver<()>) -> Result<(), String> {
        if self.received.elapsed() >= Duration::from_secs(30) {
            return Err("MCP_EXPIRED: 已超时，需重新确认".into());
        }
        self.connection_open(stop)
    }

    // peek 只能说明本机目前没有读到 FIN，不能证明对端还能发送。
    // 所有异步预检完成后再做一次往返，确认仍是同一个已批准请求。
    async fn confirm_peer(&self, stop: &mut oneshot::Receiver<()>) -> Result<(), String> {
        use std::hash::BuildHasher as _;
        self.connected(stop)?;
        let nonce = std::collections::hash_map::RandomState::new().hash_one(self.received);
        let probe = format!("OPENAPE-CHECK {nonce:016x}\n");
        let exchange = async {
            let mut stream = TcpStream::from_std(self.socket.try_clone()?)?;
            stream.write_all(probe.as_bytes()).await?;
            let mut answer = vec![0; probe.len()];
            stream.read_exact(&mut answer).await?;
            Ok::<_, std::io::Error>(answer == probe.as_bytes())
        };
        tokio::select! {
            _ = &mut *stop => return Err("MCP_STOP: 已接管，未执行".into()),
            result = timeout(Duration::from_secs(2), exchange) => {
                if !matches!(result, Ok(Ok(true))) {
                    return Err("MCP_STOP: 执行前连接确认失败，未执行，请重新申请".into());
                }
            }
        }
        self.connected(stop)
    }

    async fn execute(
        &self,
        port: u16,
        stop: &mut oneshot::Receiver<()>,
        diagnostic: &mut Option<Diagnostic>,
    ) -> Result<String, String> {
        if matches!(self.action, AssistedAction::AdapterConfigCheck { .. }) {
            return Err("MCP_ARGUMENT: 配置预校验不得改用标定编辑器".into());
        }
        if matches!(
            self.capability(),
            "workbench.group"
                | "calibration.selection"
                | "workbench.marker_preview"
                | "session.operation_history"
        ) || self.settings_request().is_some()
            || self.recording_operation().is_some()
            || self.is_view()
            || self.is_calibration_tool()
            || self.is_report()
            || self.is_analysis()
            || self.is_binding_preview()
            || self.is_descriptor_probe()
            || self.is_layout_export()
            || matches!(
                self.action,
                AssistedAction::ProjectPublish {} | AssistedAction::ExperimentPublish {}
            )
        {
            return Err("MCP_ARGUMENT: 需要桌面提供当前回放或工程预览".into());
        }
        self.connected(stop)?;
        let mut editor = Editor::for_mcp(port);
        if let Some(tx) = &self.commits {
            editor = editor.with_commits(tx.clone());
        }
        if let Some(tx) = &self.timed_commits {
            editor = editor.with_timed_commits(tx.clone());
        }
        if let Some(tx) = &self.non_success_events {
            editor = editor.with_non_success_events(tx.clone());
        }
        let scalar;
        let changes = match &self.action {
            AssistedAction::CalibrationBatchWrite { changes } => changes.as_slice(),
            AssistedAction::CalibrationWrite {
                symbol,
                expected,
                value,
            } => {
                scalar = [openape_proto::BatchChange {
                    symbol: symbol.clone(),
                    shape: vec![],
                    expected: vec![*expected],
                    values: vec![*value],
                }];
                &scalar
            }
            AssistedAction::SessionStatus {} => return editor.run(Action::Inspect).await,
            _ => return Err("MCP_ARGUMENT".into()),
        };
        let mut capture = |error: crate::editor::EditorError| {
            let (text, detail) = error.into_parts();
            *diagnostic = detail;
            text
        };
        editor
            .run_detailed(Action::Acquire)
            .await
            .map_err(&mut capture)?;
        let result = async {
            self.connected(stop)?;
            let symbols=changes.iter().map(|c|c.symbol.as_str()).collect::<Vec<_>>().join(" ");
            editor.run_detailed(Action::Read(symbols)).await.map_err(&mut capture)?;
            let mut lines=Vec::with_capacity(changes.len());
            for change in changes {
                let symbol=&change.symbol;
                let (shape, values)=editor.draft(symbol).ok_or("缺少标定读取基线")?;
                if self.scalar_change().is_some() && (!shape.is_empty() || values.len()!=1) {
                    return Err(format!("MCP_NON_SCALAR: {symbol} 形状 {shape:?} 含 {} 个值，仅允许单个标量，未写入",values.len()));
                }
                if shape != change.shape || values != change.expected {
                    if let Some((_,expected,_))=self.scalar_change(){
                        return Err(format!("MCP_CONFLICT: {symbol} 期望 {expected}，实测 {values:?}，取消写入"));
                    }
                    return Err(format!("MCP_CONFLICT: {symbol} 形状或原值已改变，整批未写入"));
                }
                let proposed=change.values.iter().map(f64::to_string).collect::<Vec<_>>().join(" ");
                lines.push(format!("{symbol}={proposed}"));
            }
            let input=lines.join("\n");
            editor.preview_detailed(&input).map_err(&mut capture)?;
            self.connected(stop)?;
            timeout(
                Duration::from_secs(10),
                editor.commit_checked_detailed(input, self.confirm_peer(stop)),
            )
            .await
            .unwrap_or_else(|_| Err(editor.take_timeout_error()))
            .map_err(&mut capture)
        }
        .await;
        if let Err(e) = editor.run(Action::Release).await {
            let primary = diagnostic.take().unwrap_or_else(|| {
                Diagnostic::new(
                    openape_diag::FaultCode::from_const(openape_diag::Domain::Session, 53),
                    openape_diag::Severity::Error,
                    "释放写权未确认",
                )
                .with_execution(if result.is_ok() {
                    ExecutionState::Succeeded
                } else {
                    ExecutionState::Unknown
                })
                .with_recovery(RecoveryState::Unknown)
            });
            *diagnostic = Some(primary.with_unconfirmed_release());
            return Err(format!("释放写权失败 {e}，请核对操作结果 {result:?}"));
        }
        result
    }
}

/// 仅包含数值与固定枚举，不向 MCP 传递工作台中的自由文本和用户数据。
pub struct HistorySnapshot(String);

impl HistorySnapshot {
    /// 固定审批前的水位，不能将审批期间新产生的事件附加到已批准范围。
    pub fn capture(safety: &openape_workbench::takeover::Safety) -> Self {
        use openape_workbench::takeover::{AuditAction, Source};
        use serde_json::json;
        let audit = safety.audit();
        let start = audit.len().saturating_sub(32);
        let events = audit[start..].iter().map(|entry| {
            let action = match entry.action {
                AuditAction::Connected => "connected",
                AuditAction::Disconnected => "disconnected",
                AuditAction::Resynced => "resynced",
                AuditAction::EventGap => "event_gap",
                AuditAction::Observed => "observed",
                AuditAction::IntentShown => "intent_shown",
                AuditAction::Amended => "amended",
                AuditAction::Confirmed => "confirmed",
                AuditAction::Denied => "denied",
                AuditAction::ConfirmationInvalidated => "confirmation_invalidated",
                AuditAction::Promoted => "promoted",
                AuditAction::StepStarted => "step_started",
                AuditAction::StepFinished => "step_finished",
                AuditAction::Paused => "paused",
                AuditAction::Resumed => "resumed",
                AuditAction::Cancelled => "cancelled",
                AuditAction::StopRequested => "stop_requested",
                AuditAction::EmergencyStopped => "emergency_stopped",
                AuditAction::Stopped => "stopped",
                AuditAction::RollbackStarted => "rollback_started",
                AuditAction::RollbackFinished => "rollback_finished",
                AuditAction::Reconciled => "reconciled",
                AuditAction::UnknownResult => "unknown_result",
                AuditAction::TakenOver => "taken_over",
                AuditAction::AiAuthorized => "ai_authorized",
            };
            let source = match entry.actor.source {
                Source::Ai => "ai", Source::Human => "human", Source::Script => "script", Source::System => "system",
            };
            json!({
                "seq": entry.seq, "at_ms": entry.at_ms, "source": source, "action": action,
                "task": entry.task.map(|id| id.get()), "operation": entry.operation.map(|id| id.get()),
                "progress": entry.progress.as_ref().map(|p| json!({"completed":p.completed, "total":p.total,"cancelled":p.cancelled})),
            })
        }).collect::<Vec<_>>();
        Self(json!({"schema_version":1,"truncated":start>0,"last_seq":audit.last().map(|e| e.seq),"events":events}).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_is_ordered_bounded_and_excludes_operator_text() {
        let mut safety = openape_workbench::takeover::Safety::new();
        for at in 0..20 {
            safety.connect(at * 2);
            safety.disconnect(at * 2 + 1);
        }
        let snapshot = HistorySnapshot::capture(&safety);
        let last = safety.audit().last().expect("审计").seq;
        safety.connect(99);
        let json: serde_json::Value = serde_json::from_str(&snapshot.0).expect("摘要");
        let events = json["events"].as_array().expect("事件");
        assert_eq!(events.len(), 32);
        assert_eq!(json["truncated"], true);
        assert_eq!(json["last_seq"], last);
        for (i, event) in events.iter().enumerate() {
            assert_eq!(event["seq"], last - 31 + i as u64);
            for key in [
                "detail",
                "summary",
                "diagnostic",
                "targets",
                "result",
                "name",
            ] {
                assert!(event.get(key).is_none());
            }
        }
    }

    #[tokio::test]
    async fn pending_peer_detects_half_close_and_extra_bytes() -> std::io::Result<()> {
        for extra in [false, true] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let mut client = TcpStream::connect(listener.local_addr()?).await?;
            client
                .write_all(b"{\"name\":\"session_status\",\"arguments\":{}}\n")
                .await?;
            let intent = Intent::accept(listener)
                .await
                .map_err(std::io::Error::other)?;
            assert!(intent.pending_peer_open());
            if extra {
                client.write_all(b"x").await?;
            } else {
                client.shutdown().await?;
            }
            timeout(Duration::from_secs(2), async {
                while intent.pending_peer_open() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await?;
            assert!(!intent.pending_peer_open());
        }
        Ok(())
    }

    #[tokio::test]
    async fn expired_request_cannot_connect_to_daemon() -> Result<(), String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|e| e.to_string())?;
        let mut client = TcpStream::connect(listener.local_addr().map_err(|e| e.to_string())?)
            .await
            .map_err(|e| e.to_string())?;
        client
            .write_all(b"{\"name\":\"session_status\",\"arguments\":{}}\n")
            .await
            .map_err(|e| e.to_string())?;
        let mut intent = Intent::accept(listener).await?;
        intent.received -= Duration::from_secs(31);
        let (_stop, rx) = oneshot::channel();
        assert!(matches!(intent.approve(0,rx).await,Err(e) if e.starts_with("MCP_EXPIRED")));
        Ok(())
    }

    #[tokio::test]
    async fn config_check_summary_hides_inline_document_and_maps_capability() -> std::io::Result<()>
    {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let action = serde_json::json!({
            "name": "adapter_config_check",
            "arguments": {
                "toml": "schema_version = 2\npassword = \"TOPSECRET\"\n"
            }
        });
        let mut client = TcpStream::connect(address).await?;
        let line = format!("{action}\n");
        client.write_all(line.as_bytes()).await?;
        let intent = Intent::accept(listener)
            .await
            .map_err(std::io::Error::other)?;
        assert_eq!(intent.capability(), "adapter.config_check");
        let summary = intent.summary();
        assert!(summary.contains("内联配置"));
        assert!(!summary.contains("TOPSECRET"));
        assert!(!summary.contains("schema_version"));
        assert!(!summary.contains("password"));
        Ok(())
    }

    #[tokio::test]
    async fn approved_connection_watch_detects_fin_and_extra_bytes() -> std::io::Result<()> {
        for extra in [false, true] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let mut client = TcpStream::connect(listener.local_addr()?).await?;
            let (server, _) = listener.accept().await?;
            let socket = server.into_std()?;
            let (mut stop, watch) = watch_peer_control(&socket).map_err(std::io::Error::other)?;
            assert!(
                timeout(Duration::from_millis(20), &mut stop).await.is_err(),
                "静默连接不得触发审批中断"
            );
            if extra {
                client.write_all(b"x").await?;
            } else {
                client.shutdown().await?;
            }
            timeout(Duration::from_secs(2), &mut stop)
                .await
                .expect("监视任务应在限时内响应")
                .expect("监视任务应发出停止信号");
            assert!(watch.peer_lost());
        }
        Ok(())
    }

    #[tokio::test]
    async fn descriptor_probe_consumes_frozen_memory_snapshot() -> std::io::Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let input = Arc::new(
            crate::descriptor::DescriptorProbeInput::new(vec![
                crate::descriptor::DescriptorFile::new(
                    crate::portable::DependencyKind::A2l,
                    include_bytes!("../../../fixtures/a2l/elf-export-golden.a2l").to_vec(),
                )
                .map_err(std::io::Error::other)?,
                crate::descriptor::DescriptorFile::new(
                    crate::portable::DependencyKind::Elf,
                    include_bytes!("../../../fixtures/elf/test.elf").to_vec(),
                )
                .map_err(std::io::Error::other)?,
            ])
            .map_err(std::io::Error::other)?,
        );
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let mut client = TcpStream::connect(address).await?;
        client
            .write_all(b"{\"name\":\"project_descriptor_probe\",\"arguments\":{}}\n")
            .await?;
        let intent = Intent::accept(listener)
            .await
            .map_err(std::io::Error::other)?;
        assert_eq!(intent.capability(), "project.descriptor_probe");
        let (_stop, rx) = oneshot::channel();
        let (result, ()) = tokio::join!(intent.share_descriptor_probe(input, rx), async {
            let mut reader = BufReader::new(&mut client);
            let mut probe = String::new();
            reader.read_line(&mut probe).await.expect("连接确认");
            assert!(probe.starts_with("OPENAPE-CHECK "));
            reader
                .get_mut()
                .write_all(probe.as_bytes())
                .await
                .expect("连接确认回执");
        });
        let text = result.map_err(std::io::Error::other)?;
        assert!(text.contains("\"capability\":\"project.descriptor_probe\""));
        assert!(text.contains("\"consistent\":true"));
        assert!(!text.contains("fixtures"));
        assert!(!text.contains("elf-export-golden"));
        let mut wire = String::new();
        client.read_to_string(&mut wire).await?;
        assert_eq!(
            serde_json::from_str::<Result<String, String>>(&wire).map_err(std::io::Error::other)?,
            Ok(text)
        );
        Ok(())
    }

    #[tokio::test]
    async fn memory_read_summary_maps_capability_and_read_kind() -> std::io::Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let action = serde_json::json!({
            "name": "memory_read",
            "arguments": {"address": "0X00001000", "len": 16}
        });
        let mut client = TcpStream::connect(address).await?;
        client.write_all(format!("{action}\n").as_bytes()).await?;
        let intent = Intent::accept(listener)
            .await
            .map_err(std::io::Error::other)?;
        assert_eq!(intent.capability(), "memory.read");
        assert_eq!(
            intent.read_kind(),
            Some(crate::assist_read::ReadKind::MemoryRead {
                address: 0x1000,
                len: 16,
            })
        );
        let summary = intent.summary();
        assert!(summary.contains("0x00001000"));
        assert!(summary.contains("16 字节"));
        assert!(summary.contains("不申请写权"));
        Ok(())
    }

    #[tokio::test]
    async fn layout_export_consumes_only_sanitized_preview() -> std::io::Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let export = crate::project::ExportPreview {
            purpose: crate::project::ExportPurpose::SignalProfile,
            format_version: crate::portable::SIGNAL_PROFILE_FORMAT_VERSION,
            package_version: crate::portable::SCHEMA_VERSION,
            files: Vec::new(),
            pages: Vec::new(),
            active_page: 0,
            channels: vec!["secret-channel".into()],
            events: vec![7],
            excluded: vec!["凭据".into()],
            dropped_fields: vec!["secret-field".into()],
        };
        let preview = crate::layout_export::LayoutExportPreview::from_export(&export);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let mut client = TcpStream::connect(address).await?;
        client
            .write_all(b"{\"name\":\"workbench_layout_export\",\"arguments\":{}}\n")
            .await?;
        let intent = Intent::accept(listener)
            .await
            .map_err(std::io::Error::other)?;
        assert_eq!(intent.capability(), "workbench.layout_export");
        let (_stop, rx) = oneshot::channel();
        let (result, ()) = tokio::join!(intent.share_layout_export(preview, rx), async {
            let mut reader = BufReader::new(&mut client);
            let mut probe = String::new();
            reader.read_line(&mut probe).await.expect("连接确认");
            assert!(probe.starts_with("OPENAPE-CHECK "));
            reader
                .get_mut()
                .write_all(probe.as_bytes())
                .await
                .expect("连接确认回执");
        });
        let text = result.map_err(std::io::Error::other)?;
        assert!(text.contains("\"capability\":\"workbench.layout_export\""));
        assert!(text.contains("\"export_performed\":false"));
        assert!(text.contains("\"channels\":1"));
        assert!(!text.contains("secret-channel"));
        assert!(!text.contains("secret-field"));
        assert!(!text.contains("凭据"));
        let mut wire = String::new();
        client.read_to_string(&mut wire).await?;
        assert_eq!(
            serde_json::from_str::<Result<String, String>>(&wire).map_err(std::io::Error::other)?,
            Ok(text)
        );
        Ok(())
    }
}
