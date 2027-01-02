//! CDFX 差异计算与轴引用归并。
use super::{
    AxisReference, BoxResult, CdfxChange, CdfxDiff, CdfxPair, ExperimentArchive,
    MAX_MANIFEST_BYTES, validation::check_entry_size,
};
use std::collections::{BTreeMap, BTreeSet};

impl CdfxDiff {
    /// 从前后 CDFX 字节计算差异。优先按 `SW-INSTANCE` 的取值提取；
    /// 取值未变化或无法提取时退回逐行比较，避免单位、轴容器等变化被吞掉。
    /// 结果不依赖原始绝对路径，可独立复算。
    pub fn compute(before: &[u8], after: &[u8]) -> Self {
        let before_text = decode_text(before);
        let after_text = decode_text(after);
        let before_entries = xml_instances(&before_text);
        let after_entries = xml_instances(&after_text);
        if !before_entries.is_empty() || !after_entries.is_empty() {
            let symbols: BTreeSet<&String> =
                before_entries.keys().chain(after_entries.keys()).collect();
            let mut changes = Vec::new();
            for symbol in symbols {
                let before_values = before_entries.get(symbol);
                let after_values = after_entries.get(symbol);
                if before_values == after_values {
                    continue;
                }
                changes.push(CdfxChange {
                    symbol: symbol.clone(),
                    before: before_values.map(|values| values.join(", ")),
                    after: after_values.map(|values| values.join(", ")),
                });
            }
            if !changes.is_empty() {
                return Self { changes };
            }
        }
        Self {
            changes: line_diff(&before_text, &after_text),
        }
    }
}

impl CdfxPair {
    /// 校验非空并计算差异。
    pub fn new(before: impl Into<Vec<u8>>, after: impl Into<Vec<u8>>) -> BoxResult<Self> {
        let before = before.into();
        let after = after.into();
        if before.is_empty() || after.is_empty() {
            return Err("前后 CDFX 不能为空".into());
        }
        check_entry_size("CDFX 前文件", &before)?;
        check_entry_size("CDFX 后文件", &after)?;
        let diff = CdfxDiff::compute(&before, &after);
        Ok(Self {
            before,
            after,
            diff,
        })
    }
}

impl ExperimentArchive {
    pub(super) fn merged_axis_references(&self) -> BoxResult<Vec<AxisReference>> {
        let mut merged = Vec::new();
        for reference in &self.axis_references {
            merge_axis_reference(&mut merged, reference.clone());
        }
        if let Some(cdfx) = &self.cdfx {
            for reference in scan_axis_references(&cdfx.before)?
                .into_iter()
                .chain(scan_axis_references(&cdfx.after)?)
            {
                merge_axis_reference(&mut merged, reference);
            }
        }
        merged.sort_by(|left, right| {
            left.owner
                .cmp(&right.owner)
                .then_with(|| left.reference.cmp(&right.reference))
        });
        Ok(merged)
    }
}
pub(super) fn merge_axis_reference(merged: &mut Vec<AxisReference>, record: AxisReference) {
    if let Some(existing) = merged
        .iter_mut()
        .find(|item| item.owner == record.owner && item.reference == record.reference)
    {
        existing.supported = existing.supported && record.supported;
    } else {
        merged.push(record);
    }
}

pub(super) fn scan_axis_references(bytes: &[u8]) -> BoxResult<Vec<AxisReference>> {
    let text = decode_text(bytes);
    let options = roxmltree::ParsingOptions {
        nodes_limit: 2_000_000,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(&text, options)
        .map_err(|error| format!("无法核对 CDFX 轴引用：{error}"))?;
    let mut references = BTreeSet::new();
    let mut remaining = MAX_MANIFEST_BYTES;
    for node in doc
        .descendants()
        .filter(|n| n.has_tag_name("SW-INSTANCE-REF"))
    {
        if !node.ancestors().any(|n| n.has_tag_name("SW-AXIS-CONTS")) {
            continue;
        }
        let owner = node
            .ancestors()
            .find(|n| n.has_tag_name("SW-INSTANCE"))
            .and_then(|instance| instance.children().find(|n| n.has_tag_name("SHORT-NAME")))
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        let value: String = node
            .children()
            .filter(|n| n.is_text())
            .filter_map(|n| n.text())
            .collect();
        let reference = match value.trim() {
            "" => "<未填写引用>",
            name => name,
        };
        // 重复引用只计一次，避免同一长实例名按轴数无限放大。
        if references.insert((owner, reference.to_owned())) {
            remaining = remaining
                .checked_sub((owner.len() + reference.len()) as u64)
                .ok_or("CDFX 轴引用超出归档清单大小限制")?;
        }
    }
    Ok(references
        .into_iter()
        .map(|(owner, reference)| AxisReference::unsupported(owner, reference))
        .collect())
}

fn xml_instances(text: &str) -> BTreeMap<String, Vec<String>> {
    if !text.trim_start().starts_with('<') {
        return BTreeMap::new();
    }
    let mut instances: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut stack: Vec<InstanceFrame> = Vec::new();
    let mut values_stack: Vec<Vec<String>> = Vec::new();
    let mut name_capture: Option<String> = None;
    let mut value_capture: Option<String> = None;
    let mut cursor = 0usize;
    while cursor < text.len() {
        let Some(offset) = text[cursor..].find('<') else {
            let chunk = &text[cursor..];
            if let Some(buffer) = name_capture.as_mut() {
                buffer.push_str(chunk);
            }
            if let Some(buffer) = value_capture.as_mut() {
                buffer.push_str(chunk);
            }
            break;
        };
        let text_end = cursor + offset;
        if text_end > cursor {
            let chunk = &text[cursor..text_end];
            if let Some(buffer) = name_capture.as_mut() {
                buffer.push_str(chunk);
            }
            if let Some(buffer) = value_capture.as_mut() {
                buffer.push_str(chunk);
            }
        }
        if text[text_end..].starts_with("<!--") {
            cursor = text[text_end..]
                .find("-->")
                .map_or(text.len(), |end| text_end + end + 3);
            continue;
        }
        if text[text_end..].starts_with("<![CDATA[") {
            let content_start = text_end + "<![CDATA[".len();
            let Some(end_rel) = text[content_start..].find("]]>") else {
                break;
            };
            let content = &text[content_start..content_start + end_rel];
            if let Some(buffer) = name_capture.as_mut() {
                buffer.push_str(content);
            }
            if let Some(buffer) = value_capture.as_mut() {
                buffer.push_str(content);
            }
            cursor = content_start + end_rel + 3;
            continue;
        }
        let Some(tag_end_rel) = text[text_end..].find('>') else {
            break;
        };
        let tag_end = text_end + tag_end_rel + 1;
        let raw = &text[text_end + 1..tag_end - 1];
        let raw_trimmed = raw.trim();
        cursor = tag_end;
        if raw_trimmed.starts_with('?') || raw_trimmed.starts_with('!') {
            continue;
        }
        if let Some(name) = raw_trimmed.strip_prefix('/') {
            let name = name.trim();
            if name == "SHORT-NAME" {
                if let Some(buffer) = name_capture.take() {
                    let value = decode_entities(buffer.trim());
                    if stack.len() >= 2 && stack[stack.len() - 2].tag == "SW-INSTANCE" {
                        let index = stack.len() - 2;
                        stack[index].name = Some(value);
                    }
                }
            } else if matches!(name, "V" | "VT") {
                if let Some(buffer) = value_capture.take() {
                    let value = decode_entities(buffer.trim());
                    if let Some(values) = values_stack.last_mut()
                        && !value.is_empty()
                    {
                        values.push(value);
                    }
                }
            } else if name == "SW-VALUES-PHYS"
                && let Some(values) = values_stack.pop()
            {
                let path = stack
                    .iter()
                    .filter(|frame| frame.tag == "SW-INSTANCE")
                    .filter_map(|frame| frame.name.as_deref())
                    .collect::<Vec<_>>()
                    .join(".");
                if !path.is_empty() && !values.is_empty() {
                    instances.entry(path).or_insert(values);
                }
            }
            if let Some(index) = stack.iter().rposition(|frame| frame.tag == name) {
                stack.truncate(index);
            }
            continue;
        }
        let self_closing = raw_trimmed.ends_with('/');
        let tag_content = raw_trimmed.trim_end_matches('/').trim();
        let tag = tag_content
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned();
        if tag.is_empty() {
            continue;
        }
        if !self_closing {
            if tag == "SHORT-NAME" {
                name_capture = Some(String::new());
            } else if matches!(tag.as_str(), "V" | "VT") && !values_stack.is_empty() {
                value_capture = Some(String::new());
            } else if tag == "SW-VALUES-PHYS" {
                values_stack.push(Vec::new());
            }
            stack.push(InstanceFrame { tag, name: None });
        }
    }
    instances
}

struct InstanceFrame {
    tag: String,
    name: Option<String>,
}

fn line_diff(before: &str, after: &str) -> Vec<CdfxChange> {
    let before_lines: Vec<&str> = before.lines().collect();
    let after_lines: Vec<&str> = after.lines().collect();
    let count = before_lines.len().max(after_lines.len());
    let mut changes = Vec::new();
    for index in 0..count {
        let before_line = before_lines.get(index).copied();
        let after_line = after_lines.get(index).copied();
        if before_line == after_line {
            continue;
        }
        changes.push(CdfxChange {
            symbol: format!("line {}", index + 1),
            before: before_line.map(ToOwned::to_owned),
            after: after_line.map(ToOwned::to_owned),
        });
    }
    changes
}

fn decode_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().map(|&byte| char::from(byte)).collect(),
    }
}

fn decode_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}
