//! 窗口逻辑像素，GPUI 已完成系统缩放换算。
pub(super) struct Density {
    pub compact: bool,
    pub recordings: f32,
    pub history: f32,
    pub grid: f32,
    pub diff: f32,
}
impl Density {
    pub fn new(width: f32, height: f32) -> Self {
        Self {
            compact: width < 1280.,
            recordings: (height * 0.20).clamp(64., 230.),
            history: (height * 0.16).clamp(56., 168.),
            grid: (176. + (height - 820.) * 0.2).clamp(128., 280.),
            diff: (height * 0.12).clamp(52., 144.),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_windows_keep_room_for_live_plot_and_editing() {
        for (w, h, scale) in [
            (1280., 720., 1.),
            (1440., 900., 1.5),
            (1920., 1080., 1.5),
            (1200., 700., 1.25),
        ] {
            let d = Density::new(w / scale, h / scale);
            assert!(d.recordings + d.history <= h / scale * 0.36);
            assert!(d.grid >= 128. && d.diff <= d.grid * 0.6);
        }
    }
    #[test]
    fn compact_controls_follow_logical_width() {
        assert!(Density::new(1440. / 1.5, 900. / 1.5).compact);
        assert!(Density::new(1279., 720.).compact);
        assert!(!Density::new(1280., 720.).compact);
        let normal = Density::new(1650. / 1.25, 1025. / 1.25);
        assert!(!normal.compact);
        assert_eq!(normal.grid, 176.);
        assert!(Density::new(1920., 1080.).grid > normal.grid);
    }
}
