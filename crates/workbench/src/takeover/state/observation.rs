use super::*;

impl Safety {
    /// 直接用事件流水位完成同步。`last_seq` 表示已覆盖的最大事件序号。
    ///
    /// 仅使用来自权威快照与历史的真实水位。
    pub fn resync(&mut self, last_seq: u64, at_ms: u64) -> Result<(), SafetyError> {
        if self.link == Link::Disconnected {
            return Err(SafetyError::Blocked(Block::Disconnected));
        }
        if last_seq == u64::MAX {
            return Err(SafetyError::SequenceExhausted);
        }
        if last_seq < self.missing_through.max(self.last_seq.unwrap_or_default()) {
            return Err(SafetyError::Blocked(if self.gap {
                Block::EventGap
            } else {
                Block::AwaitingSync
            }));
        }
        self.missing_through = 0;
        self.observed_stream = true;
        self.synced = true;
        self.gap = false;
        self.last_seq = Some(last_seq);
        self.stats.resyncs += 1;
        self.audit.push_audit(
            at_ms,
            AuditAction::Resynced,
            Actor::system("observation"),
            None,
            format!("同步快照与历史，水位 {last_seq}"),
            None,
            None,
        );
        Ok(())
    }

    /// 本机单次协作无需远程水位。保留本地审计、接管与急停锁存，不恢复授权。
    pub fn sync_local(&mut self, at_ms: u64) -> Result<(), SafetyError> {
        if self.link == Link::Disconnected {
            return Err(SafetyError::Blocked(Block::Disconnected));
        }
        if self.gap {
            return Err(SafetyError::Blocked(Block::EventGap));
        }
        if let Some(operation) = self.unresolved_current() {
            return Err(SafetyError::ReconcileRequired(operation));
        }
        if self.observed_stream || self.last_seq.is_some() {
            return Err(SafetyError::Blocked(Block::AwaitingSync));
        }
        self.synced = true;
        self.authorized = false;
        self.stats.resyncs += 1;
        self.audit.push_audit(
            at_ms,
            AuditAction::Resynced,
            Actor::system("desktop"),
            None,
            "本机单次协作，无远程观察水位",
            None,
            None,
        );
        Ok(())
    }

    /// 接收一条共享操作事件。按序去重，缺口立即阻断 AI 并触发在途核对。
    pub fn observe(&mut self, event: ObservedEvent) -> Delivery {
        self.observed_stream = true;
        if self.link == Link::Disconnected {
            return Delivery::Offline;
        }
        if self.last_seq == Some(u64::MAX) {
            return Delivery::Exhausted;
        }
        if !self.synced {
            return Delivery::NeedsSync;
        }
        let expected = match self.last_seq {
            Some(last) => last + 1,
            None => 1,
        };
        if event.seq < expected {
            self.stats.duplicate_events += 1;
            return Delivery::Duplicate(event.seq);
        }
        if event.seq > expected {
            // 必须补齐跳号前的缺失区间，当前事件由上游重新投递。
            self.missing_through = event.seq - 1;
            self.stats.gaps += 1;
            self.enter_gap(
                &event.actor,
                event.at_ms,
                format!("事件序号缺口：期望 {expected}，收到 {}", event.seq),
            );
            return Delivery::Gap {
                expected,
                got: event.seq,
            };
        }

        if let ObservedKind::Gap { skipped } = &event.kind
            && *skipped > 0
        {
            self.last_seq = Some(event.seq.saturating_add(skipped.saturating_sub(1)));
            self.stats.gaps += 1;
            self.enter_gap(
                &event.actor,
                event.at_ms,
                format!("服务端报告事件缺口，跳过 {skipped} 条"),
            );
            return Delivery::ReportedGap { skipped: *skipped };
        }

        // 最后一条仍是有效回执。先保存原始观测，再封闭该连接上的授权。
        let exhausted = (event.seq == u64::MAX).then(|| event.actor.clone());
        self.last_seq = Some(event.seq);
        self.stats.delivered += 1;
        let targets = event
            .targets
            .iter()
            .map(|target| target.key.clone())
            .collect();
        let meta = OpMeta {
            task: event.task,
            operation: event.operation,
            capability: event.capability,
            channel: event.channel,
            summary: event.summary,
            targets,
        };
        let (detail, result, diagnostic) = match &event.kind {
            ObservedKind::Intent => ("观测到操作意图".to_owned(), None, None),
            ObservedKind::ConfirmationRequest => ("观测到人工确认请求".to_owned(), None, None),
            ObservedKind::Confirmed => ("观测到人工确认事件".to_owned(), None, None),
            ObservedKind::Denied => ("观测到人工拒绝事件".to_owned(), None, None),
            ObservedKind::Result { detail } => {
                ("观测到操作结果".to_owned(), Some(detail.clone()), None)
            }
            ObservedKind::Diagnostic { code, message } => {
                (message.clone(), None, Some(code.clone()))
            }
            ObservedKind::Gap { skipped } => {
                (format!("观测缺口通知，跳过 {skipped} 条"), None, None)
            }
        };
        self.audit.push_audit_progress(
            event.at_ms,
            AuditAction::Observed,
            event.actor,
            Some(&meta),
            detail,
            event.progress,
            result,
            diagnostic,
        );
        if let Some(actor) = exhausted {
            self.stats.gaps += 1;
            self.enter_gap(&actor, event.at_ms, "事件序号已耗尽，需重新连接".into());
        }
        Delivery::Accepted
    }
}
