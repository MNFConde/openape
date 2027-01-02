//! 跨工程绑定引用的边界校验。
use std::collections::BTreeSet;

#[derive(Debug, PartialEq)]
pub(super) enum BindingError {
    Limit(String),
    Syntax(String),
    Duplicate(String),
}

impl From<BindingError> for String {
    fn from(error: BindingError) -> Self {
        let detail = match error {
            BindingError::Limit(msg) | BindingError::Syntax(msg) | BindingError::Duplicate(msg) => {
                msg
            }
        };
        format!("MCP_ARGUMENT: {detail}")
    }
}

pub(super) fn validate_binding_preview_action(
    channels: &str,
    objects: &str,
) -> Result<(), BindingError> {
    validate_map(channels, "通道映射", 64, false, channel)?;
    validate_map(objects, "对象映射", 256, true, reference)
}

fn validate_map<'a, K: Ord>(
    input: &'a str,
    label: &str,
    max: usize,
    show_side: bool,
    parse: impl Fn(&'a str) -> Result<K, FieldError>,
) -> Result<(), BindingError> {
    use BindingError::{Duplicate, Limit, Syntax};
    if input.len() > 16384 {
        return Err(Limit(format!("{label}文本超过 16384 字节上限")));
    }
    if input
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(Syntax(format!("{label}含非法控制字符")));
    }
    let mut seen = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        for item in line
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            let at = |reason: String| Syntax(format!("{label}第 {} 行{reason}", index + 1));
            let (from, to) = pair(item).map_err(|e| at(e.to_string()))?;
            if seen.len() >= max {
                return Err(Limit(format!("{label}超过 {max} 项上限")));
            }
            let field = |s, side: &str| {
                parse(s).map_err(|e| {
                    at(if show_side {
                        format!("{side}{e}")
                    } else {
                        e.to_string()
                    })
                })
            };
            let key = field(from, "源")?;
            field(to, "目标")?;
            if !seen.insert(key) {
                return Err(Duplicate(format!("{label}重复源：{from}")));
            }
        }
    }
    Ok(())
}

enum PairError {
    TooLong,
    MissingSeparator,
    ExtraSeparator,
    MissingSide,
}
impl std::fmt::Display for PairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TooLong => "单项超过 512 字节上限",
            Self::MissingSeparator => "缺少 =",
            Self::ExtraSeparator => "存在多个 =",
            Self::MissingSide => "缺少源或目标",
        })
    }
}
fn pair(item: &str) -> Result<(&str, &str), PairError> {
    if item.len() > 512 {
        return Err(PairError::TooLong);
    }
    let (from, to) = item.split_once('=').ok_or(PairError::MissingSeparator)?;
    if to.contains('=') {
        return Err(PairError::ExtraSeparator);
    }
    let (from, to) = (from.trim(), to.trim());
    if from.is_empty() || to.is_empty() {
        return Err(PairError::MissingSide);
    }
    Ok((from, to))
}

fn channel(value: &str) -> Result<&str, FieldError> {
    if value.is_empty()
        || value.len() > 64
        || value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '/')
    {
        return Err(FieldError::Channel(value.to_owned()));
    }
    Ok(value)
}

enum FieldError {
    Channel(String),
    Object(String),
    Separator(String),
}
impl std::fmt::Display for FieldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Channel(s) => write!(f, "逻辑通道名无效：{s:?}"),
            Self::Object(s) => write!(f, "对象 ID 无效：{s:?}"),
            Self::Separator(s) => write!(f, "对象引用含多余分隔符：{s}"),
        }
    }
}

fn reference(value: &str) -> Result<(&str, &str), FieldError> {
    let (name, object) = value.split_once('/').unwrap_or(("default", value));
    if object.contains('/') {
        return Err(FieldError::Separator(value.to_owned()));
    }
    channel(name)?;
    if object.is_empty()
        || object.trim() != object
        || object.chars().count() > 256
        || object.chars().any(char::is_control)
    {
        return Err(FieldError::Object(object.to_owned()));
    }
    Ok((name, object))
}
