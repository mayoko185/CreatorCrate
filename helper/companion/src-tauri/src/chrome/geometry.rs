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
/// From this width on, CreatorCrate shows its sidebar instead of the bar with the menu.
const WIDE: f64 = 1024.0;
/// The bar at the top of CreatorCrate's pages.
const BAR_HEIGHT: f64 = 56.0;
/// The same on pages without CreatorCrate's navigation.
const LOW_BAR_HEIGHT: f64 = 48.0;
/// CreatorCrate's sidebar while it is closed. Opened, it only covers more of the bar.
const SIDEBAR_WIDTH: f64 = 64.0;
/// The buttons that minimize, maximize and close the window, in its top right corner. What is
/// below them moves the window.
pub const CAPTION_WIDTH: f64 = 138.0;
const CAPTION_HEIGHT: f64 = 32.0;
/// The button that opens CreatorCrate's menu, left of them. Twice as wide as its text usually is.
const MENU_WIDTH: f64 = 120.0;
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

/// What `main` shows. Its pages belong to a server and tell Companion nothing, so Companion has to
/// know by itself where their header is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// CreatorCrate with its navigation.
    App,
    Login,
    /// Anything else from CreatorCrate's address, like the error page of a proxy. Whatever the
    /// page looks like, its header is only where all of the others have theirs.
    Unknown,
}

impl Page {
    /// `path` and `status` are those of a page from CreatorCrate's address.
    pub fn of(path: &str, status: Option<u16>) -> Self {
        match status {
            Some(500..) => Self::Unknown,
            _ if path == "/login" => Self::Login,
            _ => Self::App,
        }
    }

    /// `width` is that of the viewport, in CSS pixels.
    pub fn layout(self, width: f64) -> Layout {
        let narrow = width < WIDE;
        let height = if self == Self::App { BAR_HEIGHT } else { LOW_BAR_HEIGHT };
        let left = match self {
            Self::App if narrow => 0.0,
            Self::Login => 0.0,
            Self::App | Self::Unknown => SIDEBAR_WIDTH,
        };
        let part = |x, width, height| Rect { x, y: 0.0, width, height };
        let caption = width - CAPTION_WIDTH;
        let mut controls = vec![part(caption, CAPTION_WIDTH, CAPTION_HEIGHT)];
        if narrow && self != Self::Login {
            controls.push(part(caption - MENU_WIDTH, MENU_WIDTH, height));
        }
        Layout { viewport_width: width, header: part(left, width - left, height), controls }
    }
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
        if !width.is_finite() || !(0.0..width).contains(&x) || y.is_nan() || y < 0.0 {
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

    const PAGES: [Page; 3] = [Page::App, Page::Login, Page::Unknown];

    /// The zone at a point in `main`, whose width is that of its viewport.
    fn in_main(page: Page, width: f64, resizable: bool, (x, y): (f64, f64)) -> Zone {
        page.layout(width).zone(x, y, &Surface { width, scale: 1.0, resizable })
    }

    #[test]
    fn the_header_of_main_depends_on_the_page() {
        for (path, status, page) in [
            ("/", Some(200), Page::App),
            ("/projects/1", None, Page::App),
            ("/projects/none", Some(404), Page::App),
            ("/login/", Some(404), Page::App),
            ("/login", Some(200), Page::Login),
            ("/login", Some(401), Page::Login),
            ("/login", None, Page::Login),
            ("/login", Some(500), Page::Unknown),
            ("/projects/1", Some(500), Page::Unknown),
            ("/", Some(502), Page::Unknown),
            ("/", Some(503), Page::Unknown),
        ] {
            assert_eq!(Page::of(path, status), page, "{path} {status:?}");
        }
        for page in PAGES {
            for width in [480.0, 1023.0, 1024.0, 2560.0] {
                assert!(page.layout(width).is_usable(&Margins::NONE), "{page:?} {width}");
            }
        }
    }

    #[test]
    fn a_wide_main_is_moved_between_its_sidebar_and_its_buttons() {
        for width in [1024.0, 1280.0, 1920.0, 3840.0] {
            let zone = |x, y| in_main(Page::App, width, true, (x, y));
            for y in [4.0, 28.0, 55.9] {
                for x in [64.0, 300.0, width / 2.0, width - 138.1] {
                    assert_eq!(zone(x, y), Zone::Header, "{x}, {y} of {width}");
                }
                for x in [0.0, 32.0, 63.9] {
                    assert_eq!(zone(x, y), Zone::Body, "{x}, {y} of {width}");
                }
                // The buttons, and the free space below them.
                let expected = if y < 32.0 { Zone::Control } else { Zone::Header };
                for x in [width - 138.0, width - 69.0, width - 0.1] {
                    assert_eq!(zone(x, y), expected, "{x}, {y} of {width}");
                }
            }
        }
    }

    #[test]
    fn a_narrow_main_keeps_its_menu_and_its_buttons() {
        for width in [480.0, 800.0, 1023.0, 1023.9] {
            let zone = |x, y| in_main(Page::App, width, true, (x, y));
            for y in [4.0, 28.0, 55.9] {
                for x in [0.0, 32.0, width - 258.1] {
                    assert_eq!(zone(x, y), Zone::Header, "{x}, {y} of {width}");
                }
                // The menu, as high as the bar.
                for x in [width - 258.0, width - 200.0, width - 138.1] {
                    assert_eq!(zone(x, y), Zone::Control, "{x}, {y} of {width}");
                }
                let expected = if y < 32.0 { Zone::Control } else { Zone::Header };
                for x in [width - 138.0, width - 0.1] {
                    assert_eq!(zone(x, y), expected, "{x}, {y} of {width}");
                }
            }
        }
    }

    #[test]
    fn the_header_of_the_login_page_is_lower() {
        for width in [480.0, 1023.0, 1024.0, 1280.0] {
            let zone = |x, y| in_main(Page::Login, width, true, (x, y));
            for y in [4.0, 47.9] {
                for x in [0.0, 100.0, width - 138.1] {
                    assert_eq!(zone(x, y), Zone::Header, "{x}, {y} of {width}");
                }
            }
            for x in [width - 138.0, width - 0.1] {
                assert_eq!(zone(x, 4.0), Zone::Control);
                assert_eq!(zone(x, 31.9), Zone::Control);
                assert_eq!(zone(x, 32.0), Zone::Header);
            }
            assert_eq!(zone(100.0, 48.0), Zone::Body);
        }
    }

    /// Whoever throws the pointer into the corner of a maximized window hits Close.
    #[test]
    fn the_corner_of_a_maximized_main_is_a_button() {
        for page in PAGES {
            for width in [1366.0, 1920.0, 2560.0] {
                assert_eq!(in_main(page, width, false, (width - 1.0, 0.0)), Zone::Control);
                assert_eq!(in_main(page, width, false, (width - 139.0, 0.0)), Zone::Header);
            }
        }
    }

    /// The script draws what [`Page`] describes.
    #[test]
    fn the_title_bar_in_the_page_has_the_same_sizes() {
        let script = include_str!("../settings_entry.js");
        for (name, value) in [
            ("BAR_HEIGHT", BAR_HEIGHT),
            ("LOW_BAR_HEIGHT", LOW_BAR_HEIGHT),
            ("CAPTION_WIDTH", CAPTION_WIDTH),
            ("BUTTON_HEIGHT", CAPTION_HEIGHT),
            ("BUTTON_WIDTH", CAPTION_WIDTH / 3.0),
            ("RESIZE_EDGE", RESIZE_EDGE),
        ] {
            assert_eq!(script.matches(&format!("  const {name} = {value};\n")).count(), 1, "{name}");
        }
        assert!(script.contains(&format!("'(max-width: {}px)'", WIDE - 1.0)));
        // They touch the corner, and the strip that resizes the window ends before them.
        for part in [
            "    top: '0',\n    right: '0',\n    'z-index': '1005',",
            "    right: `${CAPTION_WIDTH}px`,\n    left: '0',\n    height: `${RESIZE_EDGE}px`,",
        ] {
            assert_eq!(script.matches(part).count(), 1, "{part}");
        }
    }

    /// An error page may contain CreatorCrate's navigation or not, and Companion can't tell.
    #[test]
    fn on_an_unknown_page_only_what_is_a_header_everywhere_moves_the_window() {
        for width in [480.0, 700.0, 1023.0, 1024.0, 1280.0] {
            let mut free = 0;
            for x in (0..width as u32).map(f64::from) {
                for y in (0..80).map(f64::from) {
                    let zone = |page| in_main(page, width, false, (x, y));
                    if zone(Page::Unknown) == Zone::Header {
                        free += 1;
                        assert_eq!(zone(Page::App), Zone::Header, "{x}, {y} of {width}");
                        assert_eq!(zone(Page::Login), Zone::Header, "{x}, {y} of {width}");
                    }
                }
            }
            assert!(free > 48 * 100, "the window can't be moved: {width}");
        }
    }

    #[test]
    fn below_its_header_main_belongs_to_the_page() {
        for page in PAGES {
            for width in [100.0, 480.0, 1023.0, 1024.0, 1280.0] {
                for resizable in [true, false] {
                    for x in [0.0, 32.0, 65.0, width / 2.0, width - 200.0, width - 1.0] {
                        for y in [56.0, 57.0, 100.0, 700.0, 5000.0] {
                            assert_eq!(in_main(page, width, resizable, (x, y)), Zone::Body);
                        }
                    }
                    for at in [(-1.0, 20.0), (width, 20.0), (300.0, -1.0), (f64::NAN, 20.0), (300.0, f64::NAN)] {
                        assert_eq!(in_main(page, width, resizable, at), Zone::Body);
                    }
                }
                // Tauri resizes from there, unless the window is maximized.
                assert_eq!(in_main(page, width, true, (width / 2.0, 3.9)), Zone::NorthEdge);
            }
            for width in [0.0, -5.0, f64::NAN, f64::INFINITY] {
                assert_eq!(in_main(page, width, false, (300.0, 20.0)), Zone::Body, "{width}");
            }
            let unscaled = Surface { width: 1280.0, scale: 0.0, resizable: false };
            assert_eq!(page.layout(1280.0).zone(300.0, 20.0, &unscaled), Zone::Body);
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
