//! 在内存中生成脱敏副本。无法安全解析的报告拒绝导出。
use super::{
    ArchiveFile, BoxResult, ExperimentArchive, ExperimentEvent, ExperimentInfo, REDACTED,
    Redaction, Role,
};
use serde_json::Value;
use std::path::Path;

const REDACTION_KEYS: &[&str] = &[
    "vin",
    "serial",
    "device_serial",
    "token",
    "secret",
    "password",
    "passwd",
    "credential",
    "authorization",
    "cookie",
    "x-openape-lease",
    "x-openape-interaction",
];

impl Redaction {
    /// 默认脱敏策略。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一个需要替换的秘密文本。
    pub fn secret(mut self, secret: impl Into<String>) -> Self {
        self.secrets.push(secret.into());
        self
    }

    fn ordered_secrets(&self) -> Vec<String> {
        let mut secrets: Vec<String> = self
            .secrets
            .iter()
            .filter(|secret| !secret.is_empty() && secret.as_str() != REDACTED)
            .cloned()
            .collect();
        secrets.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
        secrets.dedup();
        secrets
    }
}

impl ExperimentInfo {
    fn redacted(&self, policy: &Redaction) -> Self {
        Self {
            vehicle: redact_text(&self.vehicle, policy),
            condition: redact_text(&self.condition, policy),
            batch: redact_text(&self.batch, policy),
            experiment_id: redact_text(&self.experiment_id, policy),
            started_at_unix_ms: self.started_at_unix_ms,
            finished_at_unix_ms: self.finished_at_unix_ms,
            software_version: redact_text(&self.software_version, policy),
            versions: self
                .versions
                .iter()
                .map(|(name, version)| (name.clone(), redact_text(version, policy)))
                .collect(),
            vin: self.vin.as_ref().map(|_| REDACTED.to_owned()),
            device_serial: self.device_serial.as_ref().map(|_| REDACTED.to_owned()),
            operator: self.operator.as_ref().map(|_| REDACTED.to_owned()),
        }
    }
}
impl ExperimentEvent {
    fn redacted(&self, policy: &Redaction) -> Self {
        Self {
            time_us: self.time_us,
            kind: redact_text(&self.kind, policy),
            source: redact_text(&self.source, policy),
            target: redact_text(&self.target, policy),
            detail: redact_text(&self.detail, policy),
            before: self.before.as_ref().map(|text| redact_text(text, policy)),
            after: self.after.as_ref().map(|text| redact_text(text, policy)),
        }
    }
}
impl ExperimentArchive {
    /// 返回脱敏副本，不修改原归档。MF4、CDFX 与工程依赖保持原样，
    /// 试验敏感字段、事件、脚本、审计与报告按策略脱敏。
    ///
    /// 报告格式无法保证完整脱敏时返回错误，不生成带泄漏风险的副本。
    pub fn redacted(&self, policy: &Redaction) -> BoxResult<Self> {
        let mut files = Vec::with_capacity(self.files.len());
        for file in &self.files {
            let bytes = match file.role {
                Role::Audit => redact_audit(&file.bytes, policy),
                Role::Script => redact_document(&file.bytes, policy),
                Role::Report => redact_report(&file.path, &file.bytes, policy)?,
                _ => file.bytes.clone(),
            };
            files.push(ArchiveFile {
                path: file.path.clone(),
                role: file.role,
                bytes,
                kind: file.kind,
            });
        }
        Ok(Self {
            info: self.info.redacted(policy),
            events: self
                .events
                .iter()
                .map(|event| event.redacted(policy))
                .collect(),
            axis_references: self.axis_references.clone(),
            redacted: true,
            files,
            cdfx: self.cdfx.clone(),
            kind: self.kind,
        })
    }
}
fn redact_text(text: &str, policy: &Redaction) -> String {
    let mut out = text.to_owned();
    for secret in policy.ordered_secrets() {
        out = out.replace(&secret, REDACTED);
    }
    out
}

fn redact_audit(bytes: &[u8], policy: &Redaction) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return bytes.to_vec();
    };
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        let has_newline = line.ends_with('\n');
        let body = line.strip_suffix('\n').unwrap_or(line);
        let body = body.strip_suffix('\r').unwrap_or(body);
        if body.trim().is_empty() {
            out.push_str(body);
        } else if let Ok(mut value) = serde_json::from_str::<Value>(body) {
            redact_json_value(&mut value, policy);
            if let Ok(serialized) = serde_json::to_string(&value) {
                out.push_str(&serialized);
            } else {
                out.push_str(&redact_text(body, policy));
            }
        } else {
            out.push_str(&redact_text(body, policy));
        }
        if has_newline {
            out.push('\n');
        }
    }
    out.into_bytes()
}

fn redact_document(bytes: &[u8], policy: &Redaction) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return bytes.to_vec();
    };
    let trimmed = text.trim_start();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(mut value) = serde_json::from_str::<Value>(text)
    {
        redact_json_value(&mut value, policy);
        if let Ok(serialized) = serde_json::to_string_pretty(&value) {
            return serialized.into_bytes();
        }
    }
    redact_text(text, policy).into_bytes()
}

fn report_extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn binary_report_format(extension: &str) -> Option<&'static str> {
    match extension {
        "png" => Some("PNG 二进制格式"),
        "pdf" => Some("PDF 二进制格式"),
        "jpg" | "jpeg" => Some("JPEG 二进制格式"),
        "gif" => Some("GIF 二进制格式"),
        "bmp" => Some("BMP 二进制格式"),
        "webp" => Some("WebP 二进制格式"),
        "tif" | "tiff" => Some("TIFF 二进制格式"),
        "ico" => Some("ICO 二进制格式"),
        "zip" => Some("ZIP 压缩格式"),
        "gz" | "gzip" => Some("GZIP 压缩格式"),
        "xz" => Some("XZ 压缩格式"),
        "bz2" => Some("BZIP2 压缩格式"),
        "7z" => Some("7Z 压缩格式"),
        "zst" => Some("ZSTD 压缩格式"),
        "docx" | "xlsx" | "pptx" => Some("OOXML 压缩包"),
        "odt" | "ods" | "odp" => Some("OpenDocument 压缩包"),
        "doc" | "xls" | "ppt" => Some("Office 二进制格式"),
        "bin" => Some("未知二进制格式"),
        _ => None,
    }
}

fn binary_report_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"%PDF-") {
        return Some("PDF");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("PNG");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Some("JPEG");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("GIF");
    }
    if bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
    {
        return Some("ZIP");
    }
    if bytes.starts_with(b"\x1f\x8b") {
        return Some("GZIP");
    }
    if bytes.starts_with(b"\x7fELF") {
        return Some("ELF");
    }
    if bytes.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") {
        return Some("OLE");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]) {
        return Some("WebP");
    }
    None
}

fn report_text<'a>(path: &str, bytes: &'a [u8]) -> BoxResult<&'a str> {
    if bytes.contains(&0) {
        return Err(format!(
            "报告 {path} 含 NUL 字节，疑似二进制内容，无法保证脱敏，已拒绝生成脱敏副本"
        ));
    }
    std::str::from_utf8(bytes)
        .map_err(|_| format!("报告 {path} 不是有效的 UTF-8 文本，无法保证脱敏，已拒绝生成脱敏副本"))
}

fn redact_report(path: &str, bytes: &[u8], policy: &Redaction) -> BoxResult<Vec<u8>> {
    let extension = report_extension(path);
    if extension.is_empty() {
        return Err(format!(
            "报告 {path} 无扩展名，无法保证脱敏，已拒绝生成脱敏副本"
        ));
    }
    if let Some(format) = binary_report_format(&extension) {
        return Err(format!(
            "报告 {path} 为 {format}，无法保证脱敏，已拒绝生成脱敏副本"
        ));
    }
    if let Some(format) = binary_report_magic(bytes) {
        return Err(format!(
            "报告 {path} 内容为 {format} 二进制格式，无法保证脱敏，已拒绝生成脱敏副本"
        ));
    }
    if matches!(extension.as_str(), "html" | "htm" | "svg" | "xml") {
        return Err(format!(
            "报告 {path} 为标记格式，可能包含实体转义或内联资源，当前无法保证完整脱敏，已拒绝生成脱敏副本"
        ));
    }
    match extension.as_str() {
        "md" | "markdown" | "txt" | "log" => {
            let text = report_text(path, bytes)?;
            Ok(redact_text(text, policy).into_bytes())
        }
        "json" => {
            let text = report_text(path, bytes)?;
            redact_json_report(path, text, policy)
        }
        "csv" => {
            let text = report_text(path, bytes)?;
            redact_csv_report(path, text, policy)
        }
        _ => Err(format!(
            "报告 {path} 的格式无法保证完整脱敏，已拒绝生成脱敏副本；仅支持纯文本、JSON 与 CSV 报告"
        )),
    }
}

fn redact_json_report(path: &str, text: &str, policy: &Redaction) -> BoxResult<Vec<u8>> {
    let mut value: Value = serde_json::from_str(text)
        .map_err(|error| format!("报告 {path} 不是有效 JSON，无法保证脱敏：{error}"))?;
    redact_json_value(&mut value, policy);
    let serialized = serde_json::to_string_pretty(&value)
        .map_err(|error| format!("报告 {path} 脱敏后序列化失败：{error}"))?;
    Ok(serialized.into_bytes())
}

fn redact_csv_report(path: &str, text: &str, policy: &Redaction) -> BoxResult<Vec<u8>> {
    let (bom, text) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let mut output = String::with_capacity(text.len() + bom.len());
    output.push_str(bom);
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    let mut field_started = false;
    let mut after_quote = false;
    while let Some(character) = chars.next() {
        if quoted {
            if character == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                    after_quote = true;
                }
            } else {
                field.push(character);
            }
            continue;
        }
        let separator = match character {
            ',' => ",",
            '\r' if chars.peek() == Some(&'\n') => {
                chars.next();
                "\r\n"
            }
            '\r' => "\r",
            '\n' => "\n",
            _ if after_quote => {
                return Err(format!(
                    "报告 {path} 的 CSV 引号后存在非法字符，无法保证脱敏"
                ));
            }
            '"' if !field_started => {
                quoted = true;
                field_started = true;
                continue;
            }
            '"' => return Err(format!("报告 {path} 的 CSV 未转义引号非法，无法保证脱敏")),
            _ => {
                field.push(character);
                field_started = true;
                continue;
            }
        };
        write_csv_field(&mut output, &redact_text(&field, policy), after_quote);
        output.push_str(separator);
        field.clear();
        field_started = false;
        after_quote = false;
    }
    if quoted {
        return Err(format!("报告 {path} 的 CSV 引号未闭合，无法保证脱敏"));
    }
    if after_quote || field_started || text.ends_with(',') {
        write_csv_field(&mut output, &redact_text(&field, policy), after_quote);
    }
    Ok(output.into_bytes())
}

fn write_csv_field(output: &mut String, field: &str, was_quoted: bool) {
    // 单列空值若写成空串，读回时可能少一条记录。
    if (field.is_empty() && was_quoted)
        || field
            .chars()
            .any(|character| matches!(character, ',' | '"' | '\n' | '\r'))
    {
        output.push('"');
        for character in field.chars() {
            if character == '"' {
                output.push('"');
            }
            output.push(character);
        }
        output.push('"');
    } else {
        output.push_str(field);
    }
}

fn redact_json_value(value: &mut Value, policy: &Redaction) {
    match value {
        Value::Object(object) => {
            let original = std::mem::take(object);
            let mut redacted = serde_json::Map::with_capacity(original.len());
            for (key, mut child) in original {
                let sensitive = is_sensitive_key(&key);
                let redacted_key = redact_text(&key, policy);
                if sensitive {
                    child = Value::String(REDACTED.to_owned());
                } else {
                    redact_json_value(&mut child, policy);
                }
                let mut unique_key = redacted_key.clone();
                let mut suffix = 1usize;
                while redacted.contains_key(&unique_key) {
                    unique_key = format!("{redacted_key}#{suffix}");
                    suffix += 1;
                }
                redacted.insert(unique_key, child);
            }
            *object = redacted;
        }
        Value::Array(items) => {
            for item in items {
                redact_json_value(item, policy);
            }
        }
        Value::String(text) => *text = redact_text(text, policy),
        _ => {}
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    REDACTION_KEYS.contains(&lower.as_str())
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("credential")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_and_placeholder_secrets_are_ignored() {
        let policy = Redaction::new().secret("").secret(REDACTED);
        assert!(policy.ordered_secrets().is_empty());
    }

    #[test]
    fn json_scripts_with_leading_space_are_redacted_by_key() {
        let bytes = redact_document(br#"  {"token":"keep"}"#, &Redaction::new());
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains(REDACTED), "{text}");
        assert!(!text.contains("keep"), "{text}");
    }

    #[test]
    fn binary_magic_detects_every_signature_and_webp_boundary() {
        for bytes in [
            &b"GIF87a"[..],
            &b"GIF89a"[..],
            &b"PK\x03\x04"[..],
            &b"PK\x05\x06"[..],
            &b"PK\x07\x08"[..],
            &b"RIFFxxxxWEBP"[..],
        ] {
            assert!(binary_report_magic(bytes).is_some(), "{bytes:?}");
        }
        assert_eq!(binary_report_magic(b"GIF87a"), Some("GIF"));
        assert_eq!(binary_report_magic(b"GIF89a"), Some("GIF"));
        for bytes in [&b"PK\x03\x04"[..], &b"PK\x05\x06"[..], &b"PK\x07\x08"[..]] {
            assert_eq!(binary_report_magic(bytes), Some("ZIP"), "{bytes:?}");
        }
        assert_eq!(binary_report_magic(b"RIFFxxxxWEBP"), Some("WebP"));
        assert_eq!(binary_report_magic(b"RIFFxxxxNOPE"), None);
        assert_eq!(binary_report_magic(b"XXXXxxxxWEBP"), None);
    }

    #[test]
    fn report_text_and_csv_accept_empty_bom_and_reject_nul() {
        let error = report_text("report.md", b"ok\0text").unwrap_err();
        assert!(error.contains("NUL"), "{error}");
        let bytes = redact_csv_report("report.csv", "\u{feff}", &Redaction::new()).unwrap();
        assert_eq!(bytes, "\u{feff}".as_bytes());
    }

    #[test]
    fn csv_state_machine_rejects_bad_quotes_and_keeps_unquoted_tail() {
        assert_eq!(
            redact_csv_report("report.csv", "\"quoted\"\n", &Redaction::new()).unwrap(),
            b"quoted\n"
        );
        let error = redact_csv_report("report.csv", "\"a\"x", &Redaction::new()).unwrap_err();
        assert!(error.contains("引号后存在非法字符"), "{error}");
        assert_eq!(
            redact_csv_report("report.csv", "\"a\"\n\"b\"\n", &Redaction::new()).unwrap(),
            b"a\nb\n"
        );
        assert_eq!(
            redact_csv_report("report.csv", "a,\"b\"\n", &Redaction::new()).unwrap(),
            b"a,b\n"
        );
        let error = redact_csv_report("report.csv", "a\"b", &Redaction::new()).unwrap_err();
        assert!(error.contains("未转义引号"), "{error}");
        assert_eq!(
            redact_csv_report("report.csv", "a", &Redaction::new()).unwrap(),
            b"a"
        );
    }

    #[test]
    fn csv_redaction_preserves_bom_empty_cells_multiline_quotes_and_trailing_columns() {
        let csv = "\u{feff}a,,c,\r\n,\"a,\\b\n\"\"secret\"\"\",,\r\n,,";
        let expected = csv.replace("secret", REDACTED);
        assert_eq!(
            redact_csv_report("report.csv", csv, &Redaction::new().secret("secret")).unwrap(),
            expected.as_bytes()
        );
    }

    #[test]
    fn csv_redaction_keeps_empty_quoted_records_and_cr_boundaries() {
        for input in [
            "\"\"",
            "\u{feff}\"\"",
            "a\n\"\"",
            "\"\"\r\n",
            "a\rb\r",
            "\"a\rb\"\rc\r",
        ] {
            let bytes = redact_csv_report("report.csv", input, &Redaction::new()).unwrap();
            assert_eq!(bytes, input.as_bytes(), "{input:?}");
        }
    }

    #[test]
    fn every_sensitive_key_clause_redacts_its_own_marker() {
        let mut value = json!({
            "vin": "vin-value",
            "x_token": "token-value",
            "my_secret": "secret-value",
            "my_password": "password-value",
            "my_passwd": "passwd-value",
            "safe": "visible",
        });
        redact_json_value(&mut value, &Redaction::new());
        for key in ["vin", "x_token", "my_secret", "my_password", "my_passwd"] {
            assert_eq!(value[key].as_str(), Some(REDACTED), "{key}: {value}");
        }
        assert_eq!(value["safe"].as_str(), Some("visible"));
    }
}
