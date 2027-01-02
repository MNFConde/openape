use super::*;

fn grid() -> Heatmap {
    Heatmap::new(
        "bias",
        "V",
        "rpm",
        "%",
        vec![-2., 0., 6.],
        vec![0., 4.],
        vec![vec![Some(0.); 3], vec![Some(2.); 3]],
    )
    .unwrap()
}

#[test]
fn rejects_each_axis_independently_with_matching_dimensions() {
    for horizontal in [true, false] {
        let mut m = grid();
        if horizontal {
            m.x_axis.clear();
            for row in &mut m.values {
                row.clear();
            }
        } else {
            m.y_axis.clear();
            m.values.clear();
        }
        assert_eq!(m.validate(), Err(AnalysisError::Invalid("坐标轴为空")));
        for descending in [false, true] {
            let mut m = grid();
            let axis = if horizontal {
                &mut m.x_axis
            } else {
                &mut m.y_axis
            };
            axis[1] = axis[0] - f64::from(u8::from(descending));
            assert_eq!(
                m.validate(),
                Err(AnalysisError::Invalid("坐标轴必须严格递增"))
            );
        }
    }
}

#[test]
fn distinguishes_a_single_zero_from_a_hole() {
    let mut m = Heatmap::new("zero", "V", "", "", vec![1.], vec![2.], vec![vec![None]]).unwrap();
    assert_eq!(m.stats(), None);
    assert_eq!(m.coverage(), 0.);
    assert_eq!(project_map(&m, 30., 45.), Err(AnalysisError::Empty));
    let blank = m.clone();
    m.values[0][0] = Some(0.);
    assert_eq!(
        m.stats(),
        Some(GridStats {
            total: 1,
            valid: 1,
            missing: 0,
            coverage: 1.,
            min: 0.,
            max: 0.,
            mean: 0.
        })
    );
    assert_eq!(m.coverage(), 1.);
    let one = compare_maps(&m, &m, 0.).unwrap();
    assert_eq!(one.coverage(), 1.);
    let absent = compare_maps(&blank, &m, 0.).unwrap();
    assert_eq!(
        (
            absent.compared,
            absent.missing,
            absent.coverage(),
            absent.mean_delta
        ),
        (0, 1, 0., 0.)
    );
    let p = project_map(&m, 0., 0.).unwrap();
    assert_eq!(
        (p.points[0].x, p.points[0].y, p.points[0].depth),
        (0.5, 0.5, 0.)
    );
    assert!(p.faces.is_empty());
}

#[test]
fn oblique_projection_uses_the_entire_cube_and_orders_faces() {
    let mut m = grid();
    for (az, el) in [(f64::NAN, 0.), (30., f64::INFINITY)] {
        assert_eq!(project_map(&m, az, el), Err(AnalysisError::NonFinite));
    }
    let p = project_map(&m, 30., 45.).unwrap();
    assert_eq!(p.faces, [[1, 2, 5, 4], [0, 1, 4, 3]]);
    assert_eq!(p.missing_cells, 0);
    assert_eq!(p.points.len(), 6);
    // 旋转后的完整立方体半宽 (√3+1)/2，半高 (√3+3)/(2√2)。
    let k = 3_f64.sqrt();
    for (index, q) in p.points.iter().enumerate() {
        let x = [-1., -0.5, 1.][index % 3];
        let y = if index < 3 { -1. } else { 1. };
        assert_eq!((q.row, q.col, q.value), (index / 3, index % 3, y + 1.));
        assert!((q.x - (0.5 + (k * x - y) / (2. * (k + 1.)))).abs() < 1e-12);
        assert!((q.y - (0.5 + (x + (k + 2.) * y) / (2. * (k + 3.)))).abs() < 1e-12);
        assert!((q.depth - (x + (k - 2.) * y) / (2. * 2_f64.sqrt())).abs() < 1e-12);
    }
    m.values[0][0] = None;
    let sparse = project_map(&m, 30., 45.).unwrap();
    assert_eq!(sparse.missing_cells, 1);
    assert_eq!(sparse.faces, [[0, 1, 4, 3]]);
    for (a, b) in sparse.points.iter().zip(&p.points[1..]) {
        assert_eq!(a, b);
    }
}

#[test]
fn imported_comparison_checks_each_matrix_not_just_the_delta() {
    let mut good = compare_maps(&grid(), &grid(), 0.).unwrap();
    assert_eq!(validate_comparison(&good), Ok(()));
    for i in 0..6 {
        let mut bad = good.clone();
        let matrix = match i % 3 {
            0 => &mut bad.before,
            1 => &mut bad.after,
            _ => &mut bad.delta,
        };
        if i < 3 {
            matrix.pop();
        } else {
            matrix[1].pop();
        }
        assert_eq!(
            validate_comparison(&bad),
            Err(AnalysisError::Invalid("对比网格维度与坐标轴不一致"))
        );
    }
    for horizontal in [true, false] {
        let mut bad = good.clone();
        let axis = if horizontal {
            &mut bad.x_axis
        } else {
            &mut bad.y_axis
        };
        axis[1] = axis[0];
        assert_eq!(
            validate_comparison(&bad),
            Err(AnalysisError::Invalid("对比坐标轴必须严格递增"))
        );
    }
    good.x_axis.clear();
    assert_eq!(
        validate_comparison(&good),
        Err(AnalysisError::Invalid("对比坐标轴为空"))
    );
}

#[test]
fn equal_depth_faces_keep_column_order_on_both_sides() {
    let mut m = grid();
    m.y_axis = vec![0., 1., 2.];
    m.values.push(vec![Some(1.); 3]);
    let p = project_map(&m, 0., 0.).unwrap();
    assert_eq!(
        p.faces,
        [[3, 4, 7, 6], [4, 5, 8, 7], [0, 1, 4, 3], [1, 2, 5, 4]]
    );
}

#[test]
fn level_corner_and_center_belong_to_high_region() {
    let m = Heatmap::new(
        "hill",
        "V",
        "",
        "",
        vec![0., 4.],
        vec![0., 4.],
        vec![vec![Some(4.), Some(3.)], vec![Some(3.), Some(6.)]],
    )
    .unwrap();
    let lines = contours(&m, &[4.]).unwrap().segments;
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].from, (0., 0.));
    assert_eq!(lines[1].to, (0., 0.));
    assert_eq!(lines[0].to.0, 4.);
    assert_eq!(lines[1].from.1, 4.);
    assert!((lines[0].to.1 - 4. / 3.).abs() < 1e-12);
    assert!((lines[1].from.0 - 4. / 3.).abs() < 1e-12);
}
