//! 时序、散点和分布 SVG。
use super::{
    Axis, BoxPlot, Frame, Histogram, Overlay, PlotRange, SERIES_COLORS, Scatter, TEXT_COLOR,
    alignment_label, axis_label, axis_range, draw_axes, draw_legend, empty_plot, escape_xml,
    footer, format_number, map_x, map_y, plot, svg_end, svg_start,
};
use std::fmt::Write as _;

fn draw_run(output: &mut String, frame: &Frame, run: &[(i64, f64)], color: &str, range: PlotRange) {
    if run.is_empty() {
        return;
    }
    if run.len() == 1 {
        let (x, y) = run[0];
        let px = map_x(x as f64 / 1_000_000.0, range.x_min, range.x_max, frame);
        let py = map_y(y, range.y_min, range.y_max, frame);
        let _ = write!(
            output,
            r#"<circle cx="{px:.2}" cy="{py:.2}" r="2.5" fill="{color}"/>"#
        );
    } else {
        let _ = write!(
            output,
            r#"<polyline fill="none" stroke="{color}" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round" points=""#
        );
        for (index, &(x, y)) in run.iter().enumerate() {
            if index > 0 {
                output.push(' ');
            }
            let _ = write!(
                output,
                "{:.2},{:.2}",
                map_x(x as f64 / 1_000_000.0, range.x_min, range.x_max, frame),
                map_y(y, range.y_min, range.y_max, frame)
            );
        }
        output.push_str(r#""/>"#);
    }
}

pub(super) fn overlay_svg(overlay: &Overlay) -> String {
    let title = format!("多录制对齐叠加（{}）", alignment_label(overlay.alignment));
    let mut output = svg_start(&title);
    let frame = Frame::new(false);
    let plot::Extent {
        x_min,
        x_max,
        y_min,
        y_max,
        valid_count,
        missing_count,
    } = plot::overlay_extent(overlay);
    if valid_count == 0 {
        empty_plot(&mut output, &frame);
        footer(&mut output, "无有效样本");
        return svg_end(output);
    }
    let (x_range_min, x_range_max) = axis_range(x_min, x_max);
    let (y_range_min, y_range_max) = axis_range(y_min, y_max);
    let x_axis = Axis::linear("相对时间 [s]".to_owned(), x_range_min, x_range_max);
    let y_axis = Axis::linear("值".to_owned(), y_range_min, y_range_max);
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    let range = PlotRange {
        x_min: x_range_min,
        x_max: x_range_max,
        y_min: y_range_min,
        y_max: y_range_max,
    };
    let mut legend = Vec::new();
    for (index, series) in overlay.series.iter().enumerate() {
        let color = SERIES_COLORS[index % SERIES_COLORS.len()];
        for run in plot::runs(&series.points, overlay.gap_us) {
            draw_run(&mut output, &frame, run, color, range);
        }
        legend.push((
            format!(
                "{} / {}",
                series.recording,
                axis_label(&series.id, &series.unit)
            ),
            color.to_owned(),
        ));
    }
    draw_legend(&mut output, &frame, &legend);
    let mut note = format!(
        "对齐: {} · 通道 {} · 有效点 {} · 缺测点 {}",
        alignment_label(overlay.alignment),
        overlay.series.len(),
        valid_count,
        missing_count
    );
    if let Some(gap) = overlay.gap_us {
        let _ = write!(
            note,
            " · 断线阈值 {} ms",
            format_number(gap as f64 / 1000.0)
        );
    }
    footer(&mut output, &note);
    svg_end(output)
}

pub(super) fn scatter_svg(scatter: &Scatter) -> String {
    let mut output = svg_start(&format!("XY 散点：{} vs {}", scatter.x_id, scatter.y_id));
    let frame = Frame::new(false);
    let plot::Extent {
        x_min,
        x_max,
        y_min,
        y_max,
        valid_count,
        ..
    } = plot::extent(scatter.points.iter().copied());
    let note = format!(
        "配对 {} · X 缺测 {} · Y 缺测 {} · 跳过 {}",
        valid_count, scatter.x_missing, scatter.y_missing, scatter.skipped
    );
    if valid_count == 0 {
        empty_plot(&mut output, &frame);
        footer(&mut output, &note);
        return svg_end(output);
    }
    let (x_range_min, x_range_max) = axis_range(x_min, x_max);
    let (y_range_min, y_range_max) = axis_range(y_min, y_max);
    let x_axis = Axis::linear(
        axis_label(&scatter.x_id, &scatter.x_unit),
        x_range_min,
        x_range_max,
    );
    let y_axis = Axis::linear(
        axis_label(&scatter.y_id, &scatter.y_unit),
        y_range_min,
        y_range_max,
    );
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    for &(x, y) in &scatter.points {
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        let px = map_x(x, x_range_min, x_range_max, &frame);
        let py = map_y(y, y_range_min, y_range_max, &frame);
        let _ = write!(
            output,
            r##"<circle cx="{px:.2}" cy="{py:.2}" r="2.8" fill="#2563eb" fill-opacity="0.72"/>"##
        );
    }
    footer(&mut output, &note);
    svg_end(output)
}

pub(super) fn histogram_svg(histogram: &Histogram) -> String {
    let mut output = svg_start(&format!("直方图：{}", histogram.id));
    let frame = Frame::new(false);
    let note = format!(
        "有效 {} · 缺测 {} · 分箱 {}",
        histogram.total,
        histogram.missing,
        histogram.bins.len()
    );
    if histogram.bins.is_empty() {
        empty_plot(&mut output, &frame);
        footer(&mut output, &note);
        return svg_end(output);
    }
    let x_min = histogram.bins[0].lower;
    let x_max = histogram.bins[histogram.bins.len() - 1].upper;
    let x_axis = Axis::linear(axis_label(&histogram.id, &histogram.unit), x_min, x_max);
    let y_axis = Axis::frequency("频数", histogram);
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    for bin in &histogram.bins {
        if bin.count == 0 {
            continue;
        }
        let x0 = map_x(bin.lower, x_min, x_max, &frame);
        let x1 = map_x(bin.upper, x_min, x_max, &frame);
        let width = (x1 - x0).max(0.5);
        let height = bin.count as f64 / y_axis.max * frame.height;
        let y = frame.top + frame.height - height;
        let _ = write!(
            output,
            r##"<rect x="{x0:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}" fill="#3b82f6" stroke="#1d4ed8" stroke-width="0.8"/>"##
        );
        if histogram.bins.len() <= 24 {
            let _ = write!(
                output,
                r#"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="{}">{}</text>"#,
                x0 + width / 2.0,
                y - 3.0,
                TEXT_COLOR,
                bin.count
            );
        }
    }
    footer(&mut output, &note);
    svg_end(output)
}

pub(super) fn box_plot_svg(boxes: &[BoxPlot]) -> String {
    let mut output = svg_start("箱线图");
    let frame = Frame::new(false);
    if boxes.is_empty() {
        empty_plot(&mut output, &frame);
        footer(&mut output, "分组 0");
        return svg_end(output);
    }
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    let mut total = 0usize;
    let mut missing = 0usize;
    for plot in boxes {
        y_min = y_min.min(plot.lower_whisker);
        y_max = y_max.max(plot.upper_whisker);
        for &outlier in &plot.outliers {
            y_min = y_min.min(outlier);
            y_max = y_max.max(outlier);
        }
        total += plot.count;
        missing += plot.missing;
    }
    let (y_range_min, y_range_max) = axis_range(y_min, y_max);
    let same_unit = boxes.windows(2).all(|pair| pair[0].unit == pair[1].unit);
    let y_label = if same_unit {
        axis_label("值", &boxes[0].unit)
    } else {
        "值（各组单位见横轴）".to_owned()
    };
    let x_axis = Axis {
        label: String::new(),
        min: 0.0,
        max: boxes.len() as f64,
        ticks: Vec::new(),
    };
    let y_axis = Axis::linear(y_label, y_range_min, y_range_max);
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    let slot = frame.width / boxes.len() as f64;
    for (index, plot) in boxes.iter().enumerate() {
        let center = frame.left + slot * (index as f64 + 0.5);
        let half = (slot * 0.28).min(34.0);
        let color = SERIES_COLORS[index % SERIES_COLORS.len()];
        let y_upper = map_y(plot.upper_whisker, y_range_min, y_range_max, &frame);
        let y_lower = map_y(plot.lower_whisker, y_range_min, y_range_max, &frame);
        let y_q1 = map_y(plot.q1, y_range_min, y_range_max, &frame);
        let y_q3 = map_y(plot.q3, y_range_min, y_range_max, &frame);
        let y_median = map_y(plot.median, y_range_min, y_range_max, &frame);
        let _ = write!(
            output,
            r##"<line x1="{center:.2}" y1="{y_upper:.2}" x2="{center:.2}" y2="{y_lower:.2}" stroke="#374151" stroke-width="1.2"/>"##
        );
        let _ = write!(
            output,
            r##"<line x1="{:.2}" y1="{y_upper:.2}" x2="{:.2}" y2="{y_upper:.2}" stroke="#374151" stroke-width="1.2"/>"##,
            center - half * 0.5,
            center + half * 0.5
        );
        let _ = write!(
            output,
            r##"<line x1="{:.2}" y1="{y_lower:.2}" x2="{:.2}" y2="{y_lower:.2}" stroke="#374151" stroke-width="1.2"/>"##,
            center - half * 0.5,
            center + half * 0.5
        );
        let box_top = y_q3.min(y_q1);
        let box_height = (y_q3 - y_q1).abs().max(0.8);
        let _ = write!(
            output,
            r#"<rect x="{:.2}" y="{box_top:.2}" width="{:.2}" height="{box_height:.2}" fill="{color}" fill-opacity="0.25" stroke="{color}" stroke-width="1.4"/>"#,
            center - half,
            half * 2.0
        );
        let _ = write!(
            output,
            r#"<line x1="{:.2}" y1="{y_median:.2}" x2="{:.2}" y2="{y_median:.2}" stroke="{color}" stroke-width="2.2"/>"#,
            center - half,
            center + half
        );
        for &outlier in &plot.outliers {
            let py = map_y(outlier, y_range_min, y_range_max, &frame);
            let _ = write!(
                output,
                r##"<circle cx="{center:.2}" cy="{py:.2}" r="2.6" fill="#ffffff" stroke="{color}" stroke-width="1.2"/>"##
            );
        }
        let label = axis_label(&plot.id, &plot.unit);
        let _ = write!(
            output,
            r#"<text x="{center:.2}" y="{:.2}" text-anchor="middle" font-size="11" fill="{}">{}</text>"#,
            frame.top + frame.height + 18.0,
            TEXT_COLOR,
            escape_xml(&label)
        );
    }
    footer(
        &mut output,
        &format!("分组 {} · 有效 {} · 缺测 {}", boxes.len(), total, missing),
    );
    svg_end(output)
}
