use crate::analysis::{Chart, Series, box_plot};

#[test]
fn translating_pressure_preserves_fences_and_outliers() {
    for offset in [10., -10.] {
        let data = Series::new(
            "pressure",
            "bar",
            [-4., -3., 0., 0., 1., 2., 2., 5., 6.]
                .into_iter()
                .enumerate()
                .map(|(i, v)| (i as u64, v + offset))
                .collect(),
        );
        let b = box_plot(&data).unwrap();
        assert_eq!((b.q1, b.median, b.q3), (offset, offset + 1., offset + 2.));
        assert_eq!(
            (b.lower_whisker, b.upper_whisker),
            (offset - 3., offset + 5.)
        );
        assert_eq!(b.outliers, [offset - 4., offset + 6.]);
        let svg = Chart::BoxPlot(vec![b]).to_svg();
        assert_eq!(svg.matches("<circle ").count(), 2);
        assert!(svg.contains(r#"x1="495.00" y1="117.18" x2="495.00" y2="400.82""#));
    }
}
