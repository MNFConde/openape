use super::*;
use crate::recording::{open_playback, save_tracks_with_units};
use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

mod boundaries;

mod translated_series;

static NEXT_CASE: AtomicU64 = AtomicU64::new(0);

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn workspace(name: &str) -> (Cleanup, PathBuf) {
    let case = NEXT_CASE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "openape-analysis-{name}-{}-{case}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    (Cleanup(path.clone()), path)
}

#[test]
fn series_summary_matches_fixed_samples_and_coverage() {
    let series = Series::new(
        "xcp:temp",
        "°C",
        vec![
            (10, -2.0),
            (20, 0.0),
            (30, 2.0),
            (40, 6.0),
            (50, f64::NAN),
            (60, f64::INFINITY),
        ],
    );
    let summary = series.summary();
    assert_eq!(summary.id, "xcp:temp");
    assert_eq!(summary.unit, "°C");
    assert_eq!(summary.samples, 6);
    assert_eq!(summary.valid, 4);
    assert_eq!(summary.missing, 2);
    assert!((summary.coverage - 4.0 / 6.0).abs() < 1e-12);
    assert_eq!(summary.first_time_us, Some(10));
    assert_eq!(summary.last_time_us, Some(60));
    let stats = summary.stats.expect("有效样本统计");
    assert_eq!((stats.count, stats.missing), (4, 2));
    assert_eq!(stats.min, -2.0);
    assert_eq!(stats.max, 6.0);
    assert_eq!(stats.mean, 1.5);
    assert_eq!(stats.median, 1.0);
    assert!((stats.std_dev - 8.75_f64.sqrt()).abs() < 1e-12);
    assert!((stats.coverage() - 4.0 / 6.0).abs() < 1e-12);
    assert!((series.coverage().expect("序列覆盖率") - 4.0 / 6.0).abs() < 1e-12);
    assert!((histogram(&series, 4).expect("直方图").coverage() - 4.0 / 6.0).abs() < 1e-12);
    assert!((box_plot(&series).expect("箱线图").coverage() - 4.0 / 6.0).abs() < 1e-12);

    let empty = Series::new("xcp:empty", "", Vec::new());
    let empty_summary = empty.summary();
    assert_eq!(empty_summary.samples, 0);
    assert_eq!(empty_summary.coverage, 0.0);
    assert_eq!(empty_summary.first_time_us, None);
    assert_eq!(empty_summary.last_time_us, None);
    assert!(empty_summary.stats.is_none());
    assert_eq!(empty.coverage(), None);
}

#[test]
fn finite_extreme_samples_keep_stats_histogram_and_grid_mean_finite() {
    let extreme = f64::MAX;
    let series = Series::new(
        "xcp:extreme",
        "V",
        vec![(0, extreme), (1, extreme), (2, -extreme)],
    );
    let stats = series.stats().expect("finite samples have statistics");
    assert!(stats.mean.is_finite());
    assert!(stats.std_dev.is_finite());
    assert!((stats.mean - extreme / 3.0).abs() <= extreme * 1e-15);

    let histogram = histogram(&series, 2).expect("finite range has histogram bins");
    assert_eq!(histogram.bins.iter().map(|bin| bin.count).sum::<usize>(), 3);
    assert!(
        histogram
            .bins
            .iter()
            .all(|bin| bin.lower.is_finite() && bin.upper.is_finite())
    );

    let map = Heatmap::new(
        "xcp:extreme-map",
        "V",
        "rpm",
        "%",
        vec![0.0, 1.0],
        vec![0.0],
        vec![vec![Some(extreme), Some(extreme)]],
    )
    .expect("finite map");
    assert_eq!(map.stats().expect("grid stats").mean, extreme);
}

#[test]
fn aligned_pairing_supports_event_relative_negative_times()
-> std::result::Result<(), Box<dyn Error>> {
    let x = Recording {
        name: "run-a".to_owned(),
        series: vec![Series::new(
            "xcp:x",
            "rpm",
            vec![(1_000, 10.0), (2_000, 20.0), (3_000, 30.0)],
        )],
        event_us: Some(2_000),
    };
    let y = Recording {
        name: "run-b".to_owned(),
        series: vec![Series::new(
            "xcp:y",
            "%",
            vec![(1_000, 1.0), (2_000, 2.0), (3_000, 3.0)],
        )],
        event_us: Some(3_000),
    };
    let aligned_x = align(std::slice::from_ref(&x), Alignment::Event)?;
    let aligned_y = align(std::slice::from_ref(&y), Alignment::Event)?;
    let overlaid = overlay(&[x, y], Alignment::Event, None)?;
    assert_eq!(overlaid.coverage(), Some(1.0));
    assert_eq!(
        aligned_x[0]
            .points
            .iter()
            .map(|point| point.0)
            .collect::<Vec<_>>(),
        vec![-1_000, 0, 1_000]
    );
    assert_eq!(
        aligned_y[0]
            .points
            .iter()
            .map(|point| point.0)
            .collect::<Vec<_>>(),
        vec![-2_000, -1_000, 0]
    );

    let scatter = xy_scatter_aligned(&aligned_x[0], &aligned_y[0], Pairing::Exact);
    assert_eq!(scatter.points, vec![(10.0, 2.0), (20.0, 3.0)]);
    assert_eq!(
        (scatter.x_missing, scatter.y_missing, scatter.skipped),
        (1, 1, 0)
    );
    assert!((scatter.coverage().expect("配对覆盖率") - 2.0 / 3.0).abs() < 1e-12);

    let coverage = condition_coverage_aligned(&aligned_x[0], &aligned_y[0], 2, 2, Pairing::Exact)?;
    assert_eq!(coverage.samples, 2);
    assert_eq!(coverage.missing, 2);
    assert_eq!(coverage.counts, vec![vec![1, 0], vec![0, 1]]);
    assert_eq!(coverage.occupied, 2);
    assert_eq!(coverage.coverage(), 0.5);
    Ok(())
}

#[test]
fn replay_data_drives_stats_units_and_alignment_overlay() -> std::result::Result<(), Box<dyn Error>>
{
    let (_cleanup, root) = workspace("replay-overlay");
    let units = HashMap::from([
        ("xcp:rpm".to_owned(), "rpm".to_owned()),
        ("can:00000100:Speed".to_owned(), "km/h".to_owned()),
    ]);
    let saved = save_tracks_with_units(
        &root,
        &[
            (
                "xcp:rpm".to_owned(),
                vec![
                    (1_000_000, 1000.0),
                    (2_000_000, 2000.0),
                    (3_000_000, 3000.0),
                ],
            ),
            (
                "can:00000100:Speed".to_owned(),
                vec![(1_500_000, 10.0), (2_500_000, 15.0)],
            ),
        ],
        &units,
    )?;
    let dir = saved[0].path.parent().ok_or("缺少录制目录")?;
    let playbacks = open_playback(dir)?;
    assert_eq!(playbacks.len(), 2);
    let rpm = Series::from_playback(&playbacks[0]);
    assert_eq!(rpm.id, "xcp:rpm");
    assert_eq!(rpm.unit, "rpm");
    let stats = rpm.stats().ok_or("缺少统计")?;
    assert_eq!(stats.count, 3);
    assert_eq!(stats.missing, 0);
    assert_eq!(stats.min, 1000.0);
    assert_eq!(stats.max, 3000.0);
    assert_eq!(stats.mean, 2000.0);
    assert_eq!(stats.median, 2000.0);
    assert!((stats.std_dev - (2_000_000.0_f64 / 3.0).sqrt()).abs() < 1e-9);

    let first = Recording::from_playbacks("run-a", &playbacks).with_event(1_000_000);
    let second = Recording {
        name: "run-b".to_owned(),
        series: vec![rpm.clone()],
        event_us: Some(2_000_000),
    };
    let event_aligned = align(&[first.clone(), second.clone()], Alignment::Event)?;
    assert_eq!(event_aligned.len(), 3);
    assert_eq!(
        event_aligned[0]
            .points
            .iter()
            .map(|point| point.0)
            .collect::<Vec<_>>(),
        vec![0, 1_000_000, 2_000_000]
    );
    assert_eq!(
        event_aligned[2]
            .points
            .iter()
            .map(|point| point.0)
            .collect::<Vec<_>>(),
        vec![-1_000_000, 0, 1_000_000]
    );
    let time_aligned = align(std::slice::from_ref(&first), Alignment::Time)?;
    assert_eq!(time_aligned[0].points[0].0, 1_000_000);
    let start_aligned = align(&[first.clone(), second.clone()], Alignment::Start)?;
    assert_eq!(start_aligned[0].points[0].0, 0);
    assert_eq!(start_aligned[2].points[0].0, 0);
    assert!(align(std::slice::from_ref(&second), Alignment::Event).is_ok());
    assert!(
        align(
            &[Recording {
                name: "no-event".to_owned(),
                series: vec![rpm.clone()],
                event_us: None,
            }],
            Alignment::Event
        )
        .is_err()
    );
    assert!(align(&[], Alignment::Time).is_err());

    let chart = Chart::Overlay(overlay(
        &[first.clone(), second],
        Alignment::Event,
        Some(1_500_000),
    )?);
    let svg = chart.to_svg();
    assert!(svg.starts_with("<svg "));
    assert!(svg.ends_with("</svg>"));
    assert!(svg.contains("xcp:rpm [rpm]"));
    assert!(svg.contains("can:00000100:Speed [km/h]"));
    assert!(svg.contains("按事件"));
    assert!(svg.contains("断线阈值 1500 ms"));
    assert!(svg.contains("<polyline"));

    let broken = Chart::Overlay(overlay(&[first], Alignment::Event, Some(500_000))?);
    let broken_svg = broken.to_svg();
    assert!(!broken_svg.contains("<polyline"));
    assert!(broken_svg.contains("<circle"));
    Ok(())
}

#[test]
fn xy_scatter_counts_missing_and_renders_units() {
    let x = Series::new(
        "xcp:rpm",
        "rpm",
        vec![
            (0, 1000.0),
            (1, 2000.0),
            (1, 2500.0),
            (2, 3000.0),
            (3, f64::NAN),
        ],
    );
    let y = Series::new("xcp:load", "%", vec![(0, 10.0), (1, 20.0), (3, 30.0)]);
    let exact = xy_scatter(&x, &y, Pairing::Exact);
    assert_eq!(exact.points, vec![(1000.0, 10.0), (2000.0, 20.0)]);
    assert_eq!(exact.x_missing, 2);
    assert_eq!(exact.y_missing, 1);
    assert_eq!(exact.skipped, 1);
    assert_eq!(exact.coverage(), Some(0.5));
    let nearest = xy_scatter(&x, &y, Pairing::Nearest { tolerance_us: 1 });
    assert_eq!(
        nearest.points,
        vec![(1000.0, 10.0), (2000.0, 20.0), (3000.0, 30.0)]
    );
    assert_eq!(nearest.x_missing, 1);
    assert_eq!(nearest.y_missing, 0);
    assert_eq!(nearest.skipped, 1);
    assert_eq!(nearest.coverage(), Some(0.75));
    let svg = Chart::Scatter(exact).to_svg();
    assert!(svg.contains("xcp:rpm [rpm]"));
    assert!(svg.contains("xcp:load [%]"));
    assert!(svg.contains("X 缺测 2"));
    assert!(svg.contains("Y 缺测 1"));
    assert!(svg.contains("跳过 1"));
}

#[test]
fn histogram_and_box_plot_match_fixed_samples() -> std::result::Result<(), Box<dyn Error>> {
    let (_cleanup, root) = workspace("hist-box");
    let saved = save_tracks_with_units(
        &root,
        &[(
            "xcp:temp".to_owned(),
            vec![
                (0, 10.0),
                (1, 12.0),
                (2, 12.0),
                (3, 13.0),
                (4, 14.0),
                (5, 100.0),
            ],
        )],
        &HashMap::from([("xcp:temp".to_owned(), "°C".to_owned())]),
    )?;
    let playbacks = open_playback(saved[0].path.parent().ok_or("缺少目录")?)?;
    let series = Series::from_playback(&playbacks[0]);
    assert_eq!(series.unit, "°C");

    let hist = histogram(&series, 5)?;
    assert_eq!(hist.total, 6);
    assert_eq!(hist.bins.len(), 5);
    assert_eq!(hist.bins.iter().map(|bin| bin.count).sum::<usize>(), 6);
    assert_eq!(hist.bins[0].lower, 10.0);
    assert_eq!(hist.bins[4].upper, 100.0);
    assert_eq!(hist.bins[0].count, 5);
    assert_eq!(hist.bins[4].count, 1);
    let hist_svg = Chart::Histogram(hist).to_svg();
    assert!(hist_svg.contains("xcp:temp [°C]"));
    assert!(hist_svg.contains("有效 6 · 缺测 0 · 分箱 5"));

    let boxed = box_plot(&series)?;
    assert_eq!(boxed.count, 6);
    assert_eq!(boxed.missing, 0);
    assert_eq!(boxed.q1, 12.0);
    assert_eq!(boxed.median, 12.5);
    assert_eq!(boxed.q3, 13.75);
    assert_eq!(boxed.lower_whisker, 10.0);
    assert_eq!(boxed.upper_whisker, 14.0);
    assert_eq!(boxed.outliers, vec![100.0]);
    let box_svg = Chart::BoxPlot(vec![boxed]).to_svg();
    assert!(box_svg.contains("xcp:temp [°C]"));
    assert!(box_svg.contains("分组 1 · 有效 6 · 缺测 0"));

    let with_missing = Series::new("xcp:temp", "°C", vec![(0, 1.0), (1, f64::NAN), (2, 3.0)]);
    let stats = with_missing.stats().ok_or("缺少统计")?;
    assert_eq!((stats.count, stats.missing), (2, 1));
    assert!(histogram(&Series::new("empty", "", vec![(0, f64::NAN)]), 4).is_err());
    assert!(histogram(&series, 0).is_err());
    assert!(box_plots(&[]).is_err());
    Ok(())
}

#[test]
fn map_heatmap_contours_surface_and_comparison() -> std::result::Result<(), Box<dyn Error>> {
    let before = Heatmap::new(
        "xcp:map",
        "Nm",
        "rpm",
        "%",
        vec![0.0, 50.0, 100.0],
        vec![0.0, 50.0],
        vec![
            vec![Some(0.0), Some(1.0), Some(2.0)],
            vec![Some(0.0), Some(1.0), None],
        ],
    )?;
    let stats = before.stats().ok_or("缺少网格统计")?;
    assert_eq!(stats.total, 6);
    assert_eq!(stats.valid, 5);
    assert_eq!(stats.missing, 1);
    assert!((stats.coverage - 5.0 / 6.0).abs() < 1e-12);
    assert_eq!(stats.min, 0.0);
    assert_eq!(stats.max, 2.0);
    assert_eq!(stats.mean, 0.8);
    assert!((before.coverage() - 5.0 / 6.0).abs() < 1e-12);

    let linear = Heatmap::new(
        "xcp:linear",
        "V",
        "x",
        "y",
        vec![0.0, 1.0],
        vec![0.0, 1.0],
        vec![vec![Some(0.0), Some(1.0)], vec![Some(0.0), Some(1.0)]],
    )?;
    let line = contours(&linear, &[0.5])?;
    assert_eq!(line.segments.len(), 1);
    assert_eq!(line.segments[0].level, 0.5);
    assert!((line.segments[0].from.0 - 0.5).abs() < 1e-12);
    assert!((line.segments[0].to.0 - 0.5).abs() < 1e-12);
    assert!((line.segments[0].from.1 - 0.0).abs() < 1e-12);
    assert!((line.segments[0].to.1 - 1.0).abs() < 1e-12);
    assert_eq!(line.missing_cells, 0);

    let level_contours = contours(&before, &[0.5, 1.5])?;
    assert_eq!(level_contours.missing_cells, 1);
    assert_eq!(level_contours.segments.len(), 1);
    assert!(contours(&before, &[]).is_err());

    let projection = project_map(&before, 35.0, 30.0)?;
    assert_eq!(projection.points.len(), 5);
    assert_eq!(projection.faces.len(), 1);
    assert_eq!(projection.missing_cells, 1);
    assert_eq!(projection.min_value, 0.0);
    assert_eq!(projection.max_value, 2.0);
    assert!(projection.points.iter().all(|point| {
        (0.0..=1.0).contains(&point.x) && (0.0..=1.0).contains(&point.y) && point.depth.is_finite()
    }));

    let after = Heatmap::new(
        "xcp:map_v2",
        "Nm",
        "rpm",
        "%",
        vec![0.0, 50.0, 100.0],
        vec![0.0, 50.0],
        vec![
            vec![Some(0.0), Some(1.5), Some(2.0)],
            vec![Some(0.25), Some(1.0), None],
        ],
    )?;
    let comparison = compare_maps(&before, &after, 0.1)?;
    assert_eq!(comparison.compared, 5);
    assert_eq!(comparison.missing, 1);
    assert_eq!(comparison.changed, 2);
    assert_eq!(comparison.max_abs_delta, 0.5);
    assert!((comparison.mean_delta - 0.15).abs() < 1e-12);
    assert!((comparison.coverage() - 5.0 / 6.0).abs() < 1e-12);
    assert_eq!(comparison.delta[1][2], None);
    assert!(compare_maps(&before, &after, -0.1).is_err());
    let changed_unit = Heatmap::new(
        "xcp:map_v3",
        "kNm",
        "rpm",
        "%",
        vec![0.0, 50.0, 100.0],
        vec![0.0, 50.0],
        vec![
            vec![Some(0.0), Some(1.0), Some(2.0)],
            vec![Some(0.0), Some(1.0), Some(0.0)],
        ],
    )?;
    assert!(compare_maps(&before, &changed_unit, 0.1).is_err());

    let heat_svg = Chart::Heatmap(before.clone()).to_svg();
    assert!(heat_svg.contains("url(#missing-hatch)"));
    assert!(heat_svg.contains("xcp:map"));
    assert!(heat_svg.contains("rpm"));
    assert!(heat_svg.contains("覆盖率 83.3%"));
    assert!(heat_svg.contains("缺测 1"));
    let contour_svg = contour_chart(&before, &[0.5, 1.5])?.to_svg();
    assert!(contour_svg.contains("Map 等高线"));
    assert!(contour_svg.contains("线段 1"));
    assert!(contour_svg.contains("缺测单元 1"));
    let surface_svg = surface_chart(&before, 35.0, 30.0)?.to_svg();
    assert!(surface_svg.contains("Map 三维图"));
    assert!(surface_svg.contains("曲面单元 1"));
    assert!(surface_svg.contains("缺测单元 1"));
    let diff_svg = Chart::Comparison(comparison).to_svg();
    assert!(diff_svg.contains("标定前后对比"));
    assert!(diff_svg.contains("xcp:map → xcp:map_v2"));
    assert!(diff_svg.contains("变化 2"));
    assert!(diff_svg.contains("覆盖率 83.3%"));
    assert!(diff_svg.contains("Δ [Nm]"));
    Ok(())
}

#[test]
fn operating_condition_coverage_counts_bins_and_missing() -> std::result::Result<(), Box<dyn Error>>
{
    let x = Series::new(
        "xcp:rpm",
        "rpm",
        vec![(0, 0.0), (1, 0.0), (2, 10.0), (3, f64::NAN)],
    );
    let y = Series::new(
        "xcp:load",
        "%",
        vec![(0, 0.0), (1, 0.0), (2, 10.0), (3, 5.0)],
    );
    let coverage = condition_coverage(&x, &y, 2, 2, Pairing::Exact)?;
    assert_eq!(coverage.samples, 3);
    assert_eq!(coverage.missing, 2);
    assert_eq!(coverage.counts, vec![vec![2, 0], vec![0, 1]]);
    assert_eq!(coverage.occupied, 2);
    assert_eq!(coverage.cells(), 4);
    assert!((coverage.coverage() - 0.5).abs() < 1e-12);
    let svg = Chart::Coverage(coverage).to_svg();
    assert!(svg.contains("工况覆盖"));
    assert!(svg.contains("xcp:rpm [rpm]"));
    assert!(svg.contains("xcp:load [%]"));
    assert!(svg.contains("占用 2/4"));
    assert!(svg.contains("覆盖率 50.0%"));
    assert!(condition_coverage(&x, &y, 0, 2, Pairing::Exact).is_err());
    Ok(())
}

#[test]
fn svg_escapes_text_is_deterministic_and_exports() -> std::result::Result<(), Box<dyn Error>> {
    let (_cleanup, root) = workspace("svg-export");
    std::fs::create_dir_all(&root)?;
    let series = Series::new("xcp:r<&\">", "µ<&>", vec![(0, 1.0), (1, 2.0)]);
    let hist = histogram(&series, 2)?;
    let chart: Chart = hist.into();
    let first = chart.to_svg();
    let second = chart.to_svg();
    assert_eq!(first, second);
    assert!(!first.contains("xcp:r<&"));
    assert!(first.contains("xcp:r&lt;&amp;&quot;&gt;"));
    assert!(first.contains("µ&lt;&amp;&gt;"));
    let path = root.join("histogram.svg");
    chart.export_svg(&path)?;
    assert_eq!(std::fs::read_to_string(&path)?, first);

    let odd = Heatmap::new(
        "map<&>",
        "Nm<",
        "x&",
        "y\"",
        vec![0.0, 1.0],
        vec![0.0],
        vec![vec![Some(0.5), Some(1.0)]],
    )?;
    let odd_svg = Chart::Heatmap(odd).to_svg();
    assert!(odd_svg.contains("map&lt;&amp;&gt;"));
    assert!(odd_svg.contains("y&quot;"));

    let invalid = Heatmap {
        id: "broken".to_owned(),
        unit: String::new(),
        x_unit: String::new(),
        y_unit: String::new(),
        x_axis: Vec::new(),
        y_axis: Vec::new(),
        values: Vec::new(),
    };
    let invalid_svg = Chart::Heatmap(invalid).to_svg();
    assert!(invalid_svg.starts_with("<svg "));
    assert!(invalid_svg.ends_with("</svg>"));
    assert!(invalid_svg.contains("坐标轴为空"));
    Ok(())
}

#[test]
fn surface_projection_preserves_finite_extremes_and_skips_broken_faces() {
    let m = f64::MAX;
    let map = Heatmap::new(
        "load",
        "Nm",
        "rpm",
        "%",
        vec![-m, m],
        vec![-m, m],
        vec![vec![Some(-m), Some(m)], vec![Some(-m), Some(m)]],
    )
    .expect("有限极值网格");
    let mut projection = project_map(&map, 35., 30.).expect("可投影");
    assert_eq!(projection.points.len(), 4);
    assert!(
        projection.points.iter().all(|p| (0.0..=1.0).contains(&p.x)
            && (0.0..=1.0).contains(&p.y)
            && p.depth.is_finite())
    );
    projection.faces.push([0, 1, 2, usize::MAX]);
    let colors = plot::surface_faces(&projection)
        .map(|(_, value)| value)
        .collect::<Vec<_>>();
    assert_eq!(colors, [0.5]);
    let svg = Chart::Surface { map, projection }.to_svg();
    assert!(!svg.contains("NaN") && !svg.contains("inf,"));
    assert_eq!(svg.matches("<polygon ").count(), 1);
}

mod maps;
