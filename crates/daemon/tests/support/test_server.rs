//! 等待 Axum 的连接任务释放路由，再删除或复用状态目录。
use std::time::Duration;
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

pub(crate) struct TestServer {
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl TestServer {
    pub(crate) fn start(listener: TcpListener, app: axum::Router) -> Self {
        let (shutdown, signal) = oneshot::channel();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    // 测试提前退出时，发送端析构也会触发关停。
                    let _ = signal.await;
                })
                .await
                .expect("测试服务运行失败");
        });
        Self { shutdown, task }
    }

    pub(crate) async fn stop(self) {
        self.shutdown.send(()).expect("测试服务提前退出");
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .expect("等待测试服务连接退出超时")
            .expect("测试服务任务异常");
    }
}
