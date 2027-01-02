//! 只读重算，不持有编辑器、租约、审批状态或运行控制句柄。
use super::{Error, Series, Template};
use crate::archive::ExperimentArchive;
use std::path::Path;

#[derive(serde::Deserialize)]
struct Evidence {
    exact: Exact,
    schema_version: u32,
    task: String,
    template: Template,
    script: Option<super::ScriptPin>,
    template_sha256: String,
    before: Vec<(u64, f64)>,
    after: Vec<(u64, f64)>,
    before_mean: f64,
    after_mean: f64,
    outcome: Outcome,
    write: String,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    evaluated: bool,
}

// serde_json 默认十进制解析可能相差一个 ULP。保留原始位，同时核对人读字段的同源编码。
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Exact {
    parameters: [u64; 6],
    means: [Option<u64>; 2],
    before: Vec<u64>,
    after: Vec<u64>,
}

impl Exact {
    pub(super) fn capture(run: &super::Run<'_>, before: Option<f64>, after: Option<f64>) -> Self {
        let t = run.template();
        let bits = |samples: &[(u64, f64)]| samples.iter().map(|(_, x)| x.to_bits()).collect();
        Self {
            parameters: t.parameter_bits(),
            means: [before, after].map(|m| m.map(f64::to_bits)),
            before: bits(&run.window.before),
            after: bits(&run.window.after),
        }
    }
}

impl Template {
    pub(super) fn parameter_bits(&self) -> [u64; 6] {
        [
            self.expected,
            self.target,
            self.trigger.low,
            self.trigger.high,
            self.acceptance.low,
            self.acceptance.high,
        ]
        .map(f64::to_bits)
    }

    pub(super) fn restore_parameters(&mut self, bits: [u64; 6]) -> Result<(), Error> {
        let t = self;
        let fields = [
            &mut t.expected,
            &mut t.target,
            &mut t.trigger.low,
            &mut t.trigger.high,
            &mut t.acceptance.low,
            &mut t.acceptance.high,
        ];
        for (v, bits) in fields.into_iter().zip(bits) {
            *v = restore(*v, bits)?;
        }
        Ok(())
    }
}

fn restore(display: f64, bits: u64) -> Result<f64, Error> {
    let exact = f64::from_bits(bits);
    if !exact.is_finite() {
        return Err(Error::Archive);
    }
    if display.to_bits() != bits {
        let encoded = serde_json::to_vec(&exact).map_err(|_| Error::Archive)?;
        let parsed: f64 = serde_json::from_slice(&encoded).map_err(|_| Error::Archive)?;
        if parsed.to_bits() != display.to_bits() {
            return Err(Error::Archive);
        }
    }
    Ok(exact)
}

/// 已完成判定的离线复算结果。停止或未知的记录仍可通过原归档只读查看。
#[derive(Debug)]
pub struct Replay {
    /// 来源任务号。
    pub task: String,
    /// 已复核摘要的版本化模板。
    pub template: Template,
    /// 写前物理均值。
    pub before: f64,
    /// 写后物理均值。
    pub after: f64,
    /// 原始阈值的判定。
    pub passed: bool,
}
impl Replay {
    /// 从原试验包重开。只接受完整、已提交并且所有窗口和原记录相符的报告。
    pub fn open(dir: &Path) -> Result<Self, Error> {
        let archive = ExperimentArchive::open(dir).map_err(|_| Error::Archive)?;
        let bytes = &archive
            .file("report/workflow.json")
            .ok_or(Error::Archive)?
            .bytes;
        Self::verify(bytes)
    }
    fn verify(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > 1024 * 1024 {
            return Err(Error::Archive);
        }
        let mut e: Evidence = serde_json::from_slice(bytes).map_err(|_| Error::Archive)?;
        e.template.restore_parameters(e.exact.parameters)?;
        if e.schema_version != 1
            || e.script != e.template.script
            || !openape_proto::valid_task_id(&e.task)
            || e.write != "committed"
            || e.template.fingerprint()? != e.template_sha256
        {
            return Err(Error::Archive);
        }
        if e.before
            .last()
            .zip(e.after.first())
            .is_none_or(|(a, b)| a.0 >= b.0)
        {
            return Err(Error::Archive);
        }
        let before = window(&e.template, e.before, &e.exact.before)?;
        let after = window(&e.template, e.after, &e.exact.after)?;
        let passed = e.template.acceptance.contains(after);
        let means = [before.to_bits(), after.to_bits()];
        if e.exact.means != means.map(Some) || passed != e.outcome.evaluated {
            return Err(Error::Archive);
        }
        restore(e.before_mean, means[0])?;
        restore(e.after_mean, means[1])?;
        Ok(Self {
            task: e.task,
            template: e.template,
            before,
            after,
            passed,
        })
    }
}
fn window(t: &Template, mut points: Vec<(u64, f64)>, bits: &[u64]) -> Result<f64, Error> {
    if points.len() != bits.len()
        || points.len() != usize::from(t.samples)
        || points
            .windows(2)
            .any(|p| p[1].0 <= p[0].0 || p[1].0 - p[0].0 > t.max_gap_us)
    {
        return Err(Error::Archive);
    }
    for ((_, v), bits) in points.iter_mut().zip(bits) {
        *v = restore(*v, *bits)?;
    }
    Series::new(&t.signal, "", points)
        .stats()
        .map(|s| s.mean)
        .filter(|m| m.is_finite())
        .ok_or(Error::Archive)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archived_binary_mean_survives_decimal_rounding_without_relaxing_limits() {
        let mean = 988.6574401855469_f64;
        let displayed: f64 = serde_json::from_str("988.6574401855469").unwrap();
        let exact = restore(displayed, mean.to_bits()).unwrap();
        assert_eq!(exact.to_bits(), mean.to_bits());
        assert!(restore(988., mean.to_bits()).is_err());
        assert!(restore(0., f64::NAN.to_bits()).is_err());
        let mut t = Template::rpm("demo".into());
        t.acceptance.high = mean.next_down();
        assert!(!t.acceptance.contains(exact));
        t.acceptance.high = mean;
        assert!(t.acceptance.contains(exact));
    }
}
