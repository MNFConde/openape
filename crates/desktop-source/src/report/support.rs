//! 报告渲染共用的文本、单位与转义辅助。

use std::fmt::Write as _;

pub(super) fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return "缺测".to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let magnitude = value.abs();
    if !(1e-4..1e6).contains(&magnitude) {
        return format!("{value:.3e}");
    }
    let formatted = format!("{value:.6}");
    formatted
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

pub(super) fn format_signed(value: f64) -> String {
    let formatted = format_number(value);
    if value > 0.0 {
        format!("+{formatted}")
    } else {
        formatted
    }
}

pub(super) fn format_percent(value: f64) -> String {
    format!("{:.1}%", value * 100.0)
}

pub(super) fn format_seconds(time_us: u64) -> String {
    format_number(time_us as f64 / 1_000_000.0)
}

pub(super) fn format_time_range(first: Option<u64>, last: Option<u64>) -> String {
    match (first, last) {
        (Some(first), Some(last)) => {
            format!("{}–{} s", format_seconds(first), format_seconds(last))
        }
        _ => "—".to_owned(),
    }
}

pub(super) fn unit_or_undeclared(unit: &str) -> String {
    if unit.trim().is_empty() {
        "未声明".to_owned()
    } else {
        unit.to_owned()
    }
}

pub(super) fn axis_label(name: &str, unit: &str) -> String {
    format!("{name} [{}]", unit_or_undeclared(unit))
}

pub(super) fn html_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

pub(super) fn csv_field(text: &str) -> String {
    if text
        .chars()
        .any(|character| matches!(character, ',' | '"' | '\n' | '\r'))
    {
        let mut quoted = String::with_capacity(text.len() + 2);
        quoted.push('"');
        for character in text.chars() {
            if character == '"' {
                quoted.push('"');
            }
            quoted.push(character);
        }
        quoted.push('"');
        quoted
    } else {
        text.to_owned()
    }
}

/// CSV 文本单元格：中和电子表格公式前导符，再按 CSV 规则转义。
pub(super) fn csv_text_field(text: &str) -> String {
    let trimmed = text.trim_start();
    let formula_prefix = matches!(text.chars().next(), Some('\t' | '\r' | '\n'))
        || matches!(
            trimmed.chars().next(),
            Some('=' | '+' | '-' | '@' | '\t' | '\r' | '\n')
        );
    if formula_prefix {
        let mut neutralized = String::with_capacity(text.len() + 1);
        neutralized.push('\'');
        neutralized.push_str(text);
        csv_field(&neutralized)
    } else {
        csv_field(text)
    }
}

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// 把常见中文标签和全角符号换成栅格/PDF 可读的文本；保留拉丁单位和常用符号。
pub(super) fn normalize_readable(text: &str) -> String {
    let mut normalized = text.to_owned();
    for (from, to) in [
        ("回放离线分析报告", "Replay Offline Analysis Report"),
        ("离线分析报告", "Offline Analysis Report"),
        ("回放分析报告", "Replay Analysis Report"),
        ("通道统计与缺测", "Channel Statistics and Missing"),
        ("样本总数", "Total Samples"),
        ("有效样本", "Valid Samples"),
        ("缺测样本", "Missing Samples"),
        ("总覆盖率", "Total Coverage"),
        ("事件标记", "Event Markers"),
        ("导出文件", "Exported Files"),
        ("没有可显示的图表", "no charts to display"),
        ("没有录制数据", "no recording data"),
        ("无有效样本", "no valid samples"),
        ("未渲染：输入数据无效", "not rendered: invalid input data"),
        ("输入数据无效", "invalid input data"),
        ("缺测说明", "missing data note"),
        ("坐标轴为空", "empty axis"),
        ("网格行数与 Y 轴长度不一致", "grid rows do not match Y axis"),
        (
            "网格列数与 X 轴长度不一致",
            "grid columns do not match X axis",
        ),
        ("坐标轴必须严格递增", "axis must be strictly increasing"),
        ("输入包含非有限数值", "input contains non-finite values"),
        ("对比坐标轴为空", "comparison axis is empty"),
        (
            "对比坐标轴必须严格递增",
            "comparison axis must be strictly increasing",
        ),
        (
            "对比网格维度与坐标轴不一致",
            "comparison grid shape mismatch",
        ),
        ("覆盖分箱边界不足", "coverage edges are too short"),
        (
            "覆盖分箱边界必须严格递增",
            "coverage edges must be strictly increasing",
        ),
        (
            "覆盖计数与分箱边界不一致",
            "coverage counts do not match edges",
        ),
        ("录制均值对比", "recording mean comparison"),
        (
            "不同单位不能共用同一纵轴",
            "different units cannot share one value axis",
        ),
        ("请按单位拆分叠加", "split overlays by unit"),
        ("原始时标曲线", "original-time curve"),
        ("原始时标叠加", "original-time overlay"),
        ("首点对齐叠加", "first-point aligned overlay"),
        ("事件对齐叠加", "event-aligned overlay"),
        ("原始时标配对", "original-time pairing"),
        ("首点对齐配对", "first-point aligned pairing"),
        ("事件对齐配对", "event-aligned pairing"),
        ("原始时标", "original time"),
        ("对齐坐标", "aligned coordinate"),
        ("各录制未重定零", "each recording not re-zeroed"),
        ("各录制首点=0", "each recording first point = 0"),
        ("首点对齐", "first-point aligned"),
        ("事件对齐", "event-aligned"),
        ("未命名事件", "unnamed event"),
        ("配对坐标", "pairing coordinate"),
        ("配对", "paired"),
        ("每对计 2 点", "2 points per pair"),
        ("未配对", "unpaired"),
        ("全部", "all"),
        ("类型", "type"),
        ("原因", "cause"),
        ("多录制按时间叠加", "multi-recording time overlay"),
        ("多录制按事件叠加", "multi-recording event overlay"),
        ("多录制对齐叠加", "multi-recording overlay"),
        ("多录制", "multi-recording"),
        ("时间叠加", "time overlay"),
        ("直方图", "histogram"),
        ("箱线图", "box plot"),
        ("散点", "scatter"),
        ("工况覆盖", "condition coverage"),
        ("离线回放", "offline replay"),
        ("未指定车辆", "unspecified vehicle"),
        ("Map 热力图", "map heatmap"),
        ("Map 等高线", "map contours"),
        ("Map 三维图", "map 3d surface"),
        ("热力图", "heatmap"),
        ("等高线", "contours"),
        ("三维图", "3d surface"),
        ("按时间", "by time"),
        ("按起点", "by start"),
        ("按事件", "by event"),
        ("缺测单元", "missing cells"),
        ("断线阈值", "gap threshold"),
        ("时间缺口", "time gaps"),
        ("覆盖率", "coverage"),
        ("值单位", "value unit"),
        ("无有效", "no valid"),
        ("缺测", "missing"),
        ("有效", "valid"),
        ("分箱", "bins"),
        ("分组", "groups"),
        ("频数", "count"),
        ("单位", "unit"),
        ("未声明", "undeclared"),
        ("样本", "samples"),
        ("变化", "changed"),
        ("平均", "mean"),
        ("最大", "max"),
        ("范围", "range"),
        ("中位数", "median"),
        ("标准差", "std dev"),
        ("层级", "levels"),
        ("线段", "segments"),
        ("单元", "cells"),
        ("占用", "occupied"),
        ("跳过", "skipped"),
        ("顶点", "points"),
        ("曲面", "faces"),
        ("通道", "channels"),
        ("对齐", "alignment"),
        ("标定", "calibration"),
        ("事件", "event"),
        ("暂停", "pause"),
        ("恢复", "resume"),
        ("时间", "time"),
        ("其余", "other"),
        ("项", "items"),
        ("报告", "report"),
        ("摄氏度", "°C"),
        ("千米/小时", "km/h"),
        ("公里/小时", "km/h"),
        ("米/秒", "m/s"),
        ("转/分", "rpm"),
        ("转每分", "rpm"),
        ("弧度/秒", "rad/s"),
        ("度/秒", "deg/s"),
        ("牛·米", "Nm"),
        ("牛米", "Nm"),
        ("牛顿米", "Nm"),
        ("毫秒", "ms"),
        ("微秒", "us"),
        ("伏特", "V"),
        ("安培", "A"),
        ("欧姆", "Ohm"),
        ("千瓦时", "kWh"),
        ("千瓦", "kW"),
        ("瓦特", "W"),
        ("兆帕", "MPa"),
        ("千帕", "kPa"),
        ("百分比", "%"),
        ("℃", "°C"),
        ("μ", "µ"),
        ("Ω", "Ohm"),
        ("％", "%"),
        ("（", "("),
        ("）", ")"),
        ("：", ":"),
        (" · ", " - "),
        ("·", "."),
        ("／", "/"),
        ("→", "->"),
        ("←", "<-"),
        ("–", "-"),
        ("—", "-"),
        ("…", "..."),
    ] {
        if normalized.contains(from) {
            normalized = normalized.replace(from, to);
        }
    }
    normalized
}

/// PNG 栅格使用 5x7 位图字体，仅保留 ASCII 与常用单位符号。
pub(super) fn ascii_text(text: &str) -> String {
    let normalized = normalize_readable(text);
    let mut result = String::with_capacity(normalized.len());
    for character in normalized.chars() {
        match character {
            '\n' | '\r' | '\t' => result.push(' '),
            '°' | 'µ' | '±' | '×' | 'Δ' => result.push(character),
            character if character.is_ascii() && !character.is_control() => result.push(character),
            _ => result.push('?'),
        }
    }
    result
}

/// PDF 内置 Helvetica/WinAnsi 可读文本；不支持的字符降级为 `?`，并保留常用符号。
pub(super) fn pdf_string(text: &str) -> Vec<u8> {
    let normalized = normalize_readable(text);
    let mut bytes = Vec::with_capacity(normalized.len());
    for character in normalized.chars() {
        match character {
            '\n' | '\r' | '\t' => bytes.push(b' '),
            '\\' => bytes.extend_from_slice(b"\\\\"),
            '(' => bytes.extend_from_slice(b"\\("),
            ')' => bytes.extend_from_slice(b"\\)"),
            '°' => bytes.push(0xb0),
            'µ' => bytes.push(0xb5),
            '±' => bytes.push(0xb1),
            '×' => bytes.push(0xd7),
            '÷' => bytes.push(0xf7),
            '©' => bytes.push(0xa9),
            'Δ' => bytes.push(b'd'),
            character if (' '..='~').contains(&character) => bytes.push(character as u8),
            character if ('\u{00a0}'..='\u{00ff}').contains(&character) => {
                bytes.push(character as u8);
            }
            _ => bytes.push(b'?'),
        }
    }
    bytes
}

pub(super) fn pdf_utf16_hex(text: &str) -> String {
    let mut hex = String::with_capacity(6 + text.len() * 4);
    hex.push_str("<FEFF");
    for unit in text.encode_utf16() {
        let _ = write!(&mut hex, "{unit:04X}");
    }
    hex.push('>');
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_csv_html_and_keeps_units_readable() {
        assert_eq!(html_escape("a<&\"'"), "a&lt;&amp;&quot;&#39;");
        assert_eq!(csv_field("rpm,°C"), "\"rpm,°C\"");
        assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_field("-1.25"), "-1.25");
        assert_eq!(csv_text_field("=SUM(A1:A2)"), "'=SUM(A1:A2)");
        assert_eq!(csv_text_field("+cmd"), "'+cmd");
        assert_eq!(csv_text_field("-cmd"), "'-cmd");
        assert_eq!(csv_text_field("@cmd"), "'@cmd");
        assert_eq!(csv_text_field("  =1+1"), "'  =1+1");
        assert_eq!(csv_text_field("\t=1+1"), "'\t=1+1");
        assert_eq!(csv_text_field("a,b"), "\"a,b\"");
        assert_eq!(unit_or_undeclared(""), "未声明");
        assert_eq!(axis_label("转速", "rpm"), "转速 [rpm]");
        assert_eq!(ascii_text("℃"), "°C");
        assert_eq!(pdf_string("°C"), vec![0xb0, b'C']);
    }
}

#[cfg(test)]
mod format_tests;
