//! A window turned on a panel: where the window's pixels land on the panel
//! ([`Rotation::to_panel`]), and where a touch on the panel lands in the
//! window ([`Rotation::to_window`], the same map run backwards).
//!
//! Both sides of the turn use this one definition: the Kindle backend draws
//! with Slint's software renderer turned by [`Rotation::rendering`] and maps
//! touches with [`Rotation::to_window`]; kindil's tests check that the
//! renderer puts every pixel where [`Rotation::to_panel`] says.
//!
//! Coordinates are continuous: pixel `(x, y)` covers `[x, x + 1) × [y, y + 1)`,
//! so a pixel's corners, a rectangle's edges and a touch all map exactly,
//! and pixel `(x, y)` lands on the panel pixel under `to_panel` of its centre.

use slint::platform::software_renderer::RenderingRotation;

/// How far the window is turned clockwise on the panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Rotation {
    /// Upright: the window is the panel.
    #[default]
    None,
    /// A quarter turn clockwise: the window's top runs down the panel's
    /// right edge. Read with the device turned a quarter to the left.
    Clockwise,
    /// Upside down.
    HalfTurn,
    /// A quarter turn counter-clockwise: the window's top runs up the
    /// panel's left edge. Read with the device turned a quarter to the right.
    CounterClockwise,
}

/// A size in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// A point, in pixels from the top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

/// A rectangle of whole pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rotation {
    pub const ALL: [Rotation; 4] = [
        Rotation::None,
        Rotation::Clockwise,
        Rotation::HalfTurn,
        Rotation::CounterClockwise,
    ];

    /// Slint's software renderer turning its output the same way.
    pub fn rendering(self) -> RenderingRotation {
        match self {
            Rotation::None => RenderingRotation::NoRotation,
            Rotation::Clockwise => RenderingRotation::Rotate90,
            Rotation::HalfTurn => RenderingRotation::Rotate180,
            Rotation::CounterClockwise => RenderingRotation::Rotate270,
        }
    }

    /// Quarter turns clockwise, 0 to 3.
    pub fn quarters(self) -> u8 {
        match self {
            Rotation::None => 0,
            Rotation::Clockwise => 1,
            Rotation::HalfTurn => 2,
            Rotation::CounterClockwise => 3,
        }
    }

    /// `quarters` quarter turns clockwise (whole turns dropped).
    pub fn of_quarters(quarters: u8) -> Self {
        Self::ALL[usize::from(quarters % 4)]
    }

    /// Turned by `self`, then by `other`.
    pub fn then(self, other: Rotation) -> Rotation {
        Self::of_quarters(self.quarters() + other.quarters())
    }

    /// The turn that undoes this one.
    pub fn inverse(self) -> Rotation {
        Self::of_quarters(4 - self.quarters())
    }

    /// The window's size on a `panel` of this size: its sides swap on a
    /// quarter turn.
    pub fn window(self, panel: Size) -> Size {
        match self {
            Rotation::None | Rotation::HalfTurn => panel,
            Rotation::Clockwise | Rotation::CounterClockwise => Size {
                width: panel.height,
                height: panel.width,
            },
        }
    }

    /// Where window point `p` is on a `panel` of this size: the display's
    /// side of the turn.
    pub fn to_panel(self, panel: Size, p: Point) -> Point {
        let (w, h) = (panel.width as f32, panel.height as f32);
        match self {
            Rotation::None => p,
            Rotation::Clockwise => Point { x: w - p.y, y: p.x },
            Rotation::HalfTurn => Point {
                x: w - p.x,
                y: h - p.y,
            },
            Rotation::CounterClockwise => Point { x: p.y, y: h - p.x },
        }
    }

    /// Where panel point `p` (a touch) is in the window: [`Self::to_panel`]
    /// backwards, as the inverse turn from the window's frame.
    pub fn to_window(self, panel: Size, p: Point) -> Point {
        self.inverse().to_panel(self.window(panel), p)
    }

    /// The panel pixels window rectangle `r` covers: where a change in the
    /// window goes to the panel.
    pub fn rect_to_panel(self, panel: Size, r: Rect) -> Rect {
        let corner = |x: u32, y: u32| {
            self.to_panel(
                panel,
                Point {
                    x: x as f32,
                    y: y as f32,
                },
            )
        };
        let (a, b) = (corner(r.x, r.y), corner(r.x + r.width, r.y + r.height));
        // Corners of whole pixels land on whole pixels: exact in f32 at
        // panel sizes.
        let (left, top) = (a.x.min(b.x) as u32, a.y.min(b.y) as u32);
        Rect {
            x: left,
            y: top,
            width: a.x.max(b.x) as u32 - left,
            height: a.y.max(b.y) as u32 - top,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PW1: Size = Size {
        width: 758,
        height: 1024,
    };

    fn point(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    /// Deterministic points across and beyond a window: a fixed LCG, so
    /// every run checks the same thousands.
    fn points(window: Size) -> impl Iterator<Item = Point> {
        let mut state = 0x2545_f491_u32;
        std::iter::repeat_with(move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state
        })
        .map(move |r| {
            let frac = |bits: u32| (bits & 0xffff) as f32 / 65_536.0;
            point(
                frac(r) * (window.width as f32 + 2.0) - 1.0,
                frac(r >> 16) * (window.height as f32 + 2.0) - 1.0,
            )
        })
        .take(5_000)
    }

    #[test]
    fn a_touch_maps_back_to_the_window_point_drawn_there() {
        for rotation in Rotation::ALL {
            let window = rotation.window(PW1);
            for p in points(window) {
                let back = rotation.to_window(PW1, rotation.to_panel(PW1, p));
                assert!(
                    (back.x - p.x).abs() < 1e-3 && (back.y - p.y).abs() < 1e-3,
                    "{rotation:?}: {p:?} came back as {back:?}"
                );
            }
            for p in points(PW1) {
                let again = rotation.to_panel(PW1, rotation.to_window(PW1, p));
                assert!(
                    (again.x - p.x).abs() < 1e-3 && (again.y - p.y).abs() < 1e-3,
                    "{rotation:?}: panel {p:?} came back as {again:?}"
                );
            }
        }
    }

    /// The window's corners, as the person holding the device sees them
    /// (top-left, top-right, bottom-right, bottom-left), on the panel's.
    #[test]
    fn each_turn_puts_the_windows_corners_on_the_panels() {
        let (w, h) = (758.0, 1024.0);
        let panel_corners = |rotation: Rotation| {
            let window = rotation.window(PW1);
            let (ww, wh) = (window.width as f32, window.height as f32);
            [
                point(0.0, 0.0),
                point(ww, 0.0),
                point(ww, wh),
                point(0.0, wh),
            ]
            .map(|corner| rotation.to_panel(PW1, corner))
        };
        let tl = point(0.0, 0.0);
        let tr = point(w, 0.0);
        let br = point(w, h);
        let bl = point(0.0, h);
        assert_eq!(panel_corners(Rotation::None), [tl, tr, br, bl]);
        // Turned a quarter left in the hand, the panel's top-right corner is
        // the reader's top-left.
        assert_eq!(panel_corners(Rotation::Clockwise), [tr, br, bl, tl]);
        assert_eq!(panel_corners(Rotation::HalfTurn), [br, bl, tl, tr]);
        assert_eq!(panel_corners(Rotation::CounterClockwise), [bl, tl, tr, br]);
        // And touches at the panel's corners come back to the window's.
        for rotation in Rotation::ALL {
            let window = rotation.window(PW1);
            let (ww, wh) = (window.width as f32, window.height as f32);
            let corners = [
                point(0.0, 0.0),
                point(ww, 0.0),
                point(ww, wh),
                point(0.0, wh),
            ];
            let touched = panel_corners(rotation).map(|p| rotation.to_window(PW1, p));
            assert_eq!(touched, corners, "{rotation:?}");
        }
    }

    #[test]
    fn a_quarter_turn_swaps_the_windows_sides() {
        let landscape = Size {
            width: 1024,
            height: 758,
        };
        assert_eq!(Rotation::None.window(PW1), PW1);
        assert_eq!(Rotation::HalfTurn.window(PW1), PW1);
        assert_eq!(Rotation::Clockwise.window(PW1), landscape);
        assert_eq!(Rotation::CounterClockwise.window(PW1), landscape);
    }

    #[test]
    fn turns_compose_and_undo() {
        for a in Rotation::ALL {
            assert_eq!(a.then(a.inverse()), Rotation::None);
            assert_eq!(Rotation::None.then(a), a);
            for b in Rotation::ALL {
                for p in points(a.then(b).window(PW1)).take(200) {
                    // Turning by a then b is turning by a in b's turned window.
                    let both = a.then(b).to_panel(PW1, p);
                    let stepwise = b.to_panel(PW1, a.to_panel(b.window(PW1), p));
                    assert!(
                        (both.x - stepwise.x).abs() < 1e-3 && (both.y - stepwise.y).abs() < 1e-3,
                        "{a:?} then {b:?} at {p:?}"
                    );
                }
            }
        }
        assert_eq!(
            Rotation::Clockwise.then(Rotation::Clockwise),
            Rotation::HalfTurn
        );
        assert_eq!(Rotation::Clockwise.inverse(), Rotation::CounterClockwise);
        for r in Rotation::ALL {
            assert_eq!(Rotation::of_quarters(r.quarters()), r);
        }
    }

    /// Every pixel of a small window lands on its own pixel of the panel,
    /// and a rectangle's pixels are the pixels of its rectangle on the panel.
    #[test]
    fn rectangles_cover_the_pixels_they_hold() {
        let panel = Size {
            width: 6,
            height: 10,
        };
        for rotation in Rotation::ALL {
            let window = rotation.window(panel);
            let centre = |x: u32, y: u32| {
                let p = rotation.to_panel(panel, point(x as f32 + 0.5, y as f32 + 0.5));
                (p.x.floor() as u32, p.y.floor() as u32)
            };
            let mut seen = std::collections::BTreeSet::new();
            for y in 0..window.height {
                for x in 0..window.width {
                    let (px, py) = centre(x, y);
                    assert!(px < panel.width && py < panel.height);
                    assert!(seen.insert((px, py)), "{rotation:?}: two pixels on one");
                }
            }
            let r = Rect {
                x: 1,
                y: 2,
                width: 3,
                height: 2,
            };
            let on_panel = rotation.rect_to_panel(panel, r);
            for y in r.y..r.y + r.height {
                for x in r.x..r.x + r.width {
                    let (px, py) = centre(x, y);
                    assert!(
                        (on_panel.x..on_panel.x + on_panel.width).contains(&px)
                            && (on_panel.y..on_panel.y + on_panel.height).contains(&py),
                        "{rotation:?}: ({x}, {y}) outside {on_panel:?}"
                    );
                }
            }
            assert_eq!(on_panel.width * on_panel.height, r.width * r.height);
        }
    }

    #[test]
    fn a_header_strip_on_landscape_is_a_column_of_the_panel() {
        let strip = Rect {
            x: 0,
            y: 56,
            width: 1024,
            height: 200,
        };
        assert_eq!(
            Rotation::Clockwise.rect_to_panel(PW1, strip),
            Rect {
                x: 758 - 256,
                y: 0,
                width: 200,
                height: 1024
            }
        );
        assert_eq!(
            Rotation::CounterClockwise.rect_to_panel(PW1, strip),
            Rect {
                x: 56,
                y: 0,
                width: 200,
                height: 1024
            }
        );
        let portrait = Rect {
            x: 0,
            y: 56,
            width: 758,
            height: 282,
        };
        assert_eq!(
            Rotation::HalfTurn.rect_to_panel(PW1, portrait),
            Rect {
                x: 0,
                y: 1024 - 338,
                width: 758,
                height: 282
            }
        );
    }
}
