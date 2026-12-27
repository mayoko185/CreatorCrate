mod context_menu;

use std::rc::Rc;

use tauri::Url;
use tauri::webview::PlatformWebview;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, ContentLoadingEventHandler,
    LaunchingExternalUriSchemeEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, ProcessFailedEventHandler,
    ServerCertificateErrorDetectedEventHandler, WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, IStream, STREAM_SEEK_SET,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LBUTTON, VK_LWIN, VK_MENU,
    VK_N, VK_OEM_COMMA, VK_RBUTTON, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, MSG, PM_NOREMOVE, PM_QS_SENDMESSAGE, PeekMessageW, SM_SWAPBUTTON,
    SW_SHOWNORMAL,
};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, Result, w};

pub use context_menu::replace_context_menus;

use super::{Event, Observer, Shortcut};
use crate::connection::{LoadFailure, LoadOutcome};
use crate::diagnostics::note;
use crate::guard;
use crate::credentials::{Credentials, Wiped};

/// Far more than CreatorCrate's login form needs.
const MAX_FORM_LENGTH: usize = 64 * 1024;

/// Must run on the main thread in the same turn that created the WebView, before the
/// message loop can deliver the first navigation result.
pub fn observe(webview: &PlatformWebview, observer: impl Observer) -> Result<()> {
    let observer = Rc::new(observer);
    unsafe {
        let core = webview.controller().CoreWebView2()?;

        let settings = core.Settings()?.cast::<ICoreWebView2Settings4>()?;
        // WebView2's own error page would flash up before recovery replaces it.
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        settings.SetIsPasswordAutosaveEnabled(false)?;
        let (mut passwords, mut forms) = (true.into(), true.into());
        settings.IsPasswordAutosaveEnabled(&mut passwords)?;
        settings.IsGeneralAutofillEnabled(&mut forms)?;
        note(format_args!(
            "WebView2 password saving: {}, form autofill: {}",
            passwords.as_bool(),
            forms.as_bool()
        ));

        // The default action shows a warning page that lets the user continue to the
        // unverified server. Cancelling removes that choice.
        core.cast::<ICoreWebView2_14>()?
            .add_ServerCertificateErrorDetected(
                &ServerCertificateErrorDetectedEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)?;
                    }
                    Ok(())
                })),
                &mut 0,
            )?;

        let requests = observer.clone();
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                let (Some(sender), Some(args)) = (sender, args) else {
                    return Ok(());
                };
                let target = text(|value| args.Uri(value))?;
                let (mut id, mut redirected) = (0, Default::default());
                args.NavigationId(&mut id)?;
                args.IsRedirected(&mut redirected)?;
                let redirected = redirected.as_bool();
                let document = source(&sender)?;
                match Url::parse(&target) {
                    // wry's handler ran before this one and can't undo the refusal.
                    Ok(url) if requests.takes_over(document.as_ref(), &url, redirected) => {
                        return args.SetCancel(true);
                    }
                    Ok(_) => {}
                    // Tauri allows addresses it can't parse without asking its handler.
                    Err(_) => args.SetCancel(true)?,
                }
                requests.on_event(Event::Requested {
                    id,
                    document,
                    target,
                    redirected,
                });
                Ok(())
            })),
            &mut 0,
        )?;

        // Refusing a top-level navigation already keeps its address from the operating
        // system. Frames don't raise that event, so this covers them.
        core.cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        let target = text(|value| args.Uri(value))?;
                        if !Url::parse(&target).is_ok_and(|url| guard::main_may_navigate(&url)) {
                            args.SetCancel(true)?;
                        }
                    }
                    Ok(())
                })),
                &mut 0,
            )?;

        // Navigation events don't tell the HTTP method. The filters keep every other
        // request out of this handler.
        for filter in [w!("*/login"), w!("*/logout")] {
            core.AddWebResourceRequestedFilter(filter, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT)?;
        }
        let forms = observer.clone();
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let request = args.Request()?;
                let target = Url::parse(&text(|value| request.Uri(value))?);
                let (Ok(target), "POST") = (target, text(|value| request.Method(value))?.as_str())
                else {
                    return Ok(());
                };
                let readable = forms.may_read_credentials(&target);
                forms.on_event(Event::Submitted { target });
                if readable {
                    let read = request.Content().and_then(|body| credentials(&body));
                    forms.on_event(Event::Credentials(read.unwrap_or_else(|_| {
                        note(format_args!("the submitted login form can't be read"));
                        None
                    })));
                }
                Ok(())
            })),
            &mut 0,
        )?;

        let documents = observer.clone();
        core.add_ContentLoading(
            &ContentLoadingEventHandler::create(Box::new(move |sender, _| {
                if let Some(sender) = sender {
                    documents.on_event(Event::Shown { document: source(&sender)?, status: None });
                }
                Ok(())
            })),
            &mut 0,
        )?;

        let failures = observer.clone();
        core.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                if let Some(args) = args {
                    args.ProcessFailedKind(&mut kind)?;
                }
                // WebView2 restarts its other processes by itself.
                if [
                    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
                    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
                    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
                ]
                .contains(&kind)
                {
                    failures.on_event(Event::Shown { document: None, status: None });
                }
                Ok(())
            })),
            &mut 0,
        )?;

        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                let (Some(sender), Some(args)) = (sender, args) else {
                    return Ok(());
                };
                let mut id = 0;
                args.NavigationId(&mut id)?;
                observer.on_event(Event::Ended {
                    id,
                    url: source(&sender)?,
                    outcome: outcome(&args)?,
                });
                observer.on_event(Event::Ready);
                Ok(())
            })),
            &mut 0,
        )
    }
}

pub fn open_in_browser(address: &Url) -> Result<()> {
    let _com = Com::initialize()?;
    let address = HSTRING::from(address.as_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // This thread has no message loop, so the call has to finish its work itself.
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(address.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the texts in it outlive the call.
    unsafe { ShellExecuteExW(&mut info) }
}

pub struct Com;

impl Com {
    pub fn initialize() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub fn stop_loading(webview: &PlatformWebview) {
    // A navigation that can't be stopped doesn't matter: nothing acts on its result.
    let _ = unsafe { webview.controller().CoreWebView2().and_then(|core| core.Stop()) };
}

pub fn receive_sent_messages() {
    // Looking for a message delivers the sent ones, and the flags keep all others in the queue.
    let mut message = MSG::default();
    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE) };
}

/// Whether the key is down right now, whichever window has the keyboard focus.
pub fn is_down(key: VIRTUAL_KEY) -> bool {
    // The highest bit, which is the sign.
    unsafe { GetAsyncKeyState(key.0.into()) < 0 }
}

pub fn primary_button_is_down() -> bool {
    // `GetAsyncKeyState` tells physical buttons apart, whatever the user has assigned to them.
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    is_down(if swapped { VK_RBUTTON } else { VK_LBUTTON })
}

/// Nothing to do, see [`forget_session`].
pub fn remember_session(_: &PlatformWebview) {}

/// WebView2 keeps the session in a process of its own that ends with the window, and holds
/// its files open until then. Deleting them is therefore enough.
pub fn forget_session(done: impl FnOnce(bool) + Send + 'static) {
    done(true);
}

pub fn on_shortcut(
    webview: &PlatformWebview,
    wanted: &'static [Shortcut],
    activated: impl Fn(Shortcut) + 'static,
) -> Result<()> {
    unsafe {
        webview.controller().add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let (mut kind, mut key) = (COREWEBVIEW2_KEY_EVENT_KIND::default(), 0);
                args.KeyEventKind(&mut kind)?;
                args.VirtualKey(&mut key)?;
                let Some(shortcut) = shortcut(key).filter(|found| wanted.contains(found)) else {
                    return Ok(());
                };
                let pressed = |key: VIRTUAL_KEY| GetKeyState(key.0.into()) < 0;
                // AltGr counts as Ctrl+Alt and types characters.
                if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                    && pressed(VK_CONTROL)
                    && ![VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].into_iter().any(pressed)
                {
                    args.SetHandled(true)?;
                    let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
                    args.PhysicalKeyStatus(&mut status)?;
                    // The system repeats a key that stays down.
                    if !status.WasKeyDown.as_bool() {
                        activated(shortcut);
                    }
                }
                Ok(())
            })),
            &mut 0,
        )
    }
}

/// That of a virtual key, if it is pressed together with Ctrl.
fn shortcut(key: u32) -> Option<Shortcut> {
    [(VK_OEM_COMMA, Shortcut::Settings), (VK_N, Shortcut::NewWindow)]
        .into_iter()
        .find_map(|(known, shortcut)| (u32::from(known.0) == key).then_some(shortcut))
}

fn text(read: impl FnOnce(*mut PWSTR) -> Result<()>) -> Result<String> {
    let mut value = PWSTR::null();
    read(&mut value)?;
    Ok(take_pwstr(value))
}

fn source(view: &ICoreWebView2) -> Result<Option<Url>> {
    let source = text(|value| unsafe { view.Source(value) })?;
    Ok(Url::parse(&source).ok())
}

/// Reads a submitted form and rewinds it, so that the server still receives it whole.
fn credentials(body: &IStream) -> Result<Option<Credentials>> {
    let form = read_form(body);
    unsafe { body.Seek(0, STREAM_SEEK_SET, None)? };
    Ok(form?.and_then(|form| Credentials::from_fields(url::form_urlencoded::parse(&form))))
}

/// `None` if the form is too long. Its fields could be incomplete then.
fn read_form(body: &IStream) -> Result<Option<Wiped<Vec<u8>>>> {
    // One more byte tells a form that is too long from one that just fits.
    let mut form = Wiped::new(vec![0; MAX_FORM_LENGTH + 1]);
    let mut length = 0;
    while length < form.len() {
        let rest = &mut form[length..];
        let mut read = 0;
        unsafe { body.Read(rest.as_mut_ptr().cast(), rest.len() as u32, Some(&mut read)).ok()? };
        if read == 0 {
            form.truncate(length);
            return Ok(Some(form));
        }
        length += read as usize;
    }
    Ok(None)
}

fn outcome(args: &ICoreWebView2NavigationCompletedEventArgs) -> Result<LoadOutcome> {
    unsafe {
        let mut http_status = 0;
        args.cast::<ICoreWebView2NavigationCompletedEventArgs2>()?
            .HttpStatusCode(&mut http_status)?;
        let mut succeeded = Default::default();
        args.IsSuccess(&mut succeeded)?;
        let mut error = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
        args.WebErrorStatus(&mut error)?;
        Ok(classify(succeeded.as_bool(), http_status, error))
    }
}

fn classify(
    succeeded: bool,
    http_status: i32,
    error: COREWEBVIEW2_WEB_ERROR_STATUS,
) -> LoadOutcome {
    let status = u16::try_from(http_status).ok().filter(|s| *s != 0);
    if succeeded {
        return LoadOutcome::Responded(status);
    }
    #[allow(non_upper_case_globals)]
    let failure = match error {
        COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED => return LoadOutcome::Cancelled,
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CLIENT_CERTIFICATE_CONTAINS_ERRORS
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID => LoadFailure::Certificate,
        // WebView2 also marks 4xx and 5xx answers as unsuccessful.
        _ if status.is_some() => return LoadOutcome::Responded(status),
        COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => LoadFailure::Offline,
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => LoadFailure::HostNotFound,
        COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE
        | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET => LoadFailure::Unreachable,
        COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => LoadFailure::TimedOut,
        _ => LoadFailure::Unexpected,
    };
    LoadOutcome::Failed(failure)
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Com::STREAM_SEEK_CUR;
    use windows::Win32::UI::Shell::SHCreateMemStream;

    use super::*;

    /// What the server receives after Companion has looked at the form.
    fn remaining(body: &IStream) -> Vec<u8> {
        let mut position = 1;
        unsafe { body.Seek(0, STREAM_SEEK_CUR, Some(&mut position)).unwrap() };
        assert_eq!(position, 0);
        let mut bytes = vec![0; 2 * MAX_FORM_LENGTH];
        let mut read = 0;
        unsafe {
            body.Read(bytes.as_mut_ptr().cast(), bytes.len() as u32, Some(&mut read))
                .ok()
                .unwrap();
        }
        bytes.truncate(read as usize);
        bytes
    }

    #[test]
    fn a_form_is_read_whole_or_not_at_all_and_always_rewound() {
        let start = "_csrf=x&next=%2F&username=some+one&password=p%C3%A4%26%2B&more=";
        for (length, readable) in [
            (start.len(), true),
            (MAX_FORM_LENGTH, true),
            (MAX_FORM_LENGTH + 1, false),
            (MAX_FORM_LENGTH + 5000, false),
        ] {
            let form = start.to_owned() + &"x".repeat(length - start.len());
            let body = unsafe { SHCreateMemStream(Some(form.as_bytes())) }.unwrap();
            let expected = readable.then(|| Credentials::new("some one", "pä&+"));
            assert!(credentials(&body).unwrap() == expected, "{length}");
            assert!(remaining(&body) == form.as_bytes(), "{length}");
        }
        let empty = unsafe { SHCreateMemStream(None) }.unwrap();
        assert_eq!(credentials(&empty).unwrap(), None);
    }

    #[test]
    fn only_two_keys_belong_to_companion() {
        let found: Vec<_> = (0..=u32::from(u8::MAX)).filter_map(|key| Some((key, shortcut(key)?))).collect();
        assert_eq!(found, [(0x4e, Shortcut::NewWindow), (0xbc, Shortcut::Settings)]);
    }

    #[test]
    fn classifies_webview2_results() {
        use LoadFailure::*;
        for (error, expected) in [
            (COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED, Offline),
            (
                COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED,
                HostNotFound,
            ),
            (COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT, Unreachable),
            (
                COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE,
                Unreachable,
            ),
            (COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET, Unreachable),
            (COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT, TimedOut),
            (COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED, Certificate),
            (
                COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID,
                Certificate,
            ),
            (
                COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT,
                Certificate,
            ),
            (COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED, Certificate),
            (COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN, Unexpected),
        ] {
            assert_eq!(classify(false, 0, error), LoadOutcome::Failed(expected));
        }
    }

    #[test]
    fn http_error_pages_count_as_answers_but_certificate_errors_never_do() {
        assert_eq!(
            classify(false, 404, COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN),
            LoadOutcome::Responded(Some(404))
        );
        assert_eq!(
            classify(
                false,
                200,
                COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID
            ),
            LoadOutcome::Failed(LoadFailure::Certificate)
        );
        assert_eq!(
            classify(false, 0, COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED),
            LoadOutcome::Cancelled
        );
    }
}
