//! PNG/PDF 网格、覆盖、差异与三维投影。
use super::*;

fn paint_heatmap_cells(
    map: &Heatmap,
    frame: &Frame,
    min: f64,
    max: f64,
    label_cells: bool,
    painter: &mut impl Painter,
) {
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    for_each_grid_cell(
        &x_bounds,
        &y_bounds,
        frame,
        |row, col, left, top, width, height| {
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
                    painter.rect(
                        left,
                        top,
                        width,
                        height,
                        Some(fill),
                        Some((Rgb::WHITE, 1.0)),
                    );
                    if label_cells {
                        let text_color = if t > 0.55 { Rgb::WHITE } else { Rgb::TITLE };
                        painter.text(
                            left + width / 2.0,
                            top + height / 2.0 + 4.0,
                            &format_number(value),
                            12.0,
                            text_color,
                            TextAnchor::Middle,
                        );
                    }
                }
                _ => {
                    draw_missing_cell(painter, left, top, width, height);
                    if label_cells {
                        painter.text(
                            left + width / 2.0,
                            top + height / 2.0 + 4.0,
                            "Missing",
                            12.0,
                            Rgb::MUTED,
                            TextAnchor::Middle,
                        );
                    }
                }
            }
        },
    );
}

pub(super) fn paint_heatmap(map: &Heatmap, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(painter, &format!("Map Heatmap: {}", map.id));
    let frame = Frame::new(true);
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    let x_axis = Axis::sampled(axis_label("X", &map.x_unit), &x_bounds, &map.x_axis, 8);
    let y_axis = Axis::sampled(axis_label("Y", &map.y_unit), &y_bounds, &map.y_axis, 8);
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let stats = map.stats();
    let coverage = map_coverage(map);
    let (min, max) = stats.map_or((0.0, 0.0), |stats| (stats.min, stats.max));
    let label_cells = map.values.iter().map(Vec::len).sum::<usize>() <= 64;
    paint_heatmap_cells(map, &frame, min, max, label_cells, painter);
    if let Some(stats) = stats {
        let middle = plot::middle(stats.min, stats.max);
        draw_colorbar(
            painter,
            &frame,
            &format_number(stats.min),
            &format_number(middle),
            &format_number(stats.max),
            &axis_label("Value", &map.unit),
            false,
        );
        paint_footer(
            painter,
            &format!(
                "Valid {} · Missing {} · Coverage {} · Range [{}, {}]{}",
                coverage.numerator,
                coverage.denominator.saturating_sub(coverage.numerator),
                coverage_label(coverage),
                format_number(stats.min),
                format_number(stats.max),
                unit_suffix(&map.unit)
            ),
        );
    } else {
        paint_footer(
            painter,
            &format!(
                "Valid 0 · Missing {} · Coverage {}",
                coverage.denominator,
                coverage_label(coverage)
            ),
        );
    }
}

pub(super) fn paint_contours(map: &Heatmap, contours: &Contours, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(painter, &format!("Map Contours: {}", map.id));
    let frame = Frame::new(true);
    let x_bounds = grid_bounds(&map.x_axis);
    let y_bounds = grid_bounds(&map.y_axis);
    let x_axis = Axis::sampled(axis_label("X", &map.x_unit), &x_bounds, &map.x_axis, 8);
    let y_axis = Axis::sampled(axis_label("Y", &map.y_unit), &y_bounds, &map.y_axis, 8);
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let stats = map.stats();
    let coverage = map_coverage(map);
    let (min, max) = stats.map_or((0.0, 0.0), |stats| (stats.min, stats.max));
    for_each_grid_cell(
        &x_bounds,
        &y_bounds,
        &frame,
        |row, col, left, top, width, height| {
            let value = map
                .values
                .get(row)
                .and_then(|values| values.get(col))
                .copied()
                .flatten();
            match value {
                Some(value) if value.is_finite() => {
                    let t = plot::fraction(value, min, max);
                    let base = sequential_color(t);
                    let fill = mix((base.0, base.1, base.2), (255, 255, 255), 0.65);
                    painter.rect(
                        left,
                        top,
                        width,
                        height,
                        Some(fill),
                        Some((Rgb::WHITE, 0.8)),
                    );
                }
                _ => draw_missing_cell(painter, left, top, width, height),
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
        painter.line(
            map_x(segment.from.0, x_axis.min, x_axis.max, &frame),
            map_y(segment.from.1, y_axis.min, y_axis.max, &frame),
            map_x(segment.to.0, x_axis.min, x_axis.max, &frame),
            map_y(segment.to.1, y_axis.min, y_axis.max, &frame),
            color,
            1.8,
        );
    }
    if let Some(stats) = stats {
        let middle = plot::middle(stats.min, stats.max);
        draw_colorbar(
            painter,
            &frame,
            &format_number(stats.min),
            &format_number(middle),
            &format_number(stats.max),
            &axis_label("Value", &map.unit),
            false,
        );
    }
    paint_footer(
        painter,
        &format!(
            "Levels {} · Segments {} · Missing cells {} · Total cells {} · Coverage {} · Unit {}",
            contours.levels.len(),
            contours.segments.len(),
            contours.missing_cells,
            coverage.denominator,
            coverage_label(coverage),
            unit_or_undeclared(&map.unit)
        ),
    );
}

pub(super) fn paint_surface(map: &Heatmap, projection: &Projection3d, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(painter, &format!("Map 3D Surface: {}", map.id));
    let frame = Frame::new(true);
    let coverage = map_coverage(map);
    if projection.points.is_empty() {
        paint_empty(
            painter,
            &frame,
            &format!("No valid samples · 覆盖率 {}", coverage_label(coverage)),
        );
        return;
    }
    painter.rect(
        frame.left,
        frame.top,
        frame.width,
        frame.height,
        Some(Rgb::SURFACE_BG),
        Some((Rgb::AXIS, 1.0)),
    );
    for (corners, t) in plot::surface_faces(projection) {
        let corners = corners.map(|(x, y)| (x as f32, y as f32));
        let fill = sequential_color(t);
        let polygon: Vec<(f32, f32)> = corners
            .iter()
            .map(|(x, y)| {
                (
                    frame.left + x * frame.width,
                    frame.top + (1.0 - y) * frame.height,
                )
            })
            .collect();
        painter.polygon(&polygon, Some(fill), Some((Rgb::SURFACE_STROKE, 0.6)));
    }
    let middle = plot::middle(projection.min_value, projection.max_value);
    draw_colorbar(
        painter,
        &frame,
        &format_number(projection.min_value),
        &format_number(middle),
        &format_number(projection.max_value),
        &axis_label("Z", &map.unit),
        false,
    );
    paint_footer(
        painter,
        &format!(
            "Points {} · Faces {} · Missing cells {} · Total cells {} · Coverage {} · Z range [{}, {}]{} · X{} · Y{}",
            projection.points.len(),
            projection.faces.len(),
            projection.missing_cells,
            coverage.denominator,
            coverage_label(coverage),
            format_number(projection.min_value),
            format_number(projection.max_value),
            unit_suffix(&map.unit),
            unit_suffix(&map.x_unit),
            unit_suffix(&map.y_unit)
        ),
    );
}

pub(super) fn paint_coverage(
    coverage: &Coverage,
    coordinate: Option<&CoordinateBasis>,
    painter: &mut impl Painter,
) {
    paint_background(painter);
    paint_title(
        painter,
        &format!("Condition Coverage: {} x {}", coverage.x_id, coverage.y_id),
    );
    paint_coordinate(coordinate, painter);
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
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let actual_max = coverage.counts.iter().flatten().copied().max().unwrap_or(0);
    let scale_max = actual_max.max(1);
    let label_cells = coverage.cells() <= 100;
    for (row, counts) in coverage.counts.iter().enumerate() {
        let Some(&row_top) = coverage.y_edges.get(row + 1) else {
            continue;
        };
        let top = map_y(row_top, y_axis.min, y_axis.max, &frame);
        let height = (map_y(coverage.y_edges[row], y_axis.min, y_axis.max, &frame) - top).max(0.5);
        for (col, &count) in counts.iter().enumerate() {
            let Some(&col_right) = coverage.x_edges.get(col + 1) else {
                continue;
            };
            let left = map_x(coverage.x_edges[col], x_axis.min, x_axis.max, &frame);
            let width = (map_x(col_right, x_axis.min, x_axis.max, &frame) - left).max(0.5);
            let (fill, text_color) = if count == 0 {
                (Rgb::WHITE, Rgb::AXIS)
            } else {
                let t = count as f64 / scale_max as f64;
                (
                    sequential_color(t),
                    if t > 0.55 { Rgb::WHITE } else { Rgb::TITLE },
                )
            };
            painter.rect(
                left,
                top,
                width,
                height,
                Some(fill),
                Some((Rgb::MISSING_LINE, 0.8)),
            );
            if label_cells {
                painter.text(
                    left + width / 2.0,
                    top + height / 2.0 + 4.0,
                    &count.to_string(),
                    12.0,
                    text_color,
                    TextAnchor::Middle,
                );
            }
        }
    }
    draw_colorbar(
        painter,
        &frame,
        "0",
        &format_number(scale_max as f64 / 2.0),
        &format_number(scale_max as f64),
        "Samples",
        false,
    );
    paint_footer(
        painter,
        &format!(
            "Samples {} · Occupied {}/{} · Coverage {} · Missing {}",
            coverage.samples,
            coverage.occupied,
            coverage.cells(),
            coverage_label(condition_coverage_ratio(coverage)),
            coverage.missing
        ),
    );
}

pub(super) fn paint_comparison(comparison: &Comparison, painter: &mut impl Painter) {
    paint_background(painter);
    paint_title(
        painter,
        &format!(
            "Recording Mean Comparison: {} -> {}",
            comparison.before_id, comparison.after_id
        ),
    );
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
    draw_axes(painter, &frame, &x_axis, &y_axis);
    let label_cells = comparison.cells() <= 64;
    for_each_grid_cell(
        &x_bounds,
        &y_bounds,
        &frame,
        |row, col, left, top, width, height| {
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
                    painter.rect(
                        left,
                        top,
                        width,
                        height,
                        Some(fill),
                        Some((Rgb::WHITE, 1.0)),
                    );
                    if label_cells {
                        let text_color = if t.abs() > 0.55 {
                            Rgb::WHITE
                        } else {
                            Rgb::TITLE
                        };
                        painter.text(
                            left + width / 2.0,
                            top + height / 2.0 + 4.0,
                            &format_signed(value),
                            12.0,
                            text_color,
                            TextAnchor::Middle,
                        );
                    }
                }
                _ => {
                    draw_missing_cell(painter, left, top, width, height);
                    if label_cells {
                        painter.text(
                            left + width / 2.0,
                            top + height / 2.0 + 4.0,
                            "Missing",
                            12.0,
                            Rgb::MUTED,
                            TextAnchor::Middle,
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
        painter,
        &frame,
        &low,
        "0",
        &high,
        &axis_label("d", &comparison.unit),
        true,
    );
    paint_footer(
        painter,
        &format!(
            "Compared {} · Total {} · Changed {} (|d|>{}) · Missing {} · Coverage {} · Mean d {} · Max |d| {}",
            comparison.compared,
            comparison.cells(),
            comparison.changed,
            format_number(comparison.tolerance),
            comparison.missing,
            coverage_label(comparison_coverage(comparison)),
            format_signed(comparison.mean_delta),
            format_number(comparison.max_abs_delta)
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::ProjectedPoint;

    #[derive(Default)]
    struct PolygonRecorder {
        polygons: Vec<Vec<(f32, f32)>>,
    }

    impl Painter for PolygonRecorder {
        fn rect(
            &mut self,
            _x: f32,
            _y: f32,
            _width: f32,
            _height: f32,
            _fill: Option<Rgb>,
            _stroke: Option<(Rgb, f32)>,
        ) {
        }

        fn line(&mut self, _x1: f32, _y1: f32, _x2: f32, _y2: f32, _color: Rgb, _width: f32) {}

        fn polyline(&mut self, _points: &[(f32, f32)], _color: Rgb, _width: f32) {}

        fn polygon(
            &mut self,
            points: &[(f32, f32)],
            _fill: Option<Rgb>,
            _stroke: Option<(Rgb, f32)>,
        ) {
            self.polygons.push(points.to_vec());
        }

        fn circle(
            &mut self,
            _cx: f32,
            _cy: f32,
            _radius: f32,
            _fill: Option<Rgb>,
            _stroke: Option<(Rgb, f32)>,
        ) {
        }

        fn text(
            &mut self,
            _x: f32,
            _y: f32,
            _text: &str,
            _size: f32,
            _color: Rgb,
            _anchor: TextAnchor,
        ) {
        }
    }

    #[test]
    fn surface_projects_known_normalized_vertices_into_plot_coordinates() {
        let map = Heatmap::new(
            "fixture",
            "Nm",
            "rpm",
            "%",
            vec![0.0, 1.0],
            vec![0.0, 1.0],
            vec![vec![Some(0.0), Some(1.0)], vec![Some(1.0), Some(0.0)]],
        )
        .expect("valid map fixture");
        // Hand-authored normalized screen coordinates avoid deriving the expected
        // result through project_map or surface_faces, the fixture's own transforms.
        let projection = Projection3d {
            azimuth_deg: 0.0,
            elevation_deg: 0.0,
            points: vec![
                ProjectedPoint {
                    row: 0,
                    col: 0,
                    x: 0.25,
                    y: 0.25,
                    depth: 0.0,
                    value: 0.0,
                },
                ProjectedPoint {
                    row: 0,
                    col: 1,
                    x: 0.75,
                    y: 0.25,
                    depth: 0.0,
                    value: 1.0,
                },
                ProjectedPoint {
                    row: 1,
                    col: 1,
                    x: 0.75,
                    y: 0.75,
                    depth: 0.0,
                    value: 0.0,
                },
                ProjectedPoint {
                    row: 1,
                    col: 0,
                    x: 0.25,
                    y: 0.75,
                    depth: 0.0,
                    value: 1.0,
                },
            ],
            faces: vec![[0, 1, 2, 3]],
            min_value: 0.0,
            max_value: 1.0,
            missing_cells: 0,
        };
        let mut painter = PolygonRecorder::default();
        paint_surface(&map, &projection, &mut painter);

        assert_eq!(
            painter.polygons,
            [vec![
                (280.0, 356.5),
                (680.0, 356.5),
                (680.0, 161.5),
                (280.0, 161.5),
            ]]
        );
    }
}
