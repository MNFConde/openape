//! 仅供人工显式准备流程。普通 F4、临时 MCP 与其他设备操作不继承独占凭据。
use super::*;
use openape_proto::interaction_client::InteractionClient;

pub(super) struct WorkflowLease {
    channel: Channel,
    token: Option<MetadataValue<tonic::metadata::Ascii>>,
    owner: String,
    until: std::time::Instant,
    runtime: tokio::runtime::Handle,
}

fn attach<T>(mut request: Request<T>, token: MetadataValue<tonic::metadata::Ascii>) -> Request<T> {
    request
        .metadata_mut()
        .insert("x-openape-interaction", token);
    request
}

impl WorkflowLease {
    async fn obtain(channel: Channel, actor: p::ActorRequest) -> Result<Self, EditorError> {
        let started = std::time::Instant::now();
        let grant = InteractionClient::new(channel.clone())
            .acquire(actor)
            .await
            .map_err(classify_status)?
            .into_inner();
        if grant.token.is_empty() {
            return Err("空交互凭据，请核查持有人".into());
        }
        let mut token = MetadataValue::try_from(grant.token.as_str())
            .map_err(|_| EditorError::plain("交互凭据无效，请核查持有人"))?;
        token.set_sensitive(true);
        let holder = grant.holder.unwrap_or_default();
        let lease = Self {
            channel,
            token: Some(token),
            owner: holder.actor,
            until: started
                .checked_add(Duration::from_millis(holder.remaining_ms))
                .unwrap_or(started),
            runtime: tokio::runtime::Handle::current(),
        };
        if lease.owner.is_empty() || lease.until <= std::time::Instant::now() {
            lease.close().await?;
            return Err("交互授权未确认，请核查持有人".into());
        }
        Ok(lease)
    }

    fn sign<T>(&self, request: Request<T>) -> Result<Request<T>, EditorError> {
        let token = self
            .token
            .clone()
            .ok_or_else(|| EditorError::plain("交互授权已关闭"))?;
        Ok(attach(request, token))
    }

    async fn close(mut self) -> Result<(), EditorError> {
        let request = self.sign(Request::new(p::Empty {}))?;
        // daemon 在同一独占区内撤销交互及绑定写权。释放只发一次。
        self.token = None;
        Self::release_and_check(self.channel.clone(), &self.owner, request).await
    }

    async fn release_and_check(
        channel: Channel,
        owner: &str,
        request: Request<p::Empty>,
    ) -> Result<(), EditorError> {
        let receipt = InteractionClient::new(channel.clone())
            .release(request)
            .await;
        // 即使释放响应丢失也执行只读核对，不重发释放或把读回当作原回执。
        let interaction = InteractionClient::new(channel.clone())
            .get_holder(p::Empty {})
            .await;
        let write = WriteLeaseClient::new(channel).get_holder(p::Empty {}).await;
        let interaction = interaction.map_err(classify_status)?.into_inner();
        let write = write.map_err(classify_status)?.into_inner();
        if interaction.actor == owner || write.actor == owner {
            return Err("释放后仍可见原会话，须人工核查".into());
        }
        receipt.map_err(|_| EditorError::plain("交互和写权释放未确认，须人工核查"))?;
        Ok(())
    }
}

impl Drop for WorkflowLease {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            let channel = self.channel.clone();
            let owner = self.owner.clone();
            self.runtime.spawn(async move {
                let _ = Self::release_and_check(
                    channel,
                    &owner,
                    attach(Request::new(p::Empty {}), token),
                )
                .await;
            });
        }
    }
}

impl Editor {
    /// 不能吞掉普通 F4 写权、草稿或未对账批次。
    pub fn workflow_available(&self) -> bool {
        self.token.is_none()
            && self.workflow.is_none()
            && self.pending_correlation.is_none()
            && self.staged.is_empty()
            && self.drafts.is_empty()
    }

    /// 只归还流程自身持有的租约，绝不触碰普通编辑器授权。
    pub async fn release_workflow(&mut self) -> Result<(), EditorError> {
        let pair = self
            .workflow
            .take()
            .ok_or_else(|| EditorError::plain("没有流程授权"))?;
        self.token = None;
        self.lease_seen = None;
        self.clear_edits();
        pair.close().await
    }

    /// 在人工明确选择流程准备后申请独占与真实写权。不得静默切换普通 F4 租约。
    pub async fn acquire_workflow(&mut self) -> Result<(), EditorError> {
        if !self.workflow_available() {
            return Err("请先核对在途事务和草稿并人工释放原写权".into());
        }
        let channel = self.channel().await?;
        let actor = p::ActorRequest {
            kind: self.actor_kind.into(),
            name: self.actor_name.into(),
        };
        let pair = WorkflowLease::obtain(channel.clone(), actor.clone()).await?;
        let request = pair.sign(Request::new(actor))?;
        let started = std::time::Instant::now();
        let response = WriteLeaseClient::new(channel).acquire(request).await;
        let grant = match response {
            Ok(reply) => reply.into_inner(),
            Err(status) => {
                pair.close().await?;
                return Err(classify_status(status).into());
            }
        };
        if grant.token.is_empty()
            || !grant
                .holder
                .as_ref()
                .is_some_and(|h| h.actor == pair.owner && h.remaining_ms > 0)
        {
            pair.close().await?;
            return Err("写权未绑定到本次交互会话".into());
        }
        self.observe_holder(grant.holder.as_ref(), started);
        self.token = Some(grant.token);
        self.workflow = Some(pair);
        Ok(())
    }

    /// 供工作流核对本机所持会话。审计标签本身不能用于签名。
    pub fn workflow_owner(&self) -> Option<&str> {
        self.workflow_observation().map(|(owner, _)| owner)
    }

    /// 取两项授权更早的到期时刻，扣除各自的申请往返时间。
    pub fn workflow_observation(&self) -> Option<(&str, u64)> {
        let pair = self.workflow.as_ref()?;
        let (observed, remaining) = self.lease_observation()?;
        let ttl = pair
            .until
            .saturating_duration_since(std::time::Instant::now());
        let remaining = remaining.min(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX));
        (self.has_lease() && remaining > 0 && observed == pair.owner)
            .then_some((observed, remaining))
    }

    pub(super) fn sign_calibration<T>(
        &self,
        message: T,
        token: &str,
    ) -> Result<Request<T>, EditorError> {
        let request = signed(message, token)?;
        match &self.workflow {
            Some(pair) => pair.sign(request),
            None => Ok(request),
        }
    }
    pub(super) async fn request_lease(
        &mut self,
        channel: &Channel,
    ) -> Result<p::LeaseGrant, EditorError> {
        if self.workflow.is_some() {
            return Err("流程租约存在，禁止替换写权".into());
        }
        let mut client = WriteLeaseClient::new(channel.clone());
        let started = std::time::Instant::now();
        let grant = client
            .acquire(Request::new(p::ActorRequest {
                kind: self.actor_kind.to_owned(),
                name: self.actor_name.to_owned(),
            }))
            .await
            .map_err(classify_status)?
            .into_inner();
        if grant.token.is_empty() {
            return Err("daemon 返回了空写权令牌".into());
        }
        self.observe_holder(grant.holder.as_ref(), started);
        self.token = Some(grant.token.clone());
        Ok(grant)
    }

    pub(super) async fn release(&mut self) -> Result<String, EditorError> {
        if self.workflow.is_some() {
            self.release_workflow().await?;
            return Ok("已释放流程独占和写权".into());
        }
        let token = self.require_lease()?;
        let channel = self.channel().await?;
        let mut client = WriteLeaseClient::new(channel);
        client
            .release(signed(p::Empty {}, &token)?)
            .await
            .map_err(classify_status)?;
        self.token = None;
        self.lease_seen = None;
        self.clear_edits();
        Ok("已释放写权".to_owned())
    }
}

impl Editor {
    pub(crate) async fn commit_checked_detailed(
        &mut self,
        input: String,
        before_send: impl std::future::Future<Output = Result<(), String>>,
    ) -> Result<String, EditorError> {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let reference = format!("{:x}-{stamp:x}-{serial:x}", std::process::id());
        self.commit_referenced(reference, input, before_send).await
    }
}
