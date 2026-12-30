use std::{cell::Cell, rc::Rc};

use gpui::{Bounds, Pixels, Point, Size};

pub(super) const MIN_FLOAT_WIDTH: f32 = 320.;
pub(super) const MIN_FLOAT_HEIGHT: f32 = 220.;
const DEFAULT_FLOAT_WIDTH: f32 = 420.;
const DEFAULT_FLOAT_HEIGHT: f32 = 360.;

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

#[derive(Clone)]
pub(super) struct Visibility {
    floating: Rc<Cell<bool>>,
}

impl Visibility {
    fn new() -> Self {
        Self {
            floating: Rc::new(Cell::new(false)),
        }
    }

    pub fn is_floating(&self) -> bool {
        self.floating.get()
    }

    fn set_floating(&self, floating: bool) {
        self.floating.set(floating);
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

    pub fn dock_side(&self) -> DockSide {
        self.dock_side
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
}
