use super::*;
use crate::{
    archive::ExperimentInfo, assist_transaction::ConfigTransactionBinding, editor::EditorLease,
};
use openape_workbench::{Access, identity::Generation};
use std::path::PathBuf;
use tokio::sync::{oneshot, watch};

/// 本地冻结摘要。调用端不传递原文。
pub fn digest(input: &str) -> String {
    crate::portable::sha256_hex(input.as_bytes())
}

pub(super) fn number() -> Result<u128, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Storage)?;
    Ok(u128::from_le_bytes(bytes))
}

async fn live(port: u16, template: &Template) -> Option<LiveInputs> {
    let Access::Held(interaction, remaining) = crate::settings::access(port).await else {
        return None;
    };
    let current = ConfigTransactionBinding::capture(port).await.ok()?;
    let channel = crate::history::endpoint(format!("http://127.0.0.1:{port}"))
        .ok()?
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(2))
        .connect()
        .await
        .ok()?;
    let holder = openape_proto::write_lease_client::WriteLeaseClient::new(channel)
        .get_holder(openape_proto::Empty {})
        .await
        .ok()?
        .into_inner();
    if remaining == 0
        || interaction != holder.actor
        || holder.remaining_ms == 0
        || !holder.actor.starts_with("human:desktop@")
    {
        return None;
    }
    let generation = Generation {
        instance: u64::from_str_radix(&digest(&current.instance_id)[..16], 16).ok()?,
        epoch: current.expected_epoch?,
        revision: current.expected_revision,
    };
    let script = if let Some(pin) = &template.script {
        let (v, _) = pin.checked(port).await?;
        if v.instance != current.instance_id
            || v.epoch != current.expected_epoch
            || v.revision != current.expected_revision
        {
            return None;
        }
        Some(v)
    } else {
        None
    };
    Some(LiveInputs {
        binding: Binding::new(generation, holder.actor),
        project_version: template.project_version.clone(),
        script,
    })
}

/// 已核实的人工编辑器环境。一次性消费，不能通过请求构造。
pub struct Prepared {
    port: u16,
    dir: PathBuf,
    template: Template,
    inputs: LiveInputs,
    number: u128,
    store: Store,
}

impl Prepared {
    /// 脚本模板只能引用已经冻结且仍运行的只读版本。
    pub async fn capture(port: u16, dir: PathBuf, template: Template) -> Result<Self, Error> {
        template.validate()?;
        if template.channel != "primary" {
            return Err(Error::Template);
        }
        let inputs = live(port, &template).await.ok_or(Error::Baseline)?;
        let store = Store::open(&dir)?;
        store.ensure_clear()?;
        Ok(Self {
            port,
            dir,
            template,
            inputs,
            store,
            number: number()?,
        })
    }

    /// 预检时与发起时分别核对本机快照。
    pub fn matches(&self, editor: &Editor) -> bool {
        editor.workflow_owner() == Some(self.inputs.binding.write_owner.as_str())
            && editor.has_original(&self.template.symbol)
            && editor.snapshot().staged_is_empty()
            && editor
                .draft(&self.template.symbol)
                .is_some_and(|(_, v)| v == [self.template.expected])
            && editor.preview_detailed(&self.template.edit()).is_ok()
    }

    /// 包含实例、连接代次、配置、工程、持有人与一次性预检序号。
    pub fn fingerprint(&self) -> String {
        digest(&format!(
            "{:?}|{:?}|{}|{}",
            self.inputs, self.template, self.port, self.number
        ))
    }

    /// 单次消费流程授权。执行、归档及双租约归还完成后才关闭观察端。
    /// MCP 发起时必须绑定同一连接的失效信号。
    pub fn launch(
        self,
        editor: Editor,
        peer: Option<Peer>,
    ) -> (Session, tokio::task::JoinHandle<EditorLease>) {
        let control = Control {
            peer: peer.as_ref().map(|p| p.live.clone()),
            ..Control::default()
        };
        let (approve, decision) = oneshot::channel();
        let (tx, rx) = watch::channel(Progress {
            run_id: format!("{:032x}", self.number),
            phase: None,
            write: WriteState::NotSent,
            before: None,
            after: None,
            archived: None,
            released: None,
            remote: peer.is_some(),
            error: None,
            diagnostic: None,
            local_receipt: None,
        });
        let session = Session {
            control: control.clone(),
            approve: Some(approve),
            progress: rx,
        };
        let job = tokio::spawn(async move {
            let mut lease = EditorLease::new(editor);
            let result = match lease.editor_mut() {
                Some(editor) => self.drive(editor, control, decision, peer, &tx).await,
                None => Err(Error::Baseline),
            };
            if let Err(error) = result {
                tx.send_modify(|p| {
                    p.error = Some(error.to_string());
                    if p.phase.is_none() {
                        p.phase = Some(Phase::Halted(Stop::Failed));
                    }
                });
            }
            let confirmed = match lease.editor_mut() {
                Some(editor) => editor.release_workflow().await.is_ok(),
                None => false,
            };
            tx.send_modify(|p| p.released = Some(confirmed));
            lease
        });
        (session, job)
    }

    async fn drive(
        &self,
        editor: &mut Editor,
        control: Control,
        decision: oneshot::Receiver<()>,
        peer: Option<Peer>,
        tx: &watch::Sender<Progress>,
    ) -> Result<(), Error> {
        let mut safety = Safety::new();
        let now = evidence::now_ms();
        safety.connect(now);
        safety.sync_local(now).map_err(|_| Error::Phase)?;
        let safety = Mutex::new(safety);
        let mut run = Run::begin(
            self.template.clone(),
            editor,
            &self.store,
            &safety,
            Actor::human("desktop"),
            self.inputs.clone(),
            (self.number, control),
        )?;
        if peer.is_some() {
            run.record("mcp_requested");
        }
        let result = self.collect(&mut run, decision, peer, tx).await;
        if !run.closed() {
            run.halt(Stop::Failed);
        }
        publish(tx, &run);
        tx.send_modify(|p| {
            p.local_receipt = run
                .local_receipt
                .take()
                .map(|text| LocalReceipt(text.into()))
        });
        let info = ExperimentInfo::new("workflow", &self.template.id, "primary").with_window(
            run.steps().first().map_or(now, |s| s.unix_ms),
            evidence::now_ms().max(now),
        );
        let archive = run.archive(info, &self.dir.join(format!("workflow-{}", run.task())));
        tx.send_modify(|p| p.archived = Some(archive.is_ok()));
        archive.and(result)
    }

    async fn collect(
        &self,
        run: &mut Run<'_>,
        mut decision: oneshot::Receiver<()>,
        peer: Option<Peer>,
        tx: &watch::Sender<Progress>,
    ) -> Result<(), Error> {
        let check = || live(self.port, &self.template);
        if peer.as_ref().is_some_and(|p| !p.connected())
            || check().await.as_ref() != Some(&self.inputs)
        {
            return Err(run.halt(Stop::Disconnected));
        }
        let mut feed = crate::subscribe_segmented(self.port, vec![]);
        let mut cursor = output::Cursor::default();
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        publish(tx, run);
        loop {
            run.poll()?;
            if peer.as_ref().is_some_and(|p| !p.connected()) {
                return Err(run.halt(Stop::Disconnected));
            }
            let phase = run.phase();
            tokio::select! {
                _ = tick.tick() => cursor.poll(self.port,run).await?,
                event = feed.recv() => {run.observe(event.flatten().as_ref())?;}
                result = &mut decision, if phase == Phase::Approval => {
                    if result.is_err(){return Err(run.halt(Stop::Denied))}
                    self.commit(run,peer.as_ref(),&mut feed).await?;
                    cursor=output::Cursor::default();
                    feed=crate::subscribe_segmented(self.port,vec![]);
                }
            }
            if run.phase() != phase {
                if run.phase() == Phase::Approval {
                    run.propose()?;
                }
                publish(tx, run);
                if run.closed() {
                    return Ok(());
                }
            }
        }
    }

    async fn commit(
        &self,
        run: &mut Run<'_>,
        peer: Option<&Peer>,
        feed: &mut tokio::sync::mpsc::Receiver<Option<Event>>,
    ) -> Result<(), Error> {
        run.safety
            .lock()
            .map_err(|_| Error::Storage)?
            .confirm(
                &Actor::human("desktop"),
                run.intent.operation,
                evidence::now_ms(),
            )
            .map_err(|_| Error::Phase)?;
        let recheck = async {
            let current = live(self.port, &self.template).await?;
            if let Some(peer) = peer {
                peer.confirm().await?;
                // 往返期间版本或权限也可能变化。维持 peer 监视，重新取得实时绑定。
                if live(self.port, &self.template).await? != current {
                    return None;
                }
            }
            if feed.is_closed() {
                return None;
            }
            // 复核期间积压的分段和终止消息也会撤销授权。只检查当前有界队列。
            for _ in 0..feed.len() {
                if matches!(
                    feed.try_recv(),
                    Err(_) | Ok(None | Some(Event::End | Event::Failed(_)))
                ) {
                    return None;
                }
            }
            Some(current)
        };
        run.execute(recheck).await?;
        Ok(())
    }
}

pub(super) fn connected(peer: Option<&watch::Receiver<bool>>) -> bool {
    peer.is_none_or(|r| matches!(r.has_changed(), Ok(false)) && *r.borrow())
}
fn publish(tx: &watch::Sender<Progress>, run: &Run<'_>) {
    tx.send_modify(|p| {
        p.phase = Some(run.phase());
        p.write = run.write_state();
        p.diagnostic = run.diagnostic.map(|d| d.to_string());
        (p.before, p.after) = run.means();
    });
}

#[derive(Clone)]
struct LocalReceipt(Arc<str>);
impl std::fmt::Debug for LocalReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[本机回执]")
    }
}

/// 脱敏的运行回执。评估、写入和归档各自独立。
#[derive(Clone, Debug, Serialize)]
pub struct Progress {
    /// 与任务历史相同的运行号。
    pub run_id: String,
    /// 未开始采集时为空。
    pub phase: Option<Phase>,
    /// 写入对账状态。
    pub write: WriteState,
    /// 写前均值。
    pub before: Option<f64>,
    /// 写后均值。
    pub after: Option<f64>,
    /// 尚未归档为空。
    pub archived: Option<bool>,
    /// 已取得释放回执且原会话不再持有交互权和写权。未核清时不能宣布成功。
    pub released: Option<bool>,
    /// 发起者来自协作。
    pub remote: bool,
    /// 编辑器返回的稳定诊断码。
    pub diagnostic: Option<String>,
    #[serde(skip)]
    local_receipt: Option<LocalReceipt>,
    /// 固定的错误说明。
    pub error: Option<String>,
}

/// 工作台持有的单次流程句柄。丢弃句柄禁止继续发送。
pub struct Session {
    control: Control,
    approve: Option<oneshot::Sender<()>>,
    progress: watch::Receiver<Progress>,
}
impl Session {
    /// 仅允许本机人工针对已经展示的同一运行号确认一次。
    pub fn approve_local(&mut self, id: &str) -> Result<(), Error> {
        let p = self.progress.borrow();
        if p.run_id != id || p.phase != Some(Phase::Approval) || self.control.reason().is_some() {
            return Err(Error::Phase);
        }
        self.approve
            .take()
            .ok_or(Error::Phase)?
            .send(())
            .map_err(|_| Error::Phase)
    }
    /// 请求停止，保留在途对账。
    pub fn stop(&self, reason: Stop) {
        self.control.stop(reason)
    }
    /// 只向人工编辑器归还原始回执，不写入序列化状态。
    pub fn local_receipt(&self) -> Option<String> {
        self.progress
            .borrow()
            .local_receipt
            .as_ref()
            .map(|receipt| receipt.0.to_string())
    }
    /// 用户只能在尚未确认、且没有失联和停止请求的阶段批准。
    pub fn awaiting_decision(&self) -> bool {
        self.approve.is_some()
            && self.progress.borrow().phase == Some(Phase::Approval)
            && self.control.reason().is_none()
    }
    /// 单向观察，不能批准或继续写入。
    pub fn observer(&self) -> RunWatch {
        RunWatch {
            control: self.control.clone(),
            progress: self.progress.clone(),
        }
    }
    /// 本机和协作读取相同状态。
    pub fn progress(&self) -> Progress {
        self.observer().progress()
    }
    /// 不返回原始设备回执、模板值、路径或写权标识。
    pub fn json(&self) -> String {
        let p = self.progress();
        let stop = if matches!(p.phase, Some(Phase::Evaluated(_) | Phase::Halted(_))) {
            *self
                .control
                .reason
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        } else {
            self.control.reason()
        };
        serde_json::json!({"status":p,"stop_requested":stop,"approval_submitted":self.approve.is_none()}).to_string()
    }
}
/// 每次发起单独持有，后续发起不会覆盖该任务结果。
pub struct RunWatch {
    control: Control,
    progress: watch::Receiver<Progress>,
}
impl RunWatch {
    /// 直接对应任务时间线。
    pub fn run_id(&self) -> String {
        self.progress.borrow().run_id.clone()
    }
    /// 已经闭锁或收到停止请求，但在途设备回执可能尚未到达。
    pub fn stopped(&self) -> bool {
        matches!(self.progress.borrow().phase, Some(Phase::Halted(_)))
            || (!self.terminal() && self.control.reason().is_some())
    }
    /// 只有执行器关闭发送端后才可答复。包含对账、归档及失败回执。
    pub fn terminal(&self) -> bool {
        self.progress.has_changed().is_err()
    }
    /// 连接失效时阻断后续步骤，不能取消在途事务。
    pub fn interrupt(&self, reason: Stop) {
        if !self.terminal() {
            self.control.stop(reason)
        }
    }
    /// 可在 select 中反复等待，取消等待不会丢失回执。
    pub async fn wait(&mut self) -> Progress {
        while self.progress.changed().await.is_ok() {}
        self.progress()
    }
    /// 本机刷新与 MCP 查询共用快照。
    pub fn progress(&self) -> Progress {
        let closed = self.progress.has_changed().is_err();
        let mut p = self.progress.borrow().clone();
        if p.phase == Some(Phase::Approval)
            && self.control.sent.load(std::sync::atomic::Ordering::Acquire)
        {
            p.phase = Some(Phase::InFlight);
            p.write = WriteState::InFlight;
        }
        if closed && !matches!(p.phase, Some(Phase::Evaluated(_) | Phase::Halted(_))) {
            p.phase = Some(Phase::Halted(if p.write == WriteState::InFlight {
                p.write = WriteState::Unknown;
                Stop::Unknown
            } else {
                Stop::Disconnected
            }));
        }
        p.local_receipt = None;
        p
    }

    /// 仅在终态生成工具结果。
    pub fn final_json(&self) -> Option<String> {
        self.terminal().then(||serde_json::json!({"status":self.progress(),"terminal":true,"stopped":self.stopped()}).to_string())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop(Stop::Disconnected)
    }
}
