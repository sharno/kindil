//! Which way up the owner holds the Kindle (Settings → Display), and what
//! that makes of the screen: the turn of the window on the panel, which the
//! display and touch both take from [`panel_rotation`], and the window's
//! size, which the layout follows.
//!
//! The PW1 has no accelerometer: the orientation is a choice, saved in
//! prefs.toml.
use miqat::layout::Shape;
use panel_rotation::{Rotation, Size};
use serde::{Deserialize, Serialize};

/// The panel's own size: the PW1's 758 × 1024, upright.
pub const PANEL: Size = Size {
    width: 758,
    height: 1024,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Orientation {
    /// Upright, as Amazon's UI: the power button and USB port at the bottom.
    #[default]
    Portrait,
    /// On its side, turned a quarter to the left: the power button and USB
    /// port on the right.
    LandscapeLeft,
    /// On its side, turned a quarter to the right: the power button and USB
    /// port on the left.
    LandscapeRight,
    /// Upside down: the power button and USB port at the top.
    PortraitFlipped,
}

impl Orientation {
    pub const ALL: [Orientation; 4] = [
        Orientation::Portrait,
        Orientation::LandscapeLeft,
        Orientation::LandscapeRight,
        Orientation::PortraitFlipped,
    ];

    /// The window's turn on the panel: content turns against the hand, so a
    /// Kindle turned left shows the window turned right (clockwise).
    pub fn rotation(self) -> Rotation {
        match self {
            Orientation::Portrait => Rotation::None,
            Orientation::LandscapeLeft => Rotation::Clockwise,
            Orientation::LandscapeRight => Rotation::CounterClockwise,
            Orientation::PortraitFlipped => Rotation::HalfTurn,
        }
    }

    /// Which way the layout runs.
    pub fn shape(self) -> Shape {
        match self {
            Orientation::Portrait | Orientation::PortraitFlipped => Shape::Portrait,
            Orientation::LandscapeLeft | Orientation::LandscapeRight => Shape::Landscape,
        }
    }

    /// The window's size on the PW1's panel held this way.
    pub fn window(self) -> Size {
        self.rotation().window(PANEL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_orientation_is_its_own_turn() {
        let turns: std::collections::BTreeSet<_> = Orientation::ALL
            .iter()
            .map(|o| format!("{:?}", o.rotation()))
            .collect();
        assert_eq!(turns.len(), 4);
        for o in Orientation::ALL {
            let size = o.window();
            match o.shape() {
                Shape::Portrait => assert_eq!((size.width, size.height), (758, 1024)),
                Shape::Landscape => assert_eq!((size.width, size.height), (1024, 758)),
            }
        }
    }

    /// Turned left in the hand, the panel's right edge is on top: the
    /// window's top-left corner is the panel's top-right.
    #[test]
    fn turned_left_the_panels_right_edge_is_the_top() {
        let corner = Orientation::LandscapeLeft
            .rotation()
            .to_panel(PANEL, panel_rotation::Point { x: 0.0, y: 0.0 });
        assert_eq!((corner.x, corner.y), (758.0, 0.0));
        let corner = Orientation::LandscapeRight
            .rotation()
            .to_panel(PANEL, panel_rotation::Point { x: 0.0, y: 0.0 });
        assert_eq!((corner.x, corner.y), (0.0, 1024.0));
    }

    #[test]
    fn it_is_written_in_words() {
        #[derive(Serialize, Deserialize)]
        struct File {
            orientation: Orientation,
        }
        let text = toml::to_string(&File {
            orientation: Orientation::LandscapeLeft,
        })
        .unwrap();
        assert_eq!(text.trim(), "orientation = \"landscape-left\"");
        for o in Orientation::ALL {
            let text = toml::to_string(&File { orientation: o }).unwrap();
            assert_eq!(toml::from_str::<File>(&text).unwrap().orientation, o);
        }
    }
}
