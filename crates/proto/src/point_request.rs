//! 标定面板内的工作点与本地草稿请求。序号均从零开始，绑定不接受自由文本。
use serde::{Deserialize, Deserializer, Serialize};

/// 已读标定表和当前页选量均按审批时的顺序解释。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// 读取绑定和最新位置。
    Query {
        /// 目标表。
        sheet: u8,
    },
    /// 绑定当前页信号与同一网格的物理轴。
    Bind {
        /// 目标表。
        sheet: u8,
        /// 横轴信号。
        x: u8,
        /// 纵轴信号，Map 必填。
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        y: Option<u8>,
        /// 横轴表。
        x_axis: u8,
        /// 纵轴表，Map 必填。
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        y_axis: Option<u8>,
    },
    /// 预览选区物理插值。
    Interpolate {
        /// 目标表。
        sheet: u8,
    },
    /// 预览选区平滑。
    Smooth {
        /// 目标表。
        sheet: u8,
    },
    /// 仅更新网格草稿。
    Apply {
        /// 目标表。
        sheet: u8,
    },
    /// 撤销最近的工作点批次。
    Undo {
        /// 目标表。
        sheet: u8,
    },
}

fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    u8::deserialize(d).map(Some)
}

/// 请求字段之间不兼容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidBinding;
impl std::fmt::Display for InvalidBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MCP_ARGUMENT: 工作点信号或物理轴不匹配")
    }
}
impl std::error::Error for InvalidBinding {}
impl Request {
    /// 目标表序号。
    pub fn sheet(&self) -> u8 {
        match *self {
            Self::Bind { sheet, .. }
            | Self::Query { sheet }
            | Self::Interpolate { sheet }
            | Self::Smooth { sheet }
            | Self::Apply { sheet }
            | Self::Undo { sheet } => sheet,
        }
    }
    /// 校验组合约束。运行时还需核对页、表、信号、选区和版本。
    pub fn validate(&self) -> Result<(), InvalidBinding> {
        if let Self::Bind {
            sheet,
            x,
            y,
            x_axis,
            y_axis,
        } = *self
            && (sheet == x_axis
                || y_axis == Some(sheet)
                || y == Some(x)
                || y.is_some() != y_axis.is_some())
        {
            return Err(InvalidBinding);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn point_request_rejects_extra_and_invalid_fields() {
        for raw in [
            r#"{"op":"query","sheet":0,"tool":"x"}"#,
            r#"{"op":"apply","sheet":256}"#,
            r#"{"op":"undo","sheet":-1}"#,
            r#"{"op":"write","sheet":0}"#,
            r#"{"op":"bind","sheet":0,"x":"../a","x_axis":1}"#,
            r#"{"op":"bind","sheet":0,"x":0,"x_axis":1,"y":null}"#,
            r#"{"op":"smooth","sheet":1,"token":"secret"}"#,
        ] {
            assert!(serde_json::from_str::<Request>(raw).is_err(), "{raw}")
        }
        for (y, y_axis, x_axis) in [
            (Some(1), None, 1),
            (None, Some(2), 1),
            (Some(0), Some(2), 1),
            (None, None, 0),
        ] {
            assert!(
                Request::Bind {
                    sheet: 0,
                    x: 0,
                    y,
                    x_axis,
                    y_axis
                }
                .validate()
                .is_err()
            )
        }
    }
    #[test]
    fn point_request_roundtrip() {
        for op in ["query", "smooth", "interpolate", "undo", "apply", "bind"] {
            let mut input = serde_json::json!({"op":op,"sheet":0});
            if op == "bind" {
                input["x"] = 0.into();
                input["x_axis"] = 1.into();
            }
            let r: Request = serde_json::from_value(input.clone()).unwrap();
            r.validate().unwrap();
            assert_eq!(r.sheet(), 0);
            assert_eq!(serde_json::to_value(r).unwrap(), input)
        }
    }
}
