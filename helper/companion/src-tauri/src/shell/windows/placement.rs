//! Where a window of CreatorCrate opens, and how large it is. The first one opens in the middle of the
//! screen, as large as the last one was. Every other one opens next to the one that has asked for it, a
//! little further down and to the right, so that the title bars of both can be seen.
//!
//! An [`Area`] is in the pixels of the screen. The monitors of a computer share one plane, so
//! positions on one that is left of or above the first are negative. Every size of its own is in CSS
//! pixels.
//!
//! On Wayland only the size counts, because applications don't learn there where their windows are, and
//! the desktop keeps them on the screen. So nothing here needs a position to know the size.

use tauri::{
    AppHandle, Manager, Monitor, PhysicalPosition, PhysicalSize, WebviewWindow, WebviewWindowBuilder, Wry,
};

use super::size;
use crate::config::WindowSize;

/// In CSS pixels.
pub(super) const MIN_SIZE: (f64, f64) = (WindowSize::MIN.0 as f64, WindowSize::MIN.1 as f64);
/// In CSS pixels, in both directions.
const STEP: f64 = 28.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Area {
    fn new(position: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> Self {
        let length = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
        Self {
            x: position.x,
            y: position.y,
            width: length(size.width),
            height: length(size.height),
        }
    }
}

/// The window that has asked for another one.
#[derive(Clone, Copy, Debug)]
struct Spawner {
    /// `None` if it doesn't have the size and the place that the user gave it, because it is maximized,
    /// minimized or in full screen.
    area: Option<Area>,
    /// The size that it goes back to then, in CSS pixels.
    remembered: (f64, f64),
    /// Of its monitor, without the taskbar.
    work_area: Area,
    /// Pixels of the screen for each CSS pixel.
    scale: f64,
}

impl Spawner {
    /// The area of the new window. It never reaches out of the monitor unless that is smaller than any
    /// window may be.
    fn next(&self) -> Area {
        let pixels = |length: f64| (length * self.scale).round() as i32;
        let work = self.work_area;
        let from = self.area.unwrap_or(Area {
            x: work.x,
            y: work.y,
            width: pixels(self.remembered.0),
            height: pixels(self.remembered.1),
        });
        let width = from.width.min(work.width).max(pixels(MIN_SIZE.0));
        let height = from.height.min(work.height).max(pixels(MIN_SIZE.1));
        let step = pixels(STEP);
        let fit = |start: i32, first: i32, space: i32, length: i32| {
            // The top left corner has to be on the screen in any case.
            start.min(first + space - length).max(first)
        };
        let x = fit(from.x + step, work.x, work.width, width);
        let y = fit(from.y + step, work.y, work.height, height);
        // In the corner at the bottom right, it would hide the other one. So it begins again.
        let is_there = |start: i32, other: i32| (start - other).abs() < step / 4;
        let (x, y) = if is_there(x, from.x) && is_there(y, from.y) { (work.x, work.y) } else { (x, y) };
        Area { x, y, width, height }
    }
}

/// How a new window opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Place {
    /// While it isn't maximized, in CSS pixels.
    size: (f64, f64),
    maximized: bool,
    at: At,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum At {
    /// Of the screen.
    Middle,
    /// The desktop decides.
    Anywhere,
    /// Next to another window.
    Spot(Spot),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Spot {
    area: Area,
    scale: f64,
    /// How far the corner of the window is from that of its content. Windows has invisible edges.
    #[cfg_attr(not(windows), allow(dead_code))]
    edge: (i32, i32),
}

impl Place {
    /// `room` is that of the screen, if it has to fit in there.
    fn new(size: WindowSize, room: Option<(f64, f64)>, positioned: bool) -> Self {
        let fit = |length: u32, room: Option<f64>, least: f64| {
            let length = f64::from(length);
            // The screen may be smaller than any window may be.
            room.map_or(length, |room| length.min(room.floor())).max(least)
        };
        Self {
            size: (
                fit(size.width, room.map(|room| room.0), MIN_SIZE.0),
                fit(size.height, room.map(|room| room.1), MIN_SIZE.1),
            ),
            maximized: size.maximized,
            at: if positioned { At::Middle } else { At::Anywhere },
        }
    }

    fn at(spot: Spot) -> Self {
        let [width, height] =
            [spot.area.width, spot.area.height].map(|length| f64::from(length) / spot.scale);
        Self { size: (width, height), maximized: false, at: At::Spot(spot) }
    }

    /// The size with which the window opens, as [`size::look`] would tell it.
    pub(super) fn opened(&self) -> (u32, u32) {
        (self.size.0.round() as u32, self.size.1.round() as u32)
    }

    /// Whether the window has to stay hidden until it is where it belongs, or maximized. Nobody has to see
    /// how it gets there.
    ///
    /// On Wayland, tao takes the title bar of GTK away only after it has shown the window, which then stays
    /// higher by as much.
    pub(super) fn is_shown_later(&self) -> bool {
        self.maximized
            || match self.at {
                At::Middle => false,
                At::Anywhere => true,
                At::Spot(_) => cfg!(windows),
            }
    }
}

/// The size of the screen without the taskbar, in CSS pixels.
fn room(monitor: &Monitor) -> Option<(f64, f64)> {
    let (size, scale) = (monitor.work_area().size, monitor.scale_factor());
    let is_known = size.width > 0 && size.height > 0 && scale.is_finite() && scale > 0.0;
    is_known.then(|| (f64::from(size.width) / scale, f64::from(size.height) / scale))
}

/// For a window that isn't next to another one. Must run on the main thread.
pub(super) fn alone(app: &AppHandle, size: WindowSize) -> Place {
    let positioned = places_windows();
    let monitor = if positioned { app.primary_monitor().ok().flatten() } else { None };
    Place::new(size, monitor.as_ref().and_then(room), positioned)
}

/// For a window next to `spawner`. `remembered` is the size that this goes back to if it is maximized,
/// minimized or in full screen, or if the system can't tell how large it is. Must run on the main thread.
pub(super) fn beside(spawner: &WebviewWindow, remembered: WindowSize) -> Place {
    let live = size::look(spawner).filter(|look| !look.maximized);
    let size = WindowSize { maximized: false, ..live.unwrap_or(remembered) };
    if !places_windows() {
        return Place::new(size, None, false);
    }
    if let Some(spot) = spot_beside(spawner, live.is_some(), size) {
        return Place::at(spot);
    }
    Place::new(size, spawner.current_monitor().ok().flatten().as_ref().and_then(room), true)
}

/// `None` if the system can't tell where `spawner` is.
fn spot_beside(spawner: &WebviewWindow, is_normal: bool, size: WindowSize) -> Option<Spot> {
    let monitor = spawner.current_monitor().ok()??;
    let work_area = monitor.work_area();
    let (inner, outer) = (spawner.inner_position().ok()?, spawner.outer_position().ok()?);
    let own = Area::new(inner, spawner.inner_size().ok()?);
    let scale = spawner.scale_factor().ok().filter(|scale| scale.is_finite() && *scale > 0.0)?;
    let area = Spawner {
        area: is_normal.then_some(own),
        remembered: (f64::from(size.width), f64::from(size.height)),
        work_area: Area::new(work_area.position, work_area.size),
        scale,
    }
    .next();
    Some(Spot { area, scale, edge: (inner.x - outer.x, inner.y - outer.y) })
}

/// Whether a window opens where Companion wants it to.
#[cfg(windows)]
fn places_windows() -> bool {
    true
}

#[cfg(target_os = "linux")]
fn places_windows() -> bool {
    use gtk::gdk::Display;
    use gtk::gdk::prelude::DisplayExtManual;

    Display::default().is_some_and(|display| follows_position(display.backend()))
}

#[cfg(target_os = "linux")]
fn follows_position(backend: gtk::gdk::Backend) -> bool {
    backend.is_x11()
}

/// On Linux, a window has to know its place before it is shown.
///
/// A window that opens maximized gets both sizes here. On Windows, tao would restore it if it got the
/// other one later.
pub(super) fn prepare<'a, M: Manager<Wry>>(
    builder: WebviewWindowBuilder<'a, Wry, M>,
    place: &Place,
) -> WebviewWindowBuilder<'a, Wry, M> {
    let builder = builder.inner_size(place.size.0, place.size.1).maximized(place.maximized);
    match place.at {
        At::Middle => builder.center(),
        At::Spot(spot) if cfg!(target_os = "linux") => {
            let [x, y] = [spot.area.x, spot.area.y].map(|length| f64::from(length) / spot.scale);
            builder.position(x, y)
        }
        At::Spot(_) | At::Anywhere => builder,
    }
}

/// On Windows, a position in CSS pixels isn't clear if the monitors have different scales, so this
/// follows once the window is there, but not visible yet. Does nothing to one that isn't next to another
/// one, and so nothing to one that is maximized.
#[cfg(windows)]
pub(super) fn apply(window: &WebviewWindow, place: &Place) -> tauri::Result<()> {
    let At::Spot(Spot { area: Area { x, y, width, height }, edge, .. }) = place.at else {
        return Ok(());
    };
    let position = PhysicalPosition::new(x - edge.0, y - edge.1);
    // Windows changes the size if this leads to a monitor with another scale.
    window.set_position(position)?;
    window.set_size(PhysicalSize::new(width, height))?;
    window.set_position(position)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Area = Area { x: 0, y: 0, width: 1920, height: 1040 };

    fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
        Area { x, y, width, height }
    }

    /// Of a window that nobody has changed.
    const USUAL: (f64, f64) = (1280.0, 860.0);

    fn next(from: Area, work_area: Area, scale: f64) -> Area {
        // What it goes back to doesn't matter as long as it is there.
        let next = Spawner { area: Some(from), remembered: (999.0, 555.0), work_area, scale }.next();
        assert_inside(next, work_area);
        next
    }

    fn assert_inside(inner: Area, outer: Area) {
        assert!(inner.x >= outer.x && inner.y >= outer.y, "{inner:?} in {outer:?}");
        assert!(inner.x + inner.width <= outer.x + outer.width, "{inner:?} in {outer:?}");
        assert!(inner.y + inner.height <= outer.y + outer.height, "{inner:?} in {outer:?}");
    }

    #[test]
    fn another_window_opens_a_step_further_with_the_same_size() {
        assert_eq!(next(area(100, 50, 1000, 700), SCREEN, 1.0), area(128, 78, 1000, 700));
        // The step grows with everything else on the screen.
        for (scale, step) in [(1.25, 35), (1.5, 42), (2.0, 56)] {
            let from = area(100, 50, 1000, 900);
            assert_eq!(next(from, SCREEN, scale), area(100 + step, 50 + step, 1000, 900), "{scale}");
        }
    }

    #[test]
    fn it_stays_on_the_screen_at_every_edge() {
        // Right, bottom, and both.
        assert_eq!(next(area(910, 50, 1000, 700), SCREEN, 1.0), area(920, 78, 1000, 700));
        assert_eq!(next(area(100, 330, 1000, 700), SCREEN, 1.0), area(128, 340, 1000, 700));
        assert_eq!(next(area(910, 330, 1000, 700), SCREEN, 1.0), area(920, 340, 1000, 700));
        // The user has moved the first one out of the screen.
        assert_eq!(next(area(1800, 1000, 1000, 700), SCREEN, 1.0), area(920, 340, 1000, 700));
        assert_eq!(next(area(-700, -40, 1000, 700), SCREEN, 1.0), area(0, 0, 1000, 700));
    }

    /// Otherwise it would cover the other one, and nobody would see that there are two.
    #[test]
    fn it_begins_again_at_the_top_left_once_it_cannot_go_further() {
        assert_eq!(next(area(920, 340, 1000, 700), SCREEN, 1.0), area(0, 0, 1000, 700));
        // Windows draws a border around the content, which is what counts here.
        assert_eq!(next(area(919, 339, 1000, 700), SCREEN, 1.0), area(0, 0, 1000, 700));
        // One of the directions is enough to see both.
        assert_eq!(next(area(920, 100, 1000, 700), SCREEN, 1.0), area(920, 128, 1000, 700));
        // Twelve windows never leave the screen, and none is right on top of the one before it.
        let mut from = area(300, 60, 1280, 860);
        for _ in 0..12 {
            let then = next(from, SCREEN, 1.0);
            assert_ne!((then.x, then.y), (from.x, from.y));
            assert_eq!((then.width, then.height), (1280, 860));
            from = then;
        }
    }

    #[test]
    fn it_opens_on_the_same_monitor() {
        // Left of the first one, above it, and right of it with a taskbar at the left.
        for work_area in [
            area(-2560, 0, 2560, 1400),
            area(0, -1080, 1920, 1040),
            area(1980, 200, 2500, 1400),
            area(-1920, -1200, 1920, 1160),
        ] {
            let (x, y) = (work_area.x, work_area.y);
            assert_eq!(next(area(x + 40, y + 30, 900, 600), work_area, 1.0), area(x + 68, y + 58, 900, 600));
            let corner = area(x + work_area.width - 910, y + work_area.height - 605, 900, 600);
            assert_eq!(next(corner, work_area, 1.0), area(corner.x + 10, corner.y + 5, 900, 600));
        }
    }

    #[test]
    fn beside_a_maximized_window_it_has_the_size_that_this_goes_back_to() {
        for (remembered, work_area, scale, expected) in [
            (USUAL, SCREEN, 1.0, area(28, 28, 1280, 860)),
            (USUAL, area(-2560, 100, 2560, 1400), 1.5, area(-2518, 142, 1920, 1290)),
            (USUAL, area(0, 0, 3840, 2080), 2.0, area(56, 56, 2560, 1720)),
            ((1000.0, 700.0), SCREEN, 1.0, area(28, 28, 1000, 700)),
            ((1000.0, 700.0), area(0, 0, 3840, 2080), 2.0, area(56, 56, 2000, 1400)),
            // From a larger screen, or from one with another scale.
            ((2400.0, 1300.0), SCREEN, 1.0, area(0, 0, 1920, 1040)),
            ((1500.0, 700.0), SCREEN, 1.5, area(0, 0, 1920, 1040)),
        ] {
            let next = Spawner { area: None, remembered, work_area, scale }.next();
            assert_eq!(next, expected, "{scale}");
            assert_inside(next, work_area);
        }
    }

    #[test]
    fn it_is_never_larger_than_the_screen_nor_smaller_than_a_window_may_be() {
        let small = area(0, 0, 1024, 720);
        let spawner = Spawner { area: None, remembered: USUAL, work_area: small, scale: 1.0 };
        assert_eq!(spawner.next(), area(0, 0, 1024, 720));
        assert_eq!(next(area(-100, -100, 3000, 2000), small, 1.0), area(0, 0, 1024, 720));
        // Then it has to reach out of the screen, but not with its title bar.
        let tiny = area(500, 300, 400, 300);
        let own = Some(area(500, 300, 480, 400));
        let next = Spawner { area: own, remembered: USUAL, work_area: tiny, scale: 1.0 }.next();
        assert_eq!(next, area(500, 300, 480, 400));
    }

    fn size(width: u32, height: u32, maximized: bool) -> WindowSize {
        WindowSize { width, height, maximized }
    }

    #[test]
    fn the_first_window_fits_on_the_screen_whatever_its_scale_is() {
        for (remembered, room, expected) in [
            // The same screen as before.
            ((1000, 700), (1920.0, 1040.0), (1000.0, 700.0)),
            ((1920, 1040), (1920.0, 1040.0), (1920.0, 1040.0)),
            // A smaller one, or the same one with everything on it 1.25 and 1.5 times as large.
            ((1900, 1000), (1366.0, 728.0), (1366.0, 728.0)),
            ((1900, 1000), (1920.0 / 1.25, 1032.0 / 1.25), (1536.0, 825.0)),
            ((1000, 1000), (1920.0 / 1.5, 1040.0 / 1.5), (1000.0, 693.0)),
            // One that is smaller than any window may be.
            ((1280, 860), (400.0, 300.0), (480.0, 400.0)),
            ((1280, 860), (320.0, 1040.0), (480.0, 860.0)),
        ] {
            for maximized in [false, true] {
                let place = Place::new(size(remembered.0, remembered.1, maximized), Some(room), true);
                assert_eq!(place, Place { size: expected, maximized, at: At::Middle });
                // Otherwise tao would only maximize it once everybody has seen it.
                assert_eq!(place.is_shown_later(), maximized);
                assert_eq!(place.opened(), (expected.0 as u32, expected.1 as u32));
            }
        }
    }

    /// Applications don't learn there where a window is, and that is no reason to forget its size.
    #[test]
    fn without_a_position_a_window_still_has_its_size() {
        for maximized in [false, true] {
            let place = Place::new(size(1700, 1000, maximized), None, false);
            assert_eq!(place, Place { size: (1700.0, 1000.0), maximized, at: At::Anywhere });
            // Otherwise it would open higher than that.
            assert!(place.is_shown_later());
            // The screen isn't known, but it could have a position.
            assert_eq!(Place::new(size(1700, 1000, maximized), None, true).size, (1700.0, 1000.0));
        }
        let source = include_str!("placement.rs").split("#[cfg(test)]\nmod tests").next().unwrap();
        let (_, beside) = source.split_once("\npub(super) fn beside(").unwrap();
        let beside = beside.split_once("\n}\n").unwrap().0;
        let at = |part: &str| beside.find(part).unwrap_or_else(|| panic!("{part}"));
        // The size comes first, and nothing that may fail there can end this.
        assert!(at("size::look(spawner)") < at("return Place::new(size, None, false);"));
        assert!(at("return Place::new(size, None, false);") < at("spot_beside("));
        assert!(!beside.contains('?') && !beside.contains("_position"));
    }

    #[test]
    fn a_window_next_to_another_one_is_never_maximized() {
        let spot = Spot { area: area(56, 56, 2000, 1400), scale: 2.0, edge: (8, 0) };
        let place = Place::at(spot);
        assert_eq!((place.size, place.maximized), ((1000.0, 700.0), false));
        assert_eq!(place.opened(), (1000, 700));
        assert_eq!(place.is_shown_later(), cfg!(windows));
    }

    /// On Windows, tao takes a window that gets a new size out of its maximized state.
    #[test]
    fn a_maximized_window_gets_its_sizes_only_from_the_builder() {
        let source = include_str!("placement.rs").split("#[cfg(test)]\nmod tests").next().unwrap();
        assert_eq!(source.matches(concat!("set_", "size(")).count(), 1);
        let (_, apply) = source.split_once("\npub(super) fn apply(").unwrap();
        let only_spots = apply.find("= place.at else {\n        return Ok(());").unwrap();
        assert!(only_spots < apply.find(concat!("set_", "size(")).unwrap());
        assert!(source.contains(".inner_size(place.size.0, place.size.1).maximized(place.maximized);"));
        for other in [include_str!("../windows.rs"), include_str!("size.rs"), include_str!("../../shell.rs")] {
            assert!(!other.contains(concat!("set_", "size(")) && !other.contains(concat!("set_", "maximized(")));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_wayland_desktop_places_windows_itself() {
        use gtk::gdk::Backend;

        assert!(follows_position(Backend::X11));
        assert!(!follows_position(Backend::Wayland));
        assert!(!follows_position(Backend::Broadway));
    }
}
