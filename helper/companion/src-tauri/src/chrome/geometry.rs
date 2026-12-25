//! Decides what a press in a window with its own header does.
//!
//! The page tells where its header and the controls in it are. Everything that isn't surely a
//! free part of the header counts as [`Zone::Body`], where nobody may take a press away from the
//! page. That includes a window whose size no longer is the one that the page has told.

use serde::Deserialize;

/// How far the edge for resizing reaches into the window, in CSS pixels.
///
/// The page draws the same strip, see `ui/chrome.css`.
pub const RESIZE_EDGE: f64 = 4.0;
/// Higher than any header, so that a mistake of the page can't turn its content into one.
const MAX_HEADER_HEIGHT: f64 = 96.0;
const MAX_CONTROLS: usize = 8;
/// Browsers round the size of the viewport to whole CSS pixels.
const ROUNDING: f64 = 1.0;

/// The transparent space around the card in a window, in CSS pixels. The page has none of it
/// while the window is maximized.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Margins {
    pub top: f64,
    /// Left and right.
    pub side: f64,
    pub bottom: f64,
}

impl Margins {
    pub const NONE: Self = Self { top: 0.0, side: 0.0, bottom: 0.0 };
    /// Exactly as far as the shadow of the card reaches: 24 px of blur, moved down by 8 px. The
    /// page repeats these, see `ui/chrome.css`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub const CARD: Self = Self { top: 16.0, side: 24.0, bottom: 32.0 };

    /// The size of a window whose card has this size.
    pub fn around(&self, (width, height): (f64, f64)) -> (f64, f64) {
        (width + 2.0 * self.side, height + self.top + self.bottom)
    }
}

/// In CSS pixels, from the top left corner of the page.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Rect {
    fn contains(&self, x: f64, y: f64) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }

    fn is_usable(&self) -> bool {
        [self.x, self.y, self.width, self.height].iter().all(|value| value.is_finite())
            && self.width > 0.0
            && self.height > 0.0
    }
}

/// Where the page has its header, as it was when its viewport had `viewport_width`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Layout {
    viewport_width: f64,
    header: Rect,
    /// What reacts to presses itself, like the button that closes the window.
    controls: Vec<Rect>,
}

/// The area that the page fills, in the units in which the system reports presses.
#[derive(Clone, Copy, Debug)]
pub struct Surface {
    pub width: f64,
    /// Units per CSS pixel.
    pub scale: f64,
    /// Whether the top edge of the window resizes it at the moment. Never with a card, whose own
    /// edges do that.
    pub resizable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// Moves the window.
    Header,
    /// Resizes the window from its top edge.
    NorthEdge,
    /// Belongs to the page.
    Control,
    /// Belongs to the page. This is also the answer whenever something is unclear.
    Body,
}

impl Layout {
    /// Whether this can be the header of a window with these margins.
    pub fn is_usable(&self, margins: &Margins) -> bool {
        self.viewport_width.is_finite()
            && self.header.is_usable()
            && (0.0..=margins.top + RESIZE_EDGE).contains(&self.header.y)
            && self.header.y + self.header.height <= margins.top + MAX_HEADER_HEIGHT
            && self.controls.len() <= MAX_CONTROLS
            && self.controls.iter().all(Rect::is_usable)
    }

    /// `x` and `y` are in the units of `surface`, from its top left corner.
    pub fn zone(&self, x: f64, y: f64, surface: &Surface) -> Zone {
        let Surface { width, scale, resizable } = *surface;
        if !(scale.is_finite() && scale > 0.0) {
            return Zone::Body;
        }
        let (x, y, width) = (x / scale, y / scale, width / scale);
        if !(0.0..width).contains(&x) || y.is_nan() || y < 0.0 {
            return Zone::Body;
        }
        if resizable && y < RESIZE_EDGE {
            return Zone::NorthEdge;
        }
        // The window has another size now, and the page hasn't told yet where things are.
        if (self.viewport_width - width).abs() > ROUNDING {
            return Zone::Body;
        }
        if self.controls.iter().any(|control| control.contains(x, y)) {
            Zone::Control
        } else if self.header.contains(x, y) {
            Zone::Header
        } else {
            Zone::Body
        }
    }
}

/// Recognizes the second press of a double click by itself, because GTK reports it as a press
/// first. That would already start to move the window.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Default)]
pub struct DoubleClick {
    latest: Option<(f64, f64, u32)>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl DoubleClick {
    /// Whether this press completes a double click. `time` is in milliseconds and may wrap.
    pub fn pressed(&mut self, at: (f64, f64), time: u32, max_time: u32, max_distance: f64) -> bool {
        let second = self.latest.take().is_some_and(|(x, y, earlier)| {
            time.wrapping_sub(earlier) <= max_time
                && (at.0 - x).abs() <= max_distance
                && (at.1 - y).abs() <= max_distance
        });
        if !second {
            self.latest = Some((at.0, at.1, time));
        }
        second
    }

    /// Something else was pressed in between.
    pub fn forget(&mut self) {
        self.latest = None;
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const SCALES: [f64; 6] = [1.0, 1.25, 1.5, 1.75, 2.0, 3.0];
    /// The narrowest one is the smallest window of Social Poster.
    const WIDTHS: [f64; 4] = [420.0, 667.0, 960.0, 2560.0];
    const HEADER_HEIGHT: f64 = 49.0;

    /// The header of the Social Poster window: 0.5rem of space around a button of 2rem.
    pub fn layout(width: f64) -> Layout {
        Layout {
            viewport_width: width,
            header: rect(0.0, 0.0, width, HEADER_HEIGHT),
            controls: vec![rect(width - 40.0, 8.0, 32.0, 32.0)],
        }
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect { x, y, width, height }
    }

    /// Calls `check` for windows of all sizes and scales, with a function that tells the zone at
    /// a point in CSS pixels.
    fn everywhere(resizable: bool, check: impl Fn(f64, &dyn Fn(f64, f64) -> Zone)) {
        for scale in SCALES {
            for width in WIDTHS {
                let layout = layout(width);
                assert!(layout.is_usable(&Margins::NONE));
                let surface = Surface { width: (width * scale).round(), scale, resizable };
                check(width, &|x, y| layout.zone(x * scale, y * scale, &surface));
            }
        }
    }

    #[test]
    fn the_free_part_of_the_header_moves_the_window() {
        everywhere(true, |width, zone| {
            for x in [0.0, 1.0, 16.0, width / 2.0, width - 42.0] {
                for y in [4.0, 5.0, 24.0, 48.0] {
                    assert_eq!(zone(x, y), Zone::Header, "{x}, {y} of {width}");
                }
            }
            // Around the button.
            assert_eq!(zone(width - 4.0, 24.0), Zone::Header);
            assert_eq!(zone(width - 24.0, 6.0), Zone::Header);
            assert_eq!(zone(width - 24.0, 42.0), Zone::Header);
        });
    }

    #[test]
    fn controls_never_move_the_window() {
        everywhere(true, |width, zone| {
            for x in [width - 39.9, width - 24.0, width - 8.1] {
                for y in [8.1, 24.0, 39.9] {
                    assert_eq!(zone(x, y), Zone::Control, "{x}, {y} of {width}");
                }
            }
        });
    }

    #[test]
    fn the_top_edge_resizes_and_stays_clear_of_the_controls() {
        everywhere(true, |width, zone| {
            for x in [0.0, width / 2.0, width - 24.0, width - 1.0] {
                for y in [0.0, 1.0, 3.9] {
                    assert_eq!(zone(x, y), Zone::NorthEdge, "{x}, {y} of {width}");
                }
            }
            assert_eq!(zone(width - 24.0, 4.1), Zone::Header);
        });
        // A maximized window can only be moved.
        everywhere(false, |width, zone| {
            assert_eq!(zone(width / 2.0, 0.0), Zone::Header);
            assert_eq!(zone(width - 24.0, 24.0), Zone::Control);
        });
    }

    #[test]
    fn the_whole_body_belongs_to_the_page() {
        for resizable in [true, false] {
            everywhere(resizable, |width, zone| {
                let mut y = HEADER_HEIGHT + 0.1;
                while y < 2000.0 {
                    for x in [0.0, 1.0, 20.0, width / 2.0, width - 24.0, width - 1.0] {
                        assert_eq!(zone(x, y), Zone::Body, "{x}, {y} of {width}");
                    }
                    y += 7.0;
                }
                for (x, y) in [(-1.0, 20.0), (width + 1.0, 20.0), (20.0, -1.0)] {
                    assert_eq!(zone(x, y), Zone::Body, "outside");
                }
                for (x, y) in [(f64::NAN, 20.0), (20.0, f64::NAN), (f64::INFINITY, 20.0)] {
                    assert_eq!(zone(x, y), Zone::Body);
                }
            });
        }
    }

    /// Between a change of the size and the answer of the page, nothing is known for sure.
    #[test]
    fn an_outdated_layout_moves_nothing() {
        let layout = layout(960.0);
        for (width, scale) in [(1200.0, 1.0), (700.0, 1.0), (960.0, 1.5), (1440.0, 1.0)] {
            let surface = Surface { width, scale, resizable: true };
            for x in [20.0, 300.0, 600.0] {
                for y in [10.0, 40.0, 60.0, 90.0] {
                    assert_eq!(layout.zone(x * scale, y * scale, &surface), Zone::Body);
                }
            }
            // The edge doesn't depend on the page.
            assert_eq!(layout.zone(20.0, 1.0, &surface), Zone::NorthEdge);
        }
        // The same window on another monitor keeps its size in CSS pixels, give or take one.
        for (width, scale) in [(960.0, 1.0), (1440.0, 1.5), (1199.0, 1.25), (1920.0, 2.0)] {
            let surface = Surface { width, scale, resizable: true };
            assert_eq!(layout.zone(100.0 * scale, 20.0 * scale, &surface), Zone::Header);
            assert_eq!(layout.zone(100.0 * scale, 60.0 * scale, &surface), Zone::Body);
        }
        for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let surface = Surface { width: 960.0, scale, resizable: true };
            assert_eq!(layout.zone(100.0, 20.0, &surface), Zone::Body);
        }
    }

    #[test]
    fn a_page_cannot_make_its_content_a_header() {
        let valid = layout(960.0);
        let broken = [
            Layout { header: rect(0.0, 0.0, 960.0, 880.0), ..valid.clone() },
            Layout { header: rect(0.0, 60.0, 960.0, 40.0), ..valid.clone() },
            Layout { header: rect(0.0, 0.0, 960.0, 0.0), ..valid.clone() },
            Layout { header: rect(f64::NAN, 0.0, 960.0, 48.0), ..valid.clone() },
            Layout { viewport_width: f64::INFINITY, ..valid.clone() },
            Layout { controls: vec![rect(0.0, 0.0, -1.0, 5.0)], ..valid.clone() },
            Layout { controls: vec![valid.controls[0]; MAX_CONTROLS + 1], ..valid.clone() },
        ];
        for layout in broken {
            for margins in [Margins::NONE, Margins::CARD] {
                assert!(!layout.is_usable(&margins), "{layout:?}");
            }
        }
        let told: Layout = serde_json::from_value(serde_json::json!({
            "viewportWidth": 960.0,
            "header": { "x": 0.0, "y": 0.0, "width": 960.0, "height": 49.0 },
            "controls": [{ "x": 920.0, "y": 8.0, "width": 32.0, "height": 32.0 }],
        }))
        .unwrap();
        assert_eq!(told, valid);
    }

    /// The header of a card: inside of its margins and its border.
    pub fn card_layout(width: f64) -> Layout {
        let Margins { top, side, .. } = Margins::CARD;
        let right = width - side - 1.0;
        Layout {
            viewport_width: width,
            header: rect(side + 1.0, top + 1.0, width - 2.0 * (side + 1.0), HEADER_HEIGHT),
            controls: vec![rect(right - 40.0, top + 9.0, 32.0, 32.0)],
        }
    }

    #[test]
    fn a_card_is_only_moved_by_its_own_header() {
        for scale in SCALES {
            for width in WIDTHS {
                let layout = card_layout(width);
                assert!(layout.is_usable(&Margins::CARD));
                assert!(!layout.is_usable(&Margins::NONE), "an opaque window has no margins");
                let surface = Surface { width: (width * scale).round(), scale, resizable: false };
                let zone = |x: f64, y: f64| layout.zone(x * scale, y * scale, &surface);
                for x in [25.5, 60.0, width / 2.0] {
                    for y in [17.5, 40.0, 65.5] {
                        assert_eq!(zone(x, y), Zone::Header, "{x}, {y} of {width}");
                    }
                    // Above the card, and in its body.
                    for y in [0.0, 1.0, 8.0, 16.5, 66.5, 300.0] {
                        assert_eq!(zone(x, y), Zone::Body, "{x}, {y} of {width}");
                    }
                }
                for x in [0.0, 12.0, 24.5, width - 24.5, width - 1.0] {
                    assert_eq!(zone(x, 40.0), Zone::Body, "beside the card: {x} of {width}");
                }
                assert_eq!(zone(width - 49.0, 41.0), Zone::Control);
            }
        }
        // Maximized, the card fills the window.
        assert!(layout(960.0).is_usable(&Margins::CARD));
    }

    #[test]
    fn margins_only_add_to_the_window() {
        assert_eq!(Margins::NONE.around((600.0, 690.0)), (600.0, 690.0));
        assert_eq!(Margins::CARD.around((600.0, 690.0)), (648.0, 738.0));
        assert_eq!(Margins::CARD.around((360.0, 400.0)), (408.0, 448.0));
    }

    #[test]
    fn a_double_click_is_two_presses_at_one_place() {
        let mut clicks = DoubleClick::default();
        let mut pressed = |x: f64, time: u32| clicks.pressed((x, 20.0), time, 400, 5.0);
        assert!(!pressed(100.0, 1000));
        assert!(pressed(102.0, 1300));
        // The third one starts over.
        assert!(!pressed(102.0, 1400));
        assert!(!pressed(200.0, 1500), "elsewhere");
        assert!(!pressed(200.0, 2000), "too late");
        assert!(!pressed(100.0, u32::MAX - 50));
        assert!(pressed(100.0, 100), "the clock of the event wraps");
        assert!(!pressed(100.0, 200));
        clicks.forget();
        assert!(!clicks.pressed((100.0, 20.0), 250, 400, 5.0));
    }
}
