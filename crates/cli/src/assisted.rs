//! 本机桌面代理。只发一次，超时或连接中断不得重发。
use openape_proto::AssistedAction;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    time::Duration,
};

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
    let action: AssistedAction =
        match serde_json::from_value(json!({"name":name,"arguments":arguments})) {
            Ok(action) => action,
            Err(_)
                if openape_proto::registry::by_tool(name)
                    .is_some_and(|entry| entry.private_arguments) =>
            {
                return Err(format!("MCP_ARGUMENT: {name} 参数不符合固定结构").into());
            }
            Err(error) => return Err(format!("MCP_ARGUMENT: {error}").into()),
        };
    openape_proto::validate_view_action(&action)?;
    if let AssistedAction::CalibrationSelection { channel } = &action {
        openape_proto::validate_selection_channel(channel).map_err(String::from)?;
    }
    let encoded = serde_json::to_vec(&action).map_err(|_| "MCP_ARGUMENT: 无法编码请求")?;
    if encoded.len() >= openape_proto::ASSIST_LINE_LIMIT {
        return Err("MCP_ARGUMENT: 协作请求超过传输上限".into());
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
            if summary.gaps != 0 {
                return Ok(Err(Failure::from(format!("MCP_STOP: 协作事件缺口至 #{}，请核对历史并重新授权",summary.watermark))));
            }
            Ok(Ok(json!({"watermark":summary.watermark,"gaps":summary.gaps,"frames":frames}).to_string()))
        })
    })?.join().map_err(|_|std::io::Error::other("订阅线程退出"))??;
    Ok(result)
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
            | AssistedAction::MemoryRead { .. }
            | AssistedAction::CalibrationAuditList {}
            | AssistedAction::CalibrationPageGet {}
            | AssistedAction::AdapterCapabilities {}
            | AssistedAction::ConfigurationRead {}
            | AssistedAction::AdapterConfigEffective {}
            | AssistedAction::AdapterConfigTransactions {}
            | AssistedAction::AdapterConfigCheck { .. }
            | AssistedAction::ExperimentPublish {}
            | AssistedAction::ProjectBindingPreview { .. }
            | AssistedAction::ProjectDescriptorProbe {}
            | AssistedAction::WorkbenchLayoutExport {}
            | AssistedAction::RecordingLiveContinuous { .. }
            | AssistedAction::RecordingSaveWindow { .. }
            | AssistedAction::RecordingMultiTrack { .. }
            | AssistedAction::RecordingPlaybackOpen { .. }
            | AssistedAction::SessionChannelProbe { .. }
            | AssistedAction::AdapterConfigProbe { .. }
            | AssistedAction::AdapterConfigExport { .. }
            | AssistedAction::SessionConnect { .. }
            | AssistedAction::SessionDisconnect { .. }
            | AssistedAction::ProjectLoad { .. }
            | AssistedAction::ConfigurationReplace { .. }
            | AssistedAction::CaptureSet { .. }
            | AssistedAction::DaqEventsSwitch { .. }
            | AssistedAction::ProjectA2lExport { .. }
            | AssistedAction::ProjectDbcImport { .. }
            | AssistedAction::ProjectCdfImport { .. }
            | AssistedAction::AdapterConfigApply { .. }
            | AssistedAction::AdapterConfigRollback { .. }
            | AssistedAction::WorkbenchCalibrationPanels { .. }
            | AssistedAction::WorkbenchPortablePackage { .. }
            | AssistedAction::SessionInteractiveLease { .. }
            | AssistedAction::SessionWriteLease { .. }
            | AssistedAction::SessionDualChannel { .. }
            | AssistedAction::SessionEcuUnlock { .. }
            | AssistedAction::CalibrationPageSet { .. }
            | AssistedAction::ScriptHostRuntime { .. }
            | AssistedAction::CalibrationRawWrite { .. }
            | AssistedAction::CalibrationDatasetRestore { .. }
            | AssistedAction::ScriptIntentWrite { .. }
            | AssistedAction::SessionHealth {}
            | AssistedAction::RecordingSampleStream {}
            | AssistedAction::AdapterVersionedSubscription {}
            | AssistedAction::TelemetryStreamValues {}
            | AssistedAction::ObservationStreamMixed {}
            | AssistedAction::DiagnosticsMetrics {}
            | AssistedAction::DiagnosticsFaults {}
            | AssistedAction::ProjectCatalog {}
            | AssistedAction::DaqEventsQuery {}
            | AssistedAction::CalibrationBatchWrite { .. }
            | AssistedAction::CalibrationWrite { .. }
            | AssistedAction::CalibrationReadValues { .. }
            | AssistedAction::CalibrationPrepare {}
            | AssistedAction::CalibrationStagePreview { .. }
            | AssistedAction::CalibrationPageDiff { .. }
            | AssistedAction::CalibrationDatasetDiff { .. }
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
