//! Windows without a title bar, whose page draws a header instead.
//!
//! There are two kinds, see [`Style`]. An opaque window keeps the frame of the system: its
//! shadow, its border and its rounded corners. The dialogs of Companion are transparent on
//! Windows, where the page draws a card with a shadow of its own. Nothing is transparent on
//! Linux, because WebKitGTK has rendering defects there on Wayland.
//!
//! A window gets this in three steps:
//!
//! 1. Its builder goes through [`dialog`], or through [`frameless`] if it isn't a dialog.
//! 2. [`attach`] follows once it is built, before anything else listens for presses in its page.
//! 3. The page includes `ui/chrome.css` and `ui/chrome.js`, which use [`commands`]. The window
//!    has to be in [`policy`], and the commands in its capability.
//!
//! `main` shows pages of a server, which may not call Companion. It has to be opaque, goes through
//! [`server`] instead of the last two steps, and Companion uses [`actions`] for it.
//!
//! [`geometry`] decides which presses belong to the header.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use tauri::window::Color;
use tauri::{Manager, Runtime, Theme, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use actions::FrameView;
use geometry::{Layout, Margins, Surface, Zone};
use server::Server;

pub mod actions;
pub mod commands;
pub mod geometry;
#[cfg(target_os = "linux")]
mod linux;
mod policy;
pub mod server;
#[cfg(windows)]
mod windows;

/// What a window without a title bar has around its page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// The frame of the system. The only one for windows that show pages of a server.
    Opaque,
    /// Nothing at all. The page draws a card into the transparent window, and its shadow.
    #[cfg(windows)]
    Card,
}

impl Style {
    /// That of Companion's dialogs, and of CreatorCrate's in windows of their own.
    #[cfg(windows)]
    pub const DIALOG: Self = Self::Card;
    #[cfg(not(windows))]
    pub const DIALOG: Self = Self::Opaque;

    /// The transparent space around what can be seen of the window.
    pub fn margins(self) -> Margins {
        match self {
            Self::Opaque => Margins::NONE,
            #[cfg(windows)]
            Self::Card => Margins::CARD,
        }
    }

    fn is_card(self) -> bool {
        self != Self::Opaque
    }
}

/// Runs before the page is parsed. Otherwise the page would first draw itself as in an opaque
/// window, and fill the whole one with its background. `ui/chrome.js` keeps the classes up to
/// date from then on.
#[cfg(windows)]
const CARD_SCRIPT: &str = "{
    const mark = () => {
        document.documentElement?.classList.add('transparent-window', 'floating-card');
    };
    mark();
    // Usually there is no element yet.
    new MutationObserver(mark).observe(document, { childList: true });
}";

/// Takes the title bar away. [`attach`] needs the same `style`.
pub fn frameless<'a, R: Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
    style: Style,
) -> WebviewWindowBuilder<'a, R, M> {
    match style {
        // Without the shadow, Windows would also draw no border and no rounded corners. The
        // corners are asked for in `attach`.
        Style::Opaque => builder.decorations(false).shadow(true),
        // With the shadow, Windows would draw all of that around the transparent space.
        #[cfg(windows)]
        Style::Card => builder
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .background_color(Color(0, 0, 0, 0))
            .initialization_script(CARD_SCRIPT),
    }
}

/// A window that looks like a dialog of CreatorCrate. Both sizes are those of what can be seen.
/// [`attach`] needs [`Style::DIALOG`].
pub fn dialog<'a, R: Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
    size: (f64, f64),
    min_size: (f64, f64),
) -> WebviewWindowBuilder<'a, R, M> {
    let margins = Style::DIALOG.margins();
    let (width, height) = margins.around(size);
    let (min_width, min_height) = margins.around(min_size);
    frameless(builder, Style::DIALOG)
        .inner_size(width, height)
        .min_inner_size(min_width, min_height)
}

/// Must run on the main thread. Lasts until the window is destroyed.
pub fn attach(window: &WebviewWindow, style: Style) -> tauri::Result<()> {
    attach_frame(window, Arc::new(Frame::new(style)), |window, _| {
        let _ = window.eval("window.dispatchEvent(new Event('chrome:changed'))");
    })
}

/// Takes the place of [`attach`] for a window with a dialog of CreatorCrate, which is dark whatever
/// the system is. The window has to come from [`dialog`]. Its page can't call Companion, so
/// `maximized` is called with the news instead, inside of window events. A card needs it, and a button
/// that says what it does.
pub fn attach_detached(
    window: &WebviewWindow,
    maximized: impl Fn(bool) + Send + 'static,
) -> tauri::Result<()> {
    let frame = Arc::new(Frame::new(Style::DIALOG));
    #[cfg(windows)]
    attach_frame(window, frame.clone(), move |_, now| maximized(now))?;
    #[cfg(target_os = "linux")]
    {
        attach_frame(window, frame.clone(), |_, _| {})?;
        // The size may change before the window knows that it is maximized.
        let (own, watched) = (window.clone(), frame.clone());
        linux::on_state_change(&window.gtk_window()?, move || {
            if watched.maximized_changed(&own) {
                maximized(watched.maximized.load(Ordering::Relaxed));
            }
        });
        window.with_webview(|webview| linux::keep_position(&webview.inner()))?;
    }
    frame.show_as(window, Appearance { dark: true, contrast: false });
    Ok(())
}

/// The header of the dialog in such a window is there now.
pub fn set_detached_layout(window: &WebviewWindow, layout: Layout) {
    if let Some(frame) = window.state::<Frames>().of(window.label()) {
        frame.set_layout(layout);
    }
}

/// Only a card has to know when it was maximized or restored, which `changed` is called with.
fn attach_frame(
    window: &WebviewWindow,
    frame: Arc<Frame>,
    changed: impl Fn(&WebviewWindow, bool) + Send + 'static,
) -> tauri::Result<()> {
    let style = frame.style;
    #[cfg(windows)]
    if let Ok(handle) = window.hwnd() {
        match style {
            // Before Windows 11, the window simply stays square.
            Style::Opaque => {
                let rounded = windows::round_corners(handle).is_ok();
                frame.native_corners.store(rounded, Ordering::Relaxed);
            }
            Style::Card => windows::hide_outer_edges(handle),
        }
    }
    window.state::<Frames>().0.lock().unwrap().insert(window.label().to_owned(), frame.clone());
    let dark = window.theme().is_ok_and(|theme| theme == Theme::Dark);
    // The page corrects this as soon as it is there.
    frame.show_as(window, Appearance { dark, contrast: false });

    let (app, label) = (window.app_handle().clone(), window.label().to_owned());
    let attached = frame.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::Destroyed => app.state::<Frames>().remove(&label, &attached),
        // The page of an opaque window only has to know this when its own size has changed.
        WindowEvent::Resized(_) if style.is_card() => {
            if let Some(window) = app.get_webview_window(&label)
                && attached.maximized_changed(&window)
            {
                changed(&window, attached.maximized.load(Ordering::Relaxed));
            }
        }
        _ => {}
    });

    #[cfg(target_os = "linux")]
    window.with_webview(move |webview| linux::attach(&webview.inner(), frame))?;
    Ok(())
}

/// The windows that have their own header, by their label.
#[derive(Default)]
pub struct Frames(Mutex<HashMap<String, Arc<Frame>>>);

impl Frames {
    fn of(&self, label: &str) -> Option<Arc<Frame>> {
        self.0.lock().unwrap().get(label).cloned()
    }

    /// Another window may have taken over the label already.
    fn remove(&self, label: &str, frame: &Arc<Frame>) {
        let mut frames = self.0.lock().unwrap();
        if frames.get(label).is_some_and(|current| Arc::ptr_eq(current, frame)) {
            frames.remove(label);
        }
    }
}

/// What Companion knows about one of these windows.
pub struct Frame {
    style: Style,
    /// `None` until the page has told where its header is.
    layout: Mutex<Option<Layout>>,
    shown_as: Mutex<Option<Appearance>>,
    /// The system draws the border. This says nothing about the corners.
    native_border: AtomicBool,
    /// The system rounds the corners of the window itself, as long as it isn't maximized.
    native_corners: AtomicBool,
    /// When this was looked at the last time.
    maximized: AtomicBool,
    /// Only if the page belongs to a server. Nothing uses `layout` then.
    server: Option<Server>,
}

impl Frame {
    fn new(style: Style) -> Self {
        Self {
            style,
            layout: Mutex::default(),
            shown_as: Mutex::default(),
            native_border: AtomicBool::default(),
            native_corners: AtomicBool::default(),
            maximized: AtomicBool::default(),
            server: None,
        }
    }

    /// Forgets the old one if this can't be the header of the window.
    fn set_layout(&self, layout: Layout) -> bool {
        let usable = layout.is_usable(&self.style.margins());
        *self.layout.lock().unwrap() = usable.then_some(layout);
        usable
    }

    /// What a press does there. `x` and `y` are in the units of `surface`.
    fn zone(&self, x: f64, y: f64, surface: &Surface) -> Zone {
        if let Some(server) = &self.server {
            return server.zone(x, y, surface);
        }
        let layout = self.layout.lock().unwrap();
        layout.as_ref().map_or(Zone::Body, |layout| layout.zone(x, y, surface))
    }

    fn view(&self, maximized: bool, resizable: bool) -> FrameView {
        // A card has both, but as a part of the page.
        let opaque = !self.style.is_card() && !maximized;
        FrameView {
            transparent_card: self.style.is_card(),
            maximized,
            resizable,
            page_border: opaque && !self.native_border.load(Ordering::Relaxed),
            page_corners: opaque && !self.native_corners.load(Ordering::Relaxed),
            native_drag: cfg!(target_os = "linux"),
        }
    }

    /// Whether the window has been maximized or restored since the last call, by whomever.
    fn maximized_changed(&self, window: &WebviewWindow) -> bool {
        self.note_maximized(window.is_maximized().ok(), window.is_minimized().ok())
    }

    /// `None` is what the system couldn't tell. A minimized window comes back as it was, whatever
    /// it says about itself until then.
    fn note_maximized(&self, maximized: Option<bool>, minimized: Option<bool>) -> bool {
        let (Some(maximized), Some(false)) = (maximized, minimized) else {
            return false;
        };
        self.maximized.swap(maximized, Ordering::Relaxed) != maximized
    }

    /// Gives everything around the page its colours. Around a card, there is nothing to colour.
    fn show_as(&self, window: &WebviewWindow, appearance: Appearance) {
        if self.style.is_card()
            || self.shown_as.lock().unwrap().replace(appearance) == Some(appearance)
        {
            return;
        }
        // Visible until the page is there, and next to it while the window grows. A page of a
        // server may count on the browser's own white, for example below black text.
        if self.server.is_none() {
            let (red, green, blue) = appearance.background();
            let _ = window.set_background_color(Some(Color(red, green, blue, u8::MAX)));
        }
        #[cfg(windows)]
        if let Ok(handle) = window.hwnd() {
            let drawn = windows::set_border(handle, appearance.border()).is_ok();
            self.native_border.store(drawn, Ordering::Relaxed);
        }
    }
}

/// In which colours the page shows itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct Appearance {
    dark: bool,
    /// The user has chosen a contrast theme, so the system's colours replace those of the page.
    contrast: bool,
}

/// The colours of `ui/chrome.css`.
impl Appearance {
    /// `--surface-card`
    fn background(self) -> (u8, u8, u8) {
        if self.dark { (0x1d, 0x22, 0x2b) } else { (0xff, 0xff, 0xff) }
    }

    /// `--border-strong`, or `None` for the system's own colour.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn border(self) -> Option<(u8, u8, u8)> {
        match self {
            Self { contrast: true, .. } => None,
            Self { dark: true, .. } => Some((0x3a, 0x43, 0x53)),
            Self { dark: false, .. } => Some((0xb3, 0xbc, 0xca)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;

    const CHROME_CSS: &str = include_str!("../../../ui/chrome.css");
    const CHROME_JS: &str = include_str!("../../../ui/chrome.js");
    const SOCIAL_CSS: &str = include_str!("../../../ui/social-poster.css");
    const SOCIAL_HTML: &str = include_str!("../../../ui/social-poster.html");
    const SETUP_CSS: &str = include_str!("../../../ui/style.css");
    const SETUP_HTML: &str = include_str!("../../../ui/index.html");
    const SETUP_JS: &str = include_str!("../../../ui/setup.js");
    const SHELL: &str = include_str!("../shell.rs");
    const MAINS: &str = include_str!("../shell/windows.rs");
    const DETACHED: &str = include_str!("../detached.rs");
    const SOCIAL_WINDOW: &str = include_str!("../social/window.rs");

    fn sources(directory: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(sources(&path));
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
        files
    }

    /// Source files that contain `call`, relative to `src`. This test spells the calls in two
    /// parts, so that it doesn't find itself.
    fn files_with(call: &str) -> Vec<String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<_> = sources(&root)
            .into_iter()
            .filter(|path| fs::read_to_string(path).unwrap().contains(call))
            .map(|path| {
                path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/")
            })
            .collect();
        files.sort();
        files
    }

    /// The function with this signature, without its closing brace.
    fn body<'a>(source: &'a str, signature: &str) -> &'a str {
        let rest = &source[source.find(signature).unwrap()..];
        &rest[..rest.find("\n}\n").unwrap()]
    }

    /// The builder has no getters, so this reads how it is used.
    #[test]
    fn only_the_dialogs_of_windows_are_transparent() {
        // Nothing else in Companion chooses any of these.
        for call in [concat!(".decorations", "("), concat!(".shadow", "("), concat!(".transparent", "(")] {
            assert_eq!(files_with(call), ["chrome/mod.rs"], "{call}");
        }
        let source = include_str!("mod.rs");
        let builder = body(source, "pub fn frameless<");
        let squeezed: String = builder.split_whitespace().collect();
        assert!(squeezed.contains("Style::Opaque=>builder.decorations(false).shadow(true),"));
        // Linux doesn't even compile it.
        assert!(squeezed.contains(concat!(
            "#[cfg(windows)]Style::Card=>builder.decorations(false)",
            ".transparent",
            "(true).shadow(false).background_color(Color(0,0,0,0))"
        )));
        assert_eq!(source.matches(concat!(".transparent", "(")).count(), 1);
        assert!(source.contains("    #[cfg(windows)]\n    Card,\n}"));

        #[cfg(windows)]
        assert_eq!((Style::DIALOG, Style::DIALOG.is_card()), (Style::Card, true));
        #[cfg(not(windows))]
        assert_eq!((Style::DIALOG, Style::DIALOG.is_card()), (Style::Opaque, false));
        // For `main`.
        assert!(!Style::Opaque.is_card());
        assert_eq!(Style::Opaque.margins(), Margins::NONE);
    }

    /// `main` shows pages of a server, so it never is transparent.
    #[test]
    fn setup_and_social_poster_are_dialogs_and_main_is_opaque() {
        assert_eq!(
            files_with(concat!("chrome::", "dialog(")),
            ["detached.rs", "media.rs", "shell.rs", "social/window.rs"]
        );
        assert_eq!(files_with(concat!("chrome::", "attach(")), ["shell.rs", "social/window.rs"]);
        let setup = body(SHELL, "fn open_setup(");
        assert!(setup.contains("WebviewWindowBuilder::new(app, SETUP, page);"));
        assert!(setup.contains("dialog(setup, (600.0, 690.0), (360.0, 400.0))"));
        assert!(setup.contains("attach(&setup, chrome::Style::DIALOG)?;"));
        let social = body(SOCIAL_WINDOW, "fn create(");
        assert!(social.contains("dialog(builder, (960.0, 880.0), (420.0, 400.0))"));
        assert!(
            body(SOCIAL_WINDOW, "fn prepare(")
                .contains("attach(window, chrome::Style::DIALOG)?;")
        );
        // `main`, `main-2` and all others.
        let main = body(MAINS, "pub(super) fn create(");
        assert!(main.contains("WebviewWindowBuilder::new(app, label,"));
        assert_eq!(MAINS.matches("WebviewWindowBuilder::new(").count(), 1);
        assert_eq!(SHELL.matches("WebviewWindowBuilder::new(").count(), 1, "that is `setup`");
        assert!(main.contains("chrome::frameless(main, chrome::Style::Opaque)"));
        assert_eq!(main.matches("chrome::").count(), 2);
        assert!(main.contains("prepare(&window, origin)"));
        let prepare = body(MAINS, "\nfn prepare(");
        assert!(prepare.contains("chrome::server::attach(window, "));
        assert_eq!(prepare.matches("chrome::").count(), 1);
        // They share the session, and none of them can call Companion.
        assert!(main.contains(".data_directory(shell.paths.main_profile())"));
        assert!(!main.contains("with_global_tauri") && !main.contains("local_profile"));
        assert!(main.contains(".on_navigation(guard::main_may_navigate)"));
        // Nothing else can replace the frame of a window later.
        assert_eq!(files_with(concat!(".set_deco", "rations(")), ["chrome/server.rs"]);
        // It opens no other windows.
        assert!(main.contains("NewWindowResponse::Deny"));
        assert!(files_with(concat!("NewWindowResponse::", "Allow")).is_empty());
        // Except for its dialogs, and only after a request that it can't fake.
        assert_eq!(files_with(concat!("NewWindowResponse::", "Create")), ["detached.rs", "media.rs"]);
        assert!(main.contains("detached::open(&asked, &own_label, origin.as_ref(), &target, features).unwrap_or_else(|| {"));
    }

    /// The card floats on Windows only, and nothing is transparent on Linux, see [`Style::DIALOG`].
    #[test]
    fn detached_dialogs_have_the_frame_of_companions_own() {
        assert_eq!(files_with(concat!("attach_", "detached(")), ["chrome/mod.rs", "detached.rs", "media.rs"]);
        let create = body(DETACHED, "fn create(");
        assert!(create.contains(concat!("chrome::", "dialog(builder, size, min_size)")));
        assert_eq!(create.matches(".visible(false)").count(), 1);
        for own in ["inner_size(", "min_inner_size(", "initialization_script(", "with_global_tauri"] {
            assert!(!create.contains(own), "{own}");
        }
        assert!(body(include_str!("mod.rs"), "pub fn attach_detached(").contains("Frame::new(Style::DIALOG)"));
        // Shown only once the script says that the dialog is in it.
        for source in [DETACHED, include_str!("../media.rs")] {
            assert_eq!(source.matches("window.show()").count(), 1);
            assert!(body(source, "\nfn create(").contains(".visible(false)"));
        }
    }

    /// Otherwise the user would see an empty window first.
    #[test]
    fn dialogs_are_hidden_until_they_are_ready() {
        assert!(body(SHELL, "fn open_setup(").contains(".visible(false)"));
        let social = body(SOCIAL_WINDOW, "fn create(");
        let at = |part: &str| social.find(part).unwrap_or_else(|| panic!("{part}"));
        assert!(at(".visible(false)") < at("builder.build()?"));
        assert!(at("builder.build()?") < at("prepare(app, session, &window, created)"));
        assert!(at("window.destroy()") < at("shell::call_attention(&window);"));
    }

    #[test]
    fn the_page_learns_what_it_has_to_draw() {
        let opaque = Frame::new(Style::Opaque);
        let view = opaque.view(false, true);
        assert_eq!((view.transparent_card, view.maximized, view.resizable), (false, false, true));
        assert!(view.page_border && view.page_corners);
        opaque.native_border.store(true, Ordering::Relaxed);
        assert!(!opaque.view(false, true).page_border && opaque.view(false, true).page_corners);
        opaque.native_corners.store(true, Ordering::Relaxed);
        assert!(!opaque.view(false, true).page_corners);
        let maximized = Frame::new(Style::Opaque).view(true, true);
        assert!(!maximized.page_border && !maximized.page_corners && !maximized.transparent_card);

        #[cfg(windows)]
        for maximized in [false, true] {
            let view = Frame::new(Style::Card).view(maximized, true);
            assert!(view.transparent_card && view.maximized == maximized);
            assert!(!view.page_border && !view.page_corners && !view.native_drag);
            assert_eq!(
                serde_json::to_value(&view).unwrap(),
                serde_json::json!({
                    "transparentCard": true, "maximized": maximized, "resizable": true,
                    "pageBorder": false, "pageCorners": false, "nativeDrag": false,
                })
            );
        }
    }

    #[test]
    fn presses_need_a_layout_of_the_page() {
        let frame = Frame::new(Style::Opaque);
        let surface = Surface { width: 960.0, scale: 1.0, resizable: true };
        assert_eq!(frame.zone(100.0, 20.0, &surface), Zone::Body);
        assert!(frame.set_layout(geometry::tests::layout(960.0)));
        assert_eq!(frame.zone(100.0, 20.0, &surface), Zone::Header);
        assert!(!frame.set_layout(geometry::tests::card_layout(960.0)));
        assert_eq!(frame.zone(100.0, 20.0, &surface), Zone::Body);
        #[cfg(windows)]
        assert!(Frame::new(Style::Card).set_layout(geometry::tests::card_layout(960.0)));
    }

    #[test]
    fn a_window_only_removes_its_own_frame() {
        let frames = Frames::default();
        let [first, second] = [Style::DIALOG; 2].map(|style| Arc::new(Frame::new(style)));
        frames.0.lock().unwrap().insert("setup".into(), first.clone());
        frames.0.lock().unwrap().insert("setup".into(), second.clone());
        frames.remove("setup", &first);
        assert!(Arc::ptr_eq(&frames.of("setup").unwrap(), &second));
        frames.remove("setup", &second);
        assert!(frames.of("setup").is_none());
    }

    /// The values of a custom property, in the order of the file: dark, then light.
    fn values(property: &str) -> Vec<&'static str> {
        CHROME_CSS
            .lines()
            .filter_map(|line| line.trim().strip_prefix(property)?.strip_prefix(": "))
            .map(|value| value.trim_end_matches(';'))
            .collect()
    }

    #[test]
    fn the_frame_has_the_colours_of_the_page() {
        let hex = |(red, green, blue)| format!("#{red:02x}{green:02x}{blue:02x}");
        let looks = [true, false].map(|dark| Appearance { dark, contrast: false });
        assert_eq!(values("--surface-card")[..2], looks.map(|look| hex(look.background())));
        assert_eq!(values("--border-strong")[..2], looks.map(|look| hex(look.border().unwrap())));
        assert_eq!(Appearance { dark: true, contrast: true }.border(), None);
        // Those of CreatorCrate's dialogs.
        for (property, value) in [
            ("--bg", "#0d0f13"),
            ("--surface", "#171b22"),
            ("--surface-card", "#1d222b"),
            ("--border-strong", "#3a4353"),
            ("--accent", "#22d3ee"),
        ] {
            assert_eq!(values(property)[0], value, "{property}");
        }
    }

    #[test]
    fn the_pages_work_in_every_supported_webview() {
        for file in [CHROME_CSS, CHROME_JS, SOCIAL_CSS, SOCIAL_HTML, SETUP_CSS, SETUP_HTML, SETUP_JS] {
            // WebKitGTK before 2.46 doesn't know it.
            assert!(!file.contains("light-dark("));
            assert!(!file.contains("<style"));
        }
        for query in ["(prefers-color-scheme: light)", "(forced-colors: active)"] {
            assert!(CHROME_CSS.contains(&format!("@media {query}")), "{query}");
        }
        assert!(CHROME_CSS.contains(&format!("--resize-edge: {}px;", geometry::RESIZE_EDGE)));
        // Tauri would ask for a permission that these windows don't have.
        for page in [SOCIAL_HTML, SETUP_HTML] {
            assert!(!page.contains("data-tauri-drag-region"));
            for part in ["app-dialog-close", "resize-north", "dialog-shell"] {
                assert_eq!(page.matches(&format!("class=\"{part}\"")).count(), 1, "{part}");
            }
            // The header that `chrome.js` takes, and the body. Dialogs come after the shell.
            assert!(page.contains(
                "\n    <div class=\"dialog-shell\">\n      <header class=\"app-dialog-header\">"
            ));
            assert!(page.contains("\n      <main class=\"app-dialog-body\">"));
            assert!(page.contains("\n      </main>\n    </div>\n"));
            let chrome = page.find("href=\"chrome.css\"").unwrap();
            assert!(chrome < page.rfind("rel=\"stylesheet\"").unwrap());
            assert!(page.contains("<script src=\"chrome.js\" type=\"module\"></script>"));
            assert!(page.contains("type=\"button\" aria-label=\"Close\""));
        }
        // They would replace those of the frame.
        for css in [SOCIAL_CSS, SETUP_CSS] {
            assert!(!css.contains("--surface-card:") && !css.contains("color-scheme:"));
        }
    }

    /// Like those of CreatorCrate's dialogs, and of `main`.
    #[test]
    fn everything_that_scrolls_has_the_same_scroll_bar() {
        let both = |part: &str| {
            format!(".app-dialog-body{part},\n:where(main, dialog) textarea{part}")
        };
        for (part, declarations) in [
            ("", &["scrollbar-color: var(--border-strong) transparent;", "scrollbar-width: thin;"][..]),
            ("::-webkit-scrollbar", &["width: 0.5rem;", "height: 0.5rem;"]),
            (
                "::-webkit-scrollbar-thumb",
                &[
                    "border: 2px solid transparent;",
                    "border-radius: 9999px;",
                    "background-color: var(--border-strong);",
                    "background-clip: content-box;",
                ],
            ),
            ("::-webkit-scrollbar-thumb:hover", &["background-color: var(--muted);"]),
        ] {
            let found: Vec<_> = rule(CHROME_CSS, &both(part)).lines().map(str::trim).collect();
            assert_eq!(found, declarations, "{part}");
        }
        // Otherwise WebKitGTK 2.50 ignores the rules for its own scroll bars.
        let (before, after) = CHROME_CSS.split_once("\n@supports not (scrollbar-color: auto) {\n").unwrap();
        assert!(before.contains("scrollbar-width: thin;"));
        assert!(after.split_once("\n}\n").unwrap().0.contains("    scrollbar-width: auto;"));
        // With a contrast theme, `scrollbar-width` stays: WebView2 would use those rules without it.
        let (_, contrast) = CHROME_CSS.rsplit_once("@media (forced-colors: active) {").unwrap();
        assert_eq!(contrast.matches("scrollbar-color: auto;").count(), 1);
        assert!(!contrast.contains("scrollbar-width"));
        for css in [SOCIAL_CSS, SETUP_CSS] {
            // Nothing else scrolls.
            for part in ["scrollbar", "overflow: auto", "overflow: scroll", "overflow-x", "overflow-y"] {
                assert!(!css.contains(part), "{part}");
            }
        }
    }

    /// The declarations of the only rule with exactly this selector.
    fn rule<'a>(css: &'a str, selector: &str) -> &'a str {
        let start = format!("\n{selector} {{\n");
        assert_eq!(css.matches(&start).count(), 1, "{selector}");
        let rest = &css[css.find(&start).unwrap() + start.len()..];
        &rest[..rest.find('}').unwrap()]
    }

    #[test]
    fn no_button_has_a_gradient() {
        // The value itself, and the marker next to the heading of a section.
        assert_eq!(CHROME_CSS.matches("gradient(").count(), 1);
        assert_eq!(CHROME_CSS.matches("var(--accent-gradient)").count(), 1);
        assert!(rule(CHROME_CSS, "main h2::before").contains("background: var(--accent-gradient);"));
        for css in [SOCIAL_CSS, SETUP_CSS] {
            assert!(!css.contains("--accent-gradient"));
        }
        assert!(!SOCIAL_CSS.contains("gradient("));
        // What darkens the page behind a dialog.
        assert_eq!(SETUP_CSS.matches("gradient(").count(), 2);
        for selector in ["dialog::backdrop", "html.floating-card dialog::backdrop"] {
            assert!(rule(SETUP_CSS, selector).contains("gradient("));
        }
    }

    #[test]
    fn buttons_and_fields_look_like_those_of_creatorcrate() {
        let button = rule(CHROME_CSS, ":where(main, dialog) button");
        for part in [
            "--button-border: var(--primary-border);",
            "--button-fill: var(--bg);",
            "--button-border-hover: var(--accent);",
            "min-height: 2.25rem;",
            "padding: 0 0.75rem;",
            "border-radius: var(--radius-sm);",
            "font-weight: 600;",
        ] {
            assert!(button.contains(part), "{part}");
        }
        assert!(!button.contains("box-shadow:"));
        let secondary = rule(CHROME_CSS, ":where(main, dialog) button.secondary");
        assert!(secondary.contains("--button-fill: transparent;"));
        let danger = rule(CHROME_CSS, ":where(main, dialog) button.danger");
        assert!(danger.contains("--button-text: var(--danger-text);"));
        for (property, value) in [
            ("--primary-border", "#3a4353"),
            ("--danger-text", "#ff8a94"),
            ("--danger-tint", "rgb(251 113 133 / 0.1)"),
            ("--danger-tint-hover", "rgb(251 113 133 / 0.18)"),
            ("--danger-border", "rgb(251 113 133 / 0.45)"),
            ("--accent-tint", "rgb(34 211 238 / 0.1)"),
            ("--focus-shadow", "0 0 0 3px rgb(34 211 238 / 0.22)"),
            ("--transition-fast", "120ms ease"),
        ] {
            assert_eq!(values(property)[0], value, "{property}");
        }
        assert!(CHROME_CSS.contains("@media (prefers-reduced-motion: reduce)"));
        // The pages only place them.
        for css in [SOCIAL_CSS, SETUP_CSS] {
            for selector in ["\nmain button", "dialog) button", "\ninput", "\ntextarea", "\nh1", "\nh2"] {
                assert!(!css.contains(selector), "{selector}");
            }
        }
        // The only button that deletes something.
        assert_eq!(SETUP_HTML.matches("class=\"danger\"").count(), 1);
        assert!(SETUP_HTML.contains("<button id=\"reset-confirm\" type=\"button\" class=\"danger\">"));
    }

    /// The page draws all of it. Without the classes, which are never set on Linux, it is that of
    /// an opaque window.
    #[test]
    fn the_card_has_the_shape_of_creatorcrates_dialogs() {
        let shell = rule(CHROME_CSS, "html.floating-card .dialog-shell");
        for part in [
            "border: var(--card-border) solid var(--border-strong);",
            "border-radius: var(--radius-lg);",
            "box-shadow: var(--shadow-lg);",
        ] {
            assert!(shell.contains(part), "{part}");
        }
        assert!(rule(CHROME_CSS, ".dialog-shell").contains("overflow: hidden;"));
        assert_eq!(values("--radius-lg"), ["0.75rem"]);
        assert_eq!(values("--shadow-lg")[0], "0 8px 24px rgb(0 0 0 / 0.45)");
        let Margins { top, side, bottom } = Margins::CARD;
        assert_eq!((side, top, bottom), (24.0, side - 8.0, side + 8.0), "how far the shadow is");
        assert_eq!(values("--card-top"), ["0px".to_owned(), format!("{top}px")]);
        assert_eq!(values("--card-side"), ["0px".to_owned(), format!("{side}px")]);
        assert_eq!(values("--card-bottom"), ["0px".to_owned(), format!("{bottom}px")]);
        assert_eq!(values("--card-border"), ["0px", "1px"]);
        assert!(CHROME_CSS.contains("html.transparent-window body {\n  background: transparent;"));
        // What is darkened behind a dialog is the card, not the space around it.
        let backdrop = rule(SETUP_CSS, "html.floating-card dialog::backdrop");
        assert!(backdrop.contains(&format!("inset: {top}px {side}px {bottom}px;")));
        assert!(backdrop.contains("border-radius: 12px;"));
        for (_, direction) in actions::tests::DIRECTIONS {
            let name = format!("{direction:?}");
            assert!(CHROME_JS.contains(&format!("'{name}'")), "{name}");
            assert!(CHROME_CSS.contains(&format!("[data-direction='{name}']")), "{name}");
        }
        #[cfg(windows)]
        for class in ["transparent-window", "floating-card"] {
            assert!(CARD_SCRIPT.contains(class) && CHROME_JS.contains(class), "{class}");
        }
    }

    /// On Linux, Companion takes presses there without knowing what is on top.
    #[test]
    fn the_dialogs_of_setup_stay_below_the_header() {
        // 0.5rem around a button of 2rem, and the border. The variables are 0 in opaque windows.
        assert!(
            rule(SETUP_CSS, "dialog")
                .contains("top: calc(var(--card-top) + var(--card-border) + 3rem + 1px);")
        );
        assert!(
            rule(SETUP_CSS, "dialog > .app-dialog-card").contains("- 5rem - 1px);")
        );
        assert_eq!(SETUP_HTML.matches("<dialog ").count(), 2);
        for part in ["<div class=\"app-dialog-card\">", "<footer class=\"app-dialog-footer\">"] {
            assert_eq!(SETUP_HTML.matches(part).count(), 2, "{part}");
        }
        assert_eq!(SETUP_HTML.matches("role=\"alertdialog\" aria-modal=\"true\"").count(), 2);
    }
}
