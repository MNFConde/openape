//! 流程模板只包含有界数据，不接受命令、端点、脚本正文或审批状态。
use super::Error;
use crate::portable::sha256_hex;
use serde::{Deserialize, Serialize};

/// 固定顺序的可视化节点，不允许回边、跳过审批或重复写。
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Node {
    /// 信号进入闭区间并保持指定时间。
    Trigger,
    /// 写前采样。
    Measure,
    /// 人工批准后单次写标量。
    Adjust,
    /// 写后重新采样并判定均值。
    Judge,
    /// 导出本次试验的只读证据。
    Archive,
}

/// 人工和 MCP 共用的流程图。
pub const NODES: [Node; 5] = [
    Node::Trigger,
    Node::Measure,
    Node::Adjust,
    Node::Judge,
    Node::Archive,
];

/// 物理值闭区间。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Range {
    /// 含下界。
    pub low: f64,
    /// 含上界。
    pub high: f64,
}

impl Range {
    fn valid(self) -> bool {
        self.low.is_finite() && self.high.is_finite() && self.low <= self.high
    }

    pub(super) fn contains(self, value: f64) -> bool {
        (self.low..=self.high).contains(&value)
    }
}

/// 同一份模板可重复创建独立运行。版本和内容指纹均参与确认。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Template {
    /// 模板格式版本，仅支持 1。
    pub schema_version: u32,
    /// 试验标识。
    pub id: String,
    /// 工程内的模板修订号，从 1 开始。
    pub revision: u32,
    /// 工程版本或内容摘要。
    pub project_version: String,
    /// 通道标识。
    pub channel: String,
    /// 已解码观测量 ID，或已运行的脚本输出键。
    pub signal: String,
    /// 脚本输入模式须锁定源码 SHA-256。空值使用工作台测量事件。
    pub script: Option<super::ScriptPin>,
    /// 触发条件。
    pub trigger: Range,
    /// 连续满足触发条件的采样时长，单位微秒。
    pub stable_us: u64,
    /// 采样间隔上限，超限不得跨缺口累计稳定时间。
    pub max_gap_us: u64,
    /// 每个测量窗口的有限样本数。
    pub samples: u16,
    /// 触发、写前测量和写后判定各自的时限，毫秒。
    pub timeout_ms: u32,
    /// 人工确认和写前复核共用的时限，毫秒。
    pub approval_ms: u32,
    /// 唯一可调标量。
    pub symbol: String,
    /// 人工批准前必须精确匹配的物理基线。
    pub expected: f64,
    /// 批准后的目标物理值。
    pub target: f64,
    /// 写后均值通过区间。
    pub acceptance: Range,
}

fn identifier(s: &str, limit: usize, extra: &[u8]) -> bool {
    (1..=limit).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

impl Template {
    /// 拒绝未声明字段及超限文件，不在解码时启动任何业务操作。
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > 8192 {
            return Err(Error::Template);
        }
        let value: Self = serde_json::from_slice(bytes).map_err(|_| Error::Template)?;
        value.validate()?;
        Ok(value)
    }

    /// 校验内存构造与反序列化两条路径。
    pub fn validate(&self) -> Result<(), Error> {
        if self.schema_version != 1
            || self.revision == 0
            || !crate::workflow_request::valid_template_id(&self.id)
            || !identifier(&self.channel, 64, b"_.:-")
            || !identifier(&self.project_version, 128, b"_.:-")
            || !identifier(&self.signal, 128, b"_.:-")
            || !identifier(&self.symbol, 64, b"_.")
            || self
                .script
                .as_ref()
                .is_some_and(|pin| !pin.valid(&self.signal))
        {
            return Err(Error::Template);
        }
        self.validate_limits()
    }

    fn validate_limits(&self) -> Result<(), Error> {
        let window_us = u64::from(self.timeout_ms) * 1000;
        if !self.trigger.valid()
            || !self.acceptance.valid()
            || !self.expected.is_finite()
            || !self.target.is_finite()
            || self.expected == self.target
            || !(1..=4096).contains(&self.samples)
            || !(1..=600_000).contains(&self.timeout_ms)
            || !(1..=120_000).contains(&self.approval_ms)
            || !(1..=window_us).contains(&self.max_gap_us)
            || self.stable_us >= window_us
        {
            return Err(Error::Template);
        }
        Ok(())
    }

    /// 规范字段顺序的内容摘要，修订号相同也不能替换参数。
    pub fn fingerprint(&self) -> Result<String, Error> {
        self.validate()?;
        Ok(sha256_hex(
            &serde_json::to_vec(self).map_err(|_| Error::Template)?,
        ))
    }

    pub(super) fn edit(&self) -> String {
        format!("{} = {}", self.symbol, self.target)
    }
}

pub(super) fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Template {
    /// 主通道原生转速试验。没有审批、写权或脚本输入。
    pub fn rpm(project_version: String) -> Self {
        let range = Range {
            low: 700.,
            high: 6100.,
        };
        Self {
            schema_version: 1,
            id: "rpm-check".into(),
            revision: 1,
            project_version,
            channel: "primary".into(),
            signal: "xcp:obs_rpm".into(),
            script: None,
            trigger: range,
            stable_us: 100_000,
            max_gap_us: 500_000,
            samples: 8,
            timeout_ms: 5000,
            approval_ms: 20000,
            symbol: "cal_kp".into(),
            expected: 1.5,
            target: 2.5,
            acceptance: range,
        }
    }
}
