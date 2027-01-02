//! 报告图表描述及嵌入图片的元数据。
use super::*;

pub(in crate::report) fn describe(chart: &Chart) -> ChartDescription {
    match chart {
        Chart::Overlay(overlay) => describe_overlay(overlay),
        Chart::Scatter(scatter) => describe_scatter(scatter),
        Chart::Histogram(histogram) => describe_histogram(histogram),
        Chart::BoxPlot(boxes) => describe_box(boxes),
        Chart::Heatmap(map) => describe_heatmap(map),
        Chart::Contours { map, contours } => describe_contours(map, contours),
        Chart::Surface { map, projection } => describe_surface(map, projection),
        Chart::Coverage(coverage) => describe_coverage(coverage),
        Chart::Comparison(comparison) => describe_comparison(comparison),
    }
}

pub(in crate::report) fn metadata(
    chart: &Chart,
    coordinate: Option<&CoordinateBasis>,
) -> Vec<(String, String)> {
    let description = describe(chart);
    vec![
        ("Title".to_owned(), description.title),
        (
            "Units".to_owned(),
            if description.units.is_empty() {
                "未声明".to_owned()
            } else {
                description.units.join(", ")
            },
        ),
        ("Missing".to_owned(), description.missing.to_string()),
        ("Coverage".to_owned(), coverage_label(description.coverage)),
        (
            "CoverageNumerator".to_owned(),
            description.coverage.numerator.to_string(),
        ),
        (
            "CoverageDenominator".to_owned(),
            description.coverage.denominator.to_string(),
        ),
        (
            "Coordinate".to_owned(),
            coordinate.map_or_else(|| "—".to_owned(), CoordinateBasis::label),
        ),
        ("Detail".to_owned(), description.detail),
        ("Template".to_owned(), "openape-analysis/1".to_owned()),
    ]
}

fn describe_overlay(overlay: &Overlay) -> ChartDescription {
    let mut units = Vec::new();
    for series in &overlay.series {
        push_unit(&mut units, &series.unit);
    }
    let (valid, missing) = overlay.sample_counts();
    let coverage = CoverageRatio::new(valid, valid.saturating_add(missing));
    let mut detail = format!(
        "对齐: {} · 通道 {} · 有效 {} · 全部 {} · 缺测 {}",
        alignment_label(overlay.alignment),
        overlay.series.len(),
        coverage.numerator,
        coverage.denominator,
        missing
    );
    if let Some(gap) = overlay.gap_us {
        detail.push_str(&format!(
            " · 断线阈值 {} ms",
            format_number(gap as f64 / 1000.0)
        ));
    }
    ChartDescription {
        title: format!("多录制对齐叠加（{}）", alignment_label(overlay.alignment)),
        units,
        missing,
        coverage,
        detail,
    }
}

fn describe_scatter(scatter: &Scatter) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &scatter.x_unit);
    push_unit(&mut units, &scatter.y_unit);
    let coverage = scatter_coverage(scatter);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: format!("XY 散点：{} vs {}", scatter.x_id, scatter.y_id),
        units,
        missing,
        coverage,
        detail: format!(
            "配对 {}（每对计 2 点） · 全部样本 {} · X 未配对 {} · Y 未配对 {} · 非有限跳过 {}",
            scatter.points.len(),
            coverage.denominator,
            scatter.x_missing,
            scatter.y_missing,
            scatter.skipped
        ),
    }
}

fn describe_histogram(histogram: &Histogram) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &histogram.unit);
    let coverage = histogram_coverage(histogram);
    ChartDescription {
        title: format!("直方图：{}", histogram.id),
        units,
        missing: histogram.missing,
        coverage,
        detail: format!(
            "有效 {} · 全部 {} · 缺测 {} · 分箱 {}",
            histogram.total,
            coverage.denominator,
            histogram.missing,
            histogram.bins.len()
        ),
    }
}

fn describe_box(boxes: &[BoxPlot]) -> ChartDescription {
    let mut units = Vec::new();
    for plot in boxes {
        push_unit(&mut units, &plot.unit);
    }
    let coverage = box_coverage(boxes);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: "箱线图".to_owned(),
        units,
        missing,
        coverage,
        detail: format!(
            "分组 {} · 有效 {} · 全部 {} · 缺测 {}",
            boxes.len(),
            coverage.numerator,
            coverage.denominator,
            missing
        ),
    }
}

fn describe_heatmap(map: &Heatmap) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &map.unit);
    push_unit(&mut units, &map.x_unit);
    push_unit(&mut units, &map.y_unit);
    let stats = map.stats();
    let coverage = map_coverage(map);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: format!("Map 热力图：{}", map.id),
        units,
        missing,
        coverage,
        detail: match stats {
            Some(stats) => format!(
                "有效 {} · 全部 {} · 缺测 {} · 覆盖率 {} · 范围 [{}, {}]{}",
                coverage.numerator,
                coverage.denominator,
                missing,
                coverage_label(coverage),
                format_number(stats.min),
                format_number(stats.max),
                unit_suffix(&map.unit)
            ),
            None => format!(
                "有效 0 · 全部 {} · 缺测 {} · 覆盖率 {}",
                coverage.denominator,
                missing,
                coverage_label(coverage)
            ),
        },
    }
}

fn describe_contours(map: &Heatmap, contours: &Contours) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &map.unit);
    push_unit(&mut units, &map.x_unit);
    push_unit(&mut units, &map.y_unit);
    let coverage = map_coverage(map);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: format!("Map 等高线：{}", map.id),
        units,
        missing,
        coverage,
        detail: format!(
            "层级 {} · 线段 {} · 全部单元 {} · 缺测单元 {} · 覆盖率 {} · 值单位 {}",
            contours.levels.len(),
            contours.segments.len(),
            coverage.denominator,
            contours.missing_cells,
            coverage_label(coverage),
            if map.unit.is_empty() {
                "未声明".to_owned()
            } else {
                format!("[{}]", map.unit)
            }
        ),
    }
}

fn describe_surface(map: &Heatmap, projection: &Projection3d) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &map.unit);
    push_unit(&mut units, &map.x_unit);
    push_unit(&mut units, &map.y_unit);
    let coverage = map_coverage(map);
    let missing = coverage.denominator.saturating_sub(coverage.numerator);
    ChartDescription {
        title: format!("Map 三维图：{}", map.id),
        units,
        missing,
        coverage,
        detail: format!(
            "顶点 {} · 曲面单元 {} · 全部单元 {} · 缺测单元 {} · 覆盖率 {} · Z 范围 [{}, {}]{} · X{} · Y{}",
            projection.points.len(),
            projection.faces.len(),
            coverage.denominator,
            projection.missing_cells,
            coverage_label(coverage),
            format_number(projection.min_value),
            format_number(projection.max_value),
            unit_suffix(&map.unit),
            unit_suffix(&map.x_unit),
            unit_suffix(&map.y_unit)
        ),
    }
}

fn describe_coverage(coverage: &Coverage) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &coverage.x_unit);
    push_unit(&mut units, &coverage.y_unit);
    let ratio = condition_coverage_ratio(coverage);
    ChartDescription {
        title: format!("工况覆盖：{} × {}", coverage.x_id, coverage.y_id),
        units,
        missing: coverage.missing,
        coverage: ratio,
        detail: format!(
            "样本 {} · 占用 {} · 全部 {} · 覆盖率 {} · 缺测 {}",
            coverage.samples,
            coverage.occupied,
            coverage.cells(),
            coverage_label(ratio),
            coverage.missing
        ),
    }
}

fn describe_comparison(comparison: &Comparison) -> ChartDescription {
    let mut units = Vec::new();
    push_unit(&mut units, &comparison.unit);
    push_unit(&mut units, &comparison.x_unit);
    push_unit(&mut units, &comparison.y_unit);
    let coverage = comparison_coverage(comparison);
    ChartDescription {
        title: format!(
            "录制均值对比：{} → {}",
            comparison.before_id, comparison.after_id
        ),
        units,
        missing: comparison.missing,
        coverage,
        detail: format!(
            "有效 {} · 全部 {} · 变化 {}（|Δ|>{}） · 缺测 {} · 覆盖率 {} · 平均 Δ {} · 最大 |Δ| {}",
            comparison.compared,
            coverage.denominator,
            comparison.changed,
            format_number(comparison.tolerance),
            comparison.missing,
            coverage_label(coverage),
            format_signed(comparison.mean_delta),
            format_number(comparison.max_abs_delta)
        ),
    }
}

fn push_unit(units: &mut Vec<String>, unit: &str) {
    if !unit.trim().is_empty() && !units.iter().any(|existing| existing == unit) {
        units.push(unit.to_owned());
    }
}
