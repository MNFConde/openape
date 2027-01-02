//! 审批人看到的动作摘要，设备和目录参数不得从外部命令拼接。
use super::*;

fn point_label(request: &openape_proto::point_request::Request) -> String {
    use openape_proto::point_request::Request::*;
    let description = match *request {
        Query { .. } => "查询绑定和驻留".to_owned(),
        Bind {
            x,
            y,
            x_axis,
            y_axis,
            ..
        } => {
            let mut axes = format!("绑定横轴 · 信号 #{x} → 轴表 #{x_axis}");
            if let (Some(y), Some(axis)) = (y, y_axis) {
                axes.push_str(&format!(" · 纵轴信号 #{y} → 轴表 #{axis}"));
            }
            axes
        }
        Interpolate { .. } => "预览选区插值".into(),
        Smooth { .. } => "预览选区平滑".into(),
        Apply { .. } => "将预览的选区差异应用到草稿".into(),
        Undo { .. } => "撤销上次选区编辑".into(),
    };
    format!(
        "工作点 · 表 #{} · {description} · 不写设备",
        request.sheet()
    )
}

fn version_label(request: &openape_proto::version_request::Request) -> String {
    use openape_proto::version_request::Request::*;
    let action = match *request {
        Baseline {} => "用已读值建立基线 v0".to_owned(),
        Branch { parent, reason } => format!("从 v{parent} 新建分支 · {}", reason.label()),
        Preview {
            base,
            left,
            right,
            offset,
        } => format!("预览三方差异 · 基线 v{base} · v{left} ↔ v{right} · 从 #{offset} 开始"),
        Merge { base, left, right } => {
            format!("合并 v{left} 与 v{right} · 基线 v{base} · 冲突须人工裁决")
        }
        Restore { parent, target } => format!("在 v{parent} 后追加 v{target} 的还原点"),
        History { offset } => format!("从 v{offset} 开始查询历史"),
        Open {} => "校验并打开本机选定的版本库".into(),
        Save {} => "保存到本机选定的目录".into(),
    };
    format!("离线版本 · {action} · 不写设备")
}

fn workflow_label(request: &openape_proto::workflow_request::Request) -> String {
    use openape_proto::workflow_request::Request::*;
    match request {
        Start {
            template_id,
            revision,
        } => format!("启动测量 · {template_id} v{revision} · 调参须另经人工批准"),
        Query { run_id } => format!("查询流程 · {run_id}"),
        Stop { run_id } => format!("停止后续步骤 · {run_id} · 保留在途对账"),
    }
}

pub(super) fn local_summary(command: &AssistedAction) -> String {
    match command {
        AssistedAction::CalibrationOperatingPoint { request } => point_label(request),
        AssistedAction::CalibrationVersions { request } => version_label(request),
        AssistedAction::CalibrationWorkflow { request } => workflow_label(request),
        AssistedAction::MarkerPreview { number, time_us } => {
            format!("定位标记 #{number} · {time_us} µs")
        }
        AssistedAction::CalibrationSelection { channel } => {
            format!("通道 {channel:?} · 汇总各页标定选量（仅替换输入，不读取设备）")
        }
        _ => String::new(),
    }
}
impl Intent {
    /// 由已验证的参数生成，不能由调用方指定展示文案。
    pub fn summary(&self) -> String {
        match &self.action {
            command @ (AssistedAction::CalibrationOperatingPoint { .. }
            | AssistedAction::CalibrationVersions { .. }
            | AssistedAction::CalibrationWorkflow { .. }
            | AssistedAction::CalibrationSelection { .. }
            | AssistedAction::MarkerPreview { .. }) => local_summary(command),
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
            AssistedAction::OperationHistory { follow_seconds } => {
                crate::history::feed_summary(*follow_seconds)
            }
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
            AssistedAction::TaskHistory { before, task } => {
                crate::history::query_summary(*before, task)
            }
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
}
