//! Puts Companion's menus in place of those of WebKitGTK, see `context_menu`.

use std::convert::Infallible;
use std::rc::Rc;

use gtk::gdk::EventType;
use gtk::prelude::WidgetExt;
use tauri::webview::PlatformWebview;
use webkit2gtk::gio::SimpleAction;
use webkit2gtk::gio::prelude::ActionExt;
use webkit2gtk::glib;
use webkit2gtk::glib::object::ObjectExt;
use webkit2gtk::{
    ContextMenu, ContextMenuAction, ContextMenuExt, ContextMenuItem, ContextMenuItemExt,
    EditorStateExt, HitTestResult, HitTestResultExt, WebView, WebViewExt,
};

use crate::context_menu::{Entry, Native, Offered, Target};
use crate::platform::MenuOwner;

/// Must run on the main thread, before anybody can click in the window.
pub fn replace_context_menus(
    webview: &PlatformWebview,
    owner: impl MenuOwner,
) -> Result<(), Infallible> {
    let view = webview.inner();
    // Neither a menu nor a key opens the developer tools of a release.
    #[cfg(not(debug_assertions))]
    if let Some(settings) = WebViewExt::settings(&view) {
        webkit2gtk::SettingsExt::set_enable_developer_extras(&settings, false);
    }
    let owner = Rc::new(owner);
    let pressed = owner.clone();
    // Comes before the signals for single kinds of events, and keeps nothing from them.
    view.connect_event(move |_, event| {
        if matches!(
            event.event_type(),
            EventType::ButtonPress | EventType::KeyPress | EventType::TouchBegin
        ) {
            pressed.pressed();
        }
        glib::Propagation::Proceed
    });
    // True keeps WebKitGTK from showing the menu.
    view.connect_context_menu(move |view, menu, _, clicked| !fill(view, menu, clicked, &owner));
    Ok(())
}

/// Leaves nothing in the menu but what the target may have. Returns whether there is anything.
fn fill(
    view: &WebView,
    menu: &ContextMenu,
    clicked: &HitTestResult,
    owner: &Rc<impl MenuOwner>,
) -> bool {
    let mut target = Target {
        editable: clicked.context_is_editable(),
        selection: clicked.context_is_selection(),
        media: clicked.context_is_image() || clicked.context_is_media(),
        link: clicked
            .context_is_link()
            .then(|| clicked.link_uri().unwrap_or_default().into()),
        ..Target::default()
    };
    owner.complete(&mut target);

    let history = add_history(view, menu);
    let items = menu.items();
    let offered: Vec<_> = items
        .iter()
        .map(|item| match history.iter().find(|(added, _)| added == item) {
            Some((_, offered)) => *offered,
            None => offered(item),
        })
        .collect();
    let entries = owner.plan(&target).arrange(&offered);
    for (index, item) in items.iter().enumerate() {
        if !entries.contains(&Entry::Offered(index)) {
            menu.remove(item);
        }
    }
    for (index, entry) in (0..).zip(&entries) {
        let item = match *entry {
            Entry::Offered(_) => continue,
            Entry::Separator => ContextMenuItem::new_separator(),
            Entry::Own(action) => {
                let (owner, target) = (owner.clone(), target.clone());
                // WebKitGTK finds them by name, and its own have others.
                let name = format!("companion-{index}");
                command(&name, action.label(), true, move || owner.perform(action, &target))
            }
        };
        menu.insert(&item, index);
    }
    !entries.is_empty()
}

/// WebKitGTK can undo and redo, but has no items for it. Companion adds them where WebView2 has its own,
/// before those for the clipboard, and `arrange` treats them like any other. Returns what they are.
fn add_history(view: &WebView, menu: &ContextMenu) -> [(ContextMenuItem, Offered); 2] {
    let state = view.editor_state();
    let undo = state.as_ref().is_some_and(EditorStateExt::is_undo_available);
    let redo = state.as_ref().is_some_and(EditorStateExt::is_redo_available);
    let place = menu
        .items()
        .iter()
        .position(|item| {
            native(item.stock_action())
                .is_some_and(|native| matches!(native, Native::Cut | Native::Copy | Native::Paste))
        })
        .and_then(|place| i32::try_from(place).ok())
        .unwrap_or_default();
    let commands = [("Undo", Native::Undo, undo), ("Redo", Native::Redo, redo)];
    let added = commands.map(|(name, native, enabled)| {
        let view = view.downgrade();
        let run = move || {
            if let Some(view) = view.upgrade() {
                view.execute_editing_command(name);
            }
        };
        // GTK knows both in the language of the system, with the key that chooses them in the menu.
        let label = glib::dpgettext2(Some("gtk30"), "Stock label", &format!("_{name}"));
        let item = command(&format!("companion-{name}"), &label, enabled, run);
        (item, Offered::Item { native, enabled })
    });
    for (index, (item, _)) in (place..).zip(&added) {
        menu.insert(item, index);
    }
    menu.insert(&ContextMenuItem::new_separator(), place + 2);
    added
}

fn command(name: &str, label: &str, enabled: bool, run: impl Fn() + 'static) -> ContextMenuItem {
    let action = SimpleAction::new(name, None);
    action.set_enabled(enabled);
    action.connect_activate(move |_, _| run());
    ContextMenuItem::from_gaction(&action, label, None)
}

fn offered(item: &ContextMenuItem) -> Offered {
    if item.is_separator() {
        return Offered::Separator;
    }
    // One with others in it could contain anything.
    if item.submenu().is_some() {
        return Offered::Unknown;
    }
    native(item.stock_action()).map_or(Offered::Unknown, |native| Offered::Item {
        native,
        enabled: item.gaction().is_some_and(|action| action.is_enabled()),
    })
}

fn native(action: ContextMenuAction) -> Option<Native> {
    use ContextMenuAction as Stock;

    Some(match action {
        // Each suggestion. There may be several.
        Stock::SpellingGuess => Native::Spelling,
        Stock::Cut => Native::Cut,
        Stock::Copy => Native::Copy,
        Stock::Paste => Native::Paste,
        Stock::PasteAsPlainText => Native::PastePlain,
        Stock::SelectAll => Native::SelectAll,
        Stock::GoBack => Native::Back,
        Stock::GoForward => Native::Forward,
        Stock::Reload => Native::Reload,
        Stock::InspectElement => Native::Inspect,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use webkit2gtk::glib::translate::{FromGlib, IntoGlib};

    /// Every number that WebKitGTK has for an item, and those that a later version may add.
    #[test]
    fn nothing_of_a_browser_is_known() {
        use ContextMenuAction as Stock;

        let allowed = [
            Stock::SpellingGuess,
            Stock::Cut,
            Stock::Copy,
            Stock::Paste,
            Stock::PasteAsPlainText,
            Stock::SelectAll,
            Stock::GoBack,
            Stock::GoForward,
            Stock::Reload,
            Stock::InspectElement,
        ];
        for number in (-1..200).chain([Stock::Custom.into_glib(), i32::MAX]) {
            // SAFETY: every number is valid, unknown ones have a variant of their own.
            let action = unsafe { Stock::from_glib(number) };
            assert_eq!(native(action).is_some(), allowed.contains(&action), "{action:?}");
        }
        for action in [
            Stock::OpenLink,
            Stock::OpenLinkInNewWindow,
            Stock::DownloadLinkToDisk,
            Stock::CopyLinkToClipboard,
            Stock::OpenImageInNewWindow,
            Stock::DownloadImageToDisk,
            Stock::CopyImageToClipboard,
            Stock::CopyImageUrlToClipboard,
            Stock::OpenFrameInNewWindow,
            Stock::Stop,
            Stock::Delete,
            Stock::InputMethods,
            Stock::Unicode,
            Stock::InsertEmoji,
            Stock::LearnSpelling,
            Stock::DownloadVideoToDisk,
            Stock::MediaPlay,
            Stock::Custom,
        ] {
            assert_eq!(native(action), None, "{action:?}");
        }
    }
}
