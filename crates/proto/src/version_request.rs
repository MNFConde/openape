//! 离线标定版本请求。文件位置、轴、设备、署名和冲突选择均由本机提供。
use serde::{Deserialize, Serialize};

/// 分支目的，不接收自由文本。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// 标定调整。
    Tuning,
    /// 验证。
    Validation,
    /// 修正。
    Correction,
}

impl Reason {
    /// 历史记录和人工按钮共用的说明。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tuning => "标定调整",
            Self::Validation => "试验验证",
            Self::Correction => "问题修正",
        }
    }
}

/// 单个审批动作。所有版本号均为零基编号。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// 以已读值建立版本 0。
    Baseline {},
    /// 已读值加暂存批次。
    Branch {
        /// 父版本。
        parent: u16,
        /// 变更原因。
        #[serde(deserialize_with = "reason_string")]
        reason: Reason,
    },
    /// 三方预览。
    Preview {
        /// 最近共同祖先。
        base: u16,
        /// 左版本。
        left: u16,
        /// 右版本。
        right: u16,
        /// 第一个变化单元序号。
        offset: u32,
    },
    /// 发起合并。无裁决参数。
    Merge {
        /// 最近共同祖先。
        base: u16,
        /// 左版本。
        left: u16,
        /// 右版本。
        right: u16,
    },
    /// 仅在本机追加还原点。
    Restore {
        /// 当前版本。
        parent: u16,
        /// 目标版本。
        target: u16,
    },
    /// 历史分页。
    History {
        /// 第一个版本号。
        offset: u16,
    },
    /// 保存到人工指定目录。
    Save {},
    /// 校验并重开。
    Open {},
}

// 限定为 JSON 字符串，不接受外部枚举的 {"tuning":null} 对象形式。
fn reason_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Reason, D::Error> {
    let value = String::deserialize(d)?;
    Reason::deserialize(serde::de::value::StringDeserializer::<D::Error>::new(value))
}

/// 请求超出版本、分页或分支约束。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidRequest;

impl std::fmt::Display for InvalidRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MCP_ARGUMENT: 版本、分支或分页参数无效")
    }
}
impl std::error::Error for InvalidRequest {}

impl Request {
    /// 仅校验输入域。存在性和共同祖先由同一份本地历史核对。
    pub fn validate(&self) -> Result<(), InvalidRequest> {
        let valid = match *self {
            Self::Baseline {} | Self::Open {} | Self::Save {} => true,
            Self::Branch { parent, .. } | Self::History { offset: parent } => parent < 1024,
            Self::Restore { parent, target } => parent.max(target) < 1024,
            Self::Preview { offset, .. } if offset >= 1_048_576 => false,
            Self::Preview {
                base, left, right, ..
            }
            | Self::Merge { base, left, right } => {
                base.max(left).max(right) < 1024 && left != right
            }
        };
        valid.then_some(()).ok_or(InvalidRequest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_request_rejects_untrusted_fields_and_out_of_range_numbers() {
        for json in [
            r#"{"op":"baseline","path":"a"}"#,
            r#"{"op":"open","token":"a"}"#,
            r#"{"op":"save","tool":"other"}"#,
            r#"{"op":"merge","base":0,"left":1,"right":2,"choices":[]}"#,
            r#"{"op":"merge","base":0,"left":1,"right":1}"#,
            r#"{"op":"branch","parent":0,"reason":"code()"}"#,
            r#"{"op":"preview","base":0,"left":1,"right":2,"offset":1048576}"#,
            r#"{"op":"history","offset":1024}"#,
            r#"{"op":"restore","parent":1024,"target":0}"#,
            r#"{"op":"history","offset":-1}"#,
            r#"{"op":"open","op":"save"}"#,
            r#"{"op":"branch","parent":0,"reason":{"tuning":null}}"#,
            r#"{"op":"merge","base":0,"left":1,"right":2,"decisions":[{"side":"left"}]}"#,
            r#"{"op":"branch","parent":0,"reason":"tuning","parent":1}"#,
            r#"{"op":"open","directory":"C:/secret"}"#,
            r#"{"op":"history","offset":1.5}"#,
            r#"{"op":"preview","base":0,"left":1,"right":2}"#,
        ] {
            assert!(
                !serde_json::from_str::<Request>(json).is_ok_and(|r| r.validate().is_ok()),
                "{json}"
            );
        }
    }

    #[test]
    fn version_request_round_trips_exactly_one_operation() {
        for raw in [
            r#"{"op":"baseline"}"#,
            r#"{"op":"branch","parent":0,"reason":"tuning"}"#,
            r#"{"op":"branch","parent":1023,"reason":"validation"}"#,
            r#"{"op":"branch","parent":0,"reason":"correction"}"#,
            r#"{"op":"preview","base":0,"left":1,"right":2,"offset":1048575}"#,
            r#"{"op":"merge","base":0,"left":1,"right":2}"#,
            r#"{"op":"restore","parent":1023,"target":0}"#,
            r#"{"op":"history","offset":1023}"#,
            r#"{"op":"save"}"#,
            r#"{"op":"open"}"#,
        ] {
            let request: Request = serde_json::from_str(raw).unwrap();
            assert_eq!(request.validate(), Ok(()));
            assert_eq!(serde_json::to_string(&request).unwrap(), raw);
        }
    }
}
