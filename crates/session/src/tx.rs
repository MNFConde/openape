//! 会话独占事务。先串行化命令，再要求采集泵交出接收端。
use crate::{DaqCapture, Session};
use tokio::sync::{Mutex, MutexGuard, oneshot};

/// 采集泵无法确认接收端已经让出。
#[derive(Debug)]
pub struct Unavailable;

/// 持有独占会话直到命令完成。取消、错误或正常返回都会释放泵。
pub struct Exclusive<'a> {
    _hold: Option<oneshot::Sender<()>>,
    session: MutexGuard<'a, Session>,
}
impl<'a> Exclusive<'a> {
    /// 只在接收权确认后交付会话。写入仍由 Session::write_one 统一快照、读回和审计。
    pub async fn acquire(
        session: &'a Mutex<Session>,
        capture: Option<&'a DaqCapture>,
    ) -> Result<Self, Unavailable> {
        let session = session.lock().await;
        let hold = match capture {
            Some(capture) => Some(capture.exclusive().await?),
            None => None,
        };
        Ok(Self {
            _hold: hold,
            session,
        })
    }
}
impl std::ops::Deref for Exclusive<'_> {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.session
    }
}
impl std::ops::DerefMut for Exclusive<'_> {
    fn deref_mut(&mut self) -> &mut Session {
        &mut self.session
    }
}
