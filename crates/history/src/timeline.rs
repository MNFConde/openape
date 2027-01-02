//! 任务查询页的投影。只计算同页、同任务的相邻步骤，不跨过缺口估算耗时。
use crate::{DiagnosticRef, Stage, Terminal, proto};
use std::collections::HashMap;

/// 供本地历史界面与步骤指标使用。原始字段只在已获准的历史查询中展示。
#[derive(Debug)]
pub struct TimelineStep {
    /// 历史查询原文，不能用作日志标签。
    pub event: proto::TaskEvent,
    /// 和实时流一致的阶段。
    pub stage: Stage,
    /// 本步耗时。页首截断、乱序或时钟倒退时不可推算。
    pub duration_us: Option<u64>,
    /// 同页内可以证实的步骤缺口或计时异常。
    pub discontinuity: bool,
}

impl TimelineStep {
    /// 未完成、执行异常或有诊断时提示用户核查。
    pub fn needs_review(&self) -> bool {
        self.discontinuity
            || self.event.incomplete
            || matches!(self.stage, Stage::Terminal(result) if result != Terminal::Done)
            || DiagnosticRef::project(&self.event.diagnostic) != DiagnosticRef::Absent
    }
}

/// 输入和输出都按数据库序号倒序排列。旧库任务号可用于本页关联，不进入实时日志。
#[must_use]
pub fn timeline(events: Vec<proto::TaskEvent>) -> Vec<TimelineStep> {
    let mut seen = HashMap::new();
    let mut rows = Vec::with_capacity(events.len());
    for event in events.into_iter().rev() {
        let stage = Stage::project(&event.phase);
        let prior = seen.insert(event.task.clone(), (event.step, event.elapsed_us, stage));
        let start = match prior {
            None if event.step == 1 => Some(0),
            Some((step, elapsed, previous))
                if step.checked_add(1) == Some(event.step)
                    && !matches!(previous, Stage::Terminal(_)) =>
            {
                Some(elapsed)
            }
            _ => None,
        };
        let duration_us = start.and_then(|time| event.elapsed_us.checked_sub(time));
        rows.push(TimelineStep {
            discontinuity: event.step == 0 || (prior.is_some() && duration_us.is_none()),
            duration_us,
            event,
            stage,
        });
    }
    rows.reverse();
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    fn step(task: &str, phase: &str, step: u64, elapsed_us: u64) -> proto::TaskEvent {
        proto::TaskEvent {
            task: task.into(),
            phase: phase.into(),
            step,
            elapsed_us,
            ..Default::default()
        }
    }

    #[test]
    fn interleaving_old_ids_and_page_boundaries_do_not_create_false_gaps() {
        let rows = timeline(vec![
            step("a", "done", 4, 95),
            step("b", "denied", 2, 72),
            step("a", "output", 3, 70),
            step("c", "unknown", 1, 42),
        ]);
        assert_eq!(rows[0].duration_us, Some(25));
        assert_eq!(rows[1].duration_us, None);
        assert_eq!(rows[2].duration_us, None);
        assert_eq!(rows[3].duration_us, Some(42));
        assert!(rows.iter().all(|e| !e.discontinuity));
        assert!(!rows[0].needs_review());
        assert!(rows[1].needs_review());
        assert!(rows[3].needs_review());
    }

    #[test]
    fn corrupt_timing_gaps_and_late_steps_are_never_counted_as_successful_durations() {
        for (phase, step_no, time) in [("done", 2, 100), ("input", 3, 100), ("input", 2, 8)] {
            let rows = timeline(vec![
                step("x", "done", step_no, time),
                step("x", phase, 1, 9),
            ]);
            assert_eq!(rows[0].duration_us, None);
            assert!(rows[0].discontinuity);
            assert!(rows[0].needs_review());
        }
    }
}
