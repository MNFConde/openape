//! 会话独占事务。先串行化命令，再要求采集泵交出接收端。
use openape_diag::{Domain, Fault, FaultCode, Severity};
use openape_xcp::{DaqLayout, DaqListSpec};
use tokio::sync::{Mutex, MutexGuard};

use crate::capture::PumpLease;
use crate::{DaqCapture, Session, seq};

/// 采集泵无法确认接收端已经让出。
#[derive(Debug)]
pub struct Unavailable;

/// 持有独占会话直到命令完成。取消、错误或正常返回都会释放泵。
pub struct Exclusive<'a> {
    session: MutexGuard<'a, Session>,
    lease: Option<PumpLease>,
}
// 从首个可能改变 ECU 状态的命令到确认或回滚之间，取消不能恢复旧解码。
// 预留一个控制槽位，Drop 不依赖异步运行时，也不会被已满的 DTO 队列阻塞。
struct LayoutChange<'g, 's> {
    gate: &'g mut Exclusive<'s>,
    stop: Option<tokio::sync::mpsc::OwnedPermit<crate::capture::PumpControl>>,
    pending: bool,
}

impl<'g, 's> LayoutChange<'g, 's> {
    async fn begin(gate: &'g mut Exclusive<'s>) -> Self {
        let control = gate
            .lease
            .as_ref()
            .and_then(PumpLease::relay)
            .and_then(|tx| tx.upgrade());
        let stop = match control {
            Some(tx) => tx.reserve_owned().await.ok(),
            None => None,
        };
        Self {
            gate,
            stop,
            pending: true,
        }
    }
}

impl Drop for LayoutChange<'_, '_> {
    fn drop(&mut self) {
        if self.pending {
            self.gate.session.clear_active_daq();
            if let Some(bus) = &self.gate.session.command_bus {
                bus.forward_to(None);
            }
            if let Some(slot) = self.stop.take() {
                let (done, _) = tokio::sync::oneshot::channel();
                slot.send(crate::capture::PumpControl::Stop { done });
            }
        }
    }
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
        if let Some(bus) = &session.command_bus {
            bus.forward_to(hold.as_ref().and_then(PumpLease::relay));
        }
        Ok(Self {
            session,
            lease: hold,
        })
    }

    /// 验证用户看到的原事件号和目标名称，只切换目标列表。
    pub async fn switch_event(
        &mut self,
        index: u16,
        previous: u16,
        target: u16,
        name: &str,
    ) -> Result<(), Fault> {
        if !self.session.supports_list_switch() || name.trim().is_empty() {
            return Err(reconfigure_fault("缺少事件名称或驱动不支持逐列表切换"));
        }
        let lists = self
            .session
            .active_lists()
            .ok_or_else(|| reconfigure_fault("尚未启动 DAQ"))?;
        let old = lists
            .get(usize::from(index))
            .ok_or_else(|| reconfigure_fault("列表不存在"))?
            .clone();
        if old.event != previous {
            return Err(reconfigure_fault("当前事件已改变，请刷新"));
        }
        let occupied = lists.iter().filter(|l| l.event == target).count();
        let first = self
            .session
            .active_daq()
            .and_then(|l| l.absolute_pid(index, 0))
            .ok_or_else(|| reconfigure_fault("无法确认列表 PID"))?;
        let events = self.session.daq_events().await?;
        let event = events
            .iter()
            .find(|e| e.index == target && e.name == name)
            .ok_or_else(|| reconfigure_fault("目标事件与 ECU 目录不符"))?;
        if previous == target {
            return Ok(());
        }
        if event.properties & 4 == 0 || occupied >= usize::from(event.max_daq_lists) {
            return Err(reconfigure_fault("目标事件不支持 DAQ 或列表已满"));
        }
        let mut new = old.clone();
        new.event = target;
        let mut change = LayoutChange::begin(self).await;
        let result = change.gate.apply_event(index, new, old, first).await;
        change.pending = false;
        result
    }

    async fn apply_event(
        &mut self,
        index: u16,
        new: DaqListSpec,
        old: DaqListSpec,
        first: u8,
    ) -> Result<(), Fault> {
        if let Err(primary) = self.session.change_list(index, new, first).await {
            if let Err(recovery) = self.session.change_list(index, old, first).await {
                self.disarm_capture().await;
                return Err(append_hint(
                    primary,
                    format!("原事件恢复失败，采集已停止：{recovery}"),
                ));
            }
            return Err(append_hint(primary, "已恢复原事件"));
        }
        Ok(())
    }

    /// 在独占事务内替换活动 DAQ，并把新布局交给原采集泵。
    ///
    /// 新配置先做无副作用的合法性校验，校验失败不会动从站或旧采集。配置
    /// 过程中失败时自动重放旧配置；若旧配置也无法恢复，则停泵并清空
    /// [`Session::active_daq`] 的空状态，让状态查询与实际数据流一致。
    ///
    /// 成功切换不更换 [`crate::DaqStream`]，已有订阅继续读取，时间轴也不
    /// 归零。事件通道和预分频由每条 [`DaqListSpec`] 原样下发。
    pub async fn reconfigure_daq(&mut self, lists: &[DaqListSpec]) -> Result<DaqLayout, Fault> {
        self.session.validate_daq_config(lists)?;
        let mut change = LayoutChange::begin(self).await;
        let result = change.gate.apply_layout(lists).await;
        change.pending = false;
        result
    }
    async fn apply_layout(&mut self, lists: &[DaqListSpec]) -> Result<DaqLayout, Fault> {
        // 布局重配期间无法可靠判定在途 DTO 属于哪一代。
        if let Some(bus) = &self.session.command_bus {
            bus.forward_to(None);
        }
        let previous = self.session.configured_daq();

        let layout = match self.session.configure_daq(lists).await {
            Ok(layout) => layout,
            Err(primary) => return self.recover_failed_reconfigure(primary, previous).await,
        };

        let switched = match self.lease.as_mut() {
            Some(lease) => lease.replace(layout.clone()).await,
            None => Ok(()),
        };
        if switched.is_err() {
            self.disarm_capture().await;
            return Err(reconfigure_fault(
                "新 DAQ 配置已下发，但采集泵未确认切换，采集已停止",
            ));
        }
        self.resume_relay();
        Ok(layout)
    }

    async fn recover_failed_reconfigure(
        &mut self,
        primary: Fault,
        previous: Option<(Vec<DaqListSpec>, DaqLayout)>,
    ) -> Result<DaqLayout, Fault> {
        let Some((old_lists, old_layout)) = previous else {
            self.disarm_capture().await;
            return Err(append_hint(primary, "没有可恢复的旧配置，采集已停止"));
        };

        let restored = match self.session.configure_daq(&old_lists).await {
            Ok(layout) => layout,
            Err(rollback) => {
                self.disarm_capture().await;
                let text = format!("旧配置恢复失败（{rollback}），采集已停止");
                return Err(append_hint(primary, text)
                    .with_context("capture", "stopped")
                    .with_cause(rollback));
            }
        };

        if restored == old_layout {
            self.resume_relay();
            return Err(append_hint(primary, "新配置失败，已恢复旧配置，原采集继续"));
        }

        self.disarm_capture().await;
        Err(append_hint(
            primary,
            format!(
                "旧配置恢复后的布局与之前不一致（恢复 {} 个 ODT，之前 {} 个），采集已停止",
                restored.len(),
                old_layout.len()
            ),
        )
        .with_context("capture", "stopped"))
    }

    fn resume_relay(&self) {
        if let Some(bus) = &self.session.command_bus {
            bus.forward_to(self.lease.as_ref().and_then(PumpLease::relay));
        }
    }

    async fn disarm_capture(&mut self) {
        self.session.clear_active_daq();
        if let Some(lease) = self.lease.as_mut() {
            let _ = lease.stop().await;
        }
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

fn append_hint(fault: Fault, suffix: impl AsRef<str>) -> Fault {
    let suffix = suffix.as_ref();
    let hint = fault.hint().map_or_else(
        || suffix.to_owned(),
        |existing| format!("{existing}；{suffix}"),
    );
    fault.with_hint(hint)
}

fn reconfigure_fault(message: impl Into<String>) -> Fault {
    Fault::new(
        FaultCode::from_const(Domain::Session, seq::DAQ_RECONFIGURE),
        Severity::Error,
        message,
    )
    .with_hint("确认采集泵仍在运行；重新连接并启动采集后再试")
}
