//! 已批准的历史共享。流式响应须在正常结束后向本机交付完成回执。
use super::{AssistedAction, Completion, HistorySnapshot, Intent, assist_feed};
use std::time::Duration;
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::oneshot, time::timeout};

impl Intent {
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
            if summary.end != assist_feed::ServerEnd::SourceClosed {
                return Err("MCP_STOP: 已停止共享".into());
            }
            // 流式响应不走 reply_with_diagnostic。无缺口且结束帧写出后才交付本地回执。
            if let Some(sender) = self.completion {
                let _ = sender.send(Completion::Succeeded);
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
}
