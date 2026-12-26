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
    NetworkError, PolicyDecisionExt, PolicyDecisionType, PolicyError, URIRequestExt,
    URIResponseExt, WebResourceExt, WebView, WebViewExt, WebsiteDataManager,
    WebsiteDataManagerExtManual, WebsiteDataTypes,
};

use super::{Event, Observer};
use crate::connection::{LoadFailure, LoadOutcome};
use crate::guard;
use crate::credentials::Credentials;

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

pub fn open_in_browser(address: &Url) -> Result<(), webkit2gtk::Error> {
    AppInfo::launch_default_for_uri(address.as_str(), None::<&AppLaunchContext>)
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

pub fn on_settings_shortcut(
    webview: &PlatformWebview,
    activated: impl Fn() + 'static,
) -> Result<(), Infallible> {
    // Runs before WebKitGTK's own handling, which passes the key to the page.
    webview.inner().connect_key_press_event(move |_, event| {
        // Leaves out Num Lock and similar states.
        let modifiers = event.state() & gtk::accelerator_get_default_mod_mask();
        if event.keyval() == gdk::keys::constants::comma
            && modifiers == gdk::ModifierType::CONTROL_MASK
        {
            activated();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    Ok(())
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
