//! PNG/PDF 时序、散点和分布图。
use super::*;

pub(super) fn paint_overlay(
    overlay: &Overlay,
    coordinate: Option<&CoordinateBasis>,
    painter: &mut impl Painter,
) {
    if let Some(first) = overlay.series.first() {
        let unit = first.unit.trim();
        if overlay
            .series
            .iter()
            .any(|series| series.unit.trim() != unit)
        {
            paint_error(
                "多录制对齐叠加",
                "不同单位不能共用同一纵轴：请按单位拆分叠加",
                painter,
            );
            return;
        }
    }
    paint_background(painter);
    let title = format!(
        "Overlay ({}) · {} series",
        alignment_label(overlay.alignment),
        overlay.series.len()
    );
    paint_title(painter, &title);
    paint_coordinate(coordinate, painter);
    let frame = Frame::new(false);
    let plot::Extent {
        x_min,
        x_max,
        y_min,
        y_max,
        valid_count,
        missing_count,
    } = plot::overlay_extent(overlay);
    let coverage = CoverageRatio::new(valid_count, valid_count.saturating_add(missing_count));
    let mut note = format!(
        "Alignment: {} · Series {} · Valid {} · Missing {} · 覆盖率 {}",
        alignment_label(overlay.alignment),
        overlay.series.len(),
        valid_count,
        missing_count,
        coverage_label(coverage)
    );
    if let Some(gap) = overlay.gap_us {
        note.push_str(&format!(
            " · Gap threshold {} ms",
            format_number(gap as f64 / 1000.0)
        ));
    }
    if valid_count == 0 {
        paint_empty(painter, &frame, &note);
        return;
    }
    let (x_range_min, x_range_max) = axis_range(x_min, x_max);
    let (y_range_min, y_range_max) = axis_range(y_min, y_max);
    let y_label = axis_label(
        "Value",
        overlay
            .series
            .first()
            .map(|series| series.unit.as_str())
            .unwrap_or(""),
    );
    let x_axis = Axis::linear(
        coordinate
            .map_or_else(
                || alignment_axis_label(overlay.alignment),
                CoordinateBasis::svg_axis_label,
            )
            .to_owned(),
        x_range_min,
        x_range_max,
    );
    let y_axis = Axis::linear(y_label, y_range_min, y_range_max);
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let mut legend = Vec::new();
    for (index, series) in overlay.series.iter().enumerate() {
        let color = SERIES_COLORS[index % SERIES_COLORS.len()];
        let mut run = Vec::new();
        for segment in plot::runs(&series.points, overlay.gap_us) {
            run.clear();
            run.extend(segment.iter().map(|&(time_us, value)| {
                (
                    map_x(
                        time_us as f64 / 1_000_000.0,
                        x_range_min,
                        x_range_max,
                        &frame,
                    ),
                    map_y(value, y_range_min, y_range_max, &frame),
                )
            }));
            paint_finite_line(painter, &run, color, 1.8);
        }
        legend.push((
            format!(
                "{} / {} [{}]",
                series.recording,
                series.id,
                unit_or_undeclared(&series.unit)
            ),
            color,
        ));
    }
    draw_legend(painter, &frame, &legend);
    paint_footer(painter, &note);
}

pub(super) fn paint_scatter(
    scatter: &Scatter,
    coordinate: Option<&CoordinateBasis>,
    painter: &mut impl Painter,
) {
    paint_background(painter);
    paint_title(
        painter,
        &format!("XY Scatter: {} vs {}", scatter.x_id, scatter.y_id),
    );
    paint_coordinate(coordinate, painter);
    let frame = Frame::new(false);
    let plot::Extent {
        x_min,
        x_max,
        y_min,
        y_max,
        valid_count,
        ..
    } = plot::extent(scatter.points.iter().copied());
    let coverage = scatter_coverage(scatter);
    let note = format!(
        "Paired {} · X missing {} · Y missing {} · Skipped {} · 覆盖率 {}",
        valid_count,
        scatter.x_missing,
        scatter.y_missing,
        scatter.skipped,
        coverage_label(coverage)
    );
    if valid_count == 0 {
        paint_empty(painter, &frame, &note);
        return;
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
    draw_axes(painter, &frame, &x_axis, &y_axis);
    for &(x, y) in &scatter.points {
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        painter.circle(
            map_x(x, x_range_min, x_range_max, &frame),
            map_y(y, y_range_min, y_range_max, &frame),
            2.8,
            Some(Rgb::BLUE),
            None,
        );
    }
    paint_footer(painter, &note);
}

pub(super) fn paint_histogram(histogram: &Histogram, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(painter, &format!("Histogram: {}", histogram.id));
    let frame = Frame::new(false);
    let coverage = histogram_coverage(histogram);
    let note = format!(
        "Valid {} · Missing {} · Bins {} · 覆盖率 {}",
        histogram.total,
        histogram.missing,
        histogram.bins.len(),
        coverage_label(coverage)
    );
    if histogram.bins.is_empty() {
        paint_empty(painter, &frame, &note);
        return;
    }
    let x_min = histogram.bins[0].lower;
    let x_max = histogram.bins[histogram.bins.len() - 1].upper;
    let x_axis = Axis::linear(axis_label(&histogram.id, &histogram.unit), x_min, x_max);
    let y_axis = Axis::frequency("Count", histogram);
    draw_axes(painter, &frame, &x_axis, &y_axis);
    for bin in &histogram.bins {
        if bin.count == 0 {
            continue;
        }
        let x0 = map_x(bin.lower, x_min, x_max, &frame);
        let x1 = map_x(bin.upper, x_min, x_max, &frame);
        let width = (x1 - x0).max(0.5);
        let height = bin.count as f64 / y_axis.max * f64::from(frame.height);
        let y = frame.top + frame.height - height as f32;
        painter.rect(
            x0,
            y,
            width,
            height as f32,
            Some(Rgb(59, 130, 246)),
            Some((Rgb::BLUE_DARK, 0.8)),
        );
        if histogram.bins.len() <= 24 {
            painter.text(
                x0 + width / 2.0,
                y - 3.0,
                &bin.count.to_string(),
                12.0,
                Rgb::TEXT,
                TextAnchor::Middle,
            );
        }
    }
    paint_footer(painter, &note);
}

pub(super) fn paint_box_plot(boxes: &[BoxPlot], painter: &mut impl Painter) {
    if let Some(first) = boxes.first() {
        let unit = first.unit.trim();
        if boxes.iter().any(|plot| plot.unit.trim() != unit) {
            paint_error(
                "箱线图",
                "不同单位不能共用同一纵轴：请按单位拆分叠加",
                painter,
            );
            return;
        }
    }
    paint_background(painter);
    paint_title(painter, "Box Plot");
    let frame = Frame::new(false);
    let coverage = box_coverage(boxes);
    if boxes.is_empty() {
        paint_empty(
            painter,
            &frame,
            &format!("Groups 0 · 覆盖率 {}", coverage_label(coverage)),
        );
        return;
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
    let y_label = axis_label(
        "Value",
        boxes.first().map(|plot| plot.unit.as_str()).unwrap_or(""),
    );
    let x_axis = Axis {
        label: String::new(),
        min: 0.0,
        max: boxes.len() as f64,
        ticks: Vec::new(),
    };
    let y_axis = Axis::linear(y_label, y_range_min, y_range_max);
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let slot = frame.width / boxes.len() as f32;
    for (index, plot) in boxes.iter().enumerate() {
        let center = frame.left + slot * (index as f32 + 0.5);
        let half = (slot * 0.28).min(34.0);
        let color = SERIES_COLORS[index % SERIES_COLORS.len()];
        let y_upper = map_y(plot.upper_whisker, y_range_min, y_range_max, &frame);
        let y_lower = map_y(plot.lower_whisker, y_range_min, y_range_max, &frame);
        let y_q1 = map_y(plot.q1, y_range_min, y_range_max, &frame);
        let y_q3 = map_y(plot.q3, y_range_min, y_range_max, &frame);
        let y_median = map_y(plot.median, y_range_min, y_range_max, &frame);
        painter.line(center, y_upper, center, y_lower, Rgb::TEXT, 1.2);
        painter.line(
            center - half * 0.5,
            y_upper,
            center + half * 0.5,
            y_upper,
            Rgb::TEXT,
            1.2,
        );
        painter.line(
            center - half * 0.5,
            y_lower,
            center + half * 0.5,
            y_lower,
            Rgb::TEXT,
            1.2,
        );
        let box_top = y_q3.min(y_q1);
        let box_height = (y_q3 - y_q1).abs().max(0.8);
        painter.rect(
            center - half,
            box_top,
            half * 2.0,
            box_height,
            Some(mix((color.0, color.1, color.2), (255, 255, 255), 0.65)),
            Some((color, 1.4)),
        );
        painter.line(center - half, y_median, center + half, y_median, color, 2.2);
        for &outlier in &plot.outliers {
            let py = map_y(outlier, y_range_min, y_range_max, &frame);
            painter.circle(center, py, 2.6, Some(Rgb::WHITE), Some((color, 1.2)));
        }
        let label = axis_label(&plot.id, &plot.unit);
        let short = if label.chars().count() <= 18 {
            label
        } else {
            format!("{}…", label.chars().take(17).collect::<String>())
        };
        painter.text(
            center,
            frame.top + frame.height + 18.0,
            &short,
            12.0,
            Rgb::TEXT,
            TextAnchor::Middle,
        );
    }
    paint_footer(
        painter,
        &format!(
            "Groups {} · Valid {} · Missing {} · 覆盖率 {}",
            boxes.len(),
            total,
            missing,
            coverage_label(coverage)
        ),
    );
}
