//! Decides when a saved login may be submitted on CreatorCrate's login page.
//!
//! Works only from what the native WebView reports about top-level navigations. The session
//! cookie is `HttpOnly` and never read: a login counts as successful when the submitted
//! form led to a page other than `/login`.
//!
//! One automatic attempt is allowed until the next confirmed login. Anything that casts
//! doubt on the attempt suppresses further ones, because repeating a wrong password would
//! lock the user out through the server's throttling.

use std::fmt;

use url::Url;

use crate::connection::LoadOutcome;
use crate::origin::InstallOrigin;

const LOGIN: &str = "/login";
const LOGOUT: &str = "/logout";
/// Where a server without authentication redirects `/login`.
const SECURITY_SETTINGS: &str = "/settings/security";

#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials([redacted])")
    }
}

impl Credentials {
    /// Reads the fields of a submitted login form.
    pub fn from_fields<K: AsRef<str>, V: Into<String>>(
        fields: impl IntoIterator<Item = (K, V)>,
    ) -> Option<Self> {
        let (mut username, mut password) = (None, None);
        for (name, value) in fields {
            match name.as_ref() {
                "username" => username = Some(value.into()),
                "password" => password = Some(value.into()),
                _ => {}
            }
        }
        Some(Self {
            username: username?,
            password: password?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suppression {
    /// Wrong credentials or throttling. The server answers 401 to both.
    Rejected,
    /// The server refused the form's CSRF token.
    InvalidForm,
    /// The page doesn't contain the login form Companion knows.
    FormChanged,
    WrongOrigin,
    AuthenticationDisabled,
    LoggedOut,
    /// The login ended without an error but also without leaving the login page.
    Unconfirmed,
    /// Another navigation or a network failure ended the attempt.
    Aborted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Armed,
    Attempting,
    Suppressed(Suppression),
}

/// The user or Companion logged in.
#[derive(Debug, PartialEq, Eq)]
pub struct Confirmed {
    /// What was submitted, if [`SavedLogin::may_capture`] allowed reading it.
    pub credentials: Option<Credentials>,
}

/// The latest top-level navigation, including its redirects.
struct Navigation {
    id: u64,
    form: Option<Form>,
    via_login: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Login,
    Logout,
}

/// Without saved credentials this only observes.
#[derive(Default)]
pub struct SavedLogin {
    saved: Option<Credentials>,
    state: State,
    navigation: Option<Navigation>,
    /// The login page has been answered but its form may not be parsed yet.
    page_pending: bool,
    /// Submitted credentials whose login isn't confirmed yet. Held only in memory.
    candidate: Option<Credentials>,
}

impl SavedLogin {
    pub fn new(saved: Option<Credentials>) -> Self {
        Self {
            saved,
            ..Self::default()
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Whether credentials submitted to `url` may be read at all.
    pub fn may_capture(&self, origin: Option<&InstallOrigin>, url: &Url) -> bool {
        self.saved.is_some() && is_secure_login_page(origin, url)
    }

    pub fn captured(&mut self, credentials: Credentials) {
        self.candidate = Some(credentials);
    }

    /// A navigation starts, or redirects if `id` is that of the latest one.
    pub fn requested(&mut self, id: u64, url: &Url) {
        self.page_pending = false;
        let navigation = match &mut self.navigation {
            Some(navigation) if navigation.id == id => navigation,
            latest => latest.insert(Navigation {
                id,
                form: None,
                via_login: false,
            }),
        };
        navigation.via_login |= url.path() == LOGIN;
    }

    /// The latest navigation sends a form to `url`.
    pub fn submitted(&mut self, origin: Option<&InstallOrigin>, url: &Url) {
        if !origin.is_some_and(|origin| origin.is_origin_of(url)) {
            return;
        }
        let form = match url.path() {
            LOGIN => Form::Login,
            LOGOUT => Form::Logout,
            _ => return,
        };
        if let Some(navigation) = &mut self.navigation {
            navigation.form = Some(form);
        }
        if form == Form::Logout {
            self.suppress(Suppression::LoggedOut);
        }
    }

    pub fn ended(
        &mut self,
        origin: Option<&InstallOrigin>,
        id: u64,
        url: Option<&Url>,
        outcome: LoadOutcome,
    ) -> Option<Confirmed> {
        // The end of a navigation that a newer one replaced says nothing about the newer.
        let navigation = self.navigation.take_if(|navigation| navigation.id == id)?;
        let credentials = self.candidate.take();
        let attempting = self.state == State::Attempting;

        let LoadOutcome::Responded(status) = outcome else {
            if attempting {
                self.suppress(Suppression::Aborted);
            }
            return None;
        };
        let on_origin = |url: &&Url| origin.is_some_and(|origin| origin.is_origin_of(url));
        let Some(url) = url.filter(on_origin) else {
            if attempting || navigation.form == Some(Form::Login) {
                self.suppress(Suppression::WrongOrigin);
            }
            return None;
        };

        match navigation.form {
            Some(Form::Login) => match status {
                Some(401) => self.suppress(Suppression::Rejected),
                Some(403) => self.suppress(Suppression::InvalidForm),
                Some(200..=299) if url.path() != LOGIN => {
                    self.state = State::Armed;
                    return Some(Confirmed { credentials });
                }
                _ => self.suppress(Suppression::Unconfirmed),
            },
            Some(Form::Logout) => {}
            None if attempting => self.suppress(Suppression::Aborted),
            None if navigation.via_login && url.path() == SECURITY_SETTINGS => {
                self.suppress(Suppression::AuthenticationDisabled);
            }
            None => {
                self.page_pending = status == Some(200) && is_secure_login_page(origin, url);
            }
        }
        None
    }

    /// The document of the latest navigation is complete. Returns credentials at most once
    /// per login cycle; the caller has to submit them with [`submit_script`].
    pub fn page_ready(&mut self) -> Option<Credentials> {
        if !std::mem::take(&mut self.page_pending) || self.state != State::Armed {
            return None;
        }
        let credentials = self.saved.clone()?;
        self.state = State::Attempting;
        Some(credentials)
    }

    /// [`submit_script`] did not find the expected form and submitted nothing.
    pub fn form_missing(&mut self) {
        if self.state == State::Attempting {
            self.suppress(Suppression::FormChanged);
        }
    }

    fn suppress(&mut self, reason: Suppression) {
        self.state = State::Suppressed(reason);
        self.candidate = None;
        self.page_pending = false;
    }
}

fn is_secure_login_page(origin: Option<&InstallOrigin>, url: &Url) -> bool {
    url.scheme() == "https"
        && url.path() == LOGIN
        && origin.is_some_and(|origin| origin.is_origin_of(url))
}

/// Fills in and submits CreatorCrate's own login form, so that its `_csrf` and `next`
/// fields are sent unchanged. Evaluates to `true` only if it submitted the form.
///
/// The native host runs this in the page. It gives the page no way to call Companion. The
/// page could have changed since the decision to run it, so it checks the origin first,
/// using `location` because pages can't replace that object.
pub fn submit_script(origin: &InstallOrigin, credentials: &Credentials) -> String {
    let text = |value: &str| serde_json::Value::from(value).to_string();
    format!(
        r#"(() => {{
  if (location.origin !== {origin} || location.pathname !== '/login') return false;
  const forms = document.querySelectorAll('form.project-form[action="/login"][method="post"]');
  if (forms.length !== 1) return false;
  const fields = [...forms[0].elements].filter((field) => field.name);
  const named = (name) => fields.filter((field) => field.name === name);
  const username = named('username');
  const password = named('password');
  const csrf = named('_csrf');
  const next = named('next');
  if (username.length !== 1 || username[0].id !== 'username' || username[0].type !== 'text'
    || password.length !== 1 || password[0].id !== 'password' || password[0].type !== 'password'
    || csrf.length !== 1 || csrf[0].type !== 'hidden' || !csrf[0].value
    || next.length > 1 || fields.length !== 3 + next.length) return false;
  username[0].value = {username};
  password[0].value = {password};
  forms[0].requestSubmit();
  return true;
}})()"#,
        origin = text(&origin.to_string()),
        username = text(&credentials.username),
        password = text(&credentials.password),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::LoadFailure;

    const HTTPS: &str = "https://cc.example";

    fn credentials() -> Credentials {
        Credentials {
            username: "someone".into(),
            password: "pa\"ss</script>\u{2028}".into(),
        }
    }

    /// Replays navigations the way the platform modules report them.
    struct Browser {
        login: SavedLogin,
        origin: Option<InstallOrigin>,
        id: u64,
    }

    impl Browser {
        fn new(origin: &str, saved: Option<Credentials>) -> Self {
            Self {
                login: SavedLogin::new(saved),
                origin: Some(InstallOrigin::parse(origin).unwrap()),
                id: 0,
            }
        }

        fn saved() -> Self {
            Self::new(HTTPS, Some(credentials()))
        }

        fn url(&self, path: &str) -> Url {
            if path.starts_with('/') {
                self.origin.as_ref().unwrap().url().join(path).unwrap()
            } else {
                Url::parse(path).unwrap()
            }
        }

        fn start(&mut self, path: &str) {
            self.id += 1;
            self.login.requested(self.id, &self.url(path));
        }

        fn end(&mut self, path: &str, outcome: LoadOutcome) -> Option<Confirmed> {
            let url = self.url(path);
            self.login
                .ended(self.origin.as_ref(), self.id, Some(&url), outcome)
        }

        /// Follows `path` through its redirects and returns the credentials to submit.
        fn get(&mut self, path: &str, redirects: &[&str], status: u16) -> Option<Credentials> {
            self.start(path);
            for redirect in redirects {
                self.login.requested(self.id, &self.url(redirect));
            }
            let last = redirects.last().unwrap_or(&path);
            let confirmed = self.end(last, LoadOutcome::Responded(Some(status)));
            assert_eq!(confirmed, None, "a GET never confirms a login");
            self.login.page_ready()
        }

        fn send(&mut self, form: &str) {
            self.start(form);
            let url = self.url(form);
            self.login.submitted(self.origin.as_ref(), &url);
            if self.login.may_capture(self.origin.as_ref(), &url) {
                self.login.captured(credentials());
            }
        }

        fn post(&mut self, form: &str, redirect: Option<&str>, status: u16) -> Option<Confirmed> {
            self.send(form);
            if let Some(redirect) = redirect {
                self.login.requested(self.id, &self.url(redirect));
            }
            let confirmed = self.end(
                redirect.unwrap_or(form),
                LoadOutcome::Responded(Some(status)),
            );
            assert_eq!(self.login.page_ready(), None);
            confirmed
        }

        /// The page an expired session leads to.
        fn login_page(&mut self) -> Option<Credentials> {
            self.get("/projects", &["/login?next=%2Fprojects"], 200)
        }

        #[track_caller]
        fn assert_suppressed(&mut self, reason: Suppression) {
            assert_eq!(self.login.state(), State::Suppressed(reason));
            assert_eq!(self.login.candidate, None);
            for _ in 0..3 {
                assert_eq!(self.login_page(), None, "no retry after {reason:?}");
            }
        }
    }

    #[test]
    fn a_confirmed_attempt_allows_one_in_the_next_cycle() {
        let mut browser = Browser::saved();
        for _ in 0..2 {
            assert_eq!(browser.login_page(), Some(credentials()));
            assert_eq!(browser.login.state(), State::Attempting);
            assert_eq!(
                browser.post("/login", Some("/projects"), 200),
                Some(Confirmed {
                    credentials: Some(credentials())
                })
            );
            assert_eq!(browser.login.state(), State::Armed);
            assert_eq!(browser.login.candidate, None);
        }
    }

    #[test]
    fn a_login_may_return_to_the_security_settings() {
        let mut browser = Browser::saved();
        assert!(browser.login_page().is_some());
        let confirmed = browser.post("/login", Some("/settings/security"), 200);
        assert!(confirmed.is_some());
        assert_eq!(browser.login.state(), State::Armed);
    }

    #[test]
    fn nothing_is_submitted_or_captured_without_saved_credentials() {
        let mut browser = Browser::new(HTTPS, None);
        assert_eq!(browser.login_page(), None);
        assert_eq!(
            browser.post("/login", Some("/"), 200),
            Some(Confirmed { credentials: None })
        );
    }

    #[test]
    fn plain_http_is_never_eligible() {
        let mut browser = Browser::new("http://cc.example", Some(credentials()));
        assert_eq!(browser.login_page(), None);
        assert_eq!(browser.login.state(), State::Armed);
        assert_eq!(
            browser.post("/login", Some("/"), 200),
            Some(Confirmed { credentials: None })
        );
    }

    #[test]
    fn other_origins_are_never_eligible() {
        let mut browser = Browser::saved();
        for other in [
            "https://evil.example/login",
            "https://cc.example:8443/login",
            "http://cc.example/login",
            "https://cc.example.evil.example/login",
        ] {
            assert_eq!(browser.get(other, &[], 200), None, "{other}");
            assert_eq!(browser.post(other, Some("https://evil.example/"), 200), None);
            assert_eq!(browser.login.state(), State::Armed);
        }
        // Visiting another site doesn't use up the attempt.
        assert_eq!(browser.login_page(), Some(credentials()));
    }

    #[test]
    fn without_a_configured_origin_nothing_is_eligible() {
        let mut browser = Browser::saved();
        let page = browser.url("/login");
        assert!(!browser.login.may_capture(None, &page));
        browser.start("/login");
        browser
            .login
            .ended(None, 1, Some(&page), LoadOutcome::Responded(Some(200)));
        assert_eq!(browser.login.page_ready(), None);
    }

    #[test]
    fn refused_attempts_are_not_repeated() {
        use Suppression::*;
        for (redirect, status, reason) in [
            // Wrong credentials and throttling look the same.
            (None, 401, Rejected),
            (None, 403, InvalidForm),
            (None, 200, Unconfirmed),
            (None, 500, Unconfirmed),
            (Some("/login"), 200, Unconfirmed),
            (Some("/projects"), 500, Unconfirmed),
            (Some("https://evil.example/"), 200, WrongOrigin),
            (Some("http://cc.example/"), 200, WrongOrigin),
        ] {
            let mut browser = Browser::saved();
            assert!(browser.login_page().is_some());
            assert_eq!(browser.post("/login", redirect, status), None);
            browser.assert_suppressed(reason);
        }
    }

    #[test]
    fn a_refused_manual_login_also_suppresses_automatic_ones() {
        for status in [401, 403] {
            let mut browser = Browser::saved();
            assert_eq!(browser.post("/login", None, status), None);
            assert!(matches!(browser.login.state(), State::Suppressed(_)));
            assert_eq!(browser.login_page(), None);
        }
    }

    #[test]
    fn a_confirmed_manual_login_ends_suppression() {
        let mut browser = Browser::saved();
        browser.post("/login", None, 401);
        assert_eq!(browser.login_page(), None);
        assert!(browser.post("/login", Some("/"), 200).is_some());
        assert_eq!(browser.login_page(), Some(credentials()));
    }

    #[test]
    fn logging_out_is_respected() {
        for (redirect, status) in [(Some("/login"), 200), (None, 403)] {
            let mut browser = Browser::saved();
            assert_eq!(browser.post("/logout", redirect, status), None);
            browser.assert_suppressed(Suppression::LoggedOut);
        }
        // A logout that never gets an answer may still have reached the server.
        let mut browser = Browser::saved();
        browser.send("/logout");
        browser.end("/", LoadOutcome::Failed(LoadFailure::TimedOut));
        browser.assert_suppressed(Suppression::LoggedOut);
    }

    #[test]
    fn a_server_without_authentication_suppresses() {
        let mut browser = Browser::saved();
        assert_eq!(browser.get("/login", &["/settings/security"], 200), None);
        browser.assert_suppressed(Suppression::AuthenticationDisabled);

        let mut browser = Browser::saved();
        browser.get("/settings/security", &[], 200);
        assert_eq!(browser.login.state(), State::Armed);
    }

    #[test]
    fn a_changed_form_suppresses() {
        let mut browser = Browser::saved();
        assert!(browser.login_page().is_some());
        browser.login.form_missing();
        browser.assert_suppressed(Suppression::FormChanged);
    }

    #[test]
    fn only_a_complete_login_page_is_used() {
        let mut browser = Browser::saved();
        assert_eq!(browser.get("/login", &[], 503), None);
        assert_eq!(browser.get("/login/other", &[], 200), None);

        browser.start("/login");
        assert_eq!(browser.login.page_ready(), None, "not answered yet");
        browser.end("/login", LoadOutcome::Responded(Some(200)));
        browser.start("/projects");
        assert_eq!(browser.login.page_ready(), None, "already leaving");
    }

    #[test]
    fn interrupted_attempts_are_forgotten_and_not_repeated() {
        for outcome in [
            LoadOutcome::Cancelled,
            LoadOutcome::Failed(LoadFailure::Unreachable),
        ] {
            let mut browser = Browser::saved();
            assert!(browser.login_page().is_some());
            browser.send("/login");
            assert!(browser.login.candidate.is_some());
            assert_eq!(browser.end("/login", outcome), None);
            browser.assert_suppressed(Suppression::Aborted);
        }

        let mut browser = Browser::saved();
        assert!(browser.login_page().is_some());
        browser.get("/projects", &[], 200);
        browser.assert_suppressed(Suppression::Aborted);
    }

    #[test]
    fn an_interrupted_manual_login_only_drops_its_credentials() {
        let mut browser = Browser::saved();
        browser.send("/login");
        browser.end("/login", LoadOutcome::Cancelled);
        assert_eq!(browser.login.candidate, None);
        assert_eq!(browser.login.state(), State::Armed);
    }

    #[test]
    fn the_end_of_a_replaced_navigation_is_ignored() {
        let mut browser = Browser::saved();
        browser.start("/projects");
        browser.send("/login");
        let page = browser.url("/projects");
        let replaced = browser.login.ended(
            browser.origin.as_ref(),
            1,
            Some(&page),
            LoadOutcome::Cancelled,
        );
        assert_eq!(replaced, None);
        assert!(browser.login.candidate.is_some());
        let confirmed = browser.end("/", LoadOutcome::Responded(Some(200)));
        assert_eq!(confirmed.unwrap().credentials, Some(credentials()));
    }

    #[test]
    fn credentials_are_read_only_from_complete_login_fields() {
        let fields = [("_csrf", "x"), ("username", "a"), ("password", "b")];
        let credentials = Credentials::from_fields(fields).unwrap();
        assert_eq!(credentials.username, "a");
        assert_eq!(credentials.password, "b");
        assert_eq!(Credentials::from_fields([("username", "a")]), None);
        assert_eq!(format!("{credentials:?}"), "Credentials([redacted])");
    }

    #[test]
    fn the_script_embeds_credentials_as_plain_strings() {
        let origin = InstallOrigin::parse(HTTPS).unwrap();
        let script = submit_script(&origin, &credentials());
        assert!(script.contains(r#"location.origin !== "https://cc.example""#));
        assert!(script.contains(r#"= "pa\"ss</script>"#));
        assert!(script.contains("requestSubmit()"));
    }
}
