//! Puts Companion's menus in place of those of WebView2, see `context_menu`.

use std::rc::Rc;

use tauri::Url;
use tauri::webview::PlatformWebview;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    ContextMenuRequestedEventHandler, CustomItemSelectedEventHandler, ExecuteScriptCompletedHandler,
};
use windows::Win32::System::Com::IStream;
use windows::core::{BOOL, HSTRING, Interface, Result, w};

use super::text;
use crate::context_menu::{Entry, Native, Offered, Plan, Target};
use crate::diagnostics::note;
use crate::platform::MenuOwner;

/// Must run on the main thread, before anybody can click in the window. If this fails, the window has
/// no menus at all.
pub fn replace_context_menus(webview: &PlatformWebview, owner: impl MenuOwner) -> Result<()> {
    let core = unsafe { webview.controller().CoreWebView2()? };
    let settings = unsafe { core.Settings()? };
    // Neither a menu nor a key opens the developer tools of a release.
    #[cfg(not(debug_assertions))]
    unsafe {
        settings.SetAreDevToolsEnabled(false)?
    };
    listen(&core, Rc::new(owner)).inspect_err(|_| {
        let _ = unsafe { settings.SetAreDefaultContextMenusEnabled(false) };
    })
}

fn listen(core: &ICoreWebView2, owner: Rc<impl MenuOwner>) -> Result<()> {
    let environment = unsafe { core.cast::<ICoreWebView2_2>()?.Environment()? };
    let environment = environment.cast::<ICoreWebView2Environment9>()?;
    let requested = ContextMenuRequestedEventHandler::create(Box::new(move |sender, args| {
        let (Some(sender), Some(args)) = (sender, args) else {
            return Ok(());
        };
        let menu = Menu { environment: environment.clone(), args, owner: owner.clone() };
        // WebView2 would show its own menu if this returned an error.
        if menu.replace(&sender).is_err() {
            note(format_args!("a context menu couldn't be made"));
            menu.suppress();
        }
        Ok(())
    }));
    unsafe { core.cast::<ICoreWebView2_11>()?.add_ContextMenuRequested(&requested, &mut 0) }
}

/// The one that WebView2 is about to show.
struct Menu<O> {
    environment: ICoreWebView2Environment9,
    args: ICoreWebView2ContextMenuRequestedEventArgs,
    owner: Rc<O>,
}

impl<O: MenuOwner> Menu<O> {
    fn replace(&self, view: &ICoreWebView2) -> Result<()> {
        let target = self.target()?;
        let Some((question, script)) = self.owner.question(&target) else {
            return self.fill(&target);
        };
        // The menu waits for the answer, which only takes a moment. While the page hangs there is
        // none, but it couldn't be clicked then either.
        let deferral = unsafe { self.args.GetDeferral()? };
        let menu = Self {
            environment: self.environment.clone(),
            args: self.args.clone(),
            owner: self.owner.clone(),
        };
        let (mut waiting, answered) = (target, deferral.clone());
        let answered = ExecuteScriptCompletedHandler::create(Box::new(move |result, answer| {
            question.answer(&mut waiting, result.is_ok() && answer == "true");
            if menu.fill(&waiting).is_err() {
                note(format_args!("a context menu couldn't be made"));
                menu.suppress();
            }
            unsafe { answered.Complete() }
        }));
        unsafe { view.ExecuteScript(&HSTRING::from(script), &answered) }.inspect_err(|_| {
            // Nobody else is going to.
            self.suppress();
            let _ = unsafe { deferral.Complete() };
        })
    }

    fn suppress(&self) {
        let _ = unsafe { self.args.SetHandled(true) };
    }

    fn target(&self) -> Result<Target> {
        unsafe {
            let target = self.args.ContextMenuTarget()?;
            let mut kind = COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND::default();
            target.Kind(&mut kind)?;
            let has_link = flag(|value| target.HasLinkUri(value))?;
            let page = text(|value| target.PageUri(value))?;
            Ok(Target {
                // `IsRequestedForMainFrame` is false in WebView2 159, whatever was clicked.
                in_subframe: text(|value| target.FrameUri(value))? != page,
                document: Url::parse(&page).ok(),
                editable: flag(|value| target.IsEditable(value))?,
                selection: flag(|value| target.HasSelection(value))?,
                media: [
                    COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_IMAGE,
                    COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_VIDEO,
                    COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_AUDIO,
                ]
                .contains(&kind),
                link: if has_link { Some(text(|value| target.LinkUri(value))?) } else { None },
                ..Target::default()
            })
        }
    }

    /// Leaves nothing in the menu but what `target` may have.
    fn fill(&self, target: &Target) -> Result<()> {
        let plan: Plan = self.owner.plan(target);
        let menu = unsafe { self.args.MenuItems()? };
        let mut count = 0;
        unsafe { menu.Count(&mut count)? };
        let offered = (0..count)
            .map(|index| offered(&unsafe { menu.GetValueAtIndex(index)? }))
            .collect::<Result<Vec<_>>>()?;
        let entries = plan.arrange(&offered);
        // Those that stay must not be moved: WebView2 only later fills in the spelling suggestions,
        // and wouldn't if they were taken out and put back.
        for index in (0..count).rev() {
            if !entries.contains(&Entry::Offered(index as usize)) {
                unsafe { menu.RemoveValueAtIndex(index)? };
            }
        }
        if entries.is_empty() {
            // Otherwise an empty menu would appear.
            return unsafe { self.args.SetHandled(true) };
        }
        for (index, entry) in (0..).zip(entries) {
            let item = match entry {
                Entry::Offered(_) => continue,
                Entry::Separator => self.create(None)?,
                Entry::Own(action) => {
                    let item = self.create(Some(action.label()))?;
                    let (owner, target) = (self.owner.clone(), target.clone());
                    let selected = CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                        owner.perform(action, &target);
                        Ok(())
                    }));
                    unsafe { item.add_CustomItemSelected(&selected, &mut 0)? };
                    item
                }
            };
            unsafe { menu.InsertValueAtIndex(index, &item)? };
        }
        Ok(())
    }

    /// A new item, or a separator if it has no label.
    fn create(&self, label: Option<&str>) -> Result<ICoreWebView2ContextMenuItem> {
        let icon = None::<&IStream>;
        unsafe {
            match label {
                Some(label) => self.environment.CreateContextMenuItem(
                    &HSTRING::from(label),
                    icon,
                    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
                ),
                None => self.environment.CreateContextMenuItem(
                    w!(""),
                    icon,
                    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
                ),
            }
        }
    }
}

fn offered(item: &ICoreWebView2ContextMenuItem) -> Result<Offered> {
    let mut kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND::default();
    unsafe { item.Kind(&mut kind)? };
    Ok(match kind {
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR => Offered::Separator,
        // One with others in it could contain anything.
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND => {
            let name = text(|value| unsafe { item.Name(value) })?;
            let enabled = flag(|value| unsafe { item.IsEnabled(value) })?;
            native(&name).map_or(Offered::Unknown, |native| Offered::Item { native, enabled })
        }
        _ => Offered::Unknown,
    })
}

/// By the name that WebView2 gives it, which is the same in every language.
fn native(name: &str) -> Option<Native> {
    Some(match name {
        // Each suggestion. There may be several.
        "spellcheck" => Native::Spelling,
        "undo" => Native::Undo,
        "redo" => Native::Redo,
        "cut" => Native::Cut,
        "copy" => Native::Copy,
        "paste" => Native::Paste,
        "pasteAndMatchStyle" => Native::PastePlain,
        "selectAll" => Native::SelectAll,
        "back" => Native::Back,
        "forward" => Native::Forward,
        "reload" => Native::Reload,
        "inspectElement" => Native::Inspect,
        _ => return None,
    })
}

fn flag(read: impl FnOnce(*mut BOOL) -> Result<()>) -> Result<bool> {
    let mut value = BOOL::default();
    read(&mut value)?;
    Ok(value.as_bool())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All names that WebView2 was seen to use for something that a browser offers. Whatever comes with
    /// a later version isn't known either.
    #[test]
    fn nothing_of_a_browser_is_known() {
        for name in [
            "", "other", "openLinkInNewWindow", "saveLinkAs", "copyLinkLocation", "saveImageAs", "copyImage",
            "copyImageLocation", "copyLinkToHighlight", "saveAs", "print", "emoji", "moreTools", "share",
            "createQrCode", "webCapture", "webSelect", "viewSource", "savePageAs", "saveMediaAs", "copyVideoFrame",
            "loopMedia", "showAllControls", "pictureInPicture", "readAloud", "translate", "searchWebFor", "Copy",
            "COPY", "copy ", "inspect",
        ] {
            assert_eq!(native(name), None, "{name}");
        }
        assert_eq!(native("copy"), Some(Native::Copy));
        assert_eq!(native("inspectElement"), Some(Native::Inspect));
    }
}
