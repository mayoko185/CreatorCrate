//! Moving, resizing, the corners and the border on Windows.
//!
//! Without a title bar, the left, right and bottom edges of an opaque window are still outside of
//! the page and work by themselves. The top edge is inside. Tauri covers it with a thin window of
//! its own above WebView2, whose height is that of the system's frame. On a scaled display that
//! is less than the strip of the page, which therefore calls [`start_resize`] for the rest.
//!
//! A transparent window ends well outside of its card. There the page has a strip along each edge
//! of the card, which calls [`start_resize`], and those of Tauri are hidden.

use tauri::WebviewWindow;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetCursorPos, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP,
    HTTOPLEFT, HTTOPRIGHT, PostMessageW, SW_HIDE, ShowWindow, WM_NCLBUTTONDOWN,
};
use windows::core::w;

use super::actions::ResizeDirection;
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

/// Hides the strips that Tauri puts along the edges of a transparent window. Nobody can see where
/// these are, because the card ends before them.
pub fn hide_outer_edges(window: HWND) {
    // SAFETY: the name is a constant, and the window belongs to this thread.
    unsafe {
        if let Ok(strips) = FindWindowExW(Some(window), None, w!("TAURI_DRAG_RESIZE_BORDERS"), None)
        {
            // Tauri moves and shapes them later, but never shows them again.
            let _ = ShowWindow(strips, SW_HIDE);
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
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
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

    #[test]
    fn positions_keep_their_signs() {
        for (x, y) in [(0, 0), (100, 200), (-1920, 30), (5, -1080), (-1, -1), (32767, -32768)] {
            let packed = position(POINT { x, y }).0;
            assert_eq!(i32::from(packed as u16 as i16), x);
            assert_eq!(i32::from((packed as u32 >> 16) as u16 as i16), y);
        }
    }
}
