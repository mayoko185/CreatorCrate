//! What a header can do with its window.
//!
//! Nothing here asks who wants it. [`commands`](super::commands) does that for pages that may
//! call Companion. Whoever acts for another page has to do the same first.

use serde::{Deserialize, Serialize};
use tauri::{Manager, WebviewWindow};

use super::geometry::{Layout, Surface, Zone};
use super::{Appearance, Frames};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChromeError {
    Unauthorized,
    /// The window isn't one that this applies to, or not at the moment.
    Refused,
}

impl From<tauri::Error> for ChromeError {
    fn from(_: tauri::Error) -> Self {
        Self::Refused
    }
}

/// Where the pointer was pressed, in CSS pixels.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct Press {
    pub x: f64,
    pub y: f64,
}

/// The edge or corner that follows the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum ResizeDirection {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

/// Everything that the header of a page can ask for if the page may not call Companion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowAction {
    Minimize,
    ToggleMaximize,
    Close,
    /// The header was pressed.
    Drag,
    /// The top edge was pressed.
    ResizeNorth,
}

/// What the page can't know by itself.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameView {
    /// The window is transparent around the card that the page draws. A maximized one has
    /// nothing around it.
    pub transparent_card: bool,
    pub maximized: bool,
    pub resizable: bool,
    /// The window is opaque, and the page has to draw its border.
    pub page_border: bool,
    /// The window is opaque and square, and the page can only draw rounded corners into it.
    pub page_corners: bool,
    /// Companion sees presses in the header before the page does.
    pub native_drag: bool,
}

/// The page has its header there now, and shows itself in these colours.
pub fn sync(
    window: &WebviewWindow,
    layout: Layout,
    appearance: Appearance,
) -> Result<FrameView, ChromeError> {
    let frame = window.state::<Frames>().of(window.label()).ok_or(ChromeError::Refused)?;
    if !frame.set_layout(layout) {
        return Err(ChromeError::Refused);
    }
    frame.show_as(window, appearance);
    // Looked at twice, because the user may restore the window in between.
    let minimized = window.is_minimized()?;
    let maximized = window.is_maximized()?;
    let maximized = frame.comes_back_maximized(maximized, minimized || window.is_minimized()?);
    Ok(frame.view(maximized, window.is_resizable()?))
}

/// Windows: moves the window with the pointer, until the button is up. On Linux a press starts
/// this without the page, see `chrome::linux`.
pub fn start_drag(window: &WebviewWindow, press: Press) -> Result<(), ChromeError> {
    let frame = window.state::<Frames>().of(window.label()).ok_or(ChromeError::Refused)?;
    let scale = window.scale_factor()?;
    let surface = Surface {
        width: window.inner_size()?.width.into(),
        scale,
        resizable: edges_resize(window)? && !frame.style.is_card(),
    };
    if frame.zone(press.x * scale, press.y * scale, &surface) != Zone::Header {
        return Err(ChromeError::Refused);
    }
    drag(window)
}

/// Like [`start_drag`], for a press that is known to be in the header.
fn drag(window: &WebviewWindow) -> Result<(), ChromeError> {
    #[cfg(windows)]
    return Ok(super::windows::start_drag(window)?);
    #[cfg(target_os = "linux")]
    {
        let _ = window;
        Err(ChromeError::Refused)
    }
}

/// Windows: resizes the window with the pointer, until the button is up. On Linux a press starts
/// this without the page.
pub fn start_resize(
    window: &WebviewWindow,
    direction: ResizeDirection,
) -> Result<(), ChromeError> {
    if !edges_resize(window)? {
        return Err(ChromeError::Refused);
    }
    #[cfg(windows)]
    return Ok(super::windows::start_resize(window, direction)?);
    #[cfg(target_os = "linux")]
    {
        let _ = direction;
        Err(ChromeError::Refused)
    }
}

/// Windows: like [`start_drag`], but for a page that can only ask late, when the pointer has already
/// moved on from the header. The window catches up with it. On Linux a press starts this without the
/// page.
pub fn follow_drag(window: &WebviewWindow, press: Press) -> Result<(), ChromeError> {
    #[cfg(windows)]
    return Ok(super::windows::follow_drag(window, press)?);
    #[cfg(target_os = "linux")]
    {
        let _ = (window, press);
        Err(ChromeError::Refused)
    }
}

pub fn minimize(window: &WebviewWindow) -> Result<(), ChromeError> {
    Ok(window.minimize()?)
}

/// The header was double-clicked, or its button was pressed.
pub fn toggle_maximize(window: &WebviewWindow) -> Result<(), ChromeError> {
    if !window.is_resizable()? {
        return Err(ChromeError::Refused);
    }
    if window.is_maximized()? {
        window.unmaximize()?;
    } else {
        window.maximize()?;
    }
    Ok(())
}

/// The same as closing it in any other way, so whoever owns the window can still refuse it.
pub fn close(window: &WebviewWindow) -> Result<(), ChromeError> {
    Ok(window.close()?)
}

/// Does what the page in the window has asked for. The caller has made sure that it was that
/// page.
pub fn perform(window: &WebviewWindow, action: WindowAction) -> Result<(), ChromeError> {
    match action {
        WindowAction::Minimize => minimize(window),
        WindowAction::ToggleMaximize => toggle_maximize(window),
        WindowAction::Close => close(window),
        WindowAction::Drag => drag(window),
        WindowAction::ResizeNorth => start_resize(window, ResizeDirection::North),
    }
}

fn edges_resize(window: &WebviewWindow) -> Result<bool, ChromeError> {
    Ok(window.is_resizable()? && !window.is_maximized()?)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const DIRECTIONS: [(&str, ResizeDirection); 8] = [
        ("North", ResizeDirection::North),
        ("South", ResizeDirection::South),
        ("East", ResizeDirection::East),
        ("West", ResizeDirection::West),
        ("NorthEast", ResizeDirection::NorthEast),
        ("NorthWest", ResizeDirection::NorthWest),
        ("SouthEast", ResizeDirection::SouthEast),
        ("SouthWest", ResizeDirection::SouthWest),
    ];

    #[test]
    fn there_are_exactly_eight_directions() {
        for (name, direction) in DIRECTIONS {
            assert_eq!(serde_json::from_value::<ResizeDirection>(name.into()).unwrap(), direction);
        }
        for other in ["", "north", "NORTH", "Center", "Up", "North ", "EastNorth", "NorthSouth"] {
            assert!(serde_json::from_value::<ResizeDirection>(other.into()).is_err(), "{other}");
        }
        for other in [serde_json::json!(12), serde_json::json!(null), serde_json::json!(["North"])] {
            assert!(serde_json::from_value::<ResizeDirection>(other).is_err());
        }
    }
}
