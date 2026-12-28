//! 桌面本机协作。一次监听只处理一个意图，授权不跨请求复用。
use crate::editor::{Action, Editor};
use openape_proto::AssistedAction;
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

/// 尚未执行的请求。由界面持有，关闭即拒绝。
pub struct Intent {
    action: AssistedAction,
    commits: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    socket: TcpStream,
    received: tokio::time::Instant,
}

impl Intent {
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
        Self::receive(socket).await
    }

    async fn receive(mut socket: TcpStream) -> Result<Self, String> {
        let mut line = String::new();
        let mut reader = BufReader::new((&mut socket).take(2048));
        timeout(Duration::from_secs(3), reader.read_line(&mut line))
            .await
            .map_err(|_| "请求超时")?
            .map_err(|e| e.to_string())?;
        if !reader.buffer().is_empty() || !line.ends_with('\n') {
            return Err("请求过长或不完整".into());
        }
        let action: AssistedAction = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if let AssistedAction::CalibrationWrite { symbol, .. } = &action
            && (symbol.is_empty()
                || symbol.len() > 64
                || !symbol
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_.".contains(c)))
        {
            return Err("标量名须为 1～64 字节的字母、数字、下划线或点".into());
        }
        Ok(Self {
            action,
            commits: None,
            socket,
            received: tokio::time::Instant::now(),
        })
    }

    /// 由已验证的参数生成，不能由调用方指定展示文案。
    pub fn summary(&self) -> String {
        match &self.action {
            AssistedAction::ProjectPublish {} => "发布已预览的工程包".into(),
            AssistedAction::ReplayReport {} => "导出当前回放的原始 MF4 和 SVG 报告到本机".into(),
            AssistedAction::SessionStatus {} => "主通道 · 查询写权和标定目录".into(),
            AssistedAction::CalibrationWrite {
                symbol,
                expected,
                value,
            } => format!("主通道 · {symbol}  {expected} → {value}"),
        }
    }

    /// 绑定桌面的提交事件接收端。
    pub fn with_commits(mut self, tx: tokio::sync::mpsc::UnboundedSender<String>) -> Self {
        self.commits = Some(tx);
        self
    }

    /// 清单中的稳定标识，取自已验证的请求类型。
    pub fn capability(&self) -> &'static str {
        match self.action {
            AssistedAction::ProjectPublish {} => "project.publish",
            AssistedAction::ReplayReport {} => "replay.report",
            AssistedAction::SessionStatus {} => "session.status",
            AssistedAction::CalibrationWrite { .. } => "calibration.scalar_write",
        }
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

    /// 仅人工明确批准后调用。丢弃停止发送端也会撤销尚未发出的操作。
    pub async fn approve(
        self,
        port: u16,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<String, String> {
        let result = self.execute(port, &mut stop).await;
        self.reply(result).await
    }

    /// 明确拒绝，不连接 daemon。
    pub async fn reject(self) -> Result<String, String> {
        self.reply(Err("MCP_DENIED: 人工拒绝或授权超时".into()))
            .await
    }

    async fn reply(mut self, result: Result<String, String>) -> Result<String, String> {
        let mut data = serde_json::to_vec(&result).map_err(|e| e.to_string())?;
        data.push(b'\n');
        if !matches!(
            timeout(Duration::from_secs(2), self.socket.write_all(&data)).await,
            Ok(Ok(()))
        ) {
            return Err(format!("MCP_DISCONNECTED: 回执未送达，请核对 {result:?}"));
        }
        result
    }

    fn connected(&self, stop: &mut oneshot::Receiver<()>) -> Result<(), String> {
        if self.received.elapsed() >= Duration::from_secs(30) {
            return Err("MCP_EXPIRED: 已超时，需重新确认".into());
        }
        if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty))
            || !matches!(self.socket.try_read(&mut [0]),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock)
        {
            return Err("MCP_STOP: 已接管、连接中断或收到额外数据".into());
        }
        Ok(())
    }

    async fn execute(&self, port: u16, stop: &mut oneshot::Receiver<()>) -> Result<String, String> {
        if self.is_report() || matches!(self.action, AssistedAction::ProjectPublish {}) {
            return Err("MCP_ARGUMENT: 需要桌面提供当前回放或工程预览".into());
        }
        self.connected(stop)?;
        let mut editor = Editor::for_mcp(port);
        if let Some(tx) = &self.commits {
            editor = editor.with_commits(tx.clone());
        }
        let AssistedAction::CalibrationWrite {
            symbol,
            expected,
            value,
        } = &self.action
        else {
            return editor.run(Action::Inspect).await;
        };
        editor.run(Action::Acquire).await?;
        let result = async {
            self.connected(stop)?;
            editor.run(Action::Read(symbol.clone())).await?;
            let (shape, values) = editor.draft(symbol).ok_or("缺少标量")?;
            if !shape.is_empty() || values.len() != 1 {
                return Err(format!(
                    "MCP_NON_SCALAR: {symbol} 形状 {shape:?} 含 {} 个值，仅允许单个标量，未写入",
                    values.len()
                ));
            }
            if values != [*expected] {
                return Err(format!(
                    "MCP_CONFLICT: {symbol} 期望 {expected}，实测 {values:?}，取消写入"
                ));
            }
            let input = format!("{symbol}={value}");
            editor.preview(&input)?;
            self.connected(stop)?;
            timeout(
                Duration::from_secs(10),
                editor.commit_checked(input, || self.connected(stop)),
            )
            .await
            .map_err(|_| "MCP_UNKNOWN: 超时，请核对设备和审计，禁止直接重试")?
        }
        .await;
        if let Err(e) = editor.run(Action::Release).await {
            return Err(format!("释放写权失败 {e}，请核对操作结果 {result:?}"));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
