//! 布局导出的人工与 MCP 共用脱敏预览。
//!
//! 人工界面保留完整导出清单并由人工选择目标、确认写盘。这里只把已经校验的
//! 导出预览压缩为计数和固定分类；MCP 不接收路径，不执行导出，也不返回页名、
//! 选量、符号、通道名、事件号、文件名、摘要或配置内容。

use crate::{
    assist_read::{OutputFlags, encode},
    project::{ExportPreview, ExportPurpose},
};
use serde::{Deserialize, Serialize};

/// 能力清单中的稳定标识。
pub const CAPABILITY: &str = "workbench.layout_export";
/// 脱敏预览结构版本。
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PageExportCounts {
    index: usize,
    selected_references: usize,
    shared_members: usize,
    calibrations_a: usize,
    calibrations_b: usize,
    groups: usize,
    collapsed_groups: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct FileExportCounts {
    total: usize,
    config: usize,
    a2l: usize,
    dbc: usize,
    elf: usize,
    other: usize,
    bytes_total: u64,
    bytes_config: u64,
    bytes_a2l: u64,
    bytes_dbc: u64,
    bytes_elf: u64,
    bytes_other: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct LayoutExportTotals {
    selected_references: usize,
    shared_members: usize,
    calibrations_a: usize,
    calibrations_b: usize,
    groups: usize,
    collapsed_groups: usize,
    channels: usize,
    events: usize,
    excluded_categories: usize,
    dropped_fields: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PreviewData {
    schema_version: u32,
    read_only: bool,
    export_performed: bool,
    purpose: ExportPurpose,
    format_version: u32,
    package_version: u32,
    active_page: usize,
    pages: Vec<PageExportCounts>,
    files: FileExportCounts,
    totals: LayoutExportTotals,
}

/// 人工已生成、可供审批后只读共享的布局导出计数快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutExportPreview {
    schema_version: u32,
    read_only: bool,
    export_performed: bool,
    purpose: ExportPurpose,
    format_version: u32,
    package_version: u32,
    active_page: usize,
    pages: Vec<PageExportCounts>,
    files: FileExportCounts,
    totals: LayoutExportTotals,
}

impl LayoutExportPreview {
    /// 从桌面已经校验的导出预览生成只含计数与固定分类的快照。
    pub fn from_export(preview: &ExportPreview) -> Self {
        let mut pages = Vec::with_capacity(preview.pages.len());
        let mut totals = LayoutExportTotals {
            channels: preview.channels.len(),
            events: preview.events.len(),
            excluded_categories: preview.excluded.len(),
            dropped_fields: preview.dropped_fields.len(),
            ..LayoutExportTotals::default()
        };
        for (index, page) in preview.pages.iter().enumerate() {
            let collapsed_groups = page.groups.iter().filter(|group| group.2).count();
            let counts = PageExportCounts {
                index,
                selected_references: page.signals.len(),
                shared_members: page.shared.len(),
                calibrations_a: page.calibrations_a.len(),
                calibrations_b: page.calibrations_b.len(),
                groups: page.groups.len(),
                collapsed_groups,
            };
            totals.selected_references = totals
                .selected_references
                .saturating_add(counts.selected_references);
            totals.shared_members = totals.shared_members.saturating_add(counts.shared_members);
            totals.calibrations_a = totals.calibrations_a.saturating_add(counts.calibrations_a);
            totals.calibrations_b = totals.calibrations_b.saturating_add(counts.calibrations_b);
            totals.groups = totals.groups.saturating_add(counts.groups);
            totals.collapsed_groups = totals
                .collapsed_groups
                .saturating_add(counts.collapsed_groups);
            pages.push(counts);
        }

        let mut files = FileExportCounts::default();
        for file in &preview.files {
            files.total = files.total.saturating_add(1);
            files.bytes_total = files.bytes_total.saturating_add(file.size);
            match file.role.as_str() {
                "config" => {
                    files.config = files.config.saturating_add(1);
                    files.bytes_config = files.bytes_config.saturating_add(file.size);
                }
                "a2l" => {
                    files.a2l = files.a2l.saturating_add(1);
                    files.bytes_a2l = files.bytes_a2l.saturating_add(file.size);
                }
                "dbc" => {
                    files.dbc = files.dbc.saturating_add(1);
                    files.bytes_dbc = files.bytes_dbc.saturating_add(file.size);
                }
                "elf" => {
                    files.elf = files.elf.saturating_add(1);
                    files.bytes_elf = files.bytes_elf.saturating_add(file.size);
                }
                _ => {
                    files.other = files.other.saturating_add(1);
                    files.bytes_other = files.bytes_other.saturating_add(file.size);
                }
            }
        }

        let active_page = match preview.purpose {
            ExportPurpose::FullMigration => preview.active_page,
            ExportPurpose::SignalProfile => 0,
        };
        Self {
            schema_version: SCHEMA_VERSION,
            read_only: true,
            export_performed: false,
            purpose: preview.purpose,
            format_version: preview.format_version,
            package_version: preview.package_version,
            active_page,
            pages,
            files,
            totals,
        }
    }

    /// 编码为版本化严格 JSON；只包含计数、固定分类和固定布尔值。
    pub fn to_json(&self) -> Result<String, String> {
        encode(
            CAPABILITY,
            OutputFlags::default(),
            PreviewData {
                schema_version: self.schema_version,
                read_only: self.read_only,
                export_performed: self.export_performed,
                purpose: self.purpose,
                format_version: self.format_version,
                package_version: self.package_version,
                active_page: self.active_page,
                pages: self.pages.clone(),
                files: self.files.clone(),
                totals: self.totals.clone(),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture_preview() -> ExportPreview {
        serde_json::from_value(json!({
            "purpose": "full-migration",
            "format_version": 1,
            "package_version": 4,
            "files": [
                {"path": "/private/layout.openape", "role": "config", "size": 10, "sha256": "sha-secret"},
                {"path": "secret-signal.a2l", "role": "a2l", "size": 20, "sha256": "sha-secret"},
                {"path": "secret-can.dbc", "role": "dbc", "size": 30, "sha256": "sha-secret"},
                {"path": "secret-debug.elf", "role": "elf", "size": 40, "sha256": "sha-secret"}
            ],
            "pages": [
                {
                    "name": "secret-page",
                    "signals": ["secret-signal", "secret-signal-2"],
                    "shared": ["secret-shared"],
                    "calibrations_a": ["secret-calibration-a"],
                    "calibrations_b": ["secret-calibration-b"],
                    "groups": [
                        ["secret-group", ["secret-member"], true],
                        ["secret-group-2", [], false]
                    ]
                }
            ],
            "active_page": 0,
            "channels": ["secret-channel-a", "secret-channel-b"],
            "events": [123, 456],
            "excluded": ["secret-excluded-a", "secret-excluded-b"],
            "dropped_fields": ["secret-dropped-a", "secret-dropped-b"]
        }))
        .expect("fixture export preview")
    }

    fn assert_keys(value: &Value, expected: &[&str]) {
        let mut keys = value
            .as_object()
            .expect("对象")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(keys, expected);
    }

    #[test]
    fn layout_export_preview_contains_only_counts_and_fixed_categories() {
        let text = LayoutExportPreview::from_export(&fixture_preview())
            .to_json()
            .expect("脱敏预览");
        let value: Value = serde_json::from_str(&text).expect("JSON");
        assert_keys(
            &value,
            &[
                "capability",
                "data",
                "redacted",
                "schema_version",
                "truncated",
            ],
        );
        assert_eq!(value["capability"], CAPABILITY);
        assert_eq!(value["truncated"], false);
        assert_eq!(value["redacted"], false);

        let data = &value["data"];
        assert_keys(
            data,
            &[
                "active_page",
                "export_performed",
                "files",
                "format_version",
                "package_version",
                "pages",
                "purpose",
                "read_only",
                "schema_version",
                "totals",
            ],
        );
        assert_eq!(data["read_only"], true);
        assert_eq!(data["export_performed"], false);
        assert_eq!(data["purpose"], "full-migration");
        assert_eq!(data["format_version"], 1);
        assert_eq!(data["package_version"], 4);
        assert_eq!(data["active_page"], 0);

        let pages = data["pages"].as_array().expect("页计数");
        assert_eq!(pages.len(), 1);
        assert_keys(
            &pages[0],
            &[
                "calibrations_a",
                "calibrations_b",
                "collapsed_groups",
                "groups",
                "index",
                "selected_references",
                "shared_members",
            ],
        );
        assert_eq!(pages[0]["index"], 0);
        assert_eq!(pages[0]["selected_references"], 2);
        assert_eq!(pages[0]["shared_members"], 1);
        assert_eq!(pages[0]["calibrations_a"], 1);
        assert_eq!(pages[0]["calibrations_b"], 1);
        assert_eq!(pages[0]["groups"], 2);
        assert_eq!(pages[0]["collapsed_groups"], 1);

        let files = &data["files"];
        assert_keys(
            files,
            &[
                "a2l",
                "bytes_a2l",
                "bytes_config",
                "bytes_dbc",
                "bytes_elf",
                "bytes_other",
                "bytes_total",
                "config",
                "dbc",
                "elf",
                "other",
                "total",
            ],
        );
        assert_eq!(files["total"], 4);
        assert_eq!(files["config"], 1);
        assert_eq!(files["a2l"], 1);
        assert_eq!(files["dbc"], 1);
        assert_eq!(files["elf"], 1);
        assert_eq!(files["other"], 0);
        assert_eq!(files["bytes_total"], 100);

        let totals = &data["totals"];
        assert_keys(
            totals,
            &[
                "calibrations_a",
                "calibrations_b",
                "channels",
                "collapsed_groups",
                "dropped_fields",
                "events",
                "excluded_categories",
                "groups",
                "selected_references",
                "shared_members",
            ],
        );
        assert_eq!(totals["selected_references"], 2);
        assert_eq!(totals["shared_members"], 1);
        assert_eq!(totals["groups"], 2);
        assert_eq!(totals["collapsed_groups"], 1);
        assert_eq!(totals["channels"], 2);
        assert_eq!(totals["events"], 2);
        assert_eq!(totals["excluded_categories"], 2);
        assert_eq!(totals["dropped_fields"], 2);

        for secret in [
            "secret",
            "/private",
            "sha256",
            "sha-secret",
            "secret-page",
            "secret-channel",
            "secret-dropped",
        ] {
            assert!(!text.contains(secret), "脱敏预览不得包含 {secret}: {text}");
        }
    }
}
