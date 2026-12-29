//! 报告 CSV 数据：逐样本数据视图与按通道统计汇总。

use super::ReportDocument;
use super::support::{csv_field, csv_text_field, format_number, format_percent, format_seconds};

enum CsvCell<'a> {
    Text(&'a str),
    Number(&'a str),
}

pub(super) fn render_data(report: &ReportDocument) -> String {
    let mut output = String::new();
    output
        .push_str("track,source,channel,unit,unit_readable,time_us,time_s,value,missing,status\n");
    for track in &report.tracks {
        let unit_readable = super::support::unit_or_undeclared(&track.unit);
        for &(time_us, value) in &track.series.points {
            let missing = !value.is_finite();
            let value_text = if missing {
                String::new()
            } else {
                format!("{value}")
            };
            let time_us_text = time_us.to_string();
            let time_s_text = format_seconds(time_us);
            let fields = [
                CsvCell::Text(track.key.as_str()),
                CsvCell::Text(track.source.as_str()),
                CsvCell::Text(track.channel.as_str()),
                CsvCell::Text(track.unit.as_str()),
                CsvCell::Text(unit_readable.as_str()),
                CsvCell::Number(time_us_text.as_str()),
                CsvCell::Number(time_s_text.as_str()),
                CsvCell::Number(value_text.as_str()),
                CsvCell::Number(if missing { "1" } else { "0" }),
                CsvCell::Text(if missing { "缺测" } else { "ok" }),
            ];
            write_csv_row(&mut output, &fields);
        }
    }
    output
}

pub(super) fn render_summary(report: &ReportDocument) -> String {
    let mut output = String::new();
    output.push_str(
        "track,source,channel,unit,unit_readable,samples,valid,missing,coverage,coverage_percent,first_time_us,last_time_us,gaps,min,max,mean,std_dev,median\n",
    );
    for track in &report.tracks {
        let unit_readable = super::support::unit_or_undeclared(&track.unit);
        let stats = track.stats;
        let first = track
            .first_time_us
            .map_or_else(String::new, |time| time.to_string());
        let last = track
            .last_time_us
            .map_or_else(String::new, |time| time.to_string());
        let min = stats.map_or_else(String::new, |stats| format_number(stats.min));
        let max = stats.map_or_else(String::new, |stats| format_number(stats.max));
        let mean = stats.map_or_else(String::new, |stats| format_number(stats.mean));
        let std_dev = stats.map_or_else(String::new, |stats| format_number(stats.std_dev));
        let median = stats.map_or_else(String::new, |stats| format_number(stats.median));
        let samples = track.samples.to_string();
        let valid = track.valid.to_string();
        let missing = track.missing.to_string();
        let coverage = format!("{:.6}", track.coverage);
        let coverage_percent = format_percent(track.coverage);
        let gaps = track.gaps.to_string();
        let fields = [
            CsvCell::Text(track.key.as_str()),
            CsvCell::Text(track.source.as_str()),
            CsvCell::Text(track.channel.as_str()),
            CsvCell::Text(track.unit.as_str()),
            CsvCell::Text(unit_readable.as_str()),
            CsvCell::Number(samples.as_str()),
            CsvCell::Number(valid.as_str()),
            CsvCell::Number(missing.as_str()),
            CsvCell::Number(coverage.as_str()),
            CsvCell::Number(coverage_percent.as_str()),
            CsvCell::Number(first.as_str()),
            CsvCell::Number(last.as_str()),
            CsvCell::Number(gaps.as_str()),
            CsvCell::Number(min.as_str()),
            CsvCell::Number(max.as_str()),
            CsvCell::Number(mean.as_str()),
            CsvCell::Number(std_dev.as_str()),
            CsvCell::Number(median.as_str()),
        ];
        write_csv_row(&mut output, &fields);
    }
    output
}

fn write_csv_row(output: &mut String, fields: &[CsvCell<'_>]) {
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        let rendered = match field {
            CsvCell::Text(text) => csv_text_field(text),
            CsvCell::Number(number) => csv_field(number),
        };
        output.push_str(&rendered);
    }
    output.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{Series, Stats};

    #[test]
    fn csv_reports_missing_units_and_coverage() {
        let report = ReportDocument {
            title: "报告".to_owned(),
            subtitle: "离线回放".to_owned(),
            batch: "1".to_owned(),
            vehicle: "未指定车辆".to_owned(),
            condition: "离线回放".to_owned(),
            software_version: "0.5.0".to_owned(),
            source_count: 1,
            total_samples: 2,
            total_valid: 1,
            total_missing: 1,
            tracks: vec![super::super::ReportTrack {
                key: "track-001".to_owned(),
                source: "window.mf4".to_owned(),
                channel: "xcp:rpm".to_owned(),
                unit: "rpm".to_owned(),
                series: Series::new("xcp:rpm", "rpm", vec![(0, 1000.0), (1, f64::NAN)]),
                samples: 2,
                valid: 1,
                missing: 1,
                coverage: 0.5,
                first_time_us: Some(0),
                last_time_us: Some(1),
                gaps: 0,
                stats: Some(Stats {
                    count: 1,
                    missing: 1,
                    min: 1000.0,
                    max: 1000.0,
                    mean: 1000.0,
                    std_dev: 0.0,
                    median: 1000.0,
                }),
            }],
            charts: Vec::new(),
            events: Vec::new(),
        };
        let data = render_data(&report);
        assert!(data.contains("unit_readable"));
        assert!(data.contains(",rpm,rpm,"));
        assert!(data.contains(",缺测\n"));
        let summary = render_summary(&report);
        assert!(summary.contains("coverage_percent"));
        assert!(summary.contains("50.0%"));
        assert!(summary.contains("xcp:rpm,rpm,rpm,2,1,1"));
    }

    #[test]
    fn csv_neutralizes_formula_prefixes_but_keeps_negative_numbers() {
        let report = ReportDocument {
            title: "报告".to_owned(),
            subtitle: "离线回放".to_owned(),
            batch: "1".to_owned(),
            vehicle: "未指定车辆".to_owned(),
            condition: "离线回放".to_owned(),
            software_version: "0.5.0".to_owned(),
            source_count: 1,
            total_samples: 3,
            total_valid: 2,
            total_missing: 1,
            tracks: vec![super::super::ReportTrack {
                key: "track-001".to_owned(),
                source: "=SUM(A1:A2)".to_owned(),
                channel: "+cmd".to_owned(),
                unit: "@unit".to_owned(),
                series: Series::new(
                    "+cmd",
                    "@unit",
                    vec![(0, -1.25), (1_000_000, -0.001), (2_000_000, f64::NAN)],
                ),
                samples: 3,
                valid: 2,
                missing: 1,
                coverage: 2.0 / 3.0,
                first_time_us: Some(0),
                last_time_us: Some(2_000_000),
                gaps: 0,
                stats: Some(Stats {
                    count: 2,
                    missing: 1,
                    min: -1.25,
                    max: -0.001,
                    mean: -1.2495,
                    std_dev: 0.0,
                    median: -1.25,
                }),
            }],
            charts: Vec::new(),
            events: Vec::new(),
        };
        let data = render_data(&report);
        let rows = data.lines().collect::<Vec<_>>();
        assert_eq!(
            rows[1],
            "track-001,'=SUM(A1:A2),'+cmd,'@unit,'@unit,0,0,-1.25,0,ok"
        );
        assert_eq!(
            rows[2],
            "track-001,'=SUM(A1:A2),'+cmd,'@unit,'@unit,1000000,1,-0.001,0,ok"
        );
        assert_eq!(
            rows[3],
            "track-001,'=SUM(A1:A2),'+cmd,'@unit,'@unit,2000000,2,,1,缺测"
        );
        let summary = render_summary(&report);
        let summary_row = summary.lines().nth(1).expect("summary row");
        assert!(summary_row.starts_with("track-001,'=SUM(A1:A2),'+cmd,'@unit,'@unit,3,2,1,"));
        assert!(summary_row.contains(",-1.25,-0.001,"));
    }
}
