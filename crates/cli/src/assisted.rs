//! 本机桌面代理。只发一次，超时或连接中断不得重发。
use openape_proto::AssistedAction;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    time::Duration,
};

pub(crate) fn tools() -> [Value; 8] {
    [
        json!({"name":"marker_preview","description":"请求人工确认，在当前图表定位指定编号和微秒时刻的标记。仅调整视图。","inputSchema":{"type":"object","properties":{"number":{"type":"integer","minimum":0},"time_us":{"type":"integer","minimum":0}},"required":["number","time_us"],"additionalProperties":false}}),
        json!({"name":"workbench_group","description":"人工批准后操作当前页分组。assign 覆盖该组成员，其他操作 members 须为空。图表显隐 group 须为空。","inputSchema":{"type": "object", "properties": {"page": {"type": "string", "minLength": 1, "maxLength": 64}, "operation": {"type": "string", "enum": ["create", "remove", "collapse", "expand", "share", "split", "assign", "sort", "hide_chart", "show_chart"]}, "group": {"type": "string", "maxLength": 64}, "members": {"type": "array", "items": {"type": "string"}, "maxItems": 32, "uniqueItems": true}}, "required": ["page", "operation", "group", "members"], "additionalProperties": false}}),
        json!({"name":"project_publish","description":"请求桌面发布已预览的工程包。用途、清单、路径均由人工指定和确认。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"replay_report","description":"请求人工确认，将桌面当前回放的 MF4、趋势图、直方图和箱线图保存在本机。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"operation_history","description":"请求人工批准，查看本次工作台会话最近 32 条协作事件的序号、时间、任务、来源、动作与进度，不含参数、路径或设备值。","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"session_status","description":"请求桌面确认并查询主通道写权和标定目录","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"name":"calibration_write","description":"请求人工确认主通道单个标量写入并回读。原值须匹配，未知结果禁止重试。","inputSchema":{"type":"object","properties":{"symbol":{"type":"string"},"expected":{"type":"number"},"value":{"type":"number"}},"required":["symbol","expected","value"],"additionalProperties":false}}),
        json!({"name":"calibration_selection","description":"请求人工确认，按通道汇总当前工程各页去重标定符号并载入桌面选量；不读写设备。","inputSchema":{"type":"object","properties":{"channel":{"type":"string","enum":["A","B"]}},"required":["channel"],"additionalProperties":false}}),
    ]
}

pub(crate) fn call(name: &str, arguments: Value) -> Result<String, String> {
    let action: AssistedAction = serde_json::from_value(json!({"name":name,"arguments":arguments}))
        .map_err(|e| format!("MCP_ARGUMENT: {e}"))?;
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
    exchange(stream, &action)
        .map_err(|e| format!("MCP_UNKNOWN: {e}，请核对桌面记录，禁止自动重试"))?
}

fn exchange(
    mut stream: TcpStream,
    action: &AssistedAction,
) -> std::io::Result<Result<String, String>> {
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(90)))?;
    serde_json::to_writer(&stream, action)?;
    stream.write_all(b"\n")?;
    let mut response = String::new();
    let mut reader = BufReader::new(stream.take(1024 * 1024));
    reader.read_line(&mut response)?;
    if matches!(
        action,
        AssistedAction::CalibrationWrite { .. } | AssistedAction::MarkerPreview { .. }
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
