mod context_menu;

use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::ffi::{CStr, c_uint};
use std::rc::Rc;

use gtk::gdk;
use gtk::prelude::WidgetExt;
use tauri::Url;
use tauri::webview::PlatformWebview;
use webkit2gtk::gio::{AppInfo, AppLaunchContext, IOErrorEnum, ResolverError, TlsError};
use webkit2gtk::glib::object::ObjectExt;
use webkit2gtk::glib::translate::{IntoGlib, ToGlibPtr, from_glib, from_glib_none};
use webkit2gtk::glib::types::StaticType;
use webkit2gtk::glib::{self, gobject_ffi};
use webkit2gtk::{
    FormSubmissionRequest, LoadEvent, NavigationPolicyDecision, NavigationPolicyDecisionExt,
    NavigationType, NetworkError, PolicyDecisionExt, PolicyDecisionType, PolicyError, SettingsExt,
    URIRequestExt, URIResponseExt, UserContentInjectedFrames, UserContentManager,
    UserContentManagerExt, UserStyleLevel, UserStyleSheet, WebResourceExt, WebView, WebViewExt,
    WebsiteDataManager, WebsiteDataManagerExtManual, WebsiteDataTypes,
};

pub use context_menu::replace_context_menus;

use super::{Event, Observer, Shortcut};
use crate::connection::{LoadFailure, LoadOutcome};
use crate::guard;
use crate::credentials::Credentials;
use crate::origin::InstallOrigin;

/// The scroll bar of CreatorCrate's dialogs, for what `settings_entry.js` marks in `main`, and
/// `detached.js` and `media.js` in the windows of dialogs. Another page could mark something as well, but
/// only change its own look.
///
/// WebKitGTK 2.50 doesn't know `scrollbar-color`, and ignores all of this unless `scrollbar-width` is
/// `auto`. The script or CreatorCrate has set that, so only `!important` helps. Versions that know neither
/// ignore the rule, and those that know both don't need the others.
///
/// It also keeps a scroll bar that is there before the mark. What those two mark as `new` loses
/// that, and gets another one afterwards.
///
/// WebKitGTK can't return to the scroll bar of the system once there are rules for one. With a
/// contrast theme, it has the system's size and colours instead.
const SCROLLBARS: &str = "\
[data-companion-scroller]::-webkit-scrollbar { width: 0.5rem; height: 0.5rem; }
[data-companion-scroller]::-webkit-scrollbar-track,
[data-companion-scroller]::-webkit-scrollbar-corner { background: transparent; }
[data-companion-scroller]::-webkit-scrollbar-thumb {
  border: 2px solid transparent;
  border-radius: 9999px;
  background-color: var(--border-strong, #3a4353);
  background-clip: content-box;
}
[data-companion-scroller]::-webkit-scrollbar-thumb:hover { background-color: var(--muted, #8b93a3); }
@supports not (scrollbar-color: auto) {
  [data-companion-scroller] { scrollbar-width: auto !important; }
}
[data-companion-scroller=new] { overflow: hidden !important; }
@media (forced-colors: active) {
  [data-companion-scroller]::-webkit-scrollbar { width: auto; height: auto; }
  [data-companion-scroller]::-webkit-scrollbar-track,
  [data-companion-scroller]::-webkit-scrollbar-corner { background: Canvas; }
  [data-companion-scroller]::-webkit-scrollbar-thumb { background-color: CanvasText; }
  [data-companion-scroller]::-webkit-scrollbar-thumb:hover { background-color: Highlight; }
}
";

thread_local! {
    /// The session of `main`, which outlives its window.
    static SESSION: RefCell<Option<WebsiteDataManager>> = const { RefCell::new(None) };
}

/// Must run on the main thread in the same turn that created the WebView, before the
/// main loop can deliver the first navigation result.
///
/// WebKitGTK has no password manager or form autofill that would need to be turned off.
pub fn observe(webview: &PlatformWebview, observer: impl Observer) -> Result<(), Infallible> {
    let view = webview.inner();
    let observer = Rc::new(observer);
    let page = Rc::new(Page::default());

    // wry answers `decide-policy` first and thereby hides it from handlers connected later.
    let requests = observer.clone();
    let requested_from = page.clone();
    let observed = view.downgrade();
    before_handlers::<WebView>(c"decide-policy", move |values| {
        // The next `main` installs its own hook.
        let Some(observed) = observed.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let proceed = glib::ControlFlow::Continue;
        let [target_view, decision, kind] = values else {
            return proceed;
        };
        if target_view.get::<WebView>().ok() != Some(observed)
            || kind.get() != Ok(PolicyDecisionType::NavigationAction)
        {
            return proceed;
        }
        let Ok(policy_decision) = decision.get::<NavigationPolicyDecision>() else {
            return proceed;
        };
        let Some((mut action, request)) = policy_decision
            .navigation_action()
            .and_then(|action| action.request().map(|request| (action, request)))
        else {
            return proceed;
        };
        let target = request.uri().unwrap_or_default().to_string();
        let redirected = action.is_redirect();
        let url = Url::parse(&target).ok();
        // The script in the page usually has opened such a link itself, and then WebKitGTK never gets
        // here. It isn't in frames, whose links can lead out of them.
        if let Some(url) = &url
            && !redirected
            && action.navigation_type() == NavigationType::LinkClicked
            && action.is_user_gesture()
            && wants_window(action.mouse_button(), action.modifiers())
            && requests.opens_in_window(requested_from.document.borrow().as_ref(), url)
        {
            policy_decision.ignore();
            return proceed;
        }
        // WebKitGTK keeps the first answer, so wry's later one has no effect.
        match &url {
            Some(url) => {
                let document = requested_from.document.borrow().clone();
                if requests.takes_over(document.as_ref(), url, redirected) {
                    policy_decision.ignore();
                    return proceed;
                }
            }
            // Tauri allows addresses it can't parse without asking its handler.
            None => policy_decision.ignore(),
        }
        let id = match &url {
            Some(url) if !redirected && guard::is_web_page(url) => requested_from.next(),
            _ => requested_from.id.get(),
        };
        requests.on_event(Event::Requested {
            id,
            document: requested_from.document.borrow().clone(),
            target,
            redirected,
        });
        if let Some(target) = url
            && !redirected
            && request.http_method().is_some_and(|method| method == "POST")
        {
            requests.on_event(Event::Submitted { target });
        }
        proceed
    });

    let forms = observer.clone();
    let submitted_from = page.clone();
    view.connect_submit_form(move |_, form| {
        // WebKit continues with the submission on its own when no handler takes it over.
        let readable = submitted_from
            .document
            .borrow()
            .as_ref()
            .is_some_and(|document| forms.may_read_credentials(document));
        if readable {
            forms.on_event(Event::Credentials(Credentials::from_fields(text_fields(form))));
        }
    });

    // `Finished` also follows a failed load, whereas `Committed` needs an answer from the
    // server. The failure handlers return true to suppress WebKit's error page, which
    // would otherwise be committed as a page of its own.
    let loads = observer.clone();
    let loaded = page.clone();
    view.connect_load_changed(move |view, event| match event {
        LoadEvent::Committed => {
            let status = view
                .main_resource()
                .and_then(|resource| resource.response())
                .and_then(|response| u16::try_from(response.status_code()).ok())
                .filter(|status| *status != 0);
            let url = view.uri().and_then(|uri| Url::parse(&uri).ok());
            loaded.document.replace(url.clone());
            loads.on_event(Event::Shown { document: url.clone(), status });
            loads.on_event(Event::Ended {
                id: loaded.id.get(),
                url,
                outcome: LoadOutcome::Responded(status),
            });
        }
        LoadEvent::Finished => loads.on_event(Event::Ready),
        _ => {}
    });

    let crashes = observer.clone();
    view.connect_web_process_terminated(move |_, _| {
        crashes.on_event(Event::Shown { document: None, status: None });
    });

    let failures = observer.clone();
    let failed = page.clone();
    view.connect_load_failed(move |_, _, uri, error| {
        failures.on_event(Event::Ended {
            id: failed.id.get(),
            url: Url::parse(uri).ok(),
            outcome: classify(error),
        });
        true
    });

    // WebKitGTK refuses unverified certificates by default. Handling the signal without
    // adding an exception keeps the load refused.
    view.connect_load_failed_with_tls_errors(move |_, uri, _, _| {
        observer.on_event(Event::Ended {
            id: page.id.get(),
            url: Url::parse(uri).ok(),
            outcome: LoadOutcome::Failed(LoadFailure::Certificate),
        });
        true
    });
    Ok(())
}

/// Lets popups that no click has led to reach Companion as well, like in WebView2. It refuses them, but
/// the script in the page asks for something that way, see `Aside` in `settings_entry` and `parse_menu`
/// in `media`. WebKitGTK would
/// ignore them otherwise.
pub fn hear_of_every_popup(webview: &PlatformWebview) {
    if let Some(settings) = WebViewExt::settings(&webview.inner()) {
        settings.set_javascript_can_open_windows_automatically(true);
    }
}

/// Styles the scroll bars in `main`, which belongs to `origin`. Must run once for every `main`, whose
/// style sheets are gone with it.
///
/// The windows of detached dialogs open with `about:blank`, which no pattern matches, and WebKitGTK only
/// compares again after a change. So this must run again, for `main` and for such a window, once that has
/// got its address from `main`, and before anything is in it.
///
/// The policy of the page doesn't apply to this, and the page can't see it.
pub fn style_scrollbars(webview: &PlatformWebview, origin: &InstallOrigin) {
    if let Some(manager) = webview.inner().user_content_manager() {
        add_scrollbars(&manager, origin);
    }
}

fn add_scrollbars(manager: &UserContentManager, origin: &InstallOrigin) {
    // There are no others. wry only adds scripts.
    manager.remove_all_style_sheets();
    manager.add_style_sheet(&UserStyleSheet::new(
        SCROLLBARS,
        UserContentInjectedFrames::TopFrame,
        UserStyleLevel::User,
        &[&pages_of(origin)],
        &[],
    ));
}

/// The pattern for all pages of `origin`. It includes those of other ports, because WebKitGTK compares
/// the host without its port, and a pattern with one never matches.
fn pages_of(origin: &InstallOrigin) -> String {
    let url = origin.url();
    format!("{}://{}/*", url.scheme(), url.host_str().unwrap_or_default())
}

pub fn open_in_browser(address: &Url) -> Result<(), webkit2gtk::Error> {
    AppInfo::launch_default_for_uri(address.as_str(), None::<&AppLaunchContext>)
}

/// Selects everything in the frame that has the focus.
pub fn select_all(webview: &PlatformWebview) {
    webview.inner().execute_editing_command("SelectAll");
}

pub fn stop_loading(webview: &PlatformWebview) {
    webview.inner().stop_loading();
}

/// Lets [`forget_session`] clear the session of this WebView.
pub fn remember_session(webview: &PlatformWebview) {
    SESSION.set(webview.inner().website_data_manager());
}

/// Tauri keeps WebKitGTK's network process, and with it the session cookies, until
/// Companion ends. The next `main` would use them again although the files are deleted.
pub fn forget_session(done: impl FnOnce(bool) + Send + 'static) {
    let Some(session) = SESSION.with_borrow(Clone::clone) else {
        return done(true);
    };
    session.clear(
        WebsiteDataTypes::ALL,
        // Regardless of age.
        glib::TimeSpan::from_seconds(0),
        None::<&webkit2gtk::gio::Cancellable>,
        move |result| done(result.is_ok()),
    );
}

/// Whether a click opens a link in another window, like in `settings_entry.js`: with the middle
/// button, or together with Ctrl or Shift. Both are 0 if a script has clicked.
fn wants_window(button: u32, modifiers: u32) -> bool {
    use gdk::ModifierType as Key;

    let pressed = Key::from_bits_truncate(modifiers);
    match button {
        gdk::BUTTON_MIDDLE => true,
        gdk::BUTTON_PRIMARY => {
            pressed.intersects(Key::CONTROL_MASK | Key::SHIFT_MASK)
                && !pressed.intersects(Key::MOD1_MASK | Key::META_MASK | Key::SUPER_MASK)
        }
        _ => false,
    }
}

pub fn on_shortcut(
    webview: &PlatformWebview,
    wanted: &'static [Shortcut],
    activated: impl Fn(Shortcut) + 'static,
) -> Result<(), Infallible> {
    let view = webview.inner();
    // The key that is down. The system repeats it, and GTK doesn't tell.
    let down = Rc::new(Cell::new(None));
    let held = down.clone();
    // Runs before WebKitGTK's own handling, which passes the key to the page.
    view.connect_key_press_event(move |_, event| {
        // Leaves out Num Lock and similar states.
        let modifiers = event.state() & gtk::accelerator_get_default_mod_mask();
        match shortcut(event.keyval(), modifiers).filter(|found| wanted.contains(found)) {
            Some(shortcut) => {
                if held.replace(Some(event.hardware_keycode())) != Some(event.hardware_keycode()) {
                    activated(shortcut);
                }
                glib::Propagation::Stop
            }
            None => glib::Propagation::Proceed,
        }
    });
    let released = down.clone();
    view.connect_key_release_event(move |_, event| {
        if released.get() == Some(event.hardware_keycode()) {
            released.set(None);
        }
        glib::Propagation::Proceed
    });
    // Another window hears of the release then.
    view.connect_focus_out_event(move |_, _| {
        down.set(None);
        glib::Propagation::Proceed
    });
    Ok(())
}

fn shortcut(key: gdk::keys::Key, modifiers: gdk::ModifierType) -> Option<Shortcut> {
    use gdk::keys::constants::{N, comma, n};

    if modifiers != gdk::ModifierType::CONTROL_MASK {
        return None;
    }
    // Caps Lock makes the letter a capital one.
    if key == comma {
        Some(Shortcut::Settings)
    } else if key == n || key == N {
        Some(Shortcut::NewWindow)
    } else {
        None
    }
}

#[derive(Default)]
struct Page {
    /// WebKitGTK doesn't number navigations.
    id: Cell<u64>,
    /// The page shown. `WebView::uri` already names the next one while it loads.
    document: RefCell<Option<Url>>,
}

impl Page {
    fn next(&self) -> u64 {
        self.id.set(self.id.get() + 1);
        self.id.get()
    }
}

/// Calls `observer` with the arguments of every emission of `signal`, before any connected
/// handler runs and regardless of what those handlers return, until it returns `Break`. `T`
/// must have been instantiated already.
fn before_handlers<T: StaticType>(
    signal: &CStr,
    observer: impl Fn(&[glib::Value]) -> glib::ControlFlow + 'static,
) {
    unsafe extern "C" fn emitted<F: Fn(&[glib::Value]) -> glib::ControlFlow>(
        _: *mut gobject_ffi::GSignalInvocationHint,
        count: c_uint,
        values: *const gobject_ffi::GValue,
        observer: glib::ffi::gpointer,
    ) -> glib::ffi::gboolean {
        // SAFETY: GLib passes `count` initialised values, and `glib::Value` is a transparent
        // wrapper of `GValue`. `observer` lives until `removed` runs.
        unsafe {
            let values = std::slice::from_raw_parts(values.cast::<glib::Value>(), count as usize);
            // GLib removes the hook when this is false.
            (*observer.cast::<F>())(values).into_glib()
        }
    }
    unsafe extern "C" fn removed<F>(observer: glib::ffi::gpointer) {
        // SAFETY: `observer` came from `Box::into_raw` below and GLib is done with it.
        drop(unsafe { Box::from_raw(observer.cast::<F>()) });
    }
    fn add<F: Fn(&[glib::Value]) -> glib::ControlFlow + 'static>(id: c_uint, observer: F) {
        // SAFETY: the hook and the destructor both expect a boxed `F`.
        unsafe {
            gobject_ffi::g_signal_add_emission_hook(
                id,
                0,
                Some(emitted::<F>),
                Box::into_raw(Box::new(observer)).cast(),
                Some(removed::<F>),
            );
        }
    }
    // SAFETY: `signal` is NUL-terminated and `T` is a registered type.
    let id = unsafe {
        gobject_ffi::g_signal_lookup(signal.as_ptr(), T::static_type().into_glib())
    };
    add(id, observer);
}

/// The names and values of a submitted form's text and password fields. The safe binding
/// lacks this function.
fn text_fields(form: &FormSubmissionRequest) -> Vec<(String, String)> {
    let mut names = std::ptr::null_mut();
    let mut values = std::ptr::null_mut();
    // SAFETY: on success both arrays have the same length, hold C strings or null, and
    // belong to `form`.
    unsafe {
        let found: bool = from_glib(webkit2gtk::ffi::webkit_form_submission_request_list_text_fields(
            form.to_glib_none().0,
            &mut names,
            &mut values,
        ));
        if !found || names.is_null() || values.is_null() {
            return Vec::new();
        }
        let string = |array: *mut glib::ffi::GPtrArray, index: usize| -> String {
            let text: Option<glib::GString> =
                from_glib_none((*(*array).pdata.add(index)).cast::<std::ffi::c_char>());
            text.unwrap_or_default().into()
        };
        (0..(*names).len.min((*values).len) as usize)
            .map(|index| (string(names, index), string(values, index)))
            .collect()
    }
}

fn classify(error: &webkit2gtk::Error) -> LoadOutcome {
    if error.matches(NetworkError::Cancelled)
        || error.matches(PolicyError::FrameLoadInterruptedByPolicyChange)
        // A `mailto:` link, which WebKitGTK doesn't pass on to other applications.
        || error.matches(PolicyError::CannotShowUri)
    {
        return LoadOutcome::Cancelled;
    }
    let failure = if error.kind::<ResolverError>().is_some() {
        LoadFailure::HostNotFound
    } else if error.kind::<TlsError>().is_some() {
        LoadFailure::Certificate
    } else {
        match error.kind::<IOErrorEnum>() {
            Some(IOErrorEnum::NetworkUnreachable) => LoadFailure::Offline,
            Some(IOErrorEnum::TimedOut) => LoadFailure::TimedOut,
            Some(
                IOErrorEnum::ConnectionRefused
                | IOErrorEnum::HostUnreachable
                | IOErrorEnum::BrokenPipe,
            ) => LoadFailure::Unreachable,
            _ => LoadFailure::Unexpected,
        }
    };
    LoadOutcome::Failed(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use webkit2gtk::Error;

    #[test]
    fn classifies_webkitgtk_errors() {
        use LoadFailure::*;
        for (error, expected) in [
            (Error::new(ResolverError::NotFound, ""), HostNotFound),
            (Error::new(TlsError::BadCertificate, ""), Certificate),
            (Error::new(IOErrorEnum::NetworkUnreachable, ""), Offline),
            (Error::new(IOErrorEnum::ConnectionRefused, ""), Unreachable),
            (Error::new(IOErrorEnum::TimedOut, ""), TimedOut),
            (Error::new(NetworkError::Failed, ""), Unexpected),
        ] {
            assert_eq!(classify(&error), LoadOutcome::Failed(expected));
        }
        assert_eq!(
            classify(&Error::new(NetworkError::Cancelled, "")),
            LoadOutcome::Cancelled
        );
        assert_eq!(
            classify(&Error::new(PolicyError::CannotShowUri, "")),
            LoadOutcome::Cancelled
        );
    }

    #[test]
    fn the_middle_button_ctrl_and_shift_open_links_in_another_window() {
        // The numbers of GDK 3, which WebKitGTK passes on.
        const SHIFT: u32 = 1;
        const CAPS_LOCK: u32 = 1 << 1;
        const CTRL: u32 = 1 << 2;
        const ALT: u32 = 1 << 3;
        const NUM_LOCK: u32 = 1 << 4;
        const SUPER: u32 = 1 << 26;
        const META: u32 = 1 << 28;
        for modifiers in [0, SHIFT, CTRL, CTRL | SHIFT, ALT, META] {
            assert!(wants_window(2, modifiers), "{modifiers}");
        }
        for modifiers in [SHIFT, CTRL, CTRL | SHIFT, CTRL | CAPS_LOCK, SHIFT | NUM_LOCK] {
            assert!(wants_window(1, modifiers), "{modifiers}");
        }
        for modifiers in [0, CAPS_LOCK, NUM_LOCK, ALT, META, SUPER, CTRL | ALT, SHIFT | ALT, CTRL | META, SHIFT | SUPER] {
            assert!(!wants_window(1, modifiers), "{modifiers}");
        }
        // No button at all, the right one, and those for going back and forward.
        for button in [0, 3, 8, 9, u32::MAX] {
            for modifiers in [0, SHIFT, CTRL, CTRL | SHIFT, u32::MAX] {
                assert!(!wants_window(button, modifiers), "{button} {modifiers}");
            }
        }
    }

    #[test]
    fn only_ctrl_alone_makes_a_shortcut() {
        use gdk::ModifierType as Key;
        use gdk::keys::constants::{N, comma, n, w};

        for (key, expected) in [
            (comma, Some(Shortcut::Settings)),
            (n, Some(Shortcut::NewWindow)),
            (N, Some(Shortcut::NewWindow)),
            (w, None),
        ] {
            assert_eq!(shortcut(key.clone(), Key::CONTROL_MASK), expected);
            for others in [
                Key::empty(),
                Key::SHIFT_MASK,
                Key::CONTROL_MASK | Key::SHIFT_MASK,
                Key::CONTROL_MASK | Key::MOD1_MASK,
                Key::CONTROL_MASK | Key::SUPER_MASK,
            ] {
                assert_eq!(shortcut(key.clone(), others), None);
            }
        }
    }

    /// wry's `decide-policy` handler stops later handlers, so observing depends on this.
    #[test]
    fn hooks_run_before_connected_handlers() {
        use webkit2gtk::gio::prelude::{CancellableExt, CancellableExtManual};
        use webkit2gtk::gio::Cancellable;

        let cancellable = Cancellable::new();
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let connected = calls.clone();
        cancellable.connect_cancelled(move |_| connected.lock().unwrap().push("handler"));
        let hooked = calls.clone();
        let emitter = cancellable.clone();
        before_handlers::<Cancellable>(c"cancelled", move |values| {
            assert_eq!(values.len(), 1);
            if values[0].get::<Cancellable>().ok().as_ref() == Some(&emitter) {
                hooked.lock().unwrap().push("hook");
            }
            glib::ControlFlow::Continue
        });
        cancellable.cancel();
        assert_eq!(*calls.lock().unwrap(), ["hook", "handler"]);
    }

    /// `observe` relies on this to drop the hook, and all it holds, of a `main` that closed.
    #[test]
    fn a_hook_is_dropped_as_soon_as_it_breaks() {
        use webkit2gtk::gio::prelude::CancellableExt;
        use webkit2gtk::gio::Cancellable;

        let closed = Cancellable::new();
        let observed = closed.downgrade();
        let held = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = held.clone();
        before_handlers::<Cancellable>(c"cancelled", move |_| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match observed.upgrade() {
                Some(_) => glib::ControlFlow::Continue,
                None => glib::ControlFlow::Break,
            }
        });
        Cancellable::new().cancel();
        assert_eq!(std::sync::Arc::strong_count(&held), 2, "still observed");
        drop(closed);
        Cancellable::new().cancel();
        assert_eq!(std::sync::Arc::strong_count(&held), 1);
        let calls = held.load(std::sync::atomic::Ordering::SeqCst);
        Cancellable::new().cancel();
        assert_eq!(held.load(std::sync::atomic::Ordering::SeqCst), calls);
    }

    /// Handles main loop events until `done` returns something.
    fn wait_for<T>(done: impl Fn() -> Option<T>) -> T {
        let started = std::time::Instant::now();
        loop {
            if let Some(value) = done() {
                return value;
            }
            assert!(started.elapsed().as_secs() < 30, "WebKitGTK didn't answer");
            if !glib::MainContext::default().iteration(false) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    /// WebKitGTK belongs to the thread that uses it first, and every test has its own.
    #[test]
    fn webkitgtk_behaves_as_expected() {
        forgetting_the_session_reaches_the_running_network_process();
        webkitgtk_has_no_autofill_settings();
        webkitgtk_accepts_the_style_sheet();
    }

    /// Each `main` has a manager of its own, so no style sheet of the previous one stays.
    fn webkitgtk_accepts_the_style_sheet() {
        let manager = UserContentManager::new();
        add_scrollbars(&manager, &InstallOrigin::parse("http://127.0.0.1:3000").unwrap());
        let gone = manager.downgrade();
        drop(manager);
        assert!(gone.upgrade().is_none());
    }

    #[test]
    fn the_style_sheet_only_reaches_what_the_script_marks() {
        let scripts =
            [include_str!("../settings_entry.js"), include_str!("../detached.js"), include_str!("../media.js")];
        for script in scripts {
            assert_eq!(script.matches("const SCROLLER = 'data-companion-scroller';").count(), 1);
        }
        for script in &scripts[1..] {
            let what = "const SCROLLERS = '.app-dialog-body, .asset-filter-multiselect-panel';";
            assert_eq!(script.matches(what).count(), 1);
        }
        // Every rule, but not the conditions around some of them.
        let mut selectors = 0;
        for rule in SCROLLBARS.split('{').filter(|part| !part.trim_end().ends_with("active)")) {
            let selector = rule.rsplit(['}', ';']).next().unwrap().trim();
            if selector.is_empty() || selector.starts_with("@supports") {
                continue;
            }
            for one in selector.split(',') {
                let one = one.trim();
                let marked = ["[data-companion-scroller]", "[data-companion-scroller=new]"];
                assert!(marked.iter().any(|mark| one.starts_with(mark)), "{one}");
                selectors += 1;
            }
        }
        assert_eq!(selectors, SCROLLBARS.matches("[data-companion-scroller").count());
        assert_eq!(selectors, 12);
        // Only these have to win over the page's own.
        assert_eq!(SCROLLBARS.matches("!important").count(), 2);
        assert!(SCROLLBARS.contains("\n[data-companion-scroller=new] { overflow: hidden !important; }\n"));
        for forbidden in ["light-dark(", "@import", "url("] {
            assert!(!SCROLLBARS.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn the_style_sheet_has_the_scroll_bar_of_creatorcrates_dialogs() {
        for part in [
            "::-webkit-scrollbar { width: 0.5rem; height: 0.5rem; }",
            "::-webkit-scrollbar-corner { background: transparent; }",
            "border: 2px solid transparent;",
            "border-radius: 9999px;",
            "background-color: var(--border-strong, #3a4353);",
            "background-clip: content-box;",
            "::-webkit-scrollbar-thumb:hover { background-color: var(--muted, #8b93a3); }",
            // Without this, WebKitGTK 2.50 ignores everything else.
            "@supports not (scrollbar-color: auto) {\n  [data-companion-scroller] { scrollbar-width: auto !important; }\n}",
        ] {
            assert_eq!(SCROLLBARS.matches(part).count(), 1, "{part}");
        }
        // Last, because it replaces the others.
        let (_, contrast) = SCROLLBARS.split_once("@media (forced-colors: active) {").unwrap();
        for color in ["Canvas", "CanvasText", "Highlight"] {
            assert!(contrast.contains(&format!(": {color};")), "{color}");
        }
        assert!(contrast.contains("::-webkit-scrollbar { width: auto; height: auto; }"));
        assert!(contrast.trim_end().ends_with('}') && !contrast.contains('@') && !contrast.contains('#'));
    }

    #[test]
    fn the_style_sheet_belongs_to_the_origin_of_main() {
        for (origin, pattern) in [
            ("http://127.0.0.1:3000", "http://127.0.0.1/*"),
            ("https://CC.example", "https://cc.example/*"),
            ("https://b\u{fc}ro.example:8443", "https://xn--bro-hoa.example/*"),
            ("http://[::1]:3000", "http://[::1]/*"),
        ] {
            assert_eq!(pages_of(&InstallOrigin::parse(origin).unwrap()), pattern);
        }
        // Once, and only for a new `main`.
        let shell = include_str!("../shell.rs");
        assert_eq!(shell.matches("platform::style_scrollbars(").count(), 0);
        let (_, load) = shell.split_once("\nfn load_main(").unwrap();
        let load = load.split_once("\n}\n").unwrap().0;
        assert!(load.split_once("windows::create(").unwrap().0.contains("return main.navigate(url);"));
        // `main`, `main-2` and all others.
        let windows = include_str!("../shell/windows.rs");
        assert_eq!(windows.matches("platform::style_scrollbars(").count(), 1);
        let (_, prepare) = windows.split_once("\nfn prepare(").unwrap();
        assert!(prepare.split_once("\n}\n").unwrap().0.contains("platform::style_scrollbars("));
        assert_eq!(windows.matches("prepare(&window, origin)").count(), 1);
    }

    /// No pattern matches `about:blank`. Without any, it would work, but for every other page in `main` as
    /// well.
    #[test]
    fn the_window_of_a_dialog_gets_the_style_sheet_for_the_address_of_main() {
        let source = include_str!("linux.rs").split("#[cfg(test)]").next().unwrap();
        assert_eq!(source.matches("&[&pages_of(origin)],").count(), 1);
        assert_eq!(source.matches("add_style_sheet(").count(), 1);
        assert!(!pages_of(&InstallOrigin::parse("http://127.0.0.1:3000").unwrap()).contains("about"));

        // It asks once it has its address, and waits before the dialog and the page's styles get there.
        let script = include_str!("../detached.js");
        let (_, moving) = script.split_once("  async function moveOut(session) {\n").unwrap();
        let moving = moving.split_once("\n  }\n").unwrap().0;
        let at = |part: &str| moving.find(part).unwrap_or_else(|| panic!("{part}"));
        assert!(at("target.open();") < at("if (nativeDrag) await isStyled(session);"));
        assert!(at("hideRequestsIn(view);") < at("if (nativeDrag) await isStyled(session);"));
        assert!(at("if (nativeDrag) await isStyled(session);") < at("await copyStyles(target);"));
        assert!(at("await copyStyles(target);") < at("enterWindow(session);"));
        // Without an answer, the dialog opens nevertheless.
        assert!(script.contains("apply(defer, window, [resolve, STYLED_WITHIN]);"));

        // First the style sheet, then the answer.
        let (_, follow) = include_str!("../detached.rs").split_once("        WindowRequest::Style => {\n").unwrap();
        let follow = follow.split_once("WindowRequest::Show").unwrap().0;
        assert!(follow.find("style_scrollbars(app, &dialogs, &parent, &window);").unwrap() < follow.find("Message::DialogStyled").unwrap());
        // WebKitGTK 2.50 uses those of `main`, 2.40 those of the window.
        let both = "for window in app.get_webview_window(parent).iter().chain([window]) {";
        assert!(include_str!("../detached.rs").contains(both));
        // The same for a viewer, which has its address when `main` lets go of it, before its script runs.
        let media = include_str!("../media.rs");
        assert!(media.contains(both));
        let (_, hand_over) = media.split_once("\npub fn hand_over(").unwrap();
        let hand_over = hand_over.split_once("\n}\n").unwrap().0;
        let styled = hand_over.find("style_scrollbars(app, &parent, &window, &origin);").unwrap();
        assert!(styled < hand_over.find("window.eval(shell::media_script(").unwrap());
    }

    /// Deleting the files isn't enough while the network process runs.
    fn forgetting_the_session_reaches_the_running_network_process() {
        use std::fs;
        use webkit2gtk::gio::Cancellable;
        use webkit2gtk::{CookieManagerExt, CookiePersistentStorage, WebsiteDataManagerExt};

        // SAFETY: no other test uses GTK. `gtk::init` would need a display, which neither
        // cookies nor the network process do.
        unsafe { gtk::set_initialized() };
        let dir = crate::test_dir::TempDir::new("session");
        let paths = dir.paths();
        paths.create().unwrap();
        let profile = paths.main_profile();
        let file = profile.join("cookies");
        fs::write(
            &file,
            "#HttpOnly_cc.example\tFALSE\t/\tFALSE\t4102444800\tcc_session\tsecret\n",
        )
        .unwrap();

        // The same as in wry, but without a context, which would need a display.
        let manager = WebsiteDataManager::builder()
            .base_cache_directory(profile.to_string_lossy())
            .base_data_directory(profile.to_string_lossy())
            .build();
        let cookies = manager.cookie_manager().unwrap();
        cookies.set_persistent_storage(&file.to_string_lossy(), CookiePersistentStorage::Text);

        let count = || {
            let found = Rc::new(Cell::new(None));
            let result = found.clone();
            cookies.cookies(
                "http://cc.example/",
                None::<&Cancellable>,
                move |cookies| result.set(Some(cookies.unwrap().len())),
            );
            wait_for(|| found.get())
        };
        assert_eq!(count(), 1);
        fs::remove_dir_all(&profile).unwrap();
        assert_eq!(count(), 1, "the process still knows the session");

        SESSION.set(Some(manager.clone()));
        let (sender, forgotten) = std::sync::mpsc::channel();
        forget_session(move |complete| sender.send(complete).unwrap());
        assert!(wait_for(|| forgotten.try_recv().ok()));
        assert_eq!(count(), 0);
        let written = fs::read_to_string(&file).unwrap_or_default();
        assert!(!written.contains("cc_session"));
    }

    /// Fails if a WebKitGTK version adds autofill that Companion would have to turn off.
    fn webkitgtk_has_no_autofill_settings() {
        use webkit2gtk::glib::object::ObjectClassExt;

        let settings = glib::object::ObjectClass::from_type(webkit2gtk::Settings::static_type())
            .expect("WebKitSettings is an object");
        let properties = settings.list_properties();
        assert!(properties.len() > 20);
        for property in properties {
            for word in ["autofill", "autocomplete", "password", "credential"] {
                assert!(!property.name().contains(word), "{}", property.name());
            }
        }
    }
}
