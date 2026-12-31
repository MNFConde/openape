//! 控制面任务历史。单写入者、有限队列，无采集回调，无设备重放入口。
mod store;
#[cfg(test)]
mod tests;
use openape_proto as proto;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use store::Store;
use tokio::sync::{mpsc, oneshot};
use tonic::Status;

// 最后一个发送端先析构，接收线程排空已接受的事件并释放 Windows 文件句柄。
#[derive(Debug)]
struct Writer(Option<std::thread::JoinHandle<()>>);
impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(thread) = self.0.take()
            && thread.join().is_err()
        {
            tracing::error!("任务历史线程异常退出");
        }
    }
}

enum Command {
    Append(Box<proto::TaskEvent>),
    Page(
        proto::TaskQuery,
        oneshot::Sender<rusqlite::Result<proto::TaskPage>>,
    ),
}

#[derive(Debug, Clone)]
/// 有界非阻塞记录器。写失败后查询明确返回数据不完整。
pub struct History {
    tx: mpsc::Sender<Command>,
    lost: Arc<AtomicBool>,
    _writer: Arc<Writer>,
}

impl History {
    /// 打开本机状态目录，创建独立后台写入者。
    pub fn open(dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let mut store = Store::open(&dir.join("tasks.sqlite3"))?;
        let (tx, mut rx) = mpsc::channel(256);
        let lost = Arc::new(AtomicBool::new(false));
        let alarm = lost.clone();
        let loss_file = dir.join("tasks.history-loss");
        let thread = std::thread::Builder::new()
            .name("task-history".into())
            .spawn(move || {
                let mut marked = false;
                while let Some(command) = rx.blocking_recv() {
                    match command {
                        Command::Append(e) => {
                            if let Err(error) = store.append(&e)
                                && !alarm.swap(true, Ordering::Relaxed)
                            {
                                tracing::error!(%error,"历史写入失败，请核对独立审计");
                            }
                        }
                        Command::Page(query, reply) => {
                            let _ = reply.send(store.page(&query).map(|events| proto::TaskPage {
                                events,
                                history_loss: alarm.load(Ordering::Acquire)
                                    || loss_file.try_exists().unwrap_or(true),
                            }));
                        }
                    }
                    // 队列溢出也由写线程持久化，避免控制链路同步访问磁盘。
                    if !marked && alarm.load(Ordering::Acquire) {
                        marked = mark_loss(&loss_file);
                    }
                }
                if !marked && alarm.load(Ordering::Acquire) {
                    mark_loss(&loss_file);
                }
            })?;
        Ok(Self {
            tx,
            lost,
            _writer: Arc::new(Writer(Some(thread))),
        })
    }

    /// 只接收在调用侧按白名单生成的摘要。满队列时不阻塞设备线程。
    pub fn append(&self, event: proto::TaskEvent) {
        if self.tx.try_send(Command::Append(Box::new(event))).is_err()
            && !self.lost.swap(true, Ordering::Relaxed)
        {
            tracing::error!("任务历史队列不可用，须核对独立审计");
        }
    }
    /// 通过同一队列读取之前已提交的完整页。
    pub async fn page(&self, query: proto::TaskQuery) -> Result<proto::TaskPage, Status> {
        if !query.task.is_empty() && !valid_id(&query.task) {
            return Err(Status::invalid_argument("任务编号无效"));
        }
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Command::Page(query, tx))
            .map_err(|_| Status::resource_exhausted("历史队列不可用"))?;
        rx.await
            .map_err(|_| Status::unavailable("历史线程退出"))?
            .map_err(|_| Status::data_loss("历史读取失败"))
    }
}

fn mark_loss(path: &Path) -> bool {
    match std::fs::File::create_new(path) {
        Ok(file) => file.sync_all().is_ok(),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => true,
        Err(err) => {
            tracing::error!(%err,"历史丢失标志无法落盘，请核对独立审计");
            false
        }
    }
}

use proto::valid_task_id as valid_id;
