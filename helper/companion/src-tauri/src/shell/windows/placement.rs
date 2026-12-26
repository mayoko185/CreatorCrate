//! Where another window of CreatorCrate opens: next to the one that has asked for it, a little further
//! down and to the right, so that the title bars of both can be seen.
//!
//! Everything is in the pixels of the screen. The monitors of a computer share one plane, so
//! positions on one that is left of or above the first are negative.
//!
//! On Wayland only the size counts, because applications don't learn there where their windows are.

use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewWindow, WebviewWindowBuilder, Wry};

/// Of a window that the user hasn't changed, in CSS pixels.
pub(super) const SIZE: (f64, f64) = (1280.0, 860.0);
pub(super) const MIN_SIZE: (f64, f64) = (480.0, 400.0);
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
            width: pixels(SIZE.0),
            height: pixels(SIZE.1),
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

/// Where the new window has to go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Place {
    area: Area,
    scale: f64,
    /// How far the corner of the window is from that of its content. Windows has invisible edges.
    #[cfg_attr(not(windows), allow(dead_code))]
    edge: (i32, i32),
    /// Otherwise the desktop decides where it is.
    positioned: bool,
}

/// `None` if the system can't tell. Must run on the main thread.
pub(super) fn beside(spawner: &WebviewWindow) -> Option<Place> {
    let monitor = spawner.current_monitor().ok()??;
    let work_area = monitor.work_area();
    let (inner, outer) = (spawner.inner_position().ok()?, spawner.outer_position().ok()?);
    let changed = spawner.is_maximized().ok()?
        || spawner.is_minimized().ok()?
        || spawner.is_fullscreen().ok()?
        || is_enlarged(spawner);
    let own = Area::new(inner, spawner.inner_size().ok()?);
    let scale = spawner.scale_factor().ok()?;
    let area = Spawner {
        area: (!changed).then_some(own),
        work_area: Area::new(work_area.position, work_area.size),
        scale,
    }
    .next();
    let edge = (inner.x - outer.x, inner.y - outer.y);
    Some(Place { area, scale, edge, positioned: places_windows(spawner) })
}

#[cfg(windows)]
fn is_enlarged(_: &WebviewWindow) -> bool {
    false
}

/// tao only knows of a full screen that it has asked for itself, but every desktop can do that.
#[cfg(target_os = "linux")]
fn is_enlarged(window: &WebviewWindow) -> bool {
    use gtk::gdk::WindowState;
    use gtk::prelude::WidgetExt;

    let window = window.gtk_window().ok().and_then(|window| window.window());
    window.is_some_and(|window| window.state().intersects(WindowState::MAXIMIZED | WindowState::FULLSCREEN))
}

#[cfg(windows)]
fn places_windows(_: &WebviewWindow) -> bool {
    true
}

#[cfg(target_os = "linux")]
fn places_windows(window: &WebviewWindow) -> bool {
    use gtk::gdk::prelude::DisplayExtManual;
    use gtk::prelude::WidgetExt;

    window.gtk_window().is_ok_and(|window| follows_position(window.display().backend()))
}

#[cfg(target_os = "linux")]
fn follows_position(backend: gtk::gdk::Backend) -> bool {
    backend.is_x11()
}

/// On Linux, a window has to know its place before it is shown.
pub(super) fn prepare<'a, M: Manager<Wry>>(
    builder: WebviewWindowBuilder<'a, Wry, M>,
    place: Option<&Place>,
) -> WebviewWindowBuilder<'a, Wry, M> {
    let Some(place) = place else {
        return builder.inner_size(SIZE.0, SIZE.1).center();
    };
    let [x, y, width, height] = [place.area.x, place.area.y, place.area.width, place.area.height]
        .map(|length| f64::from(length) / place.scale);
    let builder = builder.inner_size(width, height);
    if place.positioned && cfg!(target_os = "linux") { builder.position(x, y) } else { builder }
}

/// On Windows, a position in CSS pixels isn't clear if the monitors have different scales, so this
/// follows once the window is there, but not visible yet.
#[cfg(windows)]
pub(super) fn apply(window: &WebviewWindow, place: &Place) -> tauri::Result<()> {
    let Area { x, y, width, height } = place.area;
    let position = PhysicalPosition::new(x - place.edge.0, y - place.edge.1);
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

    fn next(from: Area, work_area: Area, scale: f64) -> Area {
        let next = Spawner { area: Some(from), work_area, scale }.next();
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
    fn beside_a_maximized_window_it_has_the_usual_size() {
        for (work_area, scale, expected) in [
            (SCREEN, 1.0, area(28, 28, 1280, 860)),
            (area(-2560, 100, 2560, 1400), 1.5, area(-2518, 142, 1920, 1290)),
            (area(0, 0, 3840, 2080), 2.0, area(56, 56, 2560, 1720)),
        ] {
            let next = Spawner { area: None, work_area, scale }.next();
            assert_eq!(next, expected, "{scale}");
            assert_inside(next, work_area);
        }
    }

    #[test]
    fn it_is_never_larger_than_the_screen_nor_smaller_than_a_window_may_be() {
        let small = area(0, 0, 1024, 720);
        assert_eq!(Spawner { area: None, work_area: small, scale: 1.0 }.next(), area(0, 0, 1024, 720));
        assert_eq!(next(area(-100, -100, 3000, 2000), small, 1.0), area(0, 0, 1024, 720));
        // Then it has to reach out of the screen, but not with its title bar.
        let tiny = area(500, 300, 400, 300);
        let next = Spawner { area: Some(area(500, 300, 480, 400)), work_area: tiny, scale: 1.0 }.next();
        assert_eq!(next, area(500, 300, 480, 400));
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
