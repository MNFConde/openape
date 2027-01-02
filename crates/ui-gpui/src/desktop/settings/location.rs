use super::ConfigIssue;
const TOP_LEVEL_FIELDS: [&str; 17] = [
    "schema_version",
    "channel",
    "replay",
    "xcp_udp",
    "xcp_udp_headered",
    "xcp_udp_global_ctr",
    "dto_header",
    "socketcand",
    "socketcand_channel",
    "tx_id",
    "rx_id",
    "daq_event",
    "address_extension",
    "daq_timestamp",
    "a2l",
    "dbc",
    "elf",
];

const ADAPTER_KEYS: [&str; 5] = [
    "source_id",
    "timeout_ms",
    "reconnect_attempts",
    "reconnect_delay_ms",
    "fields",
];

const ADAPTER_FIELD_KEYS: [&str; 12] = [
    "id",
    "can_id",
    "extended",
    "frame_len",
    "start_bit",
    "width",
    "endian",
    "signed",
    "scale",
    "offset",
    "mux_id",
    "mux_value",
];

const CONFIG_FIELDS: [&str; 35] = [
    "reconnect_delay_ms",
    "reconnect_attempts",
    "socketcand_channel",
    "address_extension",
    "xcp_udp_headered",
    "schema_version",
    "daq_timestamp",
    "timeout_ms",
    "source_id",
    "socketcand",
    "daq_event",
    "frame_len",
    "extended",
    "mux_value",
    "start_bit",
    "dto_header",
    "xcp_udp",
    "channel",
    "replay",
    "adapter",
    "endian",
    "signed",
    "offset",
    "can_id",
    "scale",
    "width",
    "mux_id",
    "fields",
    "tx_id",
    "rx_id",
    "a2l",
    "dbc",
    "elf",
    "id",
    "xcp_udp_global_ctr",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfigScope {
    Top,
    Adapter,
    AdapterField(usize),
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConfigPoint {
    line: usize,
    column: usize,
}

struct ConfigEntry {
    line: usize,
    scope: ConfigScope,
    key: String,
    raw_key: String,
    indent: usize,
}

impl ConfigEntry {
    fn point(&self, leaf: &str) -> ConfigPoint {
        let offset = self
            .raw_key
            .rfind(leaf)
            .map(|byte| self.raw_key[..byte].chars().count())
            .unwrap_or(0);
        ConfigPoint {
            line: self.line,
            column: self.indent + offset,
        }
    }
}

#[derive(Default)]
struct ParsedConfig {
    entries: Vec<ConfigEntry>,
    adapter_header: Option<ConfigPoint>,
    fields_headers: Vec<ConfigPoint>,
    fields_table_header: Option<ConfigPoint>,
    field_ids: Vec<Option<String>>,
}

enum FieldPath {
    Top(String),
    Adapter,
    AdapterKey(String),
    AdapterFields,
    AdapterFieldIndex { index: usize, key: Option<String> },
    AdapterFieldId { id: String, key: Option<String> },
    AdapterFieldAny { key: Option<String> },
    Any(String),
}

fn is_top_level_field(field: &str) -> bool {
    TOP_LEVEL_FIELDS.contains(&field)
}

fn is_adapter_table_key(field: &str) -> bool {
    ADAPTER_KEYS.contains(&field)
}

fn is_adapter_field_key(field: &str) -> bool {
    ADAPTER_FIELD_KEYS.contains(&field)
}

fn strip_quotes(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    if len < 2 {
        return None;
    }
    let quote = bytes[0];
    ((quote == b'"' || quote == b'\'') && bytes[len - 1] == quote).then_some(&text[1..len - 1])
}

fn normalize_key(raw: &str) -> String {
    let trimmed = raw.trim();
    strip_quotes(trimmed).unwrap_or(trimmed).to_owned()
}

fn toml_string_value(raw: &str) -> Option<String> {
    let raw = raw.trim_start();
    let quote = raw.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut value = String::new();
    let mut escaped = false;
    for ch in raw[quote.len_utf8()..].chars() {
        if quote == '"' {
            if escaped {
                value.push(match ch {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '\\' => '\\',
                    '"' => '"',
                    other => other,
                });
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return Some(value);
            } else {
                value.push(ch);
            }
        } else if ch == '\'' {
            return Some(value);
        } else {
            value.push(ch);
        }
    }
    None
}

fn indent_column(line: &str) -> usize {
    line.chars().take_while(|ch| ch.is_whitespace()).count()
}

fn table_header(line: &str) -> Option<(bool, &str)> {
    let header = line.split_once('#').map_or(line, |(head, _)| head).trim();
    if let Some(inner) = header
        .strip_prefix("[[")
        .and_then(|inner| inner.strip_suffix("]]"))
    {
        return Some((true, inner.trim()));
    }
    let inner = header.strip_prefix('[')?.strip_suffix(']')?;
    Some((false, inner.trim()))
}

fn parse_config(config: &str) -> ParsedConfig {
    let mut parsed = ParsedConfig::default();
    let mut scope = ConfigScope::Top;
    for (line_index, line) in config.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = indent_column(line);
        if let Some((array, name)) = table_header(trimmed) {
            let point = ConfigPoint {
                line: line_index,
                column: indent,
            };
            match (array, name) {
                (true, "adapter.fields") => {
                    let index = parsed.fields_headers.len();
                    parsed.fields_headers.push(point);
                    parsed.field_ids.push(None);
                    scope = ConfigScope::AdapterField(index);
                }
                (true, "adapter") => {
                    parsed.adapter_header = Some(point);
                    scope = ConfigScope::Other;
                }
                (false, "adapter") => {
                    parsed.adapter_header = Some(point);
                    scope = ConfigScope::Adapter;
                }
                (false, "adapter.fields") => {
                    parsed.fields_table_header = Some(point);
                    scope = ConfigScope::Other;
                }
                _ => scope = ConfigScope::Other,
            }
            continue;
        }
        let Some((raw_key, raw_value)) = trimmed.split_once('=') else {
            continue;
        };
        let raw_key = raw_key.trim();
        if raw_key.is_empty() {
            continue;
        }
        let key = normalize_key(raw_key);
        if let ConfigScope::AdapterField(index) = scope
            && key == "id"
            && let Some(id) = toml_string_value(raw_value)
        {
            parsed.field_ids[index] = Some(id);
        }
        parsed.entries.push(ConfigEntry {
            line: line_index,
            scope,
            key,
            raw_key: raw_key.to_owned(),
            indent,
        });
    }
    parsed
}

impl ParsedConfig {
    fn entry(&self, scope: ConfigScope, key: &str) -> Option<&ConfigEntry> {
        self.entries
            .iter()
            .find(|entry| entry.scope == scope && entry.key == key)
    }

    fn field_entry(&self, index: usize, key: &str) -> Option<&ConfigEntry> {
        self.entry(ConfigScope::AdapterField(index), key)
    }

    fn adapter_location(&self) -> Option<ConfigPoint> {
        self.entry(ConfigScope::Top, "adapter")
            .map(|entry| entry.point("adapter"))
            .or(self.adapter_header)
            .or_else(|| self.fields_headers.first().copied())
    }

    fn adapter_fields_location(&self) -> Option<ConfigPoint> {
        self.entry(ConfigScope::Adapter, "fields")
            .map(|entry| entry.point("fields"))
            .or_else(|| {
                self.entry(ConfigScope::Top, "adapter.fields")
                    .map(|entry| entry.point("fields"))
            })
            .or_else(|| self.fields_headers.first().copied())
            .or(self.fields_table_header)
            .or(self.adapter_header)
            .or_else(|| self.adapter_location())
    }

    fn adapter_key_location(&self, key: &str) -> Option<ConfigPoint> {
        if key == "fields" {
            return self.adapter_fields_location();
        }
        if let Some(entry) = self.entry(ConfigScope::Adapter, key) {
            return Some(entry.point(field_leaf(key)));
        }
        let dotted = format!("adapter.{key}");
        if let Some(entry) = self.entry(ConfigScope::Top, &dotted) {
            return Some(entry.point(field_leaf(key)));
        }
        self.adapter_header.or_else(|| {
            self.entry(ConfigScope::Top, "adapter")
                .map(|entry| entry.point("adapter"))
        })
    }

    fn adapter_field_location(&self, index: usize, key: Option<&str>) -> Option<ConfigPoint> {
        let header = self.fields_headers.get(index).copied();
        let Some(key) = key else {
            return header;
        };
        self.field_entry(index, key)
            .map(|entry| entry.point(field_leaf(key)))
            .or(header)
    }

    fn any_field_location(&self, key: &str) -> Option<ConfigPoint> {
        self.fields_headers
            .iter()
            .enumerate()
            .find_map(|(index, _)| {
                self.field_entry(index, key)
                    .map(|entry| entry.point(field_leaf(key)))
            })
    }
}

fn field_leaf(field: &str) -> &str {
    field.rsplit('.').next().unwrap_or(field)
}

fn parse_field_path(field: &str) -> FieldPath {
    let field = field.trim();
    if field == "adapter" {
        return FieldPath::Adapter;
    }
    if let Some(rest) = field.strip_prefix("adapter.") {
        if rest == "fields" {
            return FieldPath::AdapterFields;
        }
        if let Some(tail) = rest.strip_prefix("fields[")
            && let Some((selector, after)) = tail.split_once(']')
        {
            let key = after
                .strip_prefix('.')
                .filter(|key| !key.is_empty())
                .map(str::to_owned);
            if selector.is_empty() {
                return FieldPath::AdapterFieldAny { key };
            }
            if selector.chars().all(|ch| ch.is_ascii_digit())
                && let Ok(index) = selector.parse::<usize>()
            {
                return FieldPath::AdapterFieldIndex { index, key };
            }
            return FieldPath::AdapterFieldId {
                id: selector.to_owned(),
                key,
            };
        }
        return FieldPath::AdapterKey(rest.to_owned());
    }
    if is_top_level_field(field) {
        return FieldPath::Top(field.to_owned());
    }
    if is_adapter_table_key(field) {
        return FieldPath::AdapterKey(field.to_owned());
    }
    if is_adapter_field_key(field) {
        return FieldPath::AdapterFieldAny {
            key: Some(field.to_owned()),
        };
    }
    FieldPath::Any(field.to_owned())
}

fn find_field_location(config: &str, field: &str) -> Option<ConfigPoint> {
    let parsed = parse_config(config);
    match parse_field_path(field) {
        FieldPath::Top(key) => parsed
            .entry(ConfigScope::Top, &key)
            .map(|entry| entry.point(field_leaf(&key))),
        FieldPath::Adapter => parsed.adapter_location(),
        FieldPath::AdapterKey(key) => parsed.adapter_key_location(&key),
        FieldPath::AdapterFields => parsed.adapter_fields_location(),
        FieldPath::AdapterFieldIndex { index, key } => parsed
            .adapter_field_location(index, key.as_deref())
            .or_else(|| parsed.adapter_fields_location()),
        FieldPath::AdapterFieldId { id, key } => {
            let index = parsed
                .field_ids
                .iter()
                .position(|candidate| candidate.as_deref() == Some(id.as_str()));
            match (index, key.as_deref()) {
                (Some(index), key) => parsed
                    .adapter_field_location(index, key)
                    .or_else(|| parsed.adapter_fields_location()),
                (None, Some(key)) => parsed
                    .any_field_location(key)
                    .or_else(|| parsed.adapter_fields_location()),
                (None, None) => parsed.adapter_fields_location(),
            }
        }
        FieldPath::AdapterFieldAny { key } => match key.as_deref() {
            Some(key) => parsed
                .any_field_location(key)
                .or_else(|| parsed.fields_headers.first().copied())
                .or_else(|| parsed.adapter_fields_location()),
            None => parsed
                .fields_headers
                .first()
                .copied()
                .or_else(|| parsed.adapter_fields_location()),
        },
        FieldPath::Any(key) => parsed
            .entry(ConfigScope::Top, &key)
            .map(|entry| entry.point(field_leaf(&key)))
            .or_else(|| {
                parsed
                    .entry(ConfigScope::Adapter, &key)
                    .map(|entry| entry.point(field_leaf(&key)))
            })
            .or_else(|| parsed.any_field_location(&key)),
    }
}

pub(super) fn locate_config_issue(config: &str, error: &str) -> ConfigIssue {
    let lines: Vec<&str> = config.lines().collect();
    let field = error_field(error);
    let point = field
        .as_deref()
        .and_then(|field| find_field_location(config, field));
    let mut line = error_line(error);
    let mut column = error_column(error);
    if line.is_none()
        && let Some(point) = point
    {
        line = Some(point.line);
        column = Some(point.column);
    }
    if line.is_none() && error.contains("schema_version") && !error.contains("语法错误") {
        line = Some(0);
    }
    if let Some(found) = line {
        let found = if lines.is_empty() {
            0
        } else {
            found.min(lines.len() - 1)
        };
        line = Some(found);
        if column.is_none() {
            column = Some(
                point
                    .filter(|point| point.line == found)
                    .map(|point| point.column)
                    .or_else(|| lines.get(found).map(|text| indent_column(text)))
                    .unwrap_or(0),
            );
        }
    }
    let field = field.or_else(|| {
        line.and_then(|line| lines.get(line))
            .and_then(|text| line_field(text))
            .map(str::to_owned)
    });
    ConfigIssue {
        field,
        line,
        column,
        detail: error.to_owned(),
    }
}

fn error_line(error: &str) -> Option<usize> {
    let mut rest = error;
    while let Some(start) = rest.find("第 ") {
        let after = &rest[start + "第 ".len()..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() && after[digits.len()..].starts_with(" 行") {
            return digits
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .map(|n| n - 1);
        }
        rest = after;
    }
    number_after(error, "line ")
        .or_else(|| number_after(error, "Line "))
        .and_then(|line| line.checked_sub(1))
}

fn error_column(error: &str) -> Option<usize> {
    number_after(error, "column ")
        .or_else(|| number_after(error, "Column "))
        .and_then(|column| column.checked_sub(1))
}

fn number_after(text: &str, marker: &str) -> Option<usize> {
    let start = text.find(marker)? + marker.len();
    let digits: String = text[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    text.split_once(marker).map(|(_, rest)| rest)
}

fn leading_field(text: &str) -> Option<String> {
    let field: String = text
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '[' | ']'))
        .collect();
    (!field.is_empty()).then_some(field)
}

fn unknown_key_field(error: &str) -> Option<String> {
    let rest = after(error, "配置表 [")?;
    let (table, tail) = rest.split_once("] 不认识的键 ")?;
    let key = tail.split('；').next()?.trim();
    if key.is_empty() {
        return None;
    }
    let table = table.trim();
    Some(if table.is_empty() {
        key.to_owned()
    } else {
        format!("{table}.{key}")
    })
}

fn error_field(error: &str) -> Option<String> {
    if error.contains("配置第 ") && error.contains("语法错误") {
        return None;
    }
    if error.contains("配置缺少 schema_version")
        || error.contains("配置写着 schema_version")
        || error.contains("配置版本")
    {
        return Some("schema_version".into());
    }
    if let Some(rest) = after(error, "配置项 ")
        && let Some(field) = leading_field(rest)
    {
        return Some(field);
    }
    if let Some(field) = unknown_key_field(error) {
        return Some(field);
    }
    if let Some(rest) = after(error, "不认识的键 ")
        && let Some(field) = leading_field(rest)
    {
        return Some(field);
    }
    if let Some(rest) = after(error, "配置同时指定了多个连接来源（")
        && let Some(fields) = rest.split('）').next()
        && let Some(field) = fields
            .split('/')
            .map(str::trim)
            .find(|item| TOP_LEVEL_FIELDS.contains(item))
    {
        return Some(field.to_owned());
    }
    if let Some(rest) = after(error, "适配配置无效：")
        && let Some(field) = leading_field(rest)
        && (field.as_str() == "adapter" || field.starts_with("adapter."))
    {
        return Some(field);
    }
    if let Some(rest) = after(error, "字段 ")
        && let Some(field) = leading_field(rest)
    {
        return Some(field);
    }
    if let Some(rest) = after(error, "工程配置 ")
        && let Some(field) = leading_field(rest)
        && matches!(field.as_str(), "a2l" | "dbc" | "elf")
    {
        return Some(field);
    }
    first_config_field(error).map(str::to_owned)
}

fn first_config_field(text: &str) -> Option<&'static str> {
    CONFIG_FIELDS
        .iter()
        .filter_map(|field| first_standalone_match(text, field).map(|start| (start, *field)))
        .min_by_key(|(start, _)| *start)
        .map(|(_, field)| field)
}

fn first_standalone_match(text: &str, field: &str) -> Option<usize> {
    text.match_indices(field).find_map(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + field.len()..].chars().next();
        (field_boundary(before) && field_boundary(after)).then_some(start)
    })
}

fn field_boundary(ch: Option<char>) -> bool {
    !ch.is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.'))
}

fn line_field(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    let (key, _) = trimmed.split_once('=')?;
    let key = key.trim();
    (!key.is_empty()).then(|| strip_quotes(key).unwrap_or(key))
}

#[cfg(test)]
mod tests {
    use super::super::issue_location;
    use super::*;

    const FIXTURE: &str = r#"schema_version = 2
channel = "vcan0"
a2l = "ecu.a2l"
tx_id = 0x211
timeout_ms = 999
scale = 9.0
can_id = 0x7ff
sourceid = "top-decoy"
future_key = 99
mux_id = "top"
mux_value = 7

[adapter]
source_id = "bench"
timeout_ms = 100
reconnect_attempts = 1
reconnect_delay_ms = 50

[[adapter.fields]]
id = "rpm"
can_id = 0x100
extended = false
frame_len = 8
start_bit = 0
width = 16
endian = "big"
signed = false
scale = 0.25
offset = 0.0

[[adapter.fields]]
id = "speed"
can_id = 0x200
extended = false
frame_len = 8
start_bit = 16
width = 16
endian = "big"
signed = false
scale = 0.5
offset = 0.0

[[adapter.fields]]
id = "state"
can_id = 0x200
extended = false
frame_len = 8
start_bit = 32
width = 8
endian = "big"
signed = false
scale = 1.0
offset = 0.0
mux_id = "speed"
mux_value = 1
"#;

    fn daemon_error(message: &str) -> String {
        format!("code: 'InvalidArgument', message: {message:?}")
    }

    fn locate(config: &str, message: &str) -> ConfigIssue {
        locate_config_issue(config, &daemon_error(message))
    }

    fn line_of(config: &str, needle: &str) -> usize {
        config
            .lines()
            .position(|line| line.contains(needle))
            .expect("fixture line")
    }

    fn repeated_lines(config: &str, needle: &str) -> Vec<usize> {
        config
            .lines()
            .enumerate()
            .filter(|(_, line)| line.contains(needle))
            .map(|(line, _)| line)
            .collect()
    }

    fn column_of(config: &str, needle: &str) -> usize {
        let line = config
            .lines()
            .find(|line| line.contains(needle))
            .expect("fixture line");
        line.find(needle).expect("fixture column")
    }

    #[test]
    fn adapter_field_paths_target_the_selected_block_and_key() {
        let can_id = FIXTURE.replacen("can_id = 0x200\n", "can_id = 0x800\n", 1);
        let issue = locate(
            &can_id,
            "适配配置无效：adapter.fields[1].can_id 无效：0x800 超出 11 位标准帧范围（0x000..=0x7FF）",
        );
        assert_eq!(issue.field.as_deref(), Some("adapter.fields[1].can_id"));
        assert_eq!(issue.line, Some(line_of(&can_id, "can_id = 0x800")));
        assert_eq!(issue.column, Some(0));
        assert_ne!(issue.line, Some(line_of(&can_id, "can_id = 0x7ff")));

        let scale = FIXTURE.replace("scale = 0.5\n", "scale = nan\n");
        let issue = locate(
            &scale,
            "适配配置无效：adapter.fields[speed].scale 无效：比例系数必须是有限数",
        );
        assert_eq!(issue.field.as_deref(), Some("adapter.fields[speed].scale"));
        assert_eq!(issue.line, Some(line_of(&scale, "scale = nan")));
        assert_ne!(issue.line, Some(line_of(&scale, "scale = 9.0")));

        let endian = FIXTURE.replacen("endian = \"big\"\n", "endian = \"middle\"\n", 1);
        let issue = locate(
            &endian,
            "适配配置无效：adapter.fields[0].endian 无效：\"middle\" 只能是 little 或 big",
        );
        assert_eq!(issue.line, Some(line_of(&endian, "endian = \"middle\"")));
        assert_eq!(issue.column, Some(0));

        let duplicate_id = FIXTURE.replacen("id = \"speed\"", "id = \"rpm\"", 1);
        let issue = locate(
            &duplicate_id,
            "适配配置无效：adapter.fields[rpm].id 无效：输出键重复：同一份配置里每个字段只能有一个",
        );
        assert_eq!(issue.line, Some(line_of(&duplicate_id, "id = \"rpm\"")));

        let invalid_id = FIXTURE.replacen("id = \"rpm\"", "id = \"\"", 1);
        let issue = locate(
            &invalid_id,
            "适配配置无效：adapter.fields[].id 无效：\"\" 不能为空，且首尾不能有空白",
        );
        assert_eq!(issue.line, Some(line_of(&invalid_id, "id = \"\"")));

        let mux = FIXTURE.replace("mux_value = 1\n", "mux_value = 999\n");
        let issue = locate(
            &mux,
            "适配配置无效：adapter.fields[state].mux_value 无效：999 在 16 位无符号选择器里不可表示",
        );
        assert_eq!(
            issue.field.as_deref(),
            Some("adapter.fields[state].mux_value")
        );
        assert_eq!(issue.line, Some(line_of(&mux, "mux_value = 999")));
        assert_ne!(issue.line, Some(line_of(&mux, "mux_value = 7")));
    }

    #[test]
    fn missing_indexed_field_points_to_that_block_instead_of_another_block() {
        let config = FIXTURE.replacen("can_id = 0x200\n", "", 1);
        let issue = locate(
            &config,
            "适配配置无效：adapter.fields[1].can_id 无效：必填项缺失",
        );
        assert_eq!(issue.field.as_deref(), Some("adapter.fields[1].can_id"));
        let headers = repeated_lines(&config, "[[adapter.fields]]");
        assert_eq!(headers.len(), 3);
        assert_eq!(issue.line, Some(headers[1]));
        assert_eq!(issue.column, Some(0));
    }

    #[test]
    fn unknown_keys_report_the_full_table_path_and_its_own_scope() {
        let adapter_unknown = FIXTURE.replace(
            "source_id = \"bench\"\n",
            "source_id = \"bench\"\nsourceid = \"bench\"\n",
        );
        let issue = locate(
            &adapter_unknown,
            "配置表 [adapter] 不认识的键 sourceid；可用：source_id、timeout_ms、reconnect_attempts、reconnect_delay_ms、fields",
        );
        assert_eq!(issue.field.as_deref(), Some("adapter.sourceid"));
        assert_eq!(
            issue.line,
            Some(line_of(&adapter_unknown, "sourceid = \"bench\""))
        );
        assert_ne!(
            issue.line,
            Some(line_of(&adapter_unknown, "sourceid = \"top-decoy\""))
        );

        let fields_unknown = FIXTURE.replace("mux_value = 1\n", "mux_value = 1\nfuture_key = 1\n");
        let issue = locate(
            &fields_unknown,
            "配置表 [adapter.fields[2]] 不认识的键 future_key；可用：id、can_id、extended、frame_len、start_bit、width、endian、signed、scale、offset、mux_id、mux_value",
        );
        assert_eq!(issue.field.as_deref(), Some("adapter.fields[2].future_key"));
        assert_eq!(issue.line, Some(line_of(&fields_unknown, "future_key = 1")));
        assert_ne!(
            issue.line,
            Some(line_of(&fields_unknown, "future_key = 99"))
        );
    }

    #[test]
    fn adapter_table_errors_keep_indentation_and_ignore_top_level_decoys() {
        let config = FIXTURE.replace("timeout_ms = 100", "    timeout_ms = 0");
        let issue = locate(
            &config,
            "适配配置无效：adapter.timeout_ms 无效：超时必须是正的毫秒数",
        );
        assert_eq!(issue.field.as_deref(), Some("adapter.timeout_ms"));
        assert_eq!(issue.line, Some(line_of(&config, "timeout_ms = 0")));
        assert_eq!(issue.column, Some(column_of(&config, "timeout_ms = 0")));
        assert_eq!(issue.column, Some(4));
        assert_ne!(issue.line, Some(line_of(&config, "timeout_ms = 999")));
        assert_eq!(
            issue_location(&issue),
            format!(
                "字段 adapter.timeout_ms · 第 {} 行第 5 列",
                issue.line.expect("located line") + 1
            )
        );

        let reconnect = FIXTURE.replace("reconnect_delay_ms = 50", "reconnect_delay_ms = 0");
        let issue = locate(
            &reconnect,
            "适配配置无效：adapter.reconnect_delay_ms 无效：启用重连（reconnect_attempts > 0）时延时必须是正数，否则会立刻连打",
        );
        assert_eq!(
            issue.line,
            Some(line_of(&reconnect, "reconnect_delay_ms = 0"))
        );

        let quoted = FIXTURE.replace("timeout_ms = 100", "    \"timeout_ms\" = 0");
        let issue = locate(
            &quoted,
            "适配配置无效：adapter.timeout_ms 无效：超时必须是正的毫秒数",
        );
        assert_eq!(issue.line, Some(line_of(&quoted, "\"timeout_ms\" = 0")));
        assert_eq!(issue.column, Some(5));
    }

    #[test]
    fn adapter_and_fields_type_errors_locate_their_declarations() {
        let adapter = "schema_version = 2\nadapter = 1\n";
        let issue = locate(
            adapter,
            "适配配置无效：adapter 无效：应为表（[adapter]），实际是整数",
        );
        assert_eq!(issue.field.as_deref(), Some("adapter"));
        assert_eq!(issue.line, Some(1));
        assert_eq!(issue.column, Some(0));

        let adapter_array = "schema_version = 2\n[[adapter]]\nsource_id = \"bench\"\n";
        let issue = locate(
            adapter_array,
            "适配配置无效：adapter 无效：应为表（[adapter]），实际是数组",
        );
        assert_eq!(issue.line, Some(1));

        let fields = "schema_version = 2\n[adapter]\nsource_id = \"bench\"\nfields = 1\n";
        let issue = locate(
            fields,
            "适配配置无效：adapter.fields 无效：应为表数组（[[adapter.fields]]），实际是整数",
        );
        assert_eq!(issue.field.as_deref(), Some("adapter.fields"));
        assert_eq!(issue.line, Some(line_of(fields, "fields = 1")));
        assert_eq!(issue.column, Some(0));

        let fields_table = "schema_version = 2\n[adapter]\nsource_id = \"bench\"\n\n[adapter.fields]\nid = \"rpm\"\n";
        let issue = locate(
            fields_table,
            "适配配置无效：adapter.fields 无效：应为表数组（[[adapter.fields]]），实际是表",
        );
        assert_eq!(issue.line, Some(line_of(fields_table, "[adapter.fields]")));

        let inline_fields = "schema_version = 2\n[adapter]\nfields = [1]\n";
        let issue = locate(
            inline_fields,
            "适配配置无效：adapter.fields[0] 无效：应为表（[[adapter.fields]]），实际是整数",
        );
        assert_eq!(issue.line, Some(line_of(inline_fields, "fields = [1]")));
    }

    #[test]
    fn schema_version_connection_and_dependency_errors_locate_top_level_fields() {
        let missing = "# 第一行\n[other]\nschema_version = 2\n";
        let issue = locate(
            missing,
            "配置缺少 schema_version，请在第一行写 schema_version = 2",
        );
        assert_eq!(issue.field.as_deref(), Some("schema_version"));
        assert_eq!(issue.line, Some(0));
        assert_eq!(issue.column, Some(0));

        let adapter_v1 = "schema_version = 1\n[adapter]\nsource_id = \"bench\"\n";
        let issue = locate(
            adapter_v1,
            "配置写着 schema_version = 1，却带了 v2 才有的 [adapter]；请把 schema_version 改成 2（打开设备前就会拒绝，不会按 v1 静默解释）",
        );
        assert_eq!(issue.field.as_deref(), Some("schema_version"));
        assert_eq!(issue.line, Some(0));

        let too_new = "schema_version = 3\n";
        let issue = locate(
            too_new,
            "配置版本 3 高于本软件支持的 2，请升级软件；若配置来自更新版本，不要强行读取",
        );
        assert_eq!(issue.field.as_deref(), Some("schema_version"));
        assert_eq!(issue.line, Some(0));

        let conflict = "schema_version = 2\nchannel = \"vcan0\"\nxcp_udp = \"127.0.0.1:5555\"\n";
        let issue = locate(
            conflict,
            "配置同时指定了多个连接来源（channel / xcp_udp），只能保留一个：channel / replay / xcp_udp / socketcand",
        );
        assert_eq!(issue.field.as_deref(), Some("channel"));
        assert_eq!(issue.line, Some(1));
        assert_eq!(issue.column, Some(0));

        let global_ctr = "schema_version = 2\nxcp_udp_global_ctr = true\n";
        let issue = locate(
            global_ctr,
            "配置项 xcp_udp_global_ctr 只在 xcp_udp_headered 模式下有效；请补上 xcp_udp_headered 或删除 xcp_udp_global_ctr",
        );
        assert_eq!(issue.field.as_deref(), Some("xcp_udp_global_ctr"));
        assert_eq!(issue.line, Some(1));

        let tx_id = FIXTURE.replace("tx_id = 0x211", "tx_id = 0x800");
        let issue = locate(
            &tx_id,
            "配置项 tx_id 无效：0x800 超出 11 位标准帧范围（0x000..=0x7FF）",
        );
        assert_eq!(issue.line, Some(line_of(&tx_id, "tx_id = 0x800")));

        let dependency = locate(FIXTURE, "工程配置 a2l 必须是字符串路径，实测 1");
        assert_eq!(dependency.field.as_deref(), Some("a2l"));
        assert_eq!(dependency.line, Some(line_of(FIXTURE, "a2l = \"ecu.a2l\"")));
        assert_eq!(dependency.column, Some(0));
    }

    #[test]
    fn syntax_errors_use_the_reported_line_and_column() {
        let config = "schema_version = 2\n\n[xcp\n";
        let issue = locate(
            config,
            "配置第 3 行语法错误：TOML parse error at line 3, column 6\n  |\n3 | [xcp\n  |      ^\ninvalid table header\nexpected `.` or `]`\n",
        );
        assert_eq!(issue.field, None);
        assert_eq!(issue.line, Some(2));
        assert_eq!(issue.column, Some(5));
        assert_eq!(issue_location(&issue), "第 3 行第 6 列");
    }

    #[test]
    fn fallback_field_choice_follows_error_text_order() {
        let error = daemon_error("无法提交：先核对 xcp_udp，再看 socketcand_channel");
        assert_eq!(error_field(&error).as_deref(), Some("xcp_udp"));
    }

    #[test]
    fn config_field_index_covers_every_scoped_field() {
        for field in TOP_LEVEL_FIELDS
            .iter()
            .chain(ADAPTER_KEYS.iter())
            .chain(ADAPTER_FIELD_KEYS.iter())
        {
            assert!(
                CONFIG_FIELDS.contains(field),
                "CONFIG_FIELDS 缺少字段 {field}"
            );
        }
        assert!(CONFIG_FIELDS.contains(&"adapter"));
        assert!(CONFIG_FIELDS.contains(&"xcp_udp_global_ctr"));
    }
}
