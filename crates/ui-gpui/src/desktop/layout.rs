use std::{cell::Cell, rc::Rc};

use gpui::{App, Bounds, DisplayId, Pixels, Point, Size};

pub(super) const MIN_FLOAT_WIDTH: f32 = 320.;
pub(super) const MIN_FLOAT_HEIGHT: f32 = 220.;
pub(super) const MIN_MAIN_WIDTH: f32 = 960.;
pub(super) const MIN_MAIN_HEIGHT: f32 = 560.;
pub(super) const DEFAULT_MAIN_WIDTH: f32 = 1320.;
pub(super) const DEFAULT_MAIN_HEIGHT: f32 = 820.;
const DEFAULT_FLOAT_WIDTH: f32 = 420.;
const DEFAULT_FLOAT_HEIGHT: f32 = 360.;
const DEFAULT_NATIVE_WIDTH: f32 = 760.;
const DEFAULT_NATIVE_HEIGHT: f32 = 620.;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Extent {
    pub width: f32,
    pub height: f32,
}

impl Extent {
    pub fn new(width: f32, height: f32) -> Self {
        Self {
            width: width.max(0.),
            height: height.max(0.),
        }
    }
}

pub(super) fn extent(size: Size<Pixels>) -> Extent {
    Extent::new(f32::from(size.width), f32::from(size.height))
}

pub(super) fn pointer(point: Point<Pixels>) -> (f32, f32) {
    (point.x.as_f32(), point.y.as_f32())
}

pub(super) fn local_pointer(point: Point<Pixels>, bounds: Bounds<Pixels>) -> (f32, f32) {
    (
        (point.x - bounds.left()).as_f32(),
        (point.y - bounds.top()).as_f32(),
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DockSide {
    Left,
    #[default]
    Right,
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Surface {
    #[default]
    Docked,
    Floating,
    Native,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FloatRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl FloatRect {
    fn initial(bounds: Extent) -> Self {
        let width = DEFAULT_FLOAT_WIDTH.min(bounds.width.max(1.));
        let height = DEFAULT_FLOAT_HEIGHT.min(bounds.height.max(1.));
        Self {
            x: (bounds.width - width - 32.).max(0.),
            y: 24.,
            width,
            height,
        }
        .clamped(bounds)
    }

    pub fn from_bounds(bounds: Bounds<Pixels>) -> Self {
        Self {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
        }
    }

    pub fn to_bounds(self) -> Bounds<Pixels> {
        Bounds::new(
            gpui::point(gpui::px(self.x), gpui::px(self.y)),
            gpui::size(gpui::px(self.width), gpui::px(self.height)),
        )
    }

    fn initial_global(area: FloatRect) -> Self {
        let width = DEFAULT_NATIVE_WIDTH.min(area.width.max(1.));
        let height = DEFAULT_NATIVE_HEIGHT.min(area.height.max(1.));
        Self {
            x: area.x + (area.width - width) / 2.,
            y: area.y + (area.height - height) / 2.,
            width,
            height,
        }
        .clamped_global(area)
    }

    pub fn clamped(self, bounds: Extent) -> Self {
        let max_width = bounds.width.max(1.);
        let max_height = bounds.height.max(1.);
        let width = self
            .width
            .min(max_width)
            .max(MIN_FLOAT_WIDTH.min(max_width));
        let height = self
            .height
            .min(max_height)
            .max(MIN_FLOAT_HEIGHT.min(max_height));
        Self {
            x: self.x.clamp(0., (bounds.width - width).max(0.)),
            y: self.y.clamp(0., (bounds.height - height).max(0.)),
            width,
            height,
        }
    }

    fn clamped_global(self, area: FloatRect) -> Self {
        self.clamped_global_with_min(area, MIN_FLOAT_WIDTH, MIN_FLOAT_HEIGHT)
    }

    fn clamped_global_with_min(self, area: FloatRect, min_width: f32, min_height: f32) -> Self {
        let max_width = area.width.max(1.);
        let max_height = area.height.max(1.);
        let width = self.width.clamp(min_width.min(max_width), max_width);
        let height = self.height.clamp(min_height.min(max_height), max_height);
        Self {
            x: self
                .x
                .clamp(area.x, (area.x + area.width - width).max(area.x)),
            y: self
                .y
                .clamp(area.y, (area.y + area.height - height).max(area.y)),
            width,
            height,
        }
    }

    fn contains(self, point: (f32, f32)) -> bool {
        point.0 >= self.x
            && point.0 < self.x + self.width
            && point.1 >= self.y
            && point.1 < self.y + self.height
    }

    fn moved(self, dx: f32, dy: f32, bounds: Extent) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
        .clamped(bounds)
    }

    fn resized(self, dx: f32, dy: f32, bounds: Extent) -> Self {
        let min_width = MIN_FLOAT_WIDTH.min(bounds.width.max(1.));
        let min_height = MIN_FLOAT_HEIGHT.min(bounds.height.max(1.));
        let max_width = (bounds.width - self.x).max(min_width);
        let max_height = (bounds.height - self.y).max(min_height);
        Self {
            width: (self.width + dx).clamp(min_width, max_width),
            height: (self.height + dy).clamp(min_height, max_height),
            ..self
        }
        .clamped(bounds)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ControllerSnapshot {
    pub dock_side: DockSide,
    pub surface: Surface,
    pub floating: Option<FloatRect>,
}

#[derive(Clone)]
pub(super) struct Visibility {
    floating: Rc<Cell<bool>>,
    native: Rc<Cell<bool>>,
}

impl Visibility {
    fn new() -> Self {
        Self {
            floating: Rc::new(Cell::new(false)),
            native: Rc::new(Cell::new(false)),
        }
    }

    pub fn is_floating(&self) -> bool {
        self.floating.get()
    }

    pub fn is_native(&self) -> bool {
        self.native.get()
    }

    fn set_floating(&self, floating: bool) {
        self.floating.set(floating);
    }

    fn set_native(&self, native: bool) {
        self.native.set(native);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    Move {
        start: (f32, f32),
        original: FloatRect,
    },
    Resize {
        start: (f32, f32),
        original: FloatRect,
    },
}

pub(super) struct Controller {
    visibility: Visibility,
    floating: Option<FloatRect>,
    last_floating: Option<FloatRect>,
    dock_side: DockSide,
    drag: Option<Drag>,
    drop_side: Option<DockSide>,
}

impl Controller {
    pub fn new() -> Self {
        Self {
            visibility: Visibility::new(),
            floating: None,
            last_floating: None,
            dock_side: DockSide::default(),
            drag: None,
            drop_side: None,
        }
    }

    pub fn visibility(&self) -> Visibility {
        self.visibility.clone()
    }

    pub fn is_floating(&self) -> bool {
        self.floating.is_some()
    }

    pub fn is_native(&self) -> bool {
        self.visibility.is_native()
    }

    pub fn dock_side(&self) -> DockSide {
        self.dock_side
    }

    pub fn snapshot(&self) -> ControllerSnapshot {
        let surface = if self.is_native() {
            Surface::Native
        } else if self.floating.is_some() {
            Surface::Floating
        } else {
            Surface::Docked
        };
        ControllerSnapshot {
            dock_side: self.dock_side,
            surface,
            floating: self.floating.or(self.last_floating),
        }
    }

    pub fn restore(&mut self, snapshot: &ControllerSnapshot, bounds: Extent) {
        self.dock_side = snapshot.dock_side;
        self.last_floating = snapshot.floating.map(|rect| rect.clamped(bounds));
        self.floating = None;
        self.drag = None;
        self.drop_side = None;
        self.visibility.set_floating(false);
        self.visibility.set_native(false);
        match snapshot.surface {
            Surface::Docked => {}
            Surface::Floating => {
                self.floating = Some(
                    self.last_floating
                        .unwrap_or_else(|| FloatRect::initial(bounds)),
                );
                self.visibility.set_floating(true);
            }
            Surface::Native => self.visibility.set_native(true),
        }
    }

    pub fn float(&mut self, bounds: Extent) {
        let rect = self
            .last_floating
            .unwrap_or_else(|| FloatRect::initial(bounds))
            .clamped(bounds);
        self.floating = Some(rect);
        self.visibility.set_floating(true);
        self.drag = None;
        self.drop_side = None;
    }

    pub fn dock(&mut self, side: Option<DockSide>, bounds: Extent) {
        if let Some(rect) = self.floating.take() {
            self.last_floating = Some(rect.clamped(bounds));
        }
        if let Some(side) = side {
            self.dock_side = side;
        }
        self.drag = None;
        self.drop_side = None;
        self.visibility.set_floating(false);
    }

    pub fn enter_native(&mut self, bounds: Extent) {
        if let Some(rect) = self.floating.take() {
            self.last_floating = Some(rect.clamped(bounds));
        }
        self.drag = None;
        self.drop_side = None;
        self.visibility.set_floating(false);
        self.visibility.set_native(true);
    }

    pub fn leave_native(&mut self) {
        self.visibility.set_native(false);
    }

    pub fn floating_rect(&self, bounds: Extent) -> Option<FloatRect> {
        self.floating.map(|rect| rect.clamped(bounds))
    }

    pub fn begin_move(&mut self, pointer: (f32, f32)) {
        if let Some(original) = self.floating {
            self.drag = Some(Drag::Move {
                start: pointer,
                original,
            });
            self.drop_side = None;
        }
    }

    pub fn begin_resize(&mut self, pointer: (f32, f32)) {
        if let Some(original) = self.floating {
            self.drag = Some(Drag::Resize {
                start: pointer,
                original,
            });
            self.drop_side = None;
        }
    }

    pub fn drag_to(&mut self, pointer: (f32, f32), local_pointer: (f32, f32), bounds: Extent) {
        let Some(drag) = self.drag else {
            return;
        };
        let (start, original) = match drag {
            Drag::Move { start, original } | Drag::Resize { start, original } => (start, original),
        };
        let dx = pointer.0 - start.0;
        let dy = pointer.1 - start.1;
        match drag {
            Drag::Move { .. } => {
                self.floating = Some(original.moved(dx, dy, bounds));
                self.drop_side = dock_zone(local_pointer, bounds);
            }
            Drag::Resize { .. } => {
                self.floating = Some(original.resized(dx, dy, bounds));
                self.drop_side = None;
            }
        }
    }

    pub fn finish_drag(&mut self) -> Option<DockSide> {
        let drag = self.drag.take();
        let drop_side = self.drop_side.take();
        if let Some(rect) = self.floating {
            self.last_floating = Some(rect);
        }
        match drag {
            Some(Drag::Move { .. }) => drop_side,
            _ => None,
        }
    }
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct NativePlacement {
    pub display: Option<String>,
    pub rect: Option<FloatRect>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct DisplayArea {
    pub id: DisplayId,
    pub key: String,
    pub primary: bool,
    pub visible: FloatRect,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct NativeWindowTarget {
    pub display: Option<DisplayId>,
    pub rect: FloatRect,
}

pub(super) fn display_areas(cx: &App) -> Vec<DisplayArea> {
    let primary = cx.primary_display().map(|display| display.id());
    cx.displays()
        .into_iter()
        .map(|display| {
            let id = display.id();
            let key = display
                .uuid()
                .map(|uuid| uuid.to_string())
                .unwrap_or_else(|_| format!("display:{}", u64::from(id)));
            let mut visible = FloatRect::from_bounds(display.visible_bounds());
            if visible.width <= 0. || visible.height <= 0. {
                visible = FloatRect::from_bounds(display.bounds());
            }
            DisplayArea {
                id,
                key,
                primary: primary == Some(id),
                visible,
            }
        })
        .collect()
}

fn intersection_area(a: FloatRect, b: FloatRect) -> f32 {
    let width = (a.x + a.width).min(b.x + b.width) - a.x.max(b.x);
    let height = (a.y + a.height).min(b.y + b.height) - a.y.max(b.y);
    width.max(0.) * height.max(0.)
}

pub(super) fn display_for_rect(rect: FloatRect, displays: &[DisplayArea]) -> Option<&DisplayArea> {
    let center = (rect.x + rect.width / 2., rect.y + rect.height / 2.);
    if let Some(display) = displays
        .iter()
        .find(|display| display.visible.contains(center))
    {
        return Some(display);
    }
    if let Some((display, _)) = displays
        .iter()
        .map(|display| (display, intersection_area(rect, display.visible)))
        .filter(|(_, area)| *area > 0.)
        .max_by(|(_, left), (_, right)| left.total_cmp(right))
    {
        return Some(display);
    }
    displays
        .iter()
        .find(|display| display.primary)
        .or_else(|| displays.first())
}

pub(super) fn recover_native(
    placement: &NativePlacement,
    displays: &[DisplayArea],
) -> NativeWindowTarget {
    let display = placement
        .display
        .as_deref()
        .and_then(|key| displays.iter().find(|display| display.key == key))
        .or_else(|| displays.iter().find(|display| display.primary))
        .or_else(|| displays.first());
    match display {
        Some(display) => {
            let rect = placement
                .rect
                .unwrap_or_else(|| FloatRect::initial_global(display.visible))
                .clamped_global(display.visible);
            NativeWindowTarget {
                display: Some(display.id),
                rect,
            }
        }
        None => NativeWindowTarget {
            display: None,
            rect: placement.rect.unwrap_or(FloatRect {
                x: 0.,
                y: 0.,
                width: DEFAULT_NATIVE_WIDTH,
                height: DEFAULT_NATIVE_HEIGHT,
            }),
        },
    }
}

pub(super) fn recover_main(
    placement: &NativePlacement,
    displays: &[DisplayArea],
) -> Option<NativeWindowTarget> {
    let rect = placement.rect?;
    let display = placement
        .display
        .as_deref()
        .and_then(|key| displays.iter().find(|display| display.key == key))
        .or_else(|| display_for_rect(rect, displays))?;
    Some(NativeWindowTarget {
        display: Some(display.id),
        rect: rect.clamped_global_with_min(display.visible, MIN_MAIN_WIDTH, MIN_MAIN_HEIGHT),
    })
}

fn dock_zone(pointer: (f32, f32), bounds: Extent) -> Option<DockSide> {
    if bounds.width <= 0. || bounds.height <= 0. {
        return None;
    }
    let x = pointer.0.clamp(0., bounds.width);
    let y = pointer.1.clamp(0., bounds.height);
    let edge_x = (bounds.width * 0.12).clamp(48., 96.).min(bounds.width / 3.);
    let edge_y = (bounds.height * 0.16)
        .clamp(48., 96.)
        .min(bounds.height / 3.);
    if y >= bounds.height - edge_y {
        Some(DockSide::Bottom)
    } else if x <= edge_x {
        Some(DockSide::Left)
    } else if x >= bounds.width - edge_x {
        Some(DockSide::Right)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
pub(super) struct MoveHandle;

#[derive(Clone, Copy)]
pub(super) struct ResizeHandle;

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds() -> Extent {
        Extent::new(1_000., 700.)
    }

    fn display(
        id: u64,
        key: &str,
        primary: bool,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> DisplayArea {
        DisplayArea {
            id: DisplayId::new(id),
            key: key.into(),
            primary,
            visible: FloatRect {
                x,
                y,
                width,
                height,
            },
        }
    }

    #[test]
    fn floating_shares_visibility_and_restores_last_rectangle() {
        let mut layout = Controller::new();
        let visibility = layout.visibility();
        layout.float(bounds());
        assert!(visibility.is_floating());

        layout.begin_move((100., 100.));
        layout.drag_to((120., 130.), (120., 130.), bounds());
        let moved = layout.floating_rect(bounds()).unwrap();
        layout.dock(None, bounds());
        assert!(!visibility.is_floating());
        assert!(layout.floating_rect(bounds()).is_none());

        layout.float(Extent::new(1_000., 700.));
        assert_eq!(layout.floating_rect(bounds()), Some(moved));
        assert!(visibility.is_floating());
    }

    #[test]
    fn moving_into_an_edge_requests_that_dock_side() {
        let mut layout = Controller::new();
        layout.float(bounds());
        layout.begin_move((100., 100.));
        layout.drag_to((980., 200.), (980., 200.), bounds());
        assert_eq!(layout.finish_drag(), Some(DockSide::Right));
        assert!(layout.is_floating());

        layout.begin_move((500., 300.));
        layout.drag_to((520., 320.), (520., 320.), bounds());
        assert_eq!(layout.finish_drag(), None);
        assert!(layout.is_floating());
    }

    #[test]
    fn resizing_respects_minimum_and_container_bounds() {
        let mut layout = Controller::new();
        layout.float(bounds());
        layout.begin_resize((500., 300.));
        layout.drag_to((10., 10.), (10., 10.), bounds());
        let small = layout.floating_rect(bounds()).unwrap();
        assert_eq!(small.width, MIN_FLOAT_WIDTH);
        assert_eq!(small.height, MIN_FLOAT_HEIGHT);
        layout.finish_drag();

        layout.begin_resize((500., 300.));
        layout.drag_to((2_000., 1_500.), (2_000., 1_500.), bounds());
        let large = layout.floating_rect(bounds()).unwrap();
        assert!(large.x + large.width <= bounds().width);
        assert!(large.y + large.height <= bounds().height);
    }

    #[test]
    fn dock_zones_cover_left_right_bottom_and_leave_the_centre_floating() {
        assert_eq!(dock_zone((20., 300.), bounds()), Some(DockSide::Left));
        assert_eq!(dock_zone((980., 300.), bounds()), Some(DockSide::Right));
        assert_eq!(dock_zone((500., 680.), bounds()), Some(DockSide::Bottom));
        assert_eq!(dock_zone((500., 300.), bounds()), None);
    }

    #[test]
    fn native_window_hides_main_panel_until_it_returns() {
        let mut layout = Controller::new();
        let visibility = layout.visibility();
        layout.float(bounds());
        layout.enter_native(bounds());
        assert!(layout.is_native());
        assert!(visibility.is_native());
        assert!(!layout.is_floating());
        assert!(!visibility.is_floating());

        layout.leave_native();
        assert!(!layout.is_native());
        assert!(!visibility.is_native());
        assert!(!visibility.is_floating());
    }

    #[test]
    fn controller_snapshot_restores_dock_float_and_native_states() {
        let mut source = Controller::new();
        source.dock(Some(DockSide::Bottom), bounds());
        let docked = source.snapshot();
        assert_eq!(docked.surface, Surface::Docked);
        assert_eq!(docked.dock_side, DockSide::Bottom);

        source.float(bounds());
        source.begin_resize((500., 300.));
        source.drag_to((620., 420.), (620., 420.), bounds());
        source.finish_drag();
        let floating = source.snapshot();
        assert_eq!(floating.surface, Surface::Floating);
        assert!(floating.floating.is_some());

        let mut restored_float = Controller::new();
        restored_float.restore(&floating, bounds());
        assert!(restored_float.is_floating());
        assert_eq!(restored_float.floating_rect(bounds()), floating.floating);

        source.enter_native(bounds());
        let native = source.snapshot();
        assert_eq!(native.surface, Surface::Native);
        let mut restored_native = Controller::new();
        restored_native.restore(&native, bounds());
        assert!(restored_native.is_native());
        assert!(!restored_native.is_floating());
        restored_native.leave_native();
        restored_native.float(bounds());
        assert_eq!(
            restored_native.floating_rect(bounds()),
            floating.floating,
            "独立窗口停靠或关闭后仍应复用上次浮动矩形"
        );
    }

    #[test]
    fn floating_restore_clamps_into_the_current_viewport() {
        let mut layout = Controller::new();
        layout.restore(
            &ControllerSnapshot {
                dock_side: DockSide::Left,
                surface: Surface::Floating,
                floating: Some(FloatRect {
                    x: 50_000.,
                    y: -4_000.,
                    width: 50.,
                    height: 20.,
                }),
            },
            bounds(),
        );
        let rect = layout.floating_rect(bounds()).unwrap();
        assert_eq!(rect.width, MIN_FLOAT_WIDTH);
        assert_eq!(rect.height, MIN_FLOAT_HEIGHT);
        assert!(rect.x >= 0. && rect.y >= 0.);
        assert!(rect.x + rect.width <= bounds().width);
        assert!(rect.y + rect.height <= bounds().height);
    }

    #[test]
    fn main_window_restores_secondary_display_and_enforces_minimum_size() {
        let displays = [
            display(1, "primary", true, 0., 0., 1_920., 1_040.),
            display(2, "secondary", false, 1_920., 0., 2_560., 1_440.),
        ];
        let placement = NativePlacement {
            display: Some("secondary".into()),
            rect: Some(FloatRect {
                x: 9_000.,
                y: 2_000.,
                width: 700.,
                height: 500.,
            }),
        };
        let target = recover_main(&placement, &displays).unwrap();
        assert_eq!(target.display, Some(DisplayId::new(2)));
        assert_eq!(target.rect.width, MIN_MAIN_WIDTH);
        assert_eq!(target.rect.height, MIN_MAIN_HEIGHT);
        assert!(target.rect.x >= 1_920.);
        assert!(target.rect.y >= 0.);
        assert!(target.rect.x + target.rect.width <= 1_920. + 2_560.);
        assert!(target.rect.y + target.rect.height <= 1_440.);
    }

    #[test]
    fn main_window_missing_display_falls_back_to_primary() {
        let displays = [
            display(1, "primary", true, 0., 0., 1_920., 1_040.),
            display(2, "other", false, 1_920., 0., 1_920., 1_080.),
        ];
        let placement = NativePlacement {
            display: Some("removed-display".into()),
            rect: Some(FloatRect {
                x: 4_400.,
                y: 900.,
                width: 1_400.,
                height: 900.,
            }),
        };
        let target = recover_main(&placement, &displays).unwrap();
        assert_eq!(target.display, Some(DisplayId::new(1)));
        assert!(target.rect.x >= 0.);
        assert!(target.rect.y >= 0.);
        assert!(target.rect.x + target.rect.width <= 1_920.);
        assert!(target.rect.y + target.rect.height <= 1_040.);
    }

    #[test]
    fn native_window_restores_on_saved_display_and_clamps_inside_visible_area() {
        let displays = [
            display(1, "primary", true, 0., 0., 1_920., 1_040.),
            display(2, "secondary", false, 1_920., 0., 2_560., 1_440.),
        ];
        let placement = NativePlacement {
            display: Some("secondary".into()),
            rect: Some(FloatRect {
                x: 5_000.,
                y: 1_200.,
                width: 900.,
                height: 700.,
            }),
        };
        let target = recover_native(&placement, &displays);
        assert_eq!(target.display, Some(DisplayId::new(2)));
        assert_eq!(target.rect.x, 3_580.);
        assert_eq!(target.rect.y, 740.);
        assert_eq!(target.rect.width, 900.);
        assert_eq!(target.rect.height, 700.);
    }

    #[test]
    fn missing_native_display_falls_back_to_primary_and_stays_visible() {
        let displays = [
            display(1, "primary", true, 0., 0., 1_920., 1_040.),
            display(2, "third", false, 4_480., 0., 1_920., 1_080.),
        ];
        let placement = NativePlacement {
            display: Some("removed-secondary".into()),
            rect: Some(FloatRect {
                x: 3_000.,
                y: 700.,
                width: 700.,
                height: 600.,
            }),
        };
        let target = recover_native(&placement, &displays);
        assert_eq!(target.display, Some(DisplayId::new(1)));
        assert!(target.rect.x >= 0.);
        assert!(target.rect.y >= 0.);
        assert!(target.rect.x + target.rect.width <= 1_920.);
        assert!(target.rect.y + target.rect.height <= 1_040.);
    }

    #[test]
    fn native_window_display_follows_its_center_across_screens() {
        let displays = [
            display(1, "primary", true, 0., 0., 1_920., 1_080.),
            display(2, "secondary", false, 1_920., 0., 2_560., 1_440.),
        ];
        let on_secondary = FloatRect {
            x: 1_500.,
            y: 120.,
            width: 1_000.,
            height: 700.,
        };
        assert_eq!(
            display_for_rect(on_secondary, &displays).map(|display| display.id),
            Some(DisplayId::new(2))
        );
        let off_screen = FloatRect {
            x: 8_000.,
            y: 2_000.,
            width: 600.,
            height: 400.,
        };
        assert_eq!(
            display_for_rect(off_screen, &displays).map(|display| display.id),
            Some(DisplayId::new(1))
        );
    }
}
