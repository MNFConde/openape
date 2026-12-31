//! 本机桌面代理。只发一次，超时或连接中断不得重发。
use openape_proto::AssistedAction;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    time::Duration,
};

pub(crate) fn tools() -> [Value; 26] {
    [
        json!({"name":"marker_preview","description":"请求人工确认，在当前图表定位指定编号和微秒时刻的标记。仅调整视图。","inputSchema":{"type":"object","properties":{"number":{"type":"integer","minimum":0},"time_us":{"type":"integer","minimum":0}},"required":["number","time_us"],"additionalProperties":false}}),
        json!({"name":"workbench_group","description":"人工批准后操作当前页分组。assign 覆盖该组成员，其他操作 members 须为空。图表显隐 group 须为空。","inputSchema":{"type": "object", "properties": {"page": {"type": "string", "minLength": 1, "maxLength": 64}, "operation": {"type": "string", "enum": ["create", "remove", "collapse", "expand", "share", "split", "assign", "sort", "hide_chart", "show_chart"]}, "group": {"type": "string", "maxLength": 64}, "members": {"type": "array", "items": {"type": "string"}, "maxItems": 32, "uniqueItems": true}}, "required": ["page", "operation", "group", "members"], "additionalProperties": false}}),
        json!({"name":"experiment_publish","description":"请求发布桌面已预览的试验归档。仅本机选择材料和目标，逐次审批，复核后返回摘要。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"project_publish","description":"请求桌面发布已预览的工程包。用途、清单、路径均由人工指定和确认。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"replay_report","description":"请求人工确认，将桌面当前回放的 MF4、统计图及可配对的样本密度、等高线、曲面和录制对比图保存在本机。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"replay_analysis","description":"经人工批准只读汇总桌面当前回放的离线分析结果，返回有界脱敏 JSON；不导出文件、不访问设备。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_channels_list","description":"逐次人工批准后查询主通道通道列表，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_report","description":"逐次人工批准后查询主通道会话参数，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"calibration_audit_list","description":"逐次人工批准后查询主通道写入审计摘要，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"calibration_page_get","description":"逐次人工批准后通过主通道向 ECU 发送读页命令，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"adapter_capabilities","description":"逐次人工批准后查询主通道适配能力，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"configuration_read","description":"逐次人工批准后查询主通道配置摘要，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"adapter_config_effective","description":"逐次人工批准后查询主通道适配有效值，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"adapter_config_transactions","description":"逐次人工批准后查询主通道配置事务，只返回有界脱敏 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_health","description":"人工批准后共享主通道健康状态脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"diagnostics_metrics","description":"人工批准后共享主通道运行指标脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"diagnostics_faults","description":"人工批准后共享主通道最近故障脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"project_catalog","description":"人工批准后共享主通道工程目录脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"daq_events_query","description":"人工批准后共享主通道DAQ 事件脱敏摘要，返回版本化 JSON，不申请写权。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"operation_history","description":"请求人工批准，查看本次工作台会话最近 32 条协作事件，可用 follow_seconds 持续订阅 1～60 秒的序号、时间、任务、来源、动作与进度，不含参数、路径或设备值。","inputSchema":{"type":"object","properties":{"follow_seconds":{"type":"integer","minimum":1,"maximum":60}},"additionalProperties":false}}),
        json!({"name":"session_status","description":"请求桌面确认并查询主通道写权和标定目录","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"calibration_write","description":"请求人工确认主通道单个标量写入并回读。原值须匹配，未知结果禁止重试。","inputSchema":{"type":"object","properties":{"symbol":{"type":"string"},"expected":{"type":"number"},"value":{"type":"number"}},"required":["symbol","expected","value"],"additionalProperties":false}}),
        json!({"name":"calibration_selection","description":"请求人工确认，按通道汇总当前工程各页去重标定符号并载入桌面选量；不读写设备。","inputSchema":{"type":"object","properties":{"channel":{"type":"string","enum":["A","B"]}},"required":["channel"],"additionalProperties":false}}),
        json!({"name":"workbench_pages","description":"人工批准后读取或调整工况页与跨页选量。operation 与附加字段须严格匹配，仅修改桌面视图，不访问设备、文件或日志。","inputSchema":{"type":"object","properties":{"operation":{"type":"string","enum":["snapshot","show_page","add_page","rename_page","move_page","close_page","copy_selection_to_page","move_selection_to_page","transfer_signal"]},"index":{"type":"integer","minimum":0},"target":{"type":"integer","minimum":0},"name":{"type":"string","minLength":1,"maxLength":64},"id":{"type":"string","minLength":1,"maxLength":256},"move_item":{"type":"boolean"}},"required":["operation"],"additionalProperties":false}}),
        json!({"name":"workbench_selection","description":"人工批准后读取或调整当前页信号选量与共轴状态。operation 与 id 须匹配，不访问设备、文件或日志。","inputSchema":{"type":"object","properties":{"operation":{"type":"string","enum":["snapshot","toggle_signal","remove_signal","clear_selection","toggle_coaxis"]},"id":{"type":"string","minLength":1,"maxLength":256}},"required":["operation"],"additionalProperties":false}}),
        json!({"name":"workbench_timeline_cursors","description":"人工批准后读取双游标读数或设置、清除桌面游标。readout 必须给出 ids、a_us 与 b_us；不访问设备、文件或日志。","inputSchema":{"type":"object","properties":{"operation":{"type":"string","enum":["snapshot","readout","set_cursors","clear_cursors"]},"ids":{"type":"array","items":{"type":"string","minLength":1,"maxLength":256},"maxItems":256,"uniqueItems":true},"a_us":{"type":"integer","minimum":0},"b_us":{"type":"integer","minimum":0}},"required":["operation"],"additionalProperties":false}}),
    ]
}

/// 保留旧版文本错误，同时接受经审批的结构化诊断。
#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum Failure {
    Text(String),
    Diagnostic(Box<openape_diag::Diagnostic>),
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Text(message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::Text(message.into())
    }
}

pub(crate) fn call(
    name: &str,
    arguments: Value,
    progress: Option<Value>,
) -> Result<String, Failure> {
    let action: AssistedAction = serde_json::from_value(json!({"name":name,"arguments":arguments}))
        .map_err(|e| format!("MCP_ARGUMENT: {e}"))?;
    openape_proto::validate_view_action(&action)?;
    if let AssistedAction::CalibrationSelection { channel } = &action
        && !matches!(channel.as_str(), "A" | "B")
    {
        return Err("MCP_ARGUMENT: channel 只接受 A 或 B".into());
    }
    let port = std::env::var("OPENAPE_ASSIST_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|p| *p > 0)
        .ok_or("MCP_OFFLINE: 请先启用桌面协作并设置 OPENAPE_ASSIST_PORT")?;
    let stream = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_secs(2),
    )
    .map_err(|e| format!("MCP_OFFLINE: {e}"))?;
    if let AssistedAction::OperationHistory {
        follow_seconds: Some(seconds),
    } = action
    {
        return follow(stream, &action, seconds, progress)
            .map_err(|_| "MCP_STOP: 订阅已断开，需重新批准".to_owned())?;
    }
    exchange(stream, &action)
        .map_err(|e| format!("MCP_UNKNOWN: {e}，请核对桌面记录，禁止自动重试"))?
}

fn follow(
    mut stream: TcpStream,
    action: &AssistedAction,
    seconds: u8,
    progress: Option<Value>,
) -> std::io::Result<Result<String, Failure>> {
    use crate::assist_feed::{self, FeedError};
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(35)))?;
    serde_json::to_writer(&stream, action)?;
    stream.write_all(b"\n")?;
    let mut line = String::new();
    BufReader::new((&stream).take(4096)).read_line(&mut line)?;
    if line != "OPENAPE-FEED-1\n" {
        return Ok(serde_json::from_str(&line)?);
    }
    stream.set_nonblocking(true)?;
    let result = std::thread::Builder::new().name("mcp-history".into()).spawn(move || -> std::io::Result<_> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async {
            let socket = tokio::net::TcpStream::from_std(stream)?;
            let (_owner, stop) = assist_feed::stop_channel();
            let mut frames=Vec::new();
            let mut bytes=0;
            let receive=assist_feed::follow_approved(socket,None,stop,Default::default(),|frame| {
                let value=json!(frame);
                bytes+=value.to_string().len();
                if bytes>512*1024 {return Err(FeedError::Output)}
                if let Some(token)=progress.as_ref() {
                    let msg=json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":token,"progress":frames.len()+1,"message":value.to_string()}});
                    let mut out=std::io::stdout().lock();
                    writeln!(out,"{msg}").and_then(|_|out.flush()).map_err(|_|FeedError::Output)?;
                }
                frames.push(value);
                Ok(())
            });
            let summary=tokio::time::timeout(Duration::from_secs(u64::from(seconds)+4),receive).await.map_err(std::io::Error::other)?.map_err(std::io::Error::other)?;
            Ok(json!({"watermark":summary.watermark,"gaps":summary.gaps,"frames":frames}).to_string())
        })
    })?.join().map_err(|_|std::io::Error::other("订阅线程退出"))??;
    Ok(Ok(result))
}

fn exchange(
    mut stream: TcpStream,
    action: &AssistedAction,
) -> std::io::Result<Result<String, Failure>> {
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(90)))?;
    serde_json::to_writer(&stream, action)?;
    stream.write_all(b"\n")?;
    let mut response = String::new();
    let mut reader = BufReader::new(stream.take(1024 * 1024));
    reader.read_line(&mut response)?;
    if matches!(
        action,
        AssistedAction::WorkbenchPages { .. }
            | AssistedAction::WorkbenchSelection { .. }
            | AssistedAction::WorkbenchTimelineCursors { .. }
            | AssistedAction::SessionChannelsList {}
            | AssistedAction::SessionReport {}
            | AssistedAction::CalibrationAuditList {}
            | AssistedAction::CalibrationPageGet {}
            | AssistedAction::AdapterCapabilities {}
            | AssistedAction::ConfigurationRead {}
            | AssistedAction::AdapterConfigEffective {}
            | AssistedAction::AdapterConfigTransactions {}
            | AssistedAction::ExperimentPublish {}
            | AssistedAction::SessionHealth {}
            | AssistedAction::DiagnosticsMetrics {}
            | AssistedAction::DiagnosticsFaults {}
            | AssistedAction::ProjectCatalog {}
            | AssistedAction::DaqEventsQuery {}
            | AssistedAction::CalibrationWrite { .. }
            | AssistedAction::MarkerPreview { .. }
    ) && let Some(nonce) = response
        .strip_prefix("OPENAPE-CHECK ")
        .and_then(|v| v.strip_suffix('\n'))
        && nonce.len() == 16
        && nonce.bytes().all(|b| b.is_ascii_hexdigit())
    {
        reader.get_mut().get_mut().write_all(response.as_bytes())?;
        response.clear();
        reader.read_line(&mut response)?;
    }
    Ok(serde_json::from_str(&response)?)
}
