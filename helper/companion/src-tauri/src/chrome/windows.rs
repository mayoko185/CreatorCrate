//! Moving, resizing, the corners and the border on Windows.
//!
//! Without a title bar, the left, right and bottom edges of an opaque window are still outside of
//! the page and work by themselves. The top edge is inside. Tauri covers it with a thin window of
//! its own above WebView2, whose height is that of the system's frame. On a scaled display that
//! is less than the strip of the page, which therefore calls [`start_resize`] for the rest.
//! Neither covers the buttons of `main`, see [`uncover_corner`].
//!
//! A transparent window ends well outside of its card. There the page has a strip along each edge
//! of the card, which calls [`start_resize`], and those of Tauri are hidden.

use tauri::WebviewWindow;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, GetWindowRgn, RGN_DIFF, RGN_ERROR, SetWindowRgn,
};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClientRect, GetCursorPos, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT,
    HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsZoomed,
    PostMessageW, SW_HIDE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow,
    WM_NCLBUTTONDOWN,
};
use windows::core::{Owned, w};

use super::actions::{Press, ResizeDirection};
use crate::platform::primary_button_is_down;

/// Does nothing if the button is up by now. Windows would otherwise move the window until the
/// next click.
pub fn start_drag(window: &WebviewWindow) -> tauri::Result<()> {
    let moved = window.clone();
    window.run_on_main_thread(move || {
        if primary_button_is_down() {
            let _ = moved.start_dragging();
        }
    })
}

/// Like [`start_drag`]. Tauri's `start_resize_dragging` does the same, but only for callers that
/// depend on its runtime directly.
pub fn start_resize(window: &WebviewWindow, direction: ResizeDirection) -> tauri::Result<()> {
    let resized = window.clone();
    window.run_on_main_thread(move || {
        let Ok(handle) = resized.hwnd() else {
            return;
        };
        if primary_button_is_down() {
            let _ = press_frame(handle, part_of_frame(direction));
        }
    })
}

/// Like [`start_drag`], but the header was pressed at `press` in the page. Windows only looks at where
/// the pointer is by now, so everything that it has moved since would be missing.
pub fn follow_drag(window: &WebviewWindow, press: Press) -> tauri::Result<()> {
    let moved = window.clone();
    window.run_on_main_thread(move || {
        let (Ok(handle), Ok(scale)) = (moved.hwnd(), moved.scale_factor()) else {
            return;
        };
        if primary_button_is_down() {
            if let Some(place) = place_in(handle, press, scale) {
                let _ = catch_up(handle, place);
            }
            let _ = press_frame(handle, HTCAPTION);
        }
    })
}

/// Moves the window by as much as the pointer has moved since it was at `place`. A maximized one
/// stays: Windows restores it below the pointer.
fn catch_up(window: HWND, place: POINT) -> windows::core::Result<()> {
    let (mut pointer, mut area) = (POINT::default(), RECT::default());
    // SAFETY: both outlive the calls, and the others only take values.
    unsafe {
        if IsZoomed(window).as_bool() {
            return Ok(());
        }
        GetCursorPos(&mut pointer)?;
        GetWindowRect(window, &mut area)?;
        let (x, y) = (area.left + pointer.x - place.x, area.top + pointer.y - place.y);
        SetWindowPos(window, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
    }
}

/// Where a point of the page is on the screen, or `None` if it isn't in the window.
fn place_in(window: HWND, press: Press, scale: f64) -> Option<POINT> {
    let mut area = RECT::default();
    // SAFETY: `area` outlives the call.
    unsafe { GetClientRect(window, &mut area) }.ok()?;
    let mut point = place_of(press, scale, (area.right, area.bottom))?;
    // SAFETY: `point` outlives the call.
    unsafe { ClientToScreen(window, &mut point) }.as_bool().then_some(point)
}

/// The physical pixel of a point in CSS pixels, if it is in an area of that size.
fn place_of(press: Press, scale: f64, (width, height): (i32, i32)) -> Option<POINT> {
    let (x, y) = ((press.x * scale).floor(), (press.y * scale).floor());
    let inside = (0.0..f64::from(width)).contains(&x) && (0.0..f64::from(height)).contains(&y);
    inside.then_some(POINT { x: x as i32, y: y as i32 })
}

fn part_of_frame(direction: ResizeDirection) -> u32 {
    match direction {
        ResizeDirection::North => HTTOP,
        ResizeDirection::South => HTBOTTOM,
        ResizeDirection::East => HTRIGHT,
        ResizeDirection::West => HTLEFT,
        ResizeDirection::NorthEast => HTTOPRIGHT,
        ResizeDirection::NorthWest => HTTOPLEFT,
        ResizeDirection::SouthEast => HTBOTTOMRIGHT,
        ResizeDirection::SouthWest => HTBOTTOMLEFT,
    }
}

/// Makes Windows believe that this part of the frame was pressed, not the page. The edge keeps
/// its distance from the pointer. Must run on the thread of the window.
fn press_frame(window: HWND, part: u32) -> windows::core::Result<()> {
    let mut pointer = POINT::default();
    // SAFETY: `pointer` outlives the call, and the others only take values.
    unsafe {
        GetCursorPos(&mut pointer)?;
        // WebView2 may have it. If nobody has, there is nothing to release.
        let _ = ReleaseCapture();
        PostMessageW(
            Some(window),
            WM_NCLBUTTONDOWN,
            WPARAM(part as usize),
            position(pointer),
        )
    }
}

/// Like the macro `MAKELPARAM`. Coordinates left of or above the main monitor are negative.
fn position(point: POINT) -> LPARAM {
    let word = |value: i32| u32::from(value as u16);
    LPARAM((word(point.y) << 16 | word(point.x)) as i32 as isize)
}

/// The window that Tauri puts above the page, for the edges that are inside of it.
fn strips_of(window: HWND) -> windows::core::Result<HWND> {
    // SAFETY: the name is a constant.
    unsafe { FindWindowExW(Some(window), None, w!("TAURI_DRAG_RESIZE_BORDERS"), None) }
}

/// Hides the strips that Tauri puts along the edges of a transparent window. Nobody can see where
/// these are, because the card ends before them.
pub fn hide_outer_edges(window: HWND) {
    if let Ok(strips) = strips_of(window) {
        // Tauri moves and shapes them later, but never shows them again.
        // SAFETY: only takes values, and the window belongs to this thread.
        let _ = unsafe { ShowWindow(strips, SW_HIDE) };
    }
}

/// Lets go of the last `width` pixels of the top edge, where the page has its buttons. Tauri shapes
/// its strip anew whenever the window changes its size, so this has to follow every time.
pub fn uncover_corner(window: HWND, width: i32) {
    if let Ok(strips) = strips_of(window) {
        let mut area = RECT::default();
        // SAFETY: `area` outlives the call.
        if unsafe { GetClientRect(window, &mut area) }.is_ok() {
            cut_off(strips, area.right - width);
        }
    }
}

/// Takes everything from `x` on away from the shape of a window. One without a shape stays whole.
fn cut_off(window: HWND, x: i32) {
    /// More than any window has.
    const FAR: i32 = i16::MAX as i32;
    // SAFETY: the regions belong to this function until Windows takes one over.
    unsafe {
        let shape = Owned::new(CreateRectRgn(0, 0, 0, 0));
        let corner = Owned::new(CreateRectRgn(x, 0, FAR, FAR));
        if GetWindowRgn(window, *shape) == RGN_ERROR
            || CombineRgn(Some(*shape), Some(*shape), Some(*corner), RGN_DIFF) == RGN_ERROR
        {
            return;
        }
        if SetWindowRgn(window, Some(*shape), true) != 0 {
            // It belongs to Windows now.
            std::mem::forget(shape);
        }
    }
}

/// Asks for the rounded corners of Windows 11, instead of leaving it to Windows whether a window
/// without a title bar gets them. Windows still makes them square while the window is maximized
/// or snapped. Fails before Windows 11, where the corners stay square.
pub fn round_corners(window: HWND) -> windows::core::Result<()> {
    set_attribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND)
}

/// Windows draws the border along the edge of the window, whatever its corners are. `None` is the
/// system's colour. Fails before Windows 11, which has no such border.
pub fn set_border(window: HWND, color: Option<(u8, u8, u8)>) -> windows::core::Result<()> {
    let color = color.map_or(COLORREF(DWMWA_COLOR_DEFAULT), |(red, green, blue)| {
        COLORREF(u32::from_le_bytes([red, green, blue, 0]))
    });
    set_attribute(window, DWMWA_BORDER_COLOR, &color)
}

/// `T` has to be the type that belongs to `attribute`.
fn set_attribute<T>(
    window: HWND,
    attribute: DWMWINDOWATTRIBUTE,
    value: &T,
) -> windows::core::Result<()> {
    // SAFETY: the pointer and the size are those of `value`, which outlives the call.
    unsafe {
        DwmSetWindowAttribute(
            window,
            attribute,
            std::ptr::from_ref(value).cast(),
            size_of::<T>() as u32,
        )
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Dwm::{
        DWM_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DwmGetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::GetWindowRgnBox;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_POPUP,
    };

    use super::*;
    use crate::chrome::actions::tests::DIRECTIONS;

    /// Windows' own table, see `WM_NCHITTEST`.
    #[test]
    fn every_direction_is_a_part_of_the_frame() {
        assert_eq!(
            DIRECTIONS.map(|(_, direction)| part_of_frame(direction)),
            [12, 15, 11, 10, 14, 13, 17, 16]
        );
    }

    fn corners(window: HWND) -> windows::core::Result<DWM_WINDOW_CORNER_PREFERENCE> {
        let mut found = DWMWCP_DEFAULT;
        // SAFETY: the pointer and the size are those of `found`, which outlives the call.
        unsafe {
            DwmGetWindowAttribute(
                window,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw mut found).cast(),
                size_of_val(&found) as u32,
            )
        }?;
        Ok(found)
    }

    /// On a window that is never shown.
    #[test]
    fn corners_are_rounded_without_the_border() {
        // SAFETY: a class of the system, and no pointers. The window belongs to this thread.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("corners"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        // Before Windows 11, both fail and nothing else happens.
        let before = corners(window);
        let rounded = round_corners(window);
        assert_eq!(rounded.is_ok(), before.is_ok());
        if rounded.is_ok() {
            assert_eq!(before.unwrap(), DWMWCP_DEFAULT);
            assert_eq!(corners(window).unwrap(), DWMWCP_ROUND);
            // Neither depends on the other.
            set_border(window, Some((0x3a, 0x43, 0x53))).unwrap();
            assert_eq!(corners(window).unwrap(), DWMWCP_ROUND);
        }
        unsafe { DestroyWindow(window) }.unwrap();
        assert!(round_corners(window).is_err());
    }

    /// The strip as Tauri shapes it, on a window that is never shown.
    #[test]
    fn the_strip_at_the_top_ends_before_the_buttons() {
        // SAFETY: a class of the system, and the region goes to the window.
        let strips = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("strips"),
                WS_POPUP,
                0,
                0,
                1000,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let bounds = || {
            let mut bounds = RECT::default();
            // SAFETY: `bounds` outlives the call.
            let kind = unsafe { GetWindowRgnBox(strips, &mut bounds) };
            (kind, (bounds.left, bounds.top, bounds.right, bounds.bottom))
        };
        cut_off(strips, 862);
        assert_eq!(bounds().0, RGN_ERROR, "nothing to cut");
        for (width, x) in [(1000, 862), (1000, 862), (500, 362)] {
            // SAFETY: as above.
            assert_ne!(unsafe { SetWindowRgn(strips, Some(CreateRectRgn(0, 0, width, 4)), true) }, 0);
            cut_off(strips, x);
            assert_eq!(bounds().1, (0, 0, x, 4));
            // Doing it twice changes nothing.
            cut_off(strips, x);
            assert_eq!(bounds().1, (0, 0, x, 4));
        }
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(strips) }.unwrap();
        uncover_corner(strips, 138);
    }

    #[test]
    fn a_press_in_the_page_is_a_point_of_the_screen() {
        let place = |x, y, scale| place_of(Press { x, y }, scale, (1048, 808)).map(|it| (it.x, it.y));
        assert_eq!(place(100.0, 40.0, 1.0), Some((100, 40)));
        assert_eq!(place(100.5, 40.0, 1.5), Some((150, 60)));
        assert_eq!(place(0.0, 807.0, 1.0), Some((0, 807)));
        for (x, y) in [
            (-1.0, 40.0),
            (1048.0, 40.0),
            (100.0, 808.0),
            (f64::NAN, 40.0),
            (f64::INFINITY, 40.0),
            (1e300, 1e300),
        ] {
            assert_eq!(place(x, y, 1.0), None, "{x}, {y}");
        }
        assert_eq!(place(100.0, 40.0, f64::NAN), None);
    }

    #[test]
    fn positions_keep_their_signs() {
        for (x, y) in [(0, 0), (100, 200), (-1920, 30), (5, -1080), (-1, -1), (32767, -32768)] {
            let packed = position(POINT { x, y }).0;
            assert_eq!(i32::from(packed as u16 as i16), x);
            assert_eq!(i32::from((packed as u32 >> 16) as u16 as i16), y);
        }
    }
}
