//! 只能引用已经打开的本地试验模板或运行，不能携带调参批准或设备命令。
use serde::{Deserialize, Serialize};

/// 协作请求与人工入口使用相同的有限动作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// 请求发起已选模板，不能批准调参。
    Start {
        /// 本机模板名。
        template_id: String,
        /// 已冻结的模板修订。
        revision: u32,
    },
    /// 查询本次运行。
    Query {
        /// 发起回执中的运行号。
        run_id: String,
    },
    /// 只停止后续步骤。
    Stop {
        /// 发起回执中的运行号。
        run_id: String,
    },
}

/// 固定参数错误，不能把违规输入回显给操作者。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    /// 非法模板标识或版本。
    Template,
    /// 非法运行号。
    Run,
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Template => "流程模板编号或修订无效",
            Self::Run => "流程运行号无效",
        })
    }
}
impl std::error::Error for Invalid {}

/// 模板编辑和请求共用的标识约束。
pub fn valid_template_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

impl Request {
    /// 反序列化和本机内存构造之后均需执行。
    pub fn validate(&self) -> Result<(), Invalid> {
        match self {
            Self::Start {
                template_id,
                revision,
            } if *revision == 0 || !valid_template_id(template_id) => Err(Invalid::Template),
            Self::Query { run_id } | Self::Stop { run_id }
                if !crate::valid_task_id(run_id)
                    || run_id.bytes().any(|b| b.is_ascii_uppercase()) =>
            {
                Err(Invalid::Run)
            }
            _ => Ok(()),
        }
    }
}

/// 仅限本机 Inspect 的可选只读扩展。缺失回应时不能退化成原生信号。
pub const OUTPUT_KEY: &str = "x-openape-workflow-key";
/// 已提交样本的二进制响应头，与同一响应的 ScriptVersion 绑定。
pub const OUTPUT_SAMPLE: &str = "x-openape-workflow-sample-bin";

/// 单个采样点，物理值用原始位避免 JSON 精度损失。
#[derive(Debug, Serialize, Deserialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    /// 提交批次序号。
    pub batch: u64,
    /// 输入逻辑时标。
    pub time_us: u64,
    /// 物理量的 binary64 表示。
    pub bits: u64,
    /// 宿主观测的缺口计数。
    pub gaps: u64,
}

/// 只允许有界的逻辑字段标识。
pub fn output_key(key: &str) -> bool {
    (1..=128).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workflow_request_accepts_only_existing_template_or_run_references() {
        let run = "0123456789abcdef0123456789abcdef";
        for request in [
            Request::Start {
                template_id: "rpm-check".into(),
                revision: 1,
            },
            Request::Query { run_id: run.into() },
            Request::Stop { run_id: run.into() },
        ] {
            let bytes = serde_json::to_vec(&request).unwrap();
            let actual: Request = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(actual, request);
            actual.validate().unwrap();
        }
        for bad in [
            serde_json::json!({"operation":"approve","run_id":run}),
            serde_json::json!({"operation":"start","template_id":"../foo","revision":1}),
            serde_json::json!({"operation":"start","template_id":"..","revision":1}),
            serde_json::json!({"operation":"start","template_id":"a".repeat(65),"revision":1}),
            serde_json::json!({"operation":"start","template_id":"a","revision":0}),
            serde_json::json!({"operation":"start","template_id":"a","revision":1,"approved":true}),
            serde_json::json!({"operation":"start","template_id":"a","revision":1,"source":"return {}"}),
            serde_json::json!({"operation":"query","run_id":run,"token":"hidden"}),
            serde_json::json!({"operation":"stop","run_id":run,"tool":"other"}),
            serde_json::json!({"operation":"stop","run_id":run.to_uppercase()}),
            serde_json::json!({"operation":"query","run_id":"a".repeat(31)}),
        ] {
            assert!(!serde_json::from_value::<Request>(bad).is_ok_and(|r| r.validate().is_ok()));
        }
    }
}
