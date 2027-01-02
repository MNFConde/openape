//! 网格、覆盖、差异与三维投影 SVG。
use super::{
    AXIS_COLOR, Axis, Comparison, Contours, Coverage, Frame, Heatmap, Projection3d, SERIES_COLORS,
    View, axis_label, diverging_color, draw_axes, draw_colorbar, empty_plot, escape_xml, footer,
    format_number, grid_bounds, map_x, map_y, missing_pattern, percent, plot, sequential_color,
    signed_number, svg_end, svg_start, unit_suffix,
};
use std::fmt::Write as _;

fn draw_grid_cells<F>(
    output: &mut String,
    frame: &Frame,
    x_bounds: &[f64],
    y_bounds: &[f64],
    mut draw_cell: F,
) where
    F: FnMut(&mut String, usize, usize, f64, f64, f64, f64),
{
    let (Some(&x_min), Some(&x_max)) = (x_bounds.first(), x_bounds.last()) else {
        return;
    };
    let (Some(&y_min), Some(&y_max)) = (y_bounds.first(), y_bounds.last()) else {
        return;
    };
    for row in 0..y_bounds.len().saturating_sub(1) {
        let top = map_y(y_bounds[row + 1], y_min, y_max, frame);
        let height = (map_y(y_bounds[row], y_min, y_max, frame) - top).max(0.5);
        for col in 0..x_bounds.len().saturating_sub(1) {
            let left = map_x(x_bounds[col], x_min, x_max, frame);
            let width = (map_x(x_bounds[col + 1], x_min, x_max, frame) - left).max(0.5);
            draw_cell(output, row, col, left, top, width, height);
        }
    }
}

pub(super) fn heatmap_svg(map: &Heatmap) -> String {
    let mut output = svg_start(&format!("Map 热力图：{}", map.id));
    let frame = Frame::new(true);
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    let x_axis = Axis::sampled(axis_label("X", &map.x_unit), &x_bounds, &map.x_axis, 8);
    let y_axis = Axis::sampled(axis_label("Y", &map.y_unit), &y_bounds, &map.y_axis, 8);
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    missing_pattern(&mut output);
    let stats = map.stats();
    let (min, max) = stats.map_or((0.0, 0.0), |stats| (stats.min, stats.max));
    let label_cells = map.values.iter().map(Vec::len).sum::<usize>() <= 64;
    draw_grid_cells(
        &mut output,
        &frame,
        &x_bounds,
        &y_bounds,
        |output, row, col, left, top, width, height| {
            let value = map
                .values
                .get(row)
                .and_then(|values| values.get(col))
                .copied()
                .flatten();
            match value {
                Some(value) if value.is_finite() => {
                    let t = plot::fraction(value, min, max);
                    let fill = sequential_color(t);
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="{fill}" stroke="#ffffff" stroke-width="1"/>"##
                    );
                    if label_cells {
                        let text_color = if t > 0.55 { "#ffffff" } else { "#111827" };
                        let _ = write!(
                            output,
                            r#"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="{text_color}">{}</text>"#,
                            left + width / 2.0,
                            top + height / 2.0 + 3.5,
                            escape_xml(&format_number(value))
                        );
                    }
                }
                _ => {
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="url(#missing-hatch)" stroke="#d1d5db" stroke-width="0.8"/>"##
                    );
                    if label_cells {
                        let _ = write!(
                            output,
                            r##"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="#6b7280">缺测</text>"##,
                            left + width / 2.0,
                            top + height / 2.0 + 3.5
                        );
                    }
                }
            }
        },
    );
    if let Some(stats) = stats {
        let middle = plot::middle(stats.min, stats.max);
        draw_colorbar(
            &mut output,
            &frame,
            &format_number(stats.min),
            &format_number(middle),
            &format_number(stats.max),
            &axis_label("值", &map.unit),
            false,
        );
        footer(
            &mut output,
            &format!(
                "有效 {} · 缺测 {} · 覆盖率 {} · 范围 [{}, {}]{}",
                stats.valid,
                stats.missing,
                percent(stats.coverage),
                format_number(stats.min),
                format_number(stats.max),
                unit_suffix(&map.unit)
            ),
        );
    } else {
        let _ = write!(
            output,
            r##"<text x="{}" y="{}" text-anchor="middle" font-size="12" fill="#6b7280">无有效数值</text>"##,
            frame.left + frame.width / 2.0,
            frame.top + frame.height / 2.0
        );
        footer(
            &mut output,
            &format!(
                "有效 0 · 缺测 {} · 覆盖率 0.0%",
                map.values.iter().map(Vec::len).sum::<usize>()
            ),
        );
    }
    svg_end(output)
}

pub(super) fn contours_svg(map: &Heatmap, contours: &Contours) -> String {
    let mut output = svg_start(&format!("Map 等高线：{}", map.id));
    let frame = Frame::new(false);
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    let x_axis = Axis::sampled(axis_label("X", &map.x_unit), &x_bounds, &map.x_axis, 8);
    let y_axis = Axis::sampled(axis_label("Y", &map.y_unit), &y_bounds, &map.y_axis, 8);
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    missing_pattern(&mut output);
    let stats = map.stats();
    let (min, max) = stats.map_or((0.0, 0.0), |stats| (stats.min, stats.max));
    draw_grid_cells(
        &mut output,
        &frame,
        &x_bounds,
        &y_bounds,
        |output, row, col, left, top, width, height| {
            let value = map
                .values
                .get(row)
                .and_then(|values| values.get(col))
                .copied()
                .flatten();
            match value {
                Some(value) if value.is_finite() => {
                    let t = plot::fraction(value, min, max);
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="{}" fill-opacity="0.3" stroke="#ffffff" stroke-width="0.8"/>"##,
                        sequential_color(t)
                    );
                }
                _ => {
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="url(#missing-hatch)" stroke="#d1d5db" stroke-width="0.8"/>"##
                    );
                }
            }
        },
    );
    for segment in &contours.segments {
        let level_index = contours
            .levels
            .iter()
            .position(|&level| level == segment.level)
            .unwrap_or(0);
        let color = SERIES_COLORS[level_index % SERIES_COLORS.len()];
        let x1 = map_x(segment.from.0, x_axis.min, x_axis.max, &frame);
        let y1 = map_y(segment.from.1, y_axis.min, y_axis.max, &frame);
        let x2 = map_x(segment.to.0, x_axis.min, x_axis.max, &frame);
        let y2 = map_y(segment.to.1, y_axis.min, y_axis.max, &frame);
        let _ = write!(
            output,
            r#"<line x1="{x1:.2}" y1="{y1:.2}" x2="{x2:.2}" y2="{y2:.2}" stroke="{color}" stroke-width="1.8" stroke-linecap="round"/>"#
        );
    }
    let coverage = map.stats().map_or(0.0, |stats| stats.coverage);
    let value_unit = if map.unit.is_empty() {
        "未声明".to_owned()
    } else {
        format!("[{}]", map.unit)
    };
    footer(
        &mut output,
        &format!(
            "层级 {} · 线段 {} · 缺测单元 {} · 覆盖率 {} · 值单位 {}",
            contours.levels.len(),
            contours.segments.len(),
            contours.missing_cells,
            percent(coverage),
            value_unit
        ),
    );
    svg_end(output)
}

pub(super) fn surface_svg(map: &Heatmap, projection: &Projection3d) -> String {
    let mut output = svg_start(&format!("Map 三维图：{}", map.id));
    let frame = Frame::new(true);
    if projection.points.is_empty() {
        empty_plot(&mut output, &frame);
        footer(&mut output, "无有效样本");
        return svg_end(output);
    }
    let _ = write!(
        output,
        r##"<rect x="{}" y="{}" width="{}" height="{}" fill="#f8fafc" stroke="{}"/>"##,
        frame.left, frame.top, frame.width, frame.height, AXIS_COLOR
    );
    for (corners, t) in plot::surface_faces(projection) {
        let fill = sequential_color(t);
        let mut points_attr = String::new();
        for (index, (x, y)) in corners.iter().enumerate() {
            if index > 0 {
                points_attr.push(' ');
            }
            let _ = write!(
                points_attr,
                "{:.2},{:.2}",
                frame.left + x * frame.width,
                frame.top + (1.0 - y) * frame.height
            );
        }
        let _ = write!(
            output,
            r##"<polygon points="{points_attr}" fill="{fill}" fill-opacity="0.88" stroke="#334155" stroke-width="0.5"/>"##
        );
    }
    let view = View::new(projection.azimuth_deg, projection.elevation_deg);
    let origin = (frame.left + 40.0, frame.top + frame.height - 32.0);
    let scale = 34.0;
    for (label, nx, ny, nz) in [
        ("X", 1.0, 0.0, 0.0),
        ("Y", 0.0, 1.0, 0.0),
        ("Z", 0.0, 0.0, 1.0),
    ] {
        let (sx, sy, _) = view.project(nx, ny, nz);
        let end_x = origin.0 + sx * scale;
        let end_y = origin.1 - sy * scale;
        let _ = write!(
            output,
            r##"<line x1="{:.2}" y1="{:.2}" x2="{end_x:.2}" y2="{end_y:.2}" stroke="#111827" stroke-width="1.2"/>"##,
            origin.0, origin.1
        );
        let _ = write!(
            output,
            r##"<text x="{end_x:.2}" y="{:.2}" text-anchor="middle" font-size="11" fill="#111827">{label}</text>"##,
            end_y - 4.0
        );
    }
    let middle = plot::middle(projection.min_value, projection.max_value);
    draw_colorbar(
        &mut output,
        &frame,
        &format_number(projection.min_value),
        &format_number(middle),
        &format_number(projection.max_value),
        &axis_label("Z", &map.unit),
        false,
    );
    footer(
        &mut output,
        &format!(
            "顶点 {} · 曲面单元 {} · 缺测单元 {} · Z 范围 [{}, {}]{} · X{} · Y{}",
            projection.points.len(),
            projection.faces.len(),
            projection.missing_cells,
            format_number(projection.min_value),
            format_number(projection.max_value),
            unit_suffix(&map.unit),
            unit_suffix(&map.x_unit),
            unit_suffix(&map.y_unit)
        ),
    );
    svg_end(output)
}

pub(super) fn coverage_svg(coverage: &Coverage) -> String {
    let mut output = svg_start(&format!("工况覆盖：{} × {}", coverage.x_id, coverage.y_id));
    let frame = Frame::new(true);
    let x_axis = Axis::sampled(
        axis_label(&coverage.x_id, &coverage.x_unit),
        &coverage.x_edges,
        &coverage.x_edges,
        6,
    );
    let y_axis = Axis::sampled(
        axis_label(&coverage.y_id, &coverage.y_unit),
        &coverage.y_edges,
        &coverage.y_edges,
        6,
    );
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    let actual_max = coverage.counts.iter().flatten().copied().max().unwrap_or(0);
    let scale_max = actual_max.max(1);
    let label_cells = coverage.cells() <= 100;
    for (row, counts) in coverage.counts.iter().enumerate() {
        let top = map_y(coverage.y_edges[row + 1], y_axis.min, y_axis.max, &frame);
        let height = (map_y(coverage.y_edges[row], y_axis.min, y_axis.max, &frame) - top).max(0.5);
        for (col, &count) in counts.iter().enumerate() {
            let left = map_x(coverage.x_edges[col], x_axis.min, x_axis.max, &frame);
            let width =
                (map_x(coverage.x_edges[col + 1], x_axis.min, x_axis.max, &frame) - left).max(0.5);
            let (fill, text_color) = if count == 0 {
                ("#ffffff".to_owned(), "#9ca3af")
            } else {
                let t = count as f64 / scale_max as f64;
                (
                    sequential_color(t),
                    if t > 0.55 { "#ffffff" } else { "#111827" },
                )
            };
            let _ = write!(
                output,
                r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="{fill}" stroke="#d1d5db" stroke-width="0.8"/>"##
            );
            if label_cells {
                let _ = write!(
                    output,
                    r#"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="{text_color}">{count}</text>"#,
                    left + width / 2.0,
                    top + height / 2.0 + 3.5
                );
            }
        }
    }
    draw_colorbar(
        &mut output,
        &frame,
        "0",
        &format_number((scale_max / 2) as f64),
        &format_number(scale_max as f64),
        "样本数",
        false,
    );
    footer(
        &mut output,
        &format!(
            "样本 {} · 占用 {}/{} · 覆盖率 {} · 缺测 {}",
            coverage.samples,
            coverage.occupied,
            coverage.cells(),
            percent(coverage.coverage()),
            coverage.missing
        ),
    );
    svg_end(output)
}

pub(super) fn comparison_svg(comparison: &Comparison, title: &str) -> String {
    let mut output = svg_start(&format!(
        "{title}：{} → {}",
        comparison.before_id, comparison.after_id
    ));
    let frame = Frame::new(true);
    let x_bounds = grid_bounds(&comparison.x_axis);
    let y_bounds = grid_bounds(&comparison.y_axis);
    let x_axis = Axis::sampled(
        axis_label("X", &comparison.x_unit),
        &x_bounds,
        &comparison.x_axis,
        8,
    );
    let y_axis = Axis::sampled(
        axis_label("Y", &comparison.y_unit),
        &y_bounds,
        &comparison.y_axis,
        8,
    );
    draw_axes(&mut output, &frame, &x_axis, &y_axis);
    missing_pattern(&mut output);
    let label_cells = comparison.cells() <= 64;
    draw_grid_cells(
        &mut output,
        &frame,
        &x_bounds,
        &y_bounds,
        |output, row, col, left, top, width, height| {
            let delta = comparison
                .delta
                .get(row)
                .and_then(|values| values.get(col))
                .copied()
                .flatten();
            match delta {
                Some(value) if value.is_finite() => {
                    let t = if comparison.max_abs_delta > 0.0 {
                        (value / comparison.max_abs_delta).clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    let fill = diverging_color(t);
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="{fill}" stroke="#ffffff" stroke-width="1"/>"##
                    );
                    if label_cells {
                        let text_color = if t.abs() > 0.55 { "#ffffff" } else { "#111827" };
                        let _ = write!(
                            output,
                            r#"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="{text_color}">{}</text>"#,
                            left + width / 2.0,
                            top + height / 2.0 + 3.5,
                            escape_xml(&signed_number(value))
                        );
                    }
                }
                _ => {
                    let _ = write!(
                        output,
                        r##"<rect x="{left:.2}" y="{top:.2}" width="{width:.2}" height="{height:.2}" fill="url(#missing-hatch)" stroke="#d1d5db" stroke-width="0.8"/>"##
                    );
                    if label_cells {
                        let _ = write!(
                            output,
                            r##"<text x="{:.2}" y="{:.2}" text-anchor="middle" font-size="10" fill="#6b7280">缺测</text>"##,
                            left + width / 2.0,
                            top + height / 2.0 + 3.5
                        );
                    }
                }
            }
        },
    );
    let max_label = format_number(comparison.max_abs_delta);
    let low = if comparison.max_abs_delta > 0.0 {
        format!("-{max_label}")
    } else {
        "0".to_owned()
    };
    let high = if comparison.max_abs_delta > 0.0 {
        format!("+{max_label}")
    } else {
        "0".to_owned()
    };
    draw_colorbar(
        &mut output,
        &frame,
        &low,
        "0",
        &high,
        &axis_label("Δ", &comparison.unit),
        true,
    );
    footer(
        &mut output,
        &format!(
            "有效 {} · 变化 {}（|Δ|>{}） · 缺测 {} · 覆盖率 {} · 平均 Δ {} · 最大 |Δ| {}",
            comparison.compared,
            comparison.changed,
            format_number(comparison.tolerance),
            comparison.missing,
            percent(comparison.coverage()),
            signed_number(comparison.mean_delta),
            format_number(comparison.max_abs_delta)
        ),
    );
    svg_end(output)
}
