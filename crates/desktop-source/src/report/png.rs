//! 纯标准库 PNG 输出：5×7 位图字体、图表栅格化与真实 PNG/zlib 编码。

use super::chart::{self, Painter, Rgb, TextAnchor};
use super::support::{
    ascii_text, format_number, format_percent, format_time_range, truncate_chars,
    unit_or_undeclared,
};
use super::{CoordinateBasis, ReportDocument};
use crate::analysis::Chart;

pub(super) struct Raster {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Raster {
    pub(super) fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![255; width.saturating_mul(height).saturating_mul(3)],
        }
    }

    fn set_pixel(&mut self, x: i32, y: i32, color: Rgb) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= self.width || y >= self.height {
            return;
        }
        let index = (y * self.width + x) * 3;
        if index + 2 < self.pixels.len() {
            self.pixels[index] = color.0;
            self.pixels[index + 1] = color.1;
            self.pixels[index + 2] = color.2;
        }
    }

    fn fill_rect_px(&mut self, left: i32, top: i32, right: i32, bottom: i32, color: Rgb) {
        let left = left.max(0);
        let top = top.max(0);
        let right = right.min(self.width as i32);
        let bottom = bottom.min(self.height as i32);
        if left >= right || top >= bottom {
            return;
        }
        for y in top..bottom {
            for x in left..right {
                self.set_pixel(x, y, color);
            }
        }
    }

    fn stroke_rect_px(&mut self, left: i32, top: i32, right: i32, bottom: i32, color: Rgb) {
        if left >= right || top >= bottom {
            return;
        }
        for x in left..=right {
            self.set_pixel(x, top, color);
            self.set_pixel(x, bottom, color);
        }
        for y in top..=bottom {
            self.set_pixel(left, y, color);
            self.set_pixel(right, y, color);
        }
    }

    fn draw_line(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, color: Rgb, thickness: i32) {
        let thickness = thickness.max(1);
        let mut x = x1;
        let mut y = y1;
        let dx = (x2 - x1).abs();
        let dy = -(y2 - y1).abs();
        let step_x = if x1 < x2 { 1 } else { -1 };
        let step_y = if y1 < y2 { 1 } else { -1 };
        let mut error = dx + dy;
        let half = thickness / 2;
        loop {
            if thickness <= 1 {
                self.set_pixel(x, y, color);
            } else {
                self.fill_rect_px(x - half, y - half, x + half + 1, y + half + 1, color);
            }
            if x == x2 && y == y2 {
                break;
            }
            let twice = 2 * error;
            if twice >= dy {
                error += dy;
                x += step_x;
            }
            if twice <= dx {
                error += dx;
                y += step_y;
            }
        }
    }

    fn fill_polygon(&mut self, points: &[(f32, f32)], color: Rgb) {
        if points.len() < 3 {
            return;
        }
        let min_y = points
            .iter()
            .map(|point| point.1)
            .fold(f32::INFINITY, f32::min)
            .floor() as i32;
        let max_y = points
            .iter()
            .map(|point| point.1)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil() as i32;
        let min_y = min_y.max(0);
        let max_y = max_y.min(self.height as i32 - 1);
        for y in min_y..=max_y {
            let scan_y = y as f32 + 0.5;
            let mut intersections = Vec::new();
            for index in 0..points.len() {
                let (x1, y1) = points[index];
                let (x2, y2) = points[(index + 1) % points.len()];
                if (y1 <= scan_y && y2 > scan_y) || (y2 <= scan_y && y1 > scan_y) {
                    let t = (scan_y - y1) / (y2 - y1);
                    intersections.push(x1 + (x2 - x1) * t);
                }
            }
            intersections.sort_by(|left, right| left.total_cmp(right));
            for pair in intersections.as_chunks::<2>().0 {
                let left = pair[0].floor() as i32;
                let right = pair[1].ceil() as i32;
                if right > left {
                    self.fill_rect_px(left, y, right, y + 1, color);
                }
            }
        }
    }

    fn draw_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        fill: Option<Rgb>,
        stroke: Option<(Rgb, f32)>,
    ) {
        let radius = radius.max(0.5);
        if let Some(fill) = fill {
            let min_x = (cx - radius).floor() as i32;
            let max_x = (cx + radius).ceil() as i32;
            let min_y = (cy - radius).floor() as i32;
            let max_y = (cy + radius).ceil() as i32;
            let radius_sq = radius * radius;
            for y in min_y.max(0)..=max_y.min(self.height as i32 - 1) {
                for x in min_x.max(0)..=max_x.min(self.width as i32 - 1) {
                    let dx = x as f32 + 0.5 - cx;
                    let dy = y as f32 + 0.5 - cy;
                    if dx * dx + dy * dy <= radius_sq {
                        self.set_pixel(x, y, fill);
                    }
                }
            }
        }
        if let Some((color, width)) = stroke {
            let segments = 32usize;
            let thickness = width.max(1.0).round() as i32;
            let mut previous = (cx + radius, cy);
            for index in 1..=segments {
                let angle = index as f32 / segments as f32 * std::f32::consts::TAU;
                let current = (cx + radius * angle.cos(), cy + radius * angle.sin());
                self.draw_line(
                    previous.0.round() as i32,
                    previous.1.round() as i32,
                    current.0.round() as i32,
                    current.1.round() as i32,
                    color,
                    thickness,
                );
                previous = current;
            }
        }
    }

    fn draw_text(&mut self, x: f32, y: f32, text: &str, size: f32, color: Rgb, anchor: TextAnchor) {
        let scale = ((size / 7.0).round() as i32).max(1);
        let text = ascii_text(text);
        if text.is_empty() {
            return;
        }
        let count = text.chars().count() as i32;
        let width = (count * 6 - 1) * scale;
        let height = 7 * scale;
        let top = y.round() as i32 - height;
        let start_x = match anchor {
            TextAnchor::Start => x.round() as i32,
            TextAnchor::Middle => x.round() as i32 - width / 2,
            TextAnchor::End => x.round() as i32 - width,
        };
        for (index, character) in text.chars().enumerate() {
            let glyph = glyph(character);
            let cell_x = start_x + index as i32 * 6 * scale;
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..5 {
                    if bits & (1 << (4 - col)) != 0 {
                        self.fill_rect_px(
                            cell_x + col * scale,
                            top + row as i32 * scale,
                            cell_x + (col + 1) * scale,
                            top + (row as i32 + 1) * scale,
                            color,
                        );
                    }
                }
            }
        }
    }

    fn blit_scaled(
        &mut self,
        source: &Raster,
        left: usize,
        top: usize,
        width: usize,
        height: usize,
    ) {
        if source.width == 0 || source.height == 0 || width == 0 || height == 0 {
            return;
        }
        for y in 0..height {
            let source_y = y * source.height / height;
            for x in 0..width {
                let source_x = x * source.width / width;
                let source_index = (source_y * source.width + source_x) * 3;
                let color = Rgb(
                    source.pixels[source_index],
                    source.pixels[source_index + 1],
                    source.pixels[source_index + 2],
                );
                self.set_pixel((left + x) as i32, (top + y) as i32, color);
            }
        }
    }

    fn encode_png(&self, metadata: &[(String, String)]) -> Vec<u8> {
        let pixel_bytes = self.width.saturating_mul(self.height).saturating_mul(3);
        let capacity = pixel_bytes
            .saturating_add(self.height.saturating_mul(6))
            .saturating_add(1024);
        let mut output = Vec::with_capacity(capacity);
        output.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&(self.width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(self.height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        write_chunk(&mut output, b"IHDR", &ihdr);
        for (key, value) in metadata {
            if key.is_empty() || key.len() > 79 || !key.is_ascii() {
                continue;
            }
            let mut data = Vec::with_capacity(key.len() + value.len() + 6);
            data.extend_from_slice(key.as_bytes());
            data.extend_from_slice(&[0, 0, 0, 0, 0]);
            data.extend_from_slice(value.as_bytes());
            write_chunk(&mut output, b"iTXt", &data);
        }
        let idat_start = output.len();
        output.extend_from_slice(&[0, 0, 0, 0]);
        output.extend_from_slice(b"IDAT");
        let data_start = output.len();
        self.write_zlib_stored(&mut output);
        let data_len = output.len() - data_start;
        output[idat_start..idat_start + 4].copy_from_slice(&(data_len as u32).to_be_bytes());
        let crc = crc32_parts(b"IDAT", &output[data_start..]);
        output.extend_from_slice(&crc.to_be_bytes());
        write_chunk(&mut output, b"IEND", &[]);
        output
    }

    fn write_zlib_stored(&self, output: &mut Vec<u8>) {
        output.extend_from_slice(&[0x78, 0x01]);
        let row_bytes = self.width.saturating_mul(3);
        let mut adler_a = 1u32;
        let mut adler_b = 0u32;
        if self.height == 0 {
            output.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
        } else {
            for y in 0..self.height {
                let row_start = y * row_bytes;
                let row = &self.pixels[row_start..row_start + row_bytes];
                let mut offset = 0usize;
                loop {
                    let include_filter = offset == 0;
                    let header_bytes = usize::from(include_filter);
                    let capacity = 65_535 - header_bytes;
                    let take = (row.len() - offset).min(capacity);
                    let last_row = y + 1 == self.height;
                    let last_block = last_row && offset + take == row.len();
                    let block_len = header_bytes + take;
                    output.push(if last_block { 0x01 } else { 0x00 });
                    let len = block_len as u16;
                    output.extend_from_slice(&len.to_le_bytes());
                    output.extend_from_slice(&(!len).to_le_bytes());
                    if include_filter {
                        output.push(0);
                        (adler_a, adler_b) = adler32_update(adler_a, adler_b, &[0]);
                    }
                    let chunk = &row[offset..offset + take];
                    output.extend_from_slice(chunk);
                    (adler_a, adler_b) = adler32_update(adler_a, adler_b, chunk);
                    offset += take;
                    if offset >= row.len() {
                        break;
                    }
                }
            }
        }
        output.extend_from_slice(&((adler_b << 16) | adler_a).to_be_bytes());
    }
}

impl Painter for Raster {
    fn rect(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        fill: Option<Rgb>,
        stroke: Option<(Rgb, f32)>,
    ) {
        let left = x.floor() as i32;
        let top = y.floor() as i32;
        let right = if width > 0.0 {
            (x + width).ceil().max(x + 1.0) as i32
        } else {
            left
        };
        let bottom = if height > 0.0 {
            (y + height).ceil().max(y + 1.0) as i32
        } else {
            top
        };
        if let Some(fill) = fill {
            self.fill_rect_px(left, top, right, bottom, fill);
        }
        if let Some((color, width)) = stroke {
            let thickness = width.max(1.0).round() as i32;
            for offset in 0..thickness {
                self.stroke_rect_px(
                    left + offset,
                    top + offset,
                    right - 1 - offset,
                    bottom - 1 - offset,
                    color,
                );
            }
        }
    }

    fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Rgb, width: f32) {
        self.draw_line(
            x1.round() as i32,
            y1.round() as i32,
            x2.round() as i32,
            y2.round() as i32,
            color,
            width.max(1.0).round() as i32,
        );
    }

    fn polyline(&mut self, points: &[(f32, f32)], color: Rgb, width: f32) {
        if points.is_empty() {
            return;
        }
        if points.len() == 1 {
            self.draw_circle(points[0].0, points[0].1, 2.8, Some(color), None);
            return;
        }
        for pair in points.windows(2) {
            self.line(pair[0].0, pair[0].1, pair[1].0, pair[1].1, color, width);
        }
    }

    fn polygon(&mut self, points: &[(f32, f32)], fill: Option<Rgb>, stroke: Option<(Rgb, f32)>) {
        if let Some(fill) = fill {
            self.fill_polygon(points, fill);
        }
        if let Some((color, width)) = stroke {
            self.polyline(points, color, width);
            if let (Some(first), Some(last)) = (points.first(), points.last()) {
                self.line(last.0, last.1, first.0, first.1, color, width);
            }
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
        self.draw_circle(cx, cy, radius, fill, stroke);
    }

    fn text(&mut self, x: f32, y: f32, text: &str, size: f32, color: Rgb, anchor: TextAnchor) {
        self.draw_text(x, y, text, size, color, anchor);
    }
}

pub(super) fn render_chart(chart: &Chart, coordinate: Option<&CoordinateBasis>) -> Vec<u8> {
    let mut raster = Raster::new(chart::WIDTH as usize, chart::HEIGHT as usize);
    chart::paint(chart, coordinate, &mut raster);
    raster.encode_png(&chart::metadata(chart, coordinate))
}

pub(super) fn render_report(report: &ReportDocument) -> Vec<u8> {
    const WIDTH: usize = 1120;
    const MARGIN: usize = 30;
    const MINI_WIDTH: usize = 520;
    const MINI_HEIGHT: usize = 292;
    const MINI_GAP: usize = 20;
    const ROW_HEIGHT: usize = 24;
    const MAX_SUMMARY_ROWS: usize = 20;
    const MAX_CHARTS: usize = 8;

    let summary_rows = report.tracks.len().min(MAX_SUMMARY_ROWS);
    let shown_charts = report.charts.len().min(MAX_CHARTS);
    let chart_rows = shown_charts.div_ceil(2);
    let header_bottom = 150;
    let table_top = header_bottom;
    let table_height = 44 + summary_rows * ROW_HEIGHT + 18;
    let charts_top = table_top + table_height + 12;
    let charts_height = chart_rows * (MINI_HEIGHT + 18);
    let footer_height = 42;
    let height = (charts_top + charts_height + footer_height).max(720);

    let mut raster = Raster::new(WIDTH, height);
    raster.rect(
        0.0,
        0.0,
        WIDTH as f32,
        height as f32,
        Some(Rgb::WHITE),
        None,
    );
    raster.text(
        MARGIN as f32,
        48.0,
        &report.title,
        22.0,
        Rgb::TITLE,
        TextAnchor::Start,
    );
    raster.text(
        MARGIN as f32,
        76.0,
        &format!(
            "{} - batch {} - software {}",
            report.subtitle, report.batch, report.software_version
        ),
        12.0,
        Rgb::TEXT,
        TextAnchor::Start,
    );
    raster.text(
        MARGIN as f32,
        102.0,
        &format!(
            "Recordings {} - Samples {} - Valid {} - Missing {} - Events {}",
            report.source_count,
            report.total_samples,
            report.total_valid,
            report.total_missing,
            report.events.len()
        ),
        12.0,
        Rgb::TEXT,
        TextAnchor::Start,
    );

    let columns = [
        (30.0, "Track", 10usize),
        (100.0, "Source", 12),
        (200.0, "Channel", 18),
        (330.0, "Unit", 11),
        (410.0, "Valid", 7),
        (465.0, "Missing", 8),
        (525.0, "Coverage N/D", 16),
        (650.0, "Gaps", 6),
        (700.0, "Min", 9),
        (750.0, "Max", 9),
        (800.0, "Mean", 9),
        (850.0, "Range", 30),
    ];
    let header_y = table_top as f32 + 28.0;
    for (x, label, _) in columns {
        raster.text(x, header_y, label, 12.0, Rgb::TITLE, TextAnchor::Start);
    }
    raster.line(
        MARGIN as f32,
        header_y + 8.0,
        (WIDTH - MARGIN) as f32,
        header_y + 8.0,
        Rgb::AXIS,
        1.0,
    );
    for (row, track) in report.tracks.iter().take(MAX_SUMMARY_ROWS).enumerate() {
        let y = header_y + 30.0 + row as f32 * ROW_HEIGHT as f32;
        let summary = &track.summary;
        let stats = summary.stats;
        let values = [
            truncate_chars(&track.key, 10),
            truncate_chars(&track.source, 12),
            truncate_chars(&summary.id, 18),
            truncate_chars(&unit_or_undeclared(&summary.unit), 11),
            summary.valid.to_string(),
            summary.missing.to_string(),
            format!(
                "{}/{} ({})",
                summary.valid,
                summary.samples,
                format_percent(summary.coverage)
            ),
            track.gaps.to_string(),
            stats.map_or_else(|| "—".to_owned(), |stats| format_number(stats.min)),
            stats.map_or_else(|| "—".to_owned(), |stats| format_number(stats.max)),
            stats.map_or_else(|| "—".to_owned(), |stats| format_number(stats.mean)),
            format_time_range(summary.first_time_us, summary.last_time_us),
        ];
        for ((x, _, max_chars), value) in columns.iter().zip(values.iter()) {
            let value = truncate_chars(value, *max_chars);
            raster.text(*x, y, &value, 12.0, Rgb::TEXT, TextAnchor::Start);
        }
        raster.line(
            MARGIN as f32,
            y + 6.0,
            (WIDTH - MARGIN) as f32,
            y + 6.0,
            Rgb::GRID,
            1.0,
        );
    }
    if report.tracks.len() > MAX_SUMMARY_ROWS {
        raster.text(
            MARGIN as f32,
            header_y + 30.0 + MAX_SUMMARY_ROWS as f32 * ROW_HEIGHT as f32,
            &format!(
                "Remaining {} recordings: see report.html or report.pdf",
                report.tracks.len() - MAX_SUMMARY_ROWS
            ),
            12.0,
            Rgb::MUTED,
            TextAnchor::Start,
        );
    }

    for (index, chart) in report.charts.iter().take(MAX_CHARTS).enumerate() {
        let column = index % 2;
        let row = index / 2;
        let left = MARGIN + column * (MINI_WIDTH + MINI_GAP);
        let top = charts_top + row * (MINI_HEIGHT + 18);
        let mut mini = Raster::new(chart::WIDTH as usize, chart::HEIGHT as usize);
        chart::paint(&chart.chart, chart.coordinate.as_ref(), &mut mini);
        raster.blit_scaled(&mini, left, top, MINI_WIDTH, MINI_HEIGHT);
        raster.rect(
            left as f32,
            top as f32,
            MINI_WIDTH as f32,
            MINI_HEIGHT as f32,
            None,
            Some((Rgb::MISSING_LINE, 1.0)),
        );
    }
    if report.charts.len() > MAX_CHARTS {
        raster.text(
            MARGIN as f32,
            (height.saturating_sub(footer_height) + 14) as f32,
            &format!(
                "Remaining {} charts: see report/*.png and report.html",
                report.charts.len() - MAX_CHARTS
            ),
            12.0,
            Rgb::MUTED,
            TextAnchor::Start,
        );
    }
    raster.text(
        MARGIN as f32,
        (height.saturating_sub(12)) as f32,
        "OpenAPE - report.png - missing values and units are shown in the summary and chart footers",
        12.0,
        Rgb::MUTED,
        TextAnchor::Start,
    );

    let summary = report
        .tracks
        .iter()
        .map(|track| {
            format!(
                "{} {} unit={} samples={} valid={} missing={} coverage={}/{} ({}) gaps={} time_basis={}",
                track.key,
                track.summary.id,
                unit_or_undeclared(&track.summary.unit),
                track.summary.samples,
                track.summary.valid,
                track.summary.missing,
                track.summary.valid,
                track.summary.samples,
                format_percent(track.summary.coverage),
                track.gaps,
                super::ORIGINAL_TIME_BASIS
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let metadata = vec![
        ("Title".to_owned(), report.title.clone()),
        ("Template".to_owned(), "openape-report/1".to_owned()),
        ("Units".to_owned(), summary.clone()),
        (
            "Missing".to_owned(),
            format!(
                "{} (coverage {}/{}, {})",
                report.total_missing,
                report.total_valid,
                report.total_samples,
                format_percent(if report.total_samples == 0 {
                    0.0
                } else {
                    report.total_valid as f64 / report.total_samples as f64
                })
            ),
        ),
        ("Summary".to_owned(), summary),
    ];
    raster.encode_png(&metadata)
}

fn write_chunk(output: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    output.extend_from_slice(kind);
    output.extend_from_slice(data);
    let crc = crc32_parts(kind, data);
    output.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_parts(kind: &[u8], data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32_update(mut a: u32, mut b: u32, bytes: &[u8]) -> (u32, u32) {
    for chunk in bytes.chunks(5_552) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    (a, b)
}

fn glyph(character: char) -> [u8; 7] {
    let character = character.to_ascii_uppercase();
    match character {
        ' ' => [0, 0, 0, 0, 0, 0, 0],
        '!' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100,
        ],
        '"' => [
            0b01010, 0b01010, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000,
        ],
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        '$' => [
            0b00100, 0b01111, 0b10100, 0b01110, 0b00101, 0b11110, 0b00100,
        ],
        '%' => [
            0b11001, 0b11010, 0b00100, 0b00100, 0b01011, 0b10011, 0b00000,
        ],
        '&' => [
            0b01100, 0b10010, 0b10100, 0b01000, 0b10101, 0b10010, 0b01101,
        ],
        '\'' => [
            0b00100, 0b00100, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000,
        ],
        '(' => [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
        ')' => [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
        '*' => [
            0b00000, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0b00000,
        ],
        '+' => [
            0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000,
        ],
        ',' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00110, 0b00100, 0b01000,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00110, 0b00110,
        ],
        '/' => [
            0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        ':' => [
            0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000,
        ],
        ';' => [
            0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b01000,
        ],
        '<' => [
            0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010,
        ],
        '=' => [
            0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000,
        ],
        '>' => [
            0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000,
        ],
        '?' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100,
        ],
        '@' => [
            0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110,
        ],
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '[' => [
            0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110,
        ],
        '\\' => [
            0b10000, 0b01000, 0b01000, 0b00100, 0b00010, 0b00010, 0b00001,
        ],
        ']' => [
            0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110,
        ],
        '^' => [
            0b00100, 0b01010, 0b10001, 0b00000, 0b00000, 0b00000, 0b00000,
        ],
        '_' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
        '`' => [
            0b01000, 0b00100, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000,
        ],
        '{' => [
            0b00010, 0b00100, 0b00100, 0b01000, 0b00100, 0b00100, 0b00010,
        ],
        '|' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        '}' => [
            0b01000, 0b00100, 0b00100, 0b00010, 0b00100, 0b00100, 0b01000,
        ],
        '~' => [
            0b00000, 0b00000, 0b01000, 0b10101, 0b00010, 0b00000, 0b00000,
        ],
        '°' => [
            0b00110, 0b01001, 0b00110, 0b00000, 0b00000, 0b00000, 0b00000,
        ],
        'µ' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01111, 0b00001,
        ],
        '±' => [
            0b00100, 0b01110, 0b00100, 0b00000, 0b11111, 0b00000, 0b00000,
        ],
        '×' => [
            0b00000, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b00000,
        ],
        'Δ' => [
            0b00100, 0b00100, 0b01010, 0b01010, 0b10001, 0b10001, 0b11111,
        ],
        _ => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{Chart, Histogram};

    #[test]
    fn png_has_real_signature_chunks_and_metadata() {
        let chart = Chart::Histogram(Histogram {
            id: "xcp:rpm".to_owned(),
            unit: "rpm".to_owned(),
            bins: Vec::new(),
            total: 0,
            missing: 3,
        });
        let bytes = render_chart(&chart, None);
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(bytes.windows(4).any(|window| window == b"IHDR"));
        assert!(bytes.windows(4).any(|window| window == b"IDAT"));
        assert!(bytes.windows(4).any(|window| window == b"IEND"));
        assert!(bytes.windows(6).any(|window| window == b"xcp:rp"));
        assert!(bytes.windows(15).any(|window| window == b"CoverageNumerat"));
        assert!(bytes.windows(3).any(|window| window == b"0/3"));
    }

    #[test]
    fn png_streams_valid_stored_zlib_blocks() {
        let mut raster = Raster::new(3, 2);
        raster.set_pixel(0, 0, Rgb(1, 2, 3));
        raster.set_pixel(2, 1, Rgb(4, 5, 6));
        let png = raster.encode_png(&[]);
        let type_pos = png
            .windows(4)
            .position(|window| window == b"IDAT")
            .expect("IDAT chunk");
        let length =
            u32::from_be_bytes(png[type_pos - 4..type_pos].try_into().expect("IDAT length"))
                as usize;
        let data = &png[type_pos + 4..type_pos + 4 + length];
        assert_eq!(&data[..2], &[0x78, 0x01]);
        let mut cursor = 2usize;
        let mut raw = Vec::new();
        let mut final_block = false;
        while !final_block {
            let header = data[cursor];
            final_block = header & 1 != 0;
            assert_eq!(header & 0xfe, 0);
            let len = u16::from_le_bytes([data[cursor + 1], data[cursor + 2]]);
            let nlen = u16::from_le_bytes([data[cursor + 3], data[cursor + 4]]);
            assert_eq!(nlen, !len);
            let start = cursor + 5;
            let end = start + usize::from(len);
            raw.extend_from_slice(&data[start..end]);
            cursor = end;
        }
        let expected_adler = adler32_update(1, 0, &raw);
        let stored_adler =
            u32::from_be_bytes(data[cursor..cursor + 4].try_into().expect("Adler-32 bytes"));
        assert_eq!(stored_adler, (expected_adler.1 << 16) | expected_adler.0);
        assert_eq!(cursor + 4, data.len());
        assert_eq!(raw.len(), 2 * (1 + 3 * 3));
        assert_eq!(raw[0], 0);
        assert_eq!(raw[10], 0);
        assert_eq!(&raw[1..4], &[1, 2, 3]);
        assert_eq!(&raw[17..20], &[4, 5, 6]);
        let stored_crc = u32::from_be_bytes(
            png[type_pos + 4 + length..type_pos + 8 + length]
                .try_into()
                .expect("IDAT CRC"),
        );
        assert_eq!(stored_crc, crc32_parts(b"IDAT", data));
        assert_eq!(
            &png[png.len() - 12..],
            b"\x00\x00\x00\x00IEND\xae\x42\x60\x82"
        );
    }
}
