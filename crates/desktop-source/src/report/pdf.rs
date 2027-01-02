//! 纯标准库 PDF 1.4 输出：标准对象表、xref、多页汇总和矢量图表。

#[cfg(test)]
use super::CoordinateBasis;
use super::ReportDocument;
use super::chart::{self, Painter, Rgb, TextAnchor};
use super::support::{
    format_number, format_percent, format_time_range, normalize_readable, pdf_string,
    pdf_utf16_hex, truncate_chars, unit_or_undeclared,
};
#[cfg(test)]
use crate::analysis::Chart;
use std::fmt::Write as _;

const PAGE_WIDTH: f32 = 842.0;
const PAGE_HEIGHT: f32 = 595.0;
const CHART_SCALE: f32 = 780.0 / chart::WIDTH;
const CHART_OFFSET_X: f32 = (PAGE_WIDTH - 780.0) / 2.0;
const CHART_OFFSET_Y: f32 = 78.0;

struct PdfPainter<'a> {
    content: &'a mut Vec<u8>,
    scale: f32,
    offset_x: f32,
    offset_y: f32,
    page_height: f32,
}

impl<'a> PdfPainter<'a> {
    fn new(
        content: &'a mut Vec<u8>,
        scale: f32,
        offset_x: f32,
        offset_y: f32,
        page_height: f32,
    ) -> Self {
        Self {
            content,
            scale,
            offset_x,
            offset_y,
            page_height,
        }
    }

    fn emit(&mut self, args: std::fmt::Arguments<'_>) {
        let mut buffer = String::new();
        let _ = std::fmt::Write::write_fmt(&mut buffer, args);
        self.content.extend_from_slice(buffer.as_bytes());
    }

    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.offset_x + x * self.scale,
            self.page_height - (self.offset_y + y * self.scale),
        )
    }

    fn set_fill(&mut self, color: Rgb) {
        self.emit(format_args!(
            "{:.3} {:.3} {:.3} rg\n",
            f32::from(color.0) / 255.0,
            f32::from(color.1) / 255.0,
            f32::from(color.2) / 255.0
        ));
    }

    fn set_stroke(&mut self, color: Rgb, width: f32) {
        self.emit(format_args!(
            "{:.3} {:.3} {:.3} RG\n{:.2} w\n",
            f32::from(color.0) / 255.0,
            f32::from(color.1) / 255.0,
            f32::from(color.2) / 255.0,
            width * self.scale
        ));
    }
}

impl Painter for PdfPainter<'_> {
    fn rect(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        fill: Option<Rgb>,
        stroke: Option<(Rgb, f32)>,
    ) {
        if fill.is_none() && stroke.is_none() {
            return;
        }
        let left = self.offset_x + x * self.scale;
        let bottom = self.page_height - (self.offset_y + (y + height) * self.scale);
        let width = width * self.scale;
        let height = height * self.scale;
        if let Some(color) = fill {
            self.set_fill(color);
        }
        if let Some((color, line_width)) = stroke {
            self.set_stroke(color, line_width);
        }
        self.emit(format_args!(
            "{left:.2} {bottom:.2} {width:.2} {height:.2} re\n"
        ));
        match (fill.is_some(), stroke.is_some()) {
            (true, true) => self.content.extend_from_slice(b"B\n"),
            (true, false) => self.content.extend_from_slice(b"f\n"),
            (false, true) => self.content.extend_from_slice(b"S\n"),
            (false, false) => {}
        }
    }

    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Rgb, width: f32) {
        let (x1, y1) = self.point(x1, y1);
        let (x2, y2) = self.point(x2, y2);
        self.set_stroke(color, width);
        self.content.extend_from_slice(b"1 J 1 j\n");
        self.emit(format_args!("{x1:.2} {y1:.2} m {x2:.2} {y2:.2} l S\n"));
    }

    fn polyline(&mut self, points: &[(f32, f32)], color: Rgb, width: f32) {
        match points {
            [] => {}
            [only] => self.circle(only.0, only.1, 2.8, Some(color), None),
            _ => {
                self.set_stroke(color, width);
                self.content.extend_from_slice(b"1 J 1 j\n");
                let (x, y) = self.point(points[0].0, points[0].1);
                self.emit(format_args!("{x:.2} {y:.2} m\n"));
                for &(px, py) in points.iter().skip(1) {
                    let (x, y) = self.point(px, py);
                    self.emit(format_args!("{x:.2} {y:.2} l\n"));
                }
                self.content.extend_from_slice(b"S\n");
            }
        }
    }

    fn polygon(&mut self, points: &[(f32, f32)], fill: Option<Rgb>, stroke: Option<(Rgb, f32)>) {
        if points.is_empty() || (fill.is_none() && stroke.is_none()) {
            return;
        }
        if let Some(color) = fill {
            self.set_fill(color);
        }
        if let Some((color, width)) = stroke {
            self.set_stroke(color, width);
        }
        let (x, y) = self.point(points[0].0, points[0].1);
        self.emit(format_args!("{x:.2} {y:.2} m\n"));
        for &(px, py) in points.iter().skip(1) {
            let (x, y) = self.point(px, py);
            self.emit(format_args!("{x:.2} {y:.2} l\n"));
        }
        self.content.extend_from_slice(b"h\n");
        match (fill.is_some(), stroke.is_some()) {
            (true, true) => self.content.extend_from_slice(b"B\n"),
            (true, false) => self.content.extend_from_slice(b"f\n"),
            (false, true) => self.content.extend_from_slice(b"S\n"),
            (false, false) => {}
        }
    }

    fn circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        fill: Option<Rgb>,
        stroke: Option<(Rgb, f32)>,
    ) {
        let segments = 24usize;
        let points: Vec<(f32, f32)> = (0..segments)
            .map(|index| {
                let angle = index as f32 / segments as f32 * std::f32::consts::TAU;
                (cx + radius * angle.cos(), cy + radius * angle.sin())
            })
            .collect();
        self.polygon(&points, fill, stroke);
    }

    fn text(&mut self, x: f32, y: f32, text: &str, size: f32, color: Rgb, anchor: TextAnchor) {
        if text.is_empty() {
            return;
        }
        let display = normalize_readable(text);
        let width = estimate_text_width(&display, size);
        let start_x = match anchor {
            TextAnchor::Start => x,
            TextAnchor::Middle => x - width / 2.0,
            TextAnchor::End => x - width,
        };
        let (px, py) = self.point(start_x, y);
        let font_size = size * self.scale;
        self.set_fill(color);
        self.emit(format_args!(
            "BT /F1 {font_size:.2} Tf 1 0 0 1 {px:.2} {py:.2} Tm ("
        ));
        self.content.extend_from_slice(&pdf_string(text));
        self.content.extend_from_slice(b") Tj ET\n");
    }
}

fn estimate_text_width(text: &str, size: f32) -> f32 {
    let units: f32 = text
        .chars()
        .map(|character| match character {
            ' ' => 0.28,
            'i' | 'l' | 'I' | '1' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' => 0.28,
            'm' | 'w' | 'M' | 'W' => 0.86,
            'A'..='Z' => 0.68,
            '0'..='9' => 0.56,
            _ => 0.52,
        })
        .sum();
    units * size
}

struct PdfBuilder {
    objects: Vec<Option<Vec<u8>>>,
}

impl PdfBuilder {
    fn new() -> Self {
        Self {
            objects: vec![None, None, None, None],
        }
    }

    fn add_object(&mut self, data: Vec<u8>) -> usize {
        self.objects.push(Some(data));
        self.objects.len()
    }

    fn set_object(&mut self, id: usize, data: Vec<u8>) {
        if id >= 1 && id <= self.objects.len() {
            self.objects[id - 1] = Some(data);
        }
    }

    fn add_stream(&mut self, content: &[u8]) -> usize {
        let mut stream = Vec::with_capacity(content.len() + 64);
        stream.extend_from_slice(format!("<< /Length {} >>\nstream\n", content.len()).as_bytes());
        stream.extend_from_slice(content);
        stream.extend_from_slice(b"\nendstream");
        self.add_object(stream)
    }

    fn add_page(&mut self, content: &[u8]) -> usize {
        let content_id = self.add_stream(content);
        let page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_WIDTH} {PAGE_HEIGHT}] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
        );
        self.add_object(page.into_bytes())
    }

    fn finish(mut self, page_ids: &[usize], title: &str, subject: &str) -> Vec<u8> {
        let mut kids = String::new();
        for (index, id) in page_ids.iter().enumerate() {
            if index > 0 {
                kids.push(' ');
            }
            let _ = write!(&mut kids, "{id} 0 R");
        }
        self.set_object(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        self.set_object(
            2,
            format!(
                "<< /Type /Pages /Kids [{kids}] /Count {} >>",
                page_ids.len()
            )
            .into_bytes(),
        );
        self.set_object(
            3,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        );
        let title_hex = pdf_utf16_hex(title);
        let subject_hex = pdf_utf16_hex(subject);
        self.set_object(
            4,
            format!(
                "<< /Title {title_hex} /Subject {subject_hex} /Creator (OpenAPE) /Producer (OpenAPE) >>"
            )
            .into_bytes(),
        );

        let mut output = Vec::new();
        output.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = Vec::with_capacity(self.objects.len() + 1);
        offsets.push(0usize);
        for (index, object) in self.objects.iter().enumerate() {
            let id = index + 1;
            offsets.push(output.len());
            output.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            output.extend_from_slice(object.as_deref().unwrap_or(b"null"));
            output.extend_from_slice(b"\nendobj\n");
        }
        let xref_offset = output.len();
        output.extend_from_slice(format!("xref\n0 {}\n", self.objects.len() + 1).as_bytes());
        output.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets.iter().skip(1) {
            output.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        output.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                self.objects.len() + 1
            )
            .as_bytes(),
        );
        output
    }
}

#[cfg(test)]
pub(super) fn render_chart(chart: &Chart) -> Vec<u8> {
    render_chart_with_coordinate(chart, None)
}

#[cfg(test)]
fn render_chart_with_coordinate(chart: &Chart, coordinate: Option<&CoordinateBasis>) -> Vec<u8> {
    let description = chart::describe(chart);
    let mut content = Vec::new();
    {
        let mut painter = PdfPainter::new(
            &mut content,
            CHART_SCALE,
            CHART_OFFSET_X,
            CHART_OFFSET_Y,
            PAGE_HEIGHT,
        );
        chart::paint(chart, coordinate, &mut painter);
    }
    {
        let mut footer = PdfPainter::new(&mut content, 1.0, 0.0, 0.0, PAGE_HEIGHT);
        footer.text(
            806.0,
            580.0,
            "OpenAPE - 1/1",
            8.0,
            Rgb::MUTED,
            TextAnchor::End,
        );
    }
    let mut builder = PdfBuilder::new();
    let page = builder.add_page(&content);
    let subject = format!(
        "{}; coordinate: {}; units: {}; missing: {}; coverage: {}",
        description.detail,
        coordinate.map_or_else(|| "none".to_owned(), CoordinateBasis::label),
        if description.units.is_empty() {
            "未声明".to_owned()
        } else {
            description.units.join(", ")
        },
        description.missing,
        chart::coverage_label(description.coverage)
    );
    builder.finish(&[page], &description.title, &subject)
}

pub(super) fn render_report(report: &ReportDocument) -> Vec<u8> {
    let summary_pages = summary_page_count(report.tracks.len());
    let event_pages = if report.events.is_empty() {
        0
    } else {
        report.events.len().div_ceil(20)
    };
    let total_pages = summary_pages + event_pages + report.charts.len();
    let mut builder = PdfBuilder::new();
    let mut page_ids = Vec::with_capacity(total_pages);
    let mut page_number = 0usize;
    let normalized_title = normalize_readable(&report.title);
    let display_title = if normalized_title.trim().is_empty() {
        "OpenAPE Replay Analysis Report"
    } else {
        normalized_title.as_str()
    };

    let mut track_index = 0usize;
    for summary_page in 0..summary_pages {
        let mut content = Vec::new();
        {
            let mut painter = PdfPainter::new(&mut content, 1.0, 0.0, 0.0, PAGE_HEIGHT);
            painter.text(
                34.0,
                48.0,
                display_title,
                20.0,
                Rgb::TITLE,
                TextAnchor::Start,
            );
            if summary_page == 0 {
                painter.text(
                    34.0,
                    76.0,
                    &format!(
                        "Batch {} · Software {} · {}",
                        report.batch, report.software_version, report.condition
                    ),
                    10.0,
                    Rgb::TEXT,
                    TextAnchor::Start,
                );
                painter.text(
                    34.0,
                    96.0,
                    &format!(
                        "Recordings {} · Samples {} · Valid {} · Missing {} · Events {}",
                        report.source_count,
                        report.total_samples,
                        report.total_valid,
                        report.total_missing,
                        report.events.len()
                    ),
                    10.0,
                    Rgb::TEXT,
                    TextAnchor::Start,
                );
                painter.text(
                    34.0,
                    116.0,
                    &format!(
                        "Vehicle {} · Coverage {}/{} ({})",
                        report.vehicle,
                        report.total_valid,
                        report.total_samples,
                        format_percent(if report.total_samples == 0 {
                            0.0
                        } else {
                            report.total_valid as f64 / report.total_samples as f64
                        })
                    ),
                    10.0,
                    Rgb::TEXT,
                    TextAnchor::Start,
                );
            }
            let (header_y, mut row_y, capacity) = if summary_page == 0 {
                (150.0, 178.0, 17usize)
            } else {
                (90.0, 118.0, 20usize)
            };
            draw_track_header(&mut painter, header_y);
            let end = (track_index + capacity).min(report.tracks.len());
            for track in &report.tracks[track_index..end] {
                draw_track_row(&mut painter, track, row_y);
                row_y += 24.0;
            }
            track_index = end;
            painter.text(
                806.0,
                580.0,
                &format!("OpenAPE - {}/{}", page_number + 1, total_pages),
                8.0,
                Rgb::MUTED,
                TextAnchor::End,
            );
        }
        page_ids.push(builder.add_page(&content));
        page_number += 1;
    }

    let mut event_index = 0usize;
    for _ in 0..event_pages {
        let mut content = Vec::new();
        {
            let mut painter = PdfPainter::new(&mut content, 1.0, 0.0, 0.0, PAGE_HEIGHT);
            painter.text(34.0, 48.0, "Events", 18.0, Rgb::TITLE, TextAnchor::Start);
            painter.text(34.0, 82.0, "Time (us)", 9.0, Rgb::TITLE, TextAnchor::Start);
            painter.text(130.0, 82.0, "Kind", 9.0, Rgb::TITLE, TextAnchor::Start);
            painter.text(320.0, 82.0, "Detail", 9.0, Rgb::TITLE, TextAnchor::Start);
            painter.line(34.0, 88.0, 806.0, 88.0, Rgb::AXIS, 1.0);
            let end = (event_index + 20).min(report.events.len());
            let mut y = 108.0;
            for (time_us, number, detail) in &report.events[event_index..end] {
                painter.text(
                    34.0,
                    y,
                    &time_us.to_string(),
                    9.0,
                    Rgb::TEXT,
                    TextAnchor::Start,
                );
                painter.text(
                    130.0,
                    y,
                    &truncate_chars(&format!("calibration #{number}"), 24),
                    9.0,
                    Rgb::TEXT,
                    TextAnchor::Start,
                );
                painter.text(
                    320.0,
                    y,
                    &truncate_chars(detail, 80),
                    9.0,
                    Rgb::TEXT,
                    TextAnchor::Start,
                );
                y += 22.0;
            }
            event_index = end;
            painter.text(
                806.0,
                580.0,
                &format!("OpenAPE - {}/{}", page_number + 1, total_pages),
                8.0,
                Rgb::MUTED,
                TextAnchor::End,
            );
        }
        page_ids.push(builder.add_page(&content));
        page_number += 1;
    }

    for chart in &report.charts {
        let mut content = Vec::new();
        {
            let mut painter = PdfPainter::new(
                &mut content,
                CHART_SCALE,
                CHART_OFFSET_X,
                CHART_OFFSET_Y,
                PAGE_HEIGHT,
            );
            chart::paint(&chart.chart, chart.coordinate.as_ref(), &mut painter);
        }
        {
            let mut footer = PdfPainter::new(&mut content, 1.0, 0.0, 0.0, PAGE_HEIGHT);
            footer.text(
                806.0,
                580.0,
                &format!("OpenAPE - {}/{}", page_number + 1, total_pages),
                8.0,
                Rgb::MUTED,
                TextAnchor::End,
            );
        }
        page_ids.push(builder.add_page(&content));
        page_number += 1;
    }

    if page_ids.is_empty() {
        let mut content = Vec::new();
        {
            let mut painter = PdfPainter::new(&mut content, 1.0, 0.0, 0.0, PAGE_HEIGHT);
            painter.text(
                34.0,
                48.0,
                display_title,
                20.0,
                Rgb::TITLE,
                TextAnchor::Start,
            );
        }
        let page = builder.add_page(&content);
        page_ids.push(page);
    }
    let subject = report_subject(report);
    builder.finish(&page_ids, &report.title, &subject)
}

fn summary_page_count(tracks: usize) -> usize {
    if tracks <= 17 {
        1
    } else {
        1 + (tracks - 17).div_ceil(20)
    }
}

fn report_subject(report: &ReportDocument) -> String {
    let mut units = Vec::new();
    for track in &report.tracks {
        if !track.summary.unit.trim().is_empty()
            && !units.iter().any(|unit| unit == &track.summary.unit)
        {
            units.push(track.summary.unit.clone());
        }
    }
    format!(
        "OpenAPE replay report; batch {}; units: {}; samples: {}; valid: {}; missing: {}; coverage: {}/{}; time basis: {}",
        report.batch,
        if units.is_empty() {
            "未声明".to_owned()
        } else {
            units.join(", ")
        },
        report.total_samples,
        report.total_valid,
        report.total_missing,
        report.total_valid,
        report.total_samples,
        super::ORIGINAL_TIME_BASIS
    )
}

const TRACK_COLUMNS: [(f32, &str, usize); 13] = [
    (34.0, "Track", 10),
    (88.0, "Source", 12),
    (150.0, "Channel", 20),
    (245.0, "Unit", 10),
    (310.0, "Samples", 6),
    (355.0, "Valid", 6),
    (400.0, "Missing", 6),
    (450.0, "Coverage N/D", 15),
    (545.0, "Gaps", 5),
    (580.0, "Min", 10),
    (625.0, "Max", 10),
    (670.0, "Mean", 10),
    (715.0, "Range", 22),
];

fn draw_track_header(painter: &mut PdfPainter<'_>, y: f32) {
    for (x, label, _) in TRACK_COLUMNS {
        painter.text(x, y, label, 8.0, Rgb::TITLE, TextAnchor::Start);
    }
    painter.line(34.0, y + 5.0, 806.0, y + 5.0, Rgb::AXIS, 1.0);
}

fn draw_track_row(painter: &mut PdfPainter<'_>, track: &super::ReportTrack, y: f32) {
    let summary = &track.summary;
    let stats = summary.stats;
    let values = [
        truncate_chars(&track.key, 8),
        truncate_chars(&track.source, 10),
        truncate_chars(&summary.id, 18),
        truncate_chars(&unit_or_undeclared(&summary.unit), 10),
        summary.samples.to_string(),
        summary.valid.to_string(),
        summary.missing.to_string(),
        format!(
            "{}/{} ({})",
            summary.valid,
            summary.samples,
            format_percent(summary.coverage)
        ),
        track.gaps.to_string(),
        stats.map_or_else(|| "-".to_owned(), |stats| format_number(stats.min)),
        stats.map_or_else(|| "-".to_owned(), |stats| format_number(stats.max)),
        stats.map_or_else(|| "-".to_owned(), |stats| format_number(stats.mean)),
        format_time_range(summary.first_time_us, summary.last_time_us),
    ];
    for ((x, _, max_chars), value) in TRACK_COLUMNS.iter().zip(values.iter()) {
        let value = truncate_chars(value, *max_chars);
        painter.text(*x, y, &value, 8.0, Rgb::TEXT, TextAnchor::Start);
    }
    painter.line(34.0, y + 6.0, 806.0, y + 6.0, Rgb::GRID, 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{Chart, Histogram};

    fn empty_report() -> ReportDocument {
        ReportDocument {
            title: "Report".into(),
            subtitle: "Replay".into(),
            batch: "batch-1".into(),
            vehicle: "vehicle".into(),
            condition: "idle".into(),
            software_version: "0.5".into(),
            source_count: 0,
            total_samples: 0,
            total_valid: 0,
            total_missing: 0,
            tracks: Vec::new(),
            charts: Vec::new(),
            events: Vec::new(),
        }
    }

    fn page_count(pdf: &[u8]) -> usize {
        pdf.windows(b"/Type /Page ".len())
            .filter(|part| *part == b"/Type /Page ")
            .count()
    }

    #[test]
    fn pdf_has_header_xref_and_eof() {
        let chart = Chart::Histogram(Histogram {
            id: "xcp:rpm".to_owned(),
            unit: "rpm".to_owned(),
            bins: Vec::new(),
            total: 0,
            missing: 2,
        });
        let bytes = render_chart(&chart);
        assert!(bytes.starts_with(b"%PDF-1.4"));
        assert!(bytes.windows(4).any(|window| window == b"xref"));
        assert!(bytes.ends_with(b"%%EOF\n"));
        assert!(bytes.windows(3).any(|window| window == b"rpm"));
        assert!(bytes.windows(3).any(|window| window == b"0/2"));
    }

    #[test]
    fn report_pdf_keeps_one_fallback_page_when_every_section_is_empty() {
        let pdf = render_report(&empty_report());
        assert_eq!(page_count(&pdf), 1);
        assert!(pdf.windows(8).any(|part| part == b"(Report)"));
        assert!(pdf.ends_with(b"%%EOF\n"));
    }

    #[test]
    fn report_pdf_counts_event_batches_and_chart_pages_in_order() {
        let mut report = empty_report();
        report.events = (0..21)
            .map(|index| (index, index, format!("event-{index}")))
            .collect();
        report.charts.push(super::super::ReportChart {
            name: "rpm".into(),
            title: "RPM".into(),
            chart: Chart::Histogram(Histogram {
                id: "xcp:rpm".into(),
                unit: "rpm".into(),
                bins: Vec::new(),
                total: 0,
                missing: 0,
            }),
            svg: String::new(),
            coordinate: None,
        });

        let pdf = render_report(&report);
        assert_eq!(page_count(&pdf), 4, "summary + two event pages + chart");
        assert!(pdf.windows(9).any(|part| part == b"(event-0)"));
        assert!(pdf.windows(10).any(|part| part == b"(event-20)"));
        assert!(pdf.windows(13).any(|part| part == b"OpenAPE - 4/4"));
        let chart_title = b"Histogram: xcp:rpm";
        assert!(
            pdf.windows(chart_title.len())
                .any(|part| part == chart_title)
        );
    }

    #[test]
    fn pdf_rect_distinguishes_fill_stroke_and_combined_paint() {
        for (fill, stroke, operator) in [
            (Some(Rgb::TITLE), None, "f"),
            (None, Some((Rgb::AXIS, 1.0)), "S"),
            (Some(Rgb::TITLE), Some((Rgb::AXIS, 1.0)), "B"),
        ] {
            let mut bytes = Vec::new();
            PdfPainter::new(&mut bytes, 2.0, 10.0, 20.0, 200.0)
                .rect(3.0, 4.0, 5.0, 6.0, fill, stroke);
            let text = String::from_utf8(bytes).expect("绘图指令为 ASCII");
            assert!(text.ends_with(&format!("16.00 160.00 10.00 12.00 re\n{operator}\n")));
        }
    }

    #[test]
    fn pdf_painter_skips_empty_shapes_and_maps_points_with_page_origin() {
        let mut content = Vec::new();
        {
            let mut painter = PdfPainter::new(&mut content, 2.0, 10.0, 20.0, 200.0);
            painter.rect(0.0, 0.0, 1.0, 1.0, None, None);
            painter.polygon(&[], Some(Rgb::TITLE), None);
            painter.text(0.0, 0.0, "", 10.0, Rgb::TEXT, TextAnchor::Start);
            painter.line(3.0, 4.0, 5.0, 6.0, Rgb::AXIS, 1.0);
        }
        let text = String::from_utf8(content).expect("PDF content is ASCII");
        assert!(!text.contains(" re\n"));
        assert!(!text.contains(" Tj ET"));
        assert!(text.contains("16.00 172.00 m 20.00 168.00 l S"));
    }
}

#[cfg(test)]
mod page_tests;
