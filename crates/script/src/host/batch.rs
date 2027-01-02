//! 入队和执行共用身份检查，执行上下文失效时整批拒绝。
use super::*;

/// 初次装载允许任意首批，显式恢复指定下一批，末批提交后只能重建。
#[derive(Clone, Copy)]
pub(super) enum BatchOrder {
    Unbound,
    Next(u64),
    Exhausted,
}

impl BatchOrder {
    fn is_replay(self, number: u64) -> bool {
        match self {
            Self::Next(next) => number < next,
            Self::Unbound => false,
            Self::Exhausted => true,
        }
    }

    fn gap(self, number: u64) -> u64 {
        match self {
            Self::Next(next) => number.saturating_sub(next),
            _ => 0,
        }
    }
}

impl ScriptHost {
    /// 收一批。只做校验与入队——真正的执行在 [`Self::service`]。
    ///
    /// 无状态路径：队列里已有待处理批时**替换**它（只保留最新批），记录被替换
    /// 区间。有状态路径：不替换，后来的批按缺批处理并置暂停，等安全重连点重建。
    pub fn submit(&mut self, batch: BatchIn) -> Result<(), ScriptError> {
        self.counters.received += 1;
        if let Err(error) = self.check_batch_identity(&batch, false) {
            self.counters.rejected += 1;
            return Err(error);
        }
        if self.order.is_replay(batch.batch_no)
            || self
                .pending
                .as_ref()
                .is_some_and(|old| !old.stale && batch.batch_no <= old.batch.batch_no)
        {
            self.counters.rejected += 1;
            return Err(ScriptError::new(
                Phase::Host,
                Code::BadBatchNo,
                format!("批号 {} 回退或重放", batch.batch_no),
            )
            .batch(batch.batch_no));
        }
        if let Some(old) = self.pending.as_ref() {
            // 旧上下文的待执行批已失效，新上下文的首批不能因此判为断流。
            if self.config.stateful && !old.stale {
                self.counters.gaps += 1;
                self.counters.dropped += 1;
                self.paused = true;
                return Ok(());
            }
            let replaced = old.batch.batch_no;
            self.replaced_from.get_or_insert(replaced);
            self.counters.dropped += 1;
        }
        self.pending = Some(PendingBatch {
            batch,
            queued_at: Instant::now(),
            stale: false,
        });
        self.peak_pending = self.peak_pending.max(1);
        Ok(())
    }

    /// 观察到的最大排队深度（单实例串行模型下恒为 1）。
    pub fn peak_pending(&self) -> usize {
        self.peak_pending
    }

    /// 当前待处理批数（0 或 1）。夹具用它逐拍核对"没有无限积压"。
    pub fn pending_len(&self) -> usize {
        usize::from(self.pending.is_some())
    }

    /// 处理待处理批。返回本次的结果序列。
    pub fn service(&mut self) -> Vec<StepOutcome> {
        self.service_with_clock(Instant::now)
    }

    fn service_with_clock(&mut self, mut now: impl FnMut() -> Instant) -> Vec<StepOutcome> {
        let mut outcomes = Vec::new();
        let Some(PendingBatch {
            batch,
            queued_at,
            stale,
        }) = self.pending.take()
        else {
            return outcomes;
        };
        let batch_no = batch.batch_no;
        if let Err(error) = self.check_batch_identity(&batch, stale) {
            self.counters.rejected += 1;
            outcomes.push(StepOutcome::Rejected { batch_no, error });
            return outcomes;
        }
        // 有状态路径缺批暂停：本批不执行，等显式安全重连点。
        let gap = self.order.gap(batch_no);
        if self.paused || (self.config.stateful && gap != 0) {
            if !self.paused {
                self.counters.gaps += 1;
                self.paused = true;
            }
            self.counters.dropped += 1;
            outcomes.push(StepOutcome::Paused { batch_no, gap });
            return outcomes;
        }
        let Some(artifact) = self.artifact.as_ref() else {
            self.counters.rejected += 1;
            outcomes.push(StepOutcome::Rejected {
                batch_no,
                error: ScriptError::new(Phase::Host, Code::NotCompiled, "宿主尚未装载制品")
                    .batch(batch_no),
            });
            return outcomes;
        };
        // 入队到期：过期不启动。
        let budget = self
            .config
            .deadline_us
            .map(std::time::Duration::from_micros);
        let expired = |at: Instant, limit| at.saturating_duration_since(queued_at) > limit;
        let started = now();
        if budget.is_some_and(|limit| expired(started, limit)) {
            self.counters.dropped += 1;
            outcomes.push(StepOutcome::Dropped {
                batch_no,
                code: Code::DeadlineMissed,
            });
            return outcomes;
        }
        self.counters.entered += 1;
        let result = self.engine.step(artifact, &self.state, &batch);
        let latency_us = now().saturating_duration_since(started).as_micros() as u64;
        let out = match result.and_then(|out| self.validate_candidate(out)) {
            Ok(out) => out,
            Err(error) => {
                self.counters.rejected += 1;
                self.counters.failed += 1;
                outcomes.push(StepOutcome::Rejected {
                    batch_no,
                    error: error.batch(batch_no),
                });
                return outcomes;
            }
        };
        // 提交阶段再查一次截止期：迟到结果丢弃，状态不前进。
        if budget.is_some_and(|limit| expired(now(), limit)) {
            self.counters.late += 1;
            outcomes.push(StepOutcome::Dropped {
                batch_no,
                code: Code::DeadlineMissed,
            });
            return outcomes;
        }
        // 意图不丢旧换新：队列满了返回忙，旧意图仍在队列里。
        if self.intents.len() + out.intents.len() > self.config.max_intents {
            self.counters.rejected += 1;
            self.counters.failed += 1;
            outcomes.push(StepOutcome::Busy {
                batch_no,
                error: ScriptError::new(Phase::Host, Code::Busy, "意图队列已满，本批不接纳")
                    .advice("等待宿主确认在途意图后再投递；旧意图不会被新意图替换"),
            });
            return outcomes;
        }
        for intent in &out.intents {
            self.intents.push_back((batch_no, intent.clone()));
            self.counters.intents += 1;
        }
        self.state = StateSnapshot {
            version: self.state.version,
            entries: out.state.clone(),
        };
        self.order = batch_no
            .checked_add(1)
            .map_or(BatchOrder::Exhausted, BatchOrder::Next);
        self.latency.record(latency_us);
        let cross_tick = latency_us > self.config.period_us;
        if cross_tick {
            self.cross_ticks += 1;
        }
        self.counters.completed += 1;
        outcomes.push(StepOutcome::Committed {
            batch_no,
            out,
            latency_us,
            cross_tick,
        });
        outcomes
    }

    /// 取走已接纳的意图（宿主上层复核权限、代次、审计后再落到设备）。
    pub fn take_intents(&mut self) -> Vec<(u64, TxIntent)> {
        self.intents.drain(..).collect()
    }

    /// 未确认的意图条数。
    pub fn pending_intents(&self) -> usize {
        self.intents.len()
    }

    // 所有检查都通过后，才允许写入状态并发布意图。
    fn validate_candidate(&self, out: BatchOut) -> Result<BatchOut, ScriptError> {
        check_state_budget(&out.state, self.state_limit(), Phase::Step)?;
        for intent in &out.intents {
            self.gate
                .check(intent)
                .map_err(|error| match self.step_line {
                    Some(line) => error.at_opt(Some(crate::abi::SourceLocation::new(line, 0, 0))),
                    None => error,
                })?;
        }
        Ok(out)
    }

    fn check_batch_identity(&self, batch: &BatchIn, stale: bool) -> Result<(), ScriptError> {
        if let Some(error) = self.disabled.clone() {
            return Err(error.batch(batch.batch_no));
        }
        if stale {
            return Err(ScriptError::new(
                Phase::Host,
                Code::StaleGeneration,
                "批入队后脚本执行上下文已更换",
            )
            .batch(batch.batch_no));
        }
        if self.artifact.is_none() || self.init_config.is_none() {
            return Err(
                ScriptError::new(Phase::Host, Code::NotCompiled, "宿主尚未初始化")
                    .batch(batch.batch_no),
            );
        }
        if batch.generation != self.generation {
            return Err(ScriptError::new(
                Phase::Host,
                Code::StaleGeneration,
                format!(
                    "批代次 {} 与当前代次 {} 不符",
                    batch.generation, self.generation
                ),
            )
            .batch(batch.batch_no));
        }
        if batch.epoch < self.epoch {
            return Err(ScriptError::new(
                Phase::Host,
                Code::StaleGeneration,
                format!("批建链代次 {} 早于当前 {}", batch.epoch, self.epoch),
            )
            .batch(batch.batch_no));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::lua::LuaEngine;
    use std::time::Duration;

    #[test]
    fn deadline_includes_queue_execution_and_validation_before_publishing() {
        for (start, end, publish_ns, commit) in [
            (60, 100, 100_000, true),
            (60, 120, 120_000, false),
            (60, 100, 101_000, false),
            (60, 100, 100_001, false),
            (100, 100, 100_000, true),
            (101, 101, 101_000, false),
        ] {
            let mut host = ScriptHost::new(
                Box::new(LuaEngine::new()),
                HostConfig {
                    stateful: true,
                    deadline_us: Some(100),
                    ..HostConfig::default()
                },
                IntentGate::new(vec![(42, 1)]),
            );
            let script = r#"function init() return { n = 0 } end
function step(state, batch)
    state.n = state.n + 1
    return {}, { { id = 1, address = 42, data = "a" } }
end"#;
            host.load(script, &LoadOptions::default()).expect("装载");
            host.init("cfg", 1, 0).expect("初始化");
            host.resume_at_safe_point(1, 1).expect("指定首批");
            let before = host.state().clone();
            host.submit(BatchIn::empty(1, 1, 1, 0)).expect("排队");
            let queued = host.pending.as_ref().expect("已入队").queued_at;
            let mut ticks = [start * 1000, end * 1000, publish_ns].into_iter();
            let result = host.service_with_clock(|| {
                queued + Duration::from_nanos(ticks.next().expect("时钟读数"))
            });
            if commit {
                assert!(
                    matches!(result[..], [StepOutcome::Committed { latency_us, .. }] if latency_us == end - start)
                );
                assert_ne!(host.state(), &before);
                assert_eq!(host.pending_intents(), 1);
            } else {
                assert!(
                    matches!(
                        result[..],
                        [StepOutcome::Dropped {
                            code: Code::DeadlineMissed,
                            ..
                        }]
                    ),
                    "{start}/{end}/{publish_ns}"
                );
                assert_eq!(host.state(), &before);
                assert_eq!(host.pending_intents(), 0);
                assert_eq!(host.counters().late, u64::from(start <= 100));
                assert_eq!(host.counters().entered, u64::from(start <= 100));
                host.submit(BatchIn::empty(2, 1, 1, 0)).expect("下一批");
                assert!(matches!(
                    host.service()[..],
                    [StepOutcome::Paused { gap: 1, .. }]
                ));
            }
            assert!(host.counters().balanced());
        }
    }
}
