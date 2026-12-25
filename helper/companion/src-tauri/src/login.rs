//! Decides when a saved login may be submitted on CreatorCrate's login page, and when the
//! user may be offered to save one.
//!
//! Works only from what the native WebView reports about top-level navigations. The session
//! cookie is `HttpOnly` and never read: a login counts as successful when the submitted
//! form led to a page other than `/login`.
//!
//! One automatic attempt is allowed until the next confirmed login. Anything that casts
//! doubt on the attempt suppresses further ones, because repeating a wrong password would
//! lock the user out through the server's throttling. After the user has logged out, only
//! signing in by hand allows it again, even after a restart.
//!
//! What the user submits is kept only in memory, and only until the login has failed or the
//! user has answered whether to save it. A saved login isn't kept here at all. It is read
//! from the vault for each decision that needs it, see [`SavedLogin::take_vault_request`].

use std::fmt::Write;

use serde::Serialize;
use url::Url;

use crate::connection::LoadOutcome;
use crate::credentials::{Credentials, Wiped};
use crate::origin::InstallOrigin;
use crate::vault::{self, VaultError, VaultStatus};

const LOGIN: &str = "/login";
const LOGOUT: &str = "/logout";
/// Where a server without authentication redirects `/login`.
const SECURITY_SETTINGS: &str = "/settings/security";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suppression {
    /// Wrong credentials or throttling. The server answers 401 to both.
    Rejected,
    /// The server refused the form's CSRF token.
    InvalidForm,
    /// The page doesn't contain the login form Companion knows, or the user is using it.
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

/// What the user can be asked after signing in by hand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PendingSaveOffer {
    #[default]
    None,
    Save,
    /// A different login is saved for this server.
    Update,
}

/// The latest top-level navigation, including its redirects.
struct Navigation {
    id: u64,
    form: Option<Form>,
    via_login: bool,
    /// The submitted form was answered by going back to the login page, or by leaving the
    /// server.
    returned_to_login: bool,
    left_origin: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Login,
    Logout,
}

/// What the vault knows about the login of the configured server.
#[derive(Default)]
pub struct Knowledge {
    /// `None` if it couldn't be found out.
    pub exists: Option<bool>,
    pub status: Option<VaultStatus>,
    pub error: Option<VaultError>,
}

#[derive(Default)]
pub struct SavedLogin {
    state: State,
    /// The user logged out and hasn't signed in by hand since.
    paused: bool,
    navigation: Option<Navigation>,
    /// The login page has been answered but its form may not be parsed yet.
    page_pending: bool,
    /// The login page is shown and waits for the vault.
    page_waiting: bool,
    /// Submitted credentials whose login isn't confirmed yet.
    candidate: Option<Credentials>,
    /// Confirmed credentials that haven't been compared with the saved ones yet.
    confirmed: Option<Credentials>,
    offer: Option<(PendingSaveOffer, Credentials)>,
    /// How many offers there were, so that an answer can be told from one to an earlier offer.
    offers: u64,
    vault_wanted: bool,
    knowledge: Knowledge,
}

impl SavedLogin {
    pub fn new(paused: bool) -> Self {
        Self {
            state: if paused {
                State::Suppressed(Suppression::LoggedOut)
            } else {
                State::Armed
            },
            paused,
            ..Self::default()
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn knowledge(&self) -> &Knowledge {
        &self.knowledge
    }

    pub fn pending_offer(&self) -> PendingSaveOffer {
        self.offer.as_ref().map(|(kind, _)| *kind).unwrap_or_default()
    }

    /// Tells the current offer from earlier ones, or `None` without one.
    pub fn offer_number(&self) -> Option<u64> {
        self.offer.as_ref().map(|_| self.offers)
    }

    pub fn offered(&self) -> Option<&Credentials> {
        self.offer.as_ref().map(|(_, credentials)| credentials)
    }

    /// Whether credentials submitted to `url` may be read at all.
    pub fn may_capture(&self, origin: Option<&InstallOrigin>, url: &Url) -> bool {
        is_secure_login_page(origin, url)
    }

    /// The login form is being sent. `None` if it couldn't be read.
    ///
    /// WebKitGTK reports this before the navigation, WebView2 after it.
    pub fn captured(&mut self, credentials: Option<Credentials>) {
        self.candidate = credentials;
        self.withdraw_offer();
    }

    /// A navigation starts, or redirects if `id` is that of the latest one.
    pub fn requested(&mut self, origin: Option<&InstallOrigin>, id: u64, url: &Url) {
        self.leave_page();
        let navigation = match &mut self.navigation {
            Some(navigation) if navigation.id == id => navigation,
            latest => latest.insert(Navigation {
                id,
                form: None,
                via_login: false,
                returned_to_login: false,
                left_origin: false,
            }),
        };
        navigation.via_login |= url.path() == LOGIN;
        if navigation.form == Some(Form::Login) {
            navigation.returned_to_login |= url.path() == LOGIN;
            navigation.left_origin |= !origin.is_some_and(|origin| origin.is_origin_of(url));
            if navigation.returned_to_login || navigation.left_origin {
                self.candidate = None;
            }
        }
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
            self.paused = true;
            self.suppress(Suppression::LoggedOut);
        }
        self.withdraw_offer();
    }

    /// Returns whether this confirms that the user or Companion logged in.
    pub fn ended(
        &mut self,
        origin: Option<&InstallOrigin>,
        id: u64,
        url: Option<&Url>,
        outcome: LoadOutcome,
    ) -> bool {
        // The end of a navigation that a newer one replaced says nothing about the newer.
        let Some(navigation) = self.navigation.take_if(|navigation| navigation.id == id) else {
            return false;
        };
        let credentials = self.candidate.take();
        let attempting = self.state == State::Attempting;

        let LoadOutcome::Responded(status) = outcome else {
            if attempting {
                self.suppress(Suppression::Aborted);
            }
            return false;
        };
        let on_origin = |url: &&Url| {
            !navigation.left_origin && origin.is_some_and(|origin| origin.is_origin_of(url))
        };
        let Some(url) = url.filter(on_origin) else {
            if attempting || navigation.form == Some(Form::Login) {
                self.suppress(Suppression::WrongOrigin);
            }
            return false;
        };

        match navigation.form {
            Some(Form::Login) => match status {
                Some(401) => self.suppress(Suppression::Rejected),
                Some(403) => self.suppress(Suppression::InvalidForm),
                Some(200..=299) if navigation.returned_to_login && url.path() == SECURITY_SETTINGS => {
                    self.suppress(Suppression::AuthenticationDisabled);
                }
                Some(200..=299) if url.path() != LOGIN && !navigation.returned_to_login => {
                    self.confirm(credentials);
                    return true;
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
        false
    }

    /// The document of the latest navigation is complete. If it is the login page and an
    /// attempt is allowed, the vault is asked for the saved login.
    pub fn page_ready(&mut self) {
        let pending = std::mem::take(&mut self.page_pending);
        if pending && self.may_attempt() {
            self.page_waiting = true;
            self.vault_wanted = true;
        }
    }

    /// The login page is gone, or not shown to the user.
    pub fn leave_page(&mut self) {
        self.page_pending = false;
        self.page_waiting = false;
    }

    /// Asks for what [`Knowledge`] contains.
    pub fn want_vault(&mut self) {
        self.vault_wanted = true;
    }

    /// Whether the vault has to be read, once for each reason to do so. The caller passes the
    /// result to [`Self::vault_answered`].
    pub fn take_vault_request(&mut self) -> bool {
        std::mem::take(&mut self.vault_wanted)
    }

    /// `status` says whether a login could be saved now. Returns credentials at most once per
    /// login cycle, if the login page still waits for them; the caller has to submit them with
    /// [`submit_script`].
    pub fn vault_answered(
        &mut self,
        result: Result<Option<Credentials>, VaultError>,
        status: VaultStatus,
    ) -> Option<Credentials> {
        let available = status == VaultStatus::Available;
        self.knowledge = Knowledge {
            exists: match &result {
                Ok(Some(_)) | Err(VaultError::Corrupt) => Some(true),
                // Some storage hides its entries while it is locked.
                Ok(None) if available => Some(false),
                _ => None,
            },
            status: Some(status),
            error: result.as_ref().err().copied(),
        };
        let waiting = std::mem::take(&mut self.page_waiting);

        if let Some(confirmed) = self.confirmed.take() {
            let offer = match &result {
                Ok(Some(saved)) if saved.same_login(&confirmed) => PendingSaveOffer::None,
                Ok(Some(_)) | Err(VaultError::Corrupt) => PendingSaveOffer::Update,
                Ok(None) if available => PendingSaveOffer::Save,
                // It couldn't be saved. The next login by hand asks again.
                _ => PendingSaveOffer::None,
            };
            self.offer = (offer != PendingSaveOffer::None).then_some((offer, confirmed));
            self.offers += u64::from(self.offer.is_some());
        }

        let saved = result.ok().flatten()?;
        if !waiting || !self.may_attempt() {
            return None;
        }
        self.state = State::Attempting;
        Some(saved)
    }

    /// [`submit_script`] did not find the expected form and submitted nothing.
    pub fn form_missing(&mut self) {
        if self.state == State::Attempting {
            self.suppress(Suppression::FormChanged);
        }
    }

    /// The offered login is in the vault now.
    pub fn saved(&mut self) {
        self.withdraw_offer();
        self.paused = false;
        if self.state != State::Attempting {
            self.state = State::Armed;
        }
        self.knowledge = Knowledge {
            exists: Some(true),
            status: Some(VaultStatus::Available),
            error: None,
        };
    }

    /// The user wants the saved login deleted. Until [`Self::forgotten`] it could still be
    /// there, so it must not be used any more.
    pub fn forget(&mut self) {
        self.navigation = None;
        self.paused = true;
        self.suppress(Suppression::LoggedOut);
    }

    /// `paused` is what [`Self::is_paused`] said before [`Self::forget`].
    pub fn forgotten(&mut self, paused: bool) {
        self.paused = paused;
        self.knowledge = Knowledge {
            exists: Some(false),
            status: Some(VaultStatus::Available),
            error: None,
        };
    }

    pub fn vault_failed(&mut self, error: VaultError) {
        match error {
            VaultError::Locked => self.knowledge.status = Some(VaultStatus::Locked),
            VaultError::Unavailable => self.knowledge.status = Some(VaultStatus::Unavailable),
            _ => {}
        }
        self.knowledge.error = Some(error);
    }

    /// The user doesn't want to save the offered login.
    pub fn withdraw_offer(&mut self) {
        self.confirmed = None;
        self.offer = None;
    }

    /// Wipes everything that was submitted or is waiting for an answer.
    pub fn forget_transient(&mut self) {
        self.candidate = None;
        self.withdraw_offer();
        self.leave_page();
    }

    /// CreatorCrate is no longer shown. Whatever its last page was doing doesn't count.
    pub fn abandon(&mut self) {
        self.forget_transient();
        self.navigation = None;
        if self.state == State::Attempting {
            self.suppress(Suppression::Aborted);
        }
    }

    fn may_attempt(&self) -> bool {
        self.state == State::Armed && !self.paused
    }

    fn confirm(&mut self, credentials: Option<Credentials>) {
        self.state = State::Armed;
        self.paused = false;
        self.confirmed = credentials.filter(vault::accepts);
        self.vault_wanted |= self.confirmed.is_some();
    }

    fn suppress(&mut self, reason: Suppression) {
        self.state = State::Suppressed(reason);
        self.forget_transient();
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
/// using `location` because pages can't replace that object. Reading the vault can take a
/// moment, so it leaves a form alone in which the user has begun to type. A form that the
/// browser wouldn't send is left empty again.
pub fn submit_script(origin: &InstallOrigin, credentials: &Credentials) -> Wiped<String> {
    let values = [credentials.username(), credentials.password()];
    let origin = serde_json::Value::from(origin.to_string()).to_string();
    let length = values.iter().map(|value| value.len()).sum();
    let mut script = Wiped::new(String::with_capacity(script_capacity(origin.len(), length)));
    let _ = write!(script, "((origin, user, pass) => {{{SUBMIT}}})({origin}");
    for value in values {
        script.push(',');
        push_json(&mut script, value);
    }
    script.push(')');
    script
}

/// The script must not grow while it contains a password, because that would leave a copy
/// behind. A string turns a byte into six at most.
const fn script_capacity(origin: usize, credentials: usize) -> usize {
    SUBMIT.len() + origin + 6 * credentials + 64
}

const SUBMIT: &str = r#"
  if (location.origin !== origin || location.pathname !== '/login') return false;
  const forms = document.querySelectorAll('form.project-form[action="/login"][method="post"]');
  if (forms.length !== 1) return false;
  const [form] = forms;
  const fields = [...form.elements].filter((field) => field.name);
  const named = (name) => fields.filter((field) => field.name === name);
  const username = named('username');
  const password = named('password');
  const csrf = named('_csrf');
  const next = named('next');
  if (username.length !== 1 || username[0].id !== 'username' || username[0].type !== 'text'
    || password.length !== 1 || password[0].id !== 'password' || password[0].type !== 'password'
    || csrf.length !== 1 || csrf[0].type !== 'hidden' || !csrf[0].value
    || next.length > 1 || fields.length !== 3 + next.length) return false;
  if (password[0].value || username[0].value !== username[0].defaultValue) return false;
  username[0].value = user;
  password[0].value = pass;
  if (!user || !pass || username[0].value !== user || password[0].value !== pass
    || !form.checkValidity()) {
    username[0].value = username[0].defaultValue;
    password[0].value = '';
    return false;
  }
  form.requestSubmit();
  return true;
"#;

/// Appends `value` as a JavaScript string.
fn push_json(script: &mut String, value: &str) {
    script.push('"');
    for character in value.chars() {
        match character {
            '"' | '\\' => {
                script.push('\\');
                script.push(character);
            }
            // The last two end a line in older versions of JavaScript.
            '\0'..='\x1f' | '\x7f' | '\u{2028}' | '\u{2029}' => {
                let _ = write!(script, "\\u{:04x}", u32::from(character));
            }
            _ => script.push(character),
        }
    }
    script.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::LoadFailure;

    const HTTPS: &str = "https://cc.example";

    fn credentials() -> Credentials {
        Credentials::new("someone", "pa\"ss</script>\\\u{2028}")
    }

    fn changed() -> Credentials {
        Credentials::new("someone", "changed")
    }

    /// Replays navigations the way the platform modules report them.
    struct Browser {
        login: SavedLogin,
        origin: Option<InstallOrigin>,
        id: u64,
        vault: Result<Option<Credentials>, VaultError>,
        status: VaultStatus,
        reads: usize,
    }

    impl Browser {
        fn new(origin: &str, saved: Option<Credentials>) -> Self {
            Self {
                login: SavedLogin::new(false),
                origin: Some(InstallOrigin::parse(origin).unwrap()),
                id: 0,
                vault: Ok(saved),
                status: VaultStatus::Available,
                reads: 0,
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

        fn request(&mut self, path: &str) {
            let url = self.url(path);
            self.login.requested(self.origin.as_ref(), self.id, &url);
        }

        fn start(&mut self, path: &str) {
            self.id += 1;
            self.request(path);
        }

        fn end(&mut self, path: &str, outcome: LoadOutcome) -> bool {
            let url = self.url(path);
            self.login
                .ended(self.origin.as_ref(), self.id, Some(&url), outcome)
        }

        /// Reads the vault if that is wanted, and returns the credentials to submit.
        fn answer(&mut self) -> Option<Credentials> {
            if !self.login.take_vault_request() {
                return None;
            }
            self.reads += 1;
            self.login.vault_answered(self.vault.clone(), self.status)
        }

        fn ready(&mut self) -> Option<Credentials> {
            self.login.page_ready();
            self.answer()
        }

        /// Follows `path` through its redirects and returns the credentials to submit.
        fn get(&mut self, path: &str, redirects: &[&str], status: u16) -> Option<Credentials> {
            self.start(path);
            for redirect in redirects {
                self.request(redirect);
            }
            let last = redirects.last().unwrap_or(&path);
            let confirmed = self.end(last, LoadOutcome::Responded(Some(status)));
            assert!(!confirmed, "a GET never confirms a login");
            self.ready()
        }

        fn send(&mut self, form: &str, credentials: &Credentials) {
            self.start(form);
            let url = self.url(form);
            self.login.submitted(self.origin.as_ref(), &url);
            if self.login.may_capture(self.origin.as_ref(), &url) {
                self.login.captured(Some(credentials.clone()));
            }
        }

        fn post_as(
            &mut self,
            credentials: &Credentials,
            form: &str,
            redirects: &[&str],
            status: u16,
        ) -> bool {
            self.send(form, credentials);
            for redirect in redirects {
                self.request(redirect);
            }
            let last = redirects.last().unwrap_or(&form);
            let confirmed = self.end(last, LoadOutcome::Responded(Some(status)));
            assert_eq!(self.ready(), None);
            confirmed
        }

        fn post(&mut self, form: &str, redirects: &[&str], status: u16) -> bool {
            self.post_as(&credentials(), form, redirects, status)
        }

        /// The page an expired session leads to.
        fn login_page(&mut self) -> Option<Credentials> {
            self.get("/projects", &["/login?next=%2Fprojects"], 200)
        }

        fn holds_nothing(&self) -> bool {
            let login = &self.login;
            login.candidate.is_none() && login.confirmed.is_none() && login.offer.is_none()
        }

        #[track_caller]
        fn assert_suppressed(&mut self, reason: Suppression) {
            assert_eq!(self.login.state(), State::Suppressed(reason));
            assert!(self.holds_nothing());
            let reads = self.reads;
            for _ in 0..3 {
                assert_eq!(self.login_page(), None, "no retry after {reason:?}");
            }
            assert_eq!(self.reads, reads, "the vault isn't even asked");
        }
    }

    #[test]
    fn a_confirmed_attempt_allows_one_in_the_next_cycle() {
        let mut browser = Browser::saved();
        for _ in 0..2 {
            assert_eq!(browser.login_page(), Some(credentials()));
            assert_eq!(browser.login.state(), State::Attempting);
            assert!(browser.post("/login", &["/projects"], 200));
            assert_eq!(browser.login.state(), State::Armed);
            assert_eq!(browser.login.pending_offer(), PendingSaveOffer::None);
            assert!(browser.holds_nothing());
        }
    }

    #[test]
    fn a_first_login_by_hand_is_offered_only_after_it_succeeded() {
        let mut browser = Browser::new(HTTPS, None);
        assert_eq!(browser.login_page(), None);
        browser.send("/login", &credentials());
        assert_eq!(browser.login.candidate, Some(credentials()));
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::None);
        browser.request("/");
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::None, "not shown yet");
        assert!(browser.end("/", LoadOutcome::Responded(Some(200))));
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::None, "not compared yet");
        assert_eq!(browser.answer(), None);
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::Save);
        assert_eq!(browser.login.offered(), Some(&credentials()));
        // It stays while the user looks around.
        browser.get("/projects", &[], 200);
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::Save);

        browser.login.saved();
        assert!(browser.holds_nothing());
        assert_eq!(browser.login.knowledge().exists, Some(true));
    }

    #[test]
    fn a_dismissed_offer_is_gone_until_the_next_login_by_hand() {
        let mut browser = Browser::new(HTTPS, None);
        browser.post("/login", &["/"], 200);
        browser.login.withdraw_offer();
        assert!(browser.holds_nothing());
        browser.get("/", &[], 200);
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::None);
        browser.post("/login", &["/"], 200);
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::Save);
    }

    #[test]
    fn a_different_login_is_offered_as_an_update() {
        for different in [changed(), Credentials::new("other", credentials().password())] {
            let mut browser = Browser::saved();
            assert!(browser.post_as(&different, "/login", &["/"], 200));
            assert_eq!(browser.login.pending_offer(), PendingSaveOffer::Update);
            assert_eq!(browser.login.offered(), Some(&different));
        }
        // An entry that can't be read has to be replaced as well.
        let mut browser = Browser::new(HTTPS, None);
        browser.vault = Err(VaultError::Corrupt);
        assert_eq!(browser.login_page(), None);
        browser.post("/login", &["/"], 200);
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::Update);
    }

    #[test]
    fn the_same_login_is_not_offered_again() {
        for same in [
            credentials(),
            Credentials::new(" Someone", credentials().password()),
        ] {
            let mut browser = Browser::saved();
            browser.post("/logout", &["/login"], 200);
            assert!(browser.login.is_paused());
            assert!(browser.post_as(&same, "/login", &["/"], 200));
            assert_eq!(browser.login.pending_offer(), PendingSaveOffer::None);
            assert!(browser.holds_nothing() && !browser.login.is_paused());
            assert_eq!(browser.login_page(), Some(credentials()));
        }
    }

    #[test]
    fn a_login_that_cannot_be_saved_is_not_offered() {
        for (vault, status) in [
            (Err(VaultError::Locked), VaultStatus::Locked),
            (Ok(None), VaultStatus::Locked),
            (Err(VaultError::Unavailable), VaultStatus::Unavailable),
            (Err(VaultError::Failed), VaultStatus::Available),
        ] {
            let mut browser = Browser::new(HTTPS, None);
            (browser.vault, browser.status) = (vault.clone(), status);
            for _ in 0..3 {
                assert_eq!(browser.login_page(), None);
                assert_eq!(browser.login.state(), State::Armed);
                assert!(browser.post("/login", &["/"], 200), "signing in by hand still works");
                assert!(browser.holds_nothing());
            }
            // Once for each page and each login, without trying again.
            assert_eq!(browser.reads, 6);
            assert_eq!(browser.login.knowledge().status, Some(status));
            assert_eq!(browser.login.knowledge().exists, None);
            assert_eq!(browser.login.knowledge().error, vault.err());

            // The user has unlocked it.
            (browser.vault, browser.status) = (Ok(None), VaultStatus::Available);
            browser.post("/login", &["/"], 200);
            assert_eq!(browser.login.pending_offer(), PendingSaveOffer::Save);
        }
        let mut browser = Browser::new(HTTPS, None);
        let long = Credentials::new("someone", "x".repeat(5000));
        assert!(browser.post_as(&long, "/login", &["/"], 200));
        assert!(browser.holds_nothing());
    }

    #[test]
    fn the_vault_may_answer_after_the_user_has_moved_on() {
        let mut browser = Browser::saved();
        browser.start("/login");
        browser.end("/login", LoadOutcome::Responded(Some(200)));
        browser.login.page_ready();
        // The user signs in before the answer.
        browser.send("/login", &credentials());
        assert_eq!(browser.answer(), None);
        assert_eq!(browser.login.state(), State::Armed);
        assert!(browser.end("/login/done", LoadOutcome::Responded(Some(200))));

        browser.start("/login");
        browser.end("/login", LoadOutcome::Responded(Some(200)));
        browser.login.page_ready();
        browser.login.abandon();
        assert_eq!(browser.answer(), None, "in recovery");
        assert_eq!(browser.login.state(), State::Armed);
    }

    #[test]
    fn a_login_may_return_to_the_security_settings() {
        let mut browser = Browser::saved();
        assert!(browser.login_page().is_some());
        assert!(browser.post("/login", &["/settings/security"], 200));
        assert_eq!(browser.login.state(), State::Armed);
    }

    #[test]
    fn plain_http_is_never_eligible() {
        let mut browser = Browser::new("http://cc.example", Some(credentials()));
        assert_eq!(browser.login_page(), None);
        assert!(browser.post("/login", &["/"], 200), "signing in by hand still works");
        assert_eq!(browser.login.state(), State::Armed);
        assert!(browser.holds_nothing());
        assert_eq!(browser.reads, 0);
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
            assert!(!browser.post(other, &["https://evil.example/"], 200));
            assert_eq!(browser.login.state(), State::Armed);
            assert!(browser.holds_nothing());
        }
        assert_eq!(browser.reads, 0);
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
        assert_eq!(browser.ready(), None);
    }

    #[test]
    fn refused_logins_are_neither_repeated_nor_offered() {
        use Suppression::*;
        let cases: [(&[&str], u16, Suppression); 11] = [
            // Wrong credentials and throttling look the same.
            (&[], 401, Rejected),
            (&[], 403, InvalidForm),
            (&[], 200, Unconfirmed),
            (&[], 500, Unconfirmed),
            (&["/login"], 200, Unconfirmed),
            (&["/projects"], 500, Unconfirmed),
            (&["/login", "/settings/security"], 200, AuthenticationDisabled),
            (&["/login", "/projects"], 200, Unconfirmed),
            (&["https://evil.example/"], 200, WrongOrigin),
            (&["http://cc.example/"], 200, WrongOrigin),
            (&["https://evil.example/", "/projects"], 200, WrongOrigin),
        ];
        for (redirects, status, reason) in cases {
            let mut browser = Browser::saved();
            assert!(browser.login_page().is_some());
            assert!(!browser.post("/login", redirects, status));
            browser.assert_suppressed(reason);

            // By hand, with and without a saved login.
            for saved in [None, Some(credentials())] {
                let mut browser = Browser::new(HTTPS, saved);
                assert!(!browser.post_as(&changed(), "/login", redirects, status));
                browser.assert_suppressed(reason);
                assert_eq!(browser.reads, 0);
            }
        }
    }

    #[test]
    fn credentials_are_dropped_as_soon_as_a_redirect_shows_the_failure() {
        for redirect in ["/login", "https://evil.example/", "http://cc.example/"] {
            let mut browser = Browser::new(HTTPS, None);
            browser.send("/login", &credentials());
            browser.request(redirect);
            assert!(browser.holds_nothing(), "{redirect}");
        }
    }

    #[test]
    fn a_new_login_withdraws_the_offer_of_the_last_one() {
        let mut browser = Browser::new(HTTPS, None);
        browser.post("/login", &["/"], 200);
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::Save);
        browser.post_as(&changed(), "/login", &[], 401);
        browser.assert_suppressed(Suppression::Rejected);

        // One whose form couldn't be read must not be taken for the one before it.
        let mut browser = Browser::new(HTTPS, None);
        browser.send("/login", &credentials());
        browser.send("/login", &changed());
        browser.login.captured(None);
        assert!(browser.end("/", LoadOutcome::Responded(Some(200))));
        assert_eq!(browser.answer(), None);
        assert!(browser.holds_nothing());
    }

    #[test]
    fn a_confirmed_manual_login_ends_suppression() {
        let mut browser = Browser::saved();
        browser.post("/login", &[], 401);
        assert_eq!(browser.login_page(), None);
        assert!(browser.post("/login", &["/"], 200));
        assert_eq!(browser.login_page(), Some(credentials()));
    }

    #[test]
    fn logging_out_is_respected() {
        let answers: [(&[&str], u16); 2] = [(&["/login"], 200), (&[], 403)];
        for (redirects, status) in answers {
            let mut browser = Browser::saved();
            assert!(!browser.post("/logout", redirects, status));
            browser.assert_suppressed(Suppression::LoggedOut);
            assert!(browser.login.is_paused());
        }
        // A logout that never gets an answer may still have reached the server.
        let mut browser = Browser::saved();
        browser.send("/logout", &credentials());
        assert!(browser.login.is_paused(), "already when it is sent");
        browser.end("/", LoadOutcome::Failed(LoadFailure::TimedOut));
        browser.assert_suppressed(Suppression::LoggedOut);

        // The pending offer belonged to the session that ended.
        let mut browser = Browser::new(HTTPS, None);
        browser.post("/login", &["/"], 200);
        browser.post("/logout", &["/login"], 200);
        assert!(browser.holds_nothing());
    }

    #[test]
    fn a_logout_outlasts_a_restart_and_failed_logins() {
        let mut browser = Browser::saved();
        browser.login = SavedLogin::new(true);
        browser.assert_suppressed(Suppression::LoggedOut);
        browser.post("/login", &[], 401);
        assert!(browser.login.is_paused());
        browser.login.abandon();
        assert!(browser.login.is_paused());
        assert!(browser.post("/login", &["/"], 200));
        assert!(!browser.login.is_paused());
        assert_eq!(browser.login_page(), Some(credentials()));
    }

    #[test]
    fn a_login_to_be_forgotten_is_not_used_again() {
        let mut browser = Browser::saved();
        assert!(browser.login_page().is_some());
        browser.send("/login", &credentials());
        browser.login.forget();
        assert!(browser.holds_nothing() && browser.login.is_paused());
        browser.end("/", LoadOutcome::Responded(Some(200)));
        assert!(browser.login.is_paused(), "the attempt was not a login by hand");
        browser.login.vault_failed(VaultError::Locked);
        assert_eq!(browser.login_page(), None);
        assert_eq!(browser.login.knowledge().status, Some(VaultStatus::Locked));

        browser.login.forgotten(false);
        assert_eq!(browser.login.knowledge().exists, Some(false));
        assert!(!browser.login.is_paused());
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
        assert_eq!(browser.ready(), None, "not answered yet");
        browser.end("/login", LoadOutcome::Responded(Some(200)));
        browser.start("/projects");
        assert_eq!(browser.ready(), None, "already leaving");
        assert_eq!(browser.reads, 0);
    }

    #[test]
    fn interrupted_attempts_are_forgotten_and_not_repeated() {
        for outcome in [
            LoadOutcome::Cancelled,
            LoadOutcome::Failed(LoadFailure::Unreachable),
        ] {
            let mut browser = Browser::saved();
            assert!(browser.login_page().is_some());
            browser.send("/login", &credentials());
            assert!(browser.login.candidate.is_some());
            assert!(!browser.end("/login", outcome));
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
        browser.send("/login", &credentials());
        browser.end("/login", LoadOutcome::Cancelled);
        assert!(browser.holds_nothing());
        assert_eq!(browser.login.state(), State::Armed);
    }

    #[test]
    fn leaving_creatorcrate_ends_whatever_was_going_on() {
        let mut browser = Browser::saved();
        browser.send("/login", &changed());
        browser.login.abandon();
        assert!(browser.holds_nothing());
        assert!(!browser.end("/", LoadOutcome::Responded(Some(200))), "too late");
        assert_eq!(browser.ready(), None);
        assert_eq!(browser.login.state(), State::Armed);

        browser.post_as(&changed(), "/login", &["/"], 200);
        assert_eq!(browser.login.pending_offer(), PendingSaveOffer::Update);
        browser.login.abandon();
        assert!(browser.holds_nothing());

        assert!(browser.login_page().is_some());
        browser.login.abandon();
        browser.assert_suppressed(Suppression::Aborted);
    }

    #[test]
    fn the_end_of_a_replaced_navigation_is_ignored() {
        let mut browser = Browser::new(HTTPS, None);
        browser.start("/projects");
        browser.send("/login", &credentials());
        let page = browser.url("/projects");
        let replaced = browser.login.ended(
            browser.origin.as_ref(),
            1,
            Some(&page),
            LoadOutcome::Cancelled,
        );
        assert!(!replaced);
        assert!(browser.login.candidate.is_some());
        assert!(browser.end("/", LoadOutcome::Responded(Some(200))));
        browser.answer();
        assert_eq!(browser.login.offered(), Some(&credentials()));
    }

    /// WebKitGTK reports the form before the navigation that sends it.
    #[test]
    fn a_form_may_be_reported_before_its_navigation() {
        let mut browser = Browser::new(HTTPS, None);
        browser.login_page();
        browser.login.captured(Some(credentials()));
        browser.start("/login");
        let target = browser.url("/login");
        browser.login.submitted(browser.origin.as_ref(), &target);
        browser.request("/projects");
        assert!(browser.end("/projects", LoadOutcome::Responded(Some(200))));
        browser.ready();
        assert_eq!(browser.login.offered(), Some(&credentials()));
    }

    #[test]
    fn the_script_embeds_credentials_as_plain_strings_without_growing() {
        let origin = InstallOrigin::parse(HTTPS).unwrap();
        let script = submit_script(&origin, &credentials());
        assert!(script.ends_with(
            r#"})("https://cc.example","someone","pa\"ss</script>\\\u2028")"#
        ));
        assert!(script.contains("requestSubmit()"));
        for character in ['\0', '\n', '"', '\u{2029}', '\u{1F408}', 'é'] {
            let text = character.to_string().repeat(600);
            let mut json = String::new();
            push_json(&mut json, &text);
            assert_eq!(serde_json::from_str::<String>(&json).unwrap(), text);
            let script = submit_script(&origin, &Credentials::new(&*text, &*text));
            assert!(script.len() <= script_capacity(HTTPS.len() + 2, 2 * text.len()));
            assert_eq!(script.capacity(), script_capacity(HTTPS.len() + 2, 2 * text.len()));
        }
    }

    #[test]
    fn nothing_about_the_state_shows_a_login() {
        let mut browser = Browser::new(HTTPS, None);
        browser.post("/login", &["/"], 200);
        let offer = serde_json::to_string(&browser.login.pending_offer()).unwrap();
        assert_eq!(offer, r#""save""#);
        assert!(!format!("{:?}", browser.login.offered()).contains("someone"));
    }
}
