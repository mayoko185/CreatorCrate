use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use tauri::Url;
use tauri::async_runtime::block_on;

use super::*;
use crate::activation::Activations;
use crate::config::Loaded;
use crate::connection::{LoadFailure, LoadOutcome};
use crate::guard::MAIN;
use crate::login::{State as LoginState, Suppression};
use crate::paths::Paths;
use crate::reset::{self, Leftover, VaultTarget};
use crate::shell::{ConnectError, Ended};
use crate::test_dir::TempDir;
use crate::vault::fake::FakeStore;
use crate::vault::{CredentialStore, Payload, Vault, VaultKey};

const HTTPS: &str = "https://cc.example";
/// Nothing else in the tests contains these.
const USERNAME: &str = "quietly-owned-username";
const PASSWORD: &str = "quietly-owned-password";

fn login() -> Credentials {
    Credentials::new(USERNAME, PASSWORD)
}

fn origin(value: &str) -> InstallOrigin {
    InstallOrigin::parse(value).unwrap()
}

/// What a click in the page leads to, for whatever is offered at that moment.
impl Shell {
    fn saved_login_snapshot(&self) -> SavedLoginSnapshot {
        self.state().snapshot()
    }

    fn click(&self, action: SavedLoginAction) -> Result<SavedLoginSnapshot, SavedLoginError> {
        self.perform(&self.answer(action)?)?;
        Ok(self.saved_login_snapshot())
    }

    fn accept_pending_save(&self) -> Result<SavedLoginSnapshot, SavedLoginError> {
        let seen = self.saved_login_snapshot().pending_offer;
        self.click(SavedLoginAction::Accept(seen))
    }

    fn dismiss_pending_save(&self) -> SavedLoginSnapshot {
        let seen = self.saved_login_snapshot().pending_offer;
        self.click(SavedLoginAction::Dismiss(seen)).unwrap()
    }

    fn forget_saved_login(&self) -> Result<SavedLoginSnapshot, SavedLoginError> {
        self.click(SavedLoginAction::Forget)
    }
}

/// Companion as far as it can run without windows. Reports navigations like `MainObserver`.
struct Companion {
    shell: Shell,
    paths: Paths,
    store: FakeStore,
    navigation: u64,
    /// The one that everything happens in.
    window: &'static str,
}

impl Companion {
    fn new(dir: &TempDir, address: &str) -> Self {
        let store = FakeStore::default();
        let companion = Self::launch(dir.paths(), store);
        companion.shell.save_origin(origin(address)).unwrap();
        companion.connected()
    }

    /// Like starting it again with the same files and the same vault.
    fn relaunch(self) -> Self {
        Self::launch(self.paths, self.store)
    }

    fn launch(paths: Paths, store: FakeStore) -> Self {
        paths.create().unwrap();
        Self {
            shell: Shell::new(paths.clone(), Vault::new(store.clone())),
            paths,
            store,
            navigation: 0,
            window: MAIN,
        }
    }

    fn connected(self) -> Self {
        let attempt = self.shell.begin_connecting().unwrap();
        assert!(self.shell.end_connecting(attempt.id, Ok(())));
        self
    }

    fn url(path: &str) -> Url {
        origin(HTTPS).url().join(path).unwrap()
    }

    /// Does what the application does whenever the vault is wanted.
    fn answer(&self, wanted: bool) -> Option<Credentials> {
        let (window, credentials) = wanted.then(|| self.shell.read_vault()).flatten()?;
        assert_eq!(window, self.window);
        Some(credentials)
    }

    fn request(&mut self, url: &Url) {
        let (id, window) = (self.navigation, self.window);
        self.shell.update_login(|login, origin| login.requested(window, origin, id, url));
    }

    fn end(&mut self, url: &Url, outcome: LoadOutcome) -> bool {
        let (id, window) = (self.navigation, self.window);
        let (confirmed, wanted) = self
            .shell
            .update_login(|login, origin| login.ended(window, origin, id, Some(url), outcome));
        self.answer(wanted);
        self.shell.load_ended(window, Some(url), outcome);
        confirmed
    }

    fn get(&mut self, path: &str) -> Option<Credentials> {
        self.navigation += 1;
        let url = Self::url(path);
        self.request(&url);
        self.end(&url, LoadOutcome::Responded(Some(200)));
        self.answer(self.shell.page_ready(self.window))
    }

    fn submit(&mut self, form: &str, credentials: &Credentials) {
        self.navigation += 1;
        let url = Self::url(form);
        self.request(&url);
        let readable = self.shell.may_capture(&url);
        let window = self.window;
        self.shell.update_login(|login, origin| login.submitted(window, origin, &url));
        if readable {
            let credentials = Some(credentials.clone());
            self.shell.update_login(|login, _| login.captured(window, credentials));
        }
    }

    fn sign_in(&mut self, credentials: &Credentials) -> bool {
        self.submit("/login", credentials);
        let page = Self::url("/projects");
        self.request(&page);
        self.end(&page, LoadOutcome::Responded(Some(200)))
    }

    fn sign_out(&mut self) {
        self.submit("/logout", &login());
        let page = Self::url("/login");
        self.request(&page);
        self.end(&page, LoadOutcome::Responded(Some(200)));
        assert_eq!(self.answer(self.shell.page_ready(self.window)), None);
    }

    fn save(&mut self) {
        assert!(self.sign_in(&login()));
        self.shell.accept_pending_save().unwrap();
    }

    fn config(&self) -> Config {
        match config::load(&self.paths.config_file()) {
            Loaded::Configured(config) => config,
            other => panic!("{other:?}"),
        }
    }

    fn snapshot(&self) -> SavedLoginSnapshot {
        self.shell.saved_login_snapshot()
    }

    fn offer(&self) -> PendingSaveOffer {
        self.snapshot().pending_offer
    }
}

#[test]
fn a_login_reaches_the_vault_only_when_the_user_agrees() {
    let dir = TempDir::new("login-save");
    let mut app = Companion::new(&dir, HTTPS);
    assert_eq!(app.get("/login"), None);
    app.submit("/login", &login());
    assert_eq!(app.offer(), PendingSaveOffer::None);
    let page = Companion::url("/projects");
    app.request(&page);
    assert!(app.end(&page, LoadOutcome::Responded(Some(200))));
    assert_eq!(app.offer(), PendingSaveOffer::Save);
    assert!(!app.store.take_calls().contains(&"save"));
    assert_eq!(app.store.origins(), [""; 0]);

    let snapshot = app.shell.accept_pending_save().unwrap();
    assert_eq!(
        snapshot,
        SavedLoginSnapshot {
            https_eligible: true,
            has_saved_login: true,
            pending_offer: PendingSaveOffer::None,
            auto_login_paused: false,
            vault_status: Some(VaultStatus::Available),
            last_error: None,
        }
    );
    assert_eq!(app.store.origins(), [HTTPS]);
    assert_eq!(app.config().saved_logins, [origin(HTTPS)]);
    assert_eq!(app.shell.accept_pending_save(), Err(SavedLoginError::NothingPending));

    // It is used after a restart.
    let mut app = app.relaunch().connected();
    assert_eq!(app.get("/login"), Some(login()));
    assert_eq!(app.shell.attempt_origin(MAIN), Some(origin(HTTPS)));
    assert!(app.sign_in(&login()));
    assert_eq!(app.offer(), PendingSaveOffer::None);
}

#[test]
fn a_dismissed_login_is_never_written() {
    let dir = TempDir::new("login-dismiss");
    let mut app = Companion::new(&dir, HTTPS);
    app.sign_in(&login());
    assert_eq!(app.shell.dismiss_pending_save().pending_offer, PendingSaveOffer::None);
    assert_eq!(app.shell.accept_pending_save(), Err(SavedLoginError::NothingPending));
    assert_eq!(app.store.take_calls(), ["load"]);
    assert!(app.config().saved_logins.is_empty());
}

#[test]
fn a_changed_password_replaces_the_old_one_only_when_the_user_agrees() {
    let dir = TempDir::new("login-update");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    let changed = Credentials::new(USERNAME, "changed");
    app.sign_in(&changed);
    assert_eq!(app.offer(), PendingSaveOffer::Update);
    assert_eq!(app.get("/login"), Some(login()));
    app.sign_in(&changed);
    app.shell.accept_pending_save().unwrap();
    assert_eq!(app.get("/login"), Some(changed));
}

#[test]
fn http_never_touches_the_vault() {
    let dir = TempDir::new("login-http");
    let mut app = Companion::new(&dir, "http://cc.example");
    let page = Url::parse("http://cc.example/login").unwrap();
    assert!(!app.shell.may_capture(&page));
    app.navigation += 1;
    app.request(&page);
    app.end(&page, LoadOutcome::Responded(Some(200)));
    assert!(!app.shell.page_ready(MAIN));
    assert!(app.shell.read_vault().is_none());
    assert_eq!(app.shell.accept_pending_save(), Err(SavedLoginError::NothingPending));
    let snapshot = app.shell.forget_saved_login().unwrap();
    assert!(!snapshot.https_eligible && !snapshot.has_saved_login);
    app.shell.begin_reset(&Activations::default()).unwrap();
    assert_eq!(app.shell.remove_saved_logins(), Ok(()));
    assert_eq!(app.store.take_calls(), [""; 0]);
}

#[test]
fn a_logout_lasts_until_the_next_login_by_hand_even_across_restarts() {
    let dir = TempDir::new("login-logout");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    app.submit("/logout", &login());
    assert!(app.config().auto_login_paused, "recorded before the server answers");

    for _ in 0..2 {
        app = app.relaunch().connected();
        assert!(app.snapshot().auto_login_paused && app.snapshot().has_saved_login);
        assert_eq!(app.get("/login"), None);
        app.submit("/login", &login());
        app.end(&Companion::url("/login"), LoadOutcome::Responded(Some(401)));
        assert!(app.config().auto_login_paused);
    }

    assert!(app.sign_in(&login()));
    assert_eq!(app.offer(), PendingSaveOffer::None, "it is saved already");
    assert!(!app.config().auto_login_paused);
    let mut app = app.relaunch().connected();
    assert_eq!(app.get("/login"), Some(login()));
}

#[test]
fn a_page_that_arrives_after_the_time_limit_signs_nobody_in() {
    let dir = TempDir::new("login-late");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    app.store.take_calls();
    for failure in [LoadFailure::TimedOut, LoadFailure::Unreachable] {
        // Before the server has answered, and after it has but before the page is complete.
        for answered in [false, true] {
            let attempt = app.shell.begin_connecting().unwrap();
            app.navigation += 1;
            let page = Companion::url("/login");
            app.request(&page);
            if answered {
                app.end(&page, LoadOutcome::Responded(Some(200)));
            }
            assert!(app.shell.end_connecting(attempt.id, Err(failure)));
            app.end(&page, LoadOutcome::Responded(Some(200)));
            assert!(!app.shell.page_ready(MAIN));
            // The hidden page may even go on by itself.
            assert_eq!(app.get("/login"), None);
            assert!(!app.shell.may_capture(&page));
            assert_eq!(app.shell.attempt_origin(MAIN), None);
        }
    }
    assert_eq!(app.store.take_calls(), [""; 0]);

    // The page of the next attempt counts again.
    let mut app = app.connected();
    assert_eq!(app.get("/login"), Some(login()));
}

#[test]
fn an_answer_of_the_vault_that_comes_too_late_signs_nobody_in() {
    let dir = TempDir::new("login-late-vault");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    let page = Companion::url("/login");
    let waiting = |app: &mut Companion| {
        app.navigation += 1;
        app.request(&page);
        app.end(&page, LoadOutcome::Responded(Some(200)));
        assert!(app.shell.page_ready(MAIN));
    };
    waiting(&mut app);
    let failed = LoadOutcome::Failed(LoadFailure::Offline);
    app.navigation += 1;
    app.request(&page);
    assert!(app.shell.load_ended(MAIN, Some(&page), failed));
    assert_eq!(app.shell.read_vault(), None);

    let mut app = app.connected();
    waiting(&mut app);
    app.shell.begin_reset(&Activations::default()).unwrap();
    assert_eq!(app.shell.read_vault(), None);
    assert_eq!(app.shell.attempt_origin(MAIN), None);
}

#[test]
fn recovery_and_another_server_wipe_what_was_submitted() {
    let dir = TempDir::new("login-recovery");
    let mut app = Companion::new(&dir, HTTPS);
    let holds_nothing = |app: &Companion| {
        app.shell.state().login.offered().is_none() && app.offer() == PendingSaveOffer::None
    };
    app.sign_in(&login());
    assert!(!holds_nothing(&app));
    let failed = LoadOutcome::Failed(LoadFailure::Offline);
    assert!(app.shell.load_ended(MAIN, None, failed));
    assert!(holds_nothing(&app));

    let mut app = app.connected();
    app.sign_in(&login());
    app.shell.save_origin(origin("https://other.example")).unwrap();
    assert!(holds_nothing(&app));

    let mut app = Companion::new(&dir, HTTPS);
    app.sign_in(&login());
    app.shell.begin_reset(&Activations::default()).unwrap();
    assert!(holds_nothing(&app));
    assert_eq!(app.snapshot(), SavedLoginSnapshot::default());
    assert_eq!(app.shell.accept_pending_save(), Err(SavedLoginError::NothingPending));
}

#[test]
fn without_a_usable_vault_signing_in_by_hand_still_works() {
    for (status, error) in [
        (VaultStatus::Locked, VaultError::Locked),
        (VaultStatus::Unavailable, VaultError::Unavailable),
    ] {
        let dir = TempDir::new("login-no-vault");
        let mut app = Companion::new(&dir, HTTPS);
        app.save();
        app.store.set_status(status);
        app.store.take_calls();
        for _ in 0..3 {
            assert_eq!(app.get("/login"), None);
            assert_eq!(app.store.take_calls(), ["load"], "one try for each page");
            assert!(app.sign_in(&login()));
            assert_eq!(app.store.take_calls(), ["load"]);
            let snapshot = app.snapshot();
            assert_eq!(snapshot.vault_status, Some(status));
            assert_eq!(snapshot.last_error, Some(error.message()));
            assert_eq!(snapshot.pending_offer, PendingSaveOffer::None);
            assert!(snapshot.has_saved_login, "as far as Companion knows");
        }
        app.store.set_status(VaultStatus::Available);
        assert_eq!(app.get("/login"), Some(login()));
        assert_eq!(app.snapshot().last_error, None);
    }
}

#[test]
fn a_login_that_could_not_be_saved_can_be_saved_again() {
    let dir = TempDir::new("login-save-fails");
    let mut app = Companion::new(&dir, HTTPS);
    app.sign_in(&login());
    app.store.set_status(VaultStatus::Locked);
    assert_eq!(
        app.shell.accept_pending_save(),
        Err(SavedLoginError::Vault(VaultError::Locked))
    );
    let snapshot = app.snapshot();
    assert_eq!(snapshot.pending_offer, PendingSaveOffer::Save);
    assert_eq!(snapshot.vault_status, Some(VaultStatus::Locked));
    assert_eq!(snapshot.last_error, Some(VaultError::Locked.message()));
    app.store.set_status(VaultStatus::Available);
    assert_eq!(app.shell.accept_pending_save().unwrap().last_error, None);
    assert_eq!(app.store.origins(), [HTTPS]);

    // Without a record a reset could miss it, so it isn't saved then.
    let dir = TempDir::new("login-unrecorded");
    let mut app = Companion::new(&dir, HTTPS);
    app.sign_in(&login());
    obstruct(&app.paths.config_file());
    assert_eq!(app.shell.accept_pending_save(), Err(SavedLoginError::NotRecorded));
    assert_eq!(app.store.origins(), [""; 0]);
    assert!(!app.snapshot().has_saved_login);
    fs::remove_dir_all(app.paths.config_file()).unwrap();
    app.shell.accept_pending_save().unwrap();
    assert_eq!(app.config().saved_logins, [origin(HTTPS)]);
}

const UNUSABLE: [(VaultStatus, VaultError); 2] = [
    (VaultStatus::Locked, VaultError::Locked),
    (VaultStatus::Unavailable, VaultError::Unavailable),
];

#[test]
fn a_first_login_that_was_not_written_leaves_no_record() {
    for (status, error) in UNUSABLE {
        let dir = TempDir::new("login-rollback");
        let mut app = Companion::new(&dir, HTTPS);
        app.sign_in(&login());
        app.store.set_status(status);
        for _ in 0..2 {
            assert_eq!(app.shell.accept_pending_save(), Err(SavedLoginError::Vault(error)));
            assert_eq!(app.snapshot().last_error, Some(error.message()));
            assert!(app.config().saved_logins.is_empty());
            // Opening the settings reads the vault again.
            assert_eq!(app.shell.read_vault(), None);
            let snapshot = app.snapshot();
            assert!(!snapshot.has_saved_login && !snapshot.auto_login_paused);
            assert_eq!(snapshot.pending_offer, PendingSaveOffer::Save);
            assert_eq!(snapshot.vault_status, Some(status));
            assert!(app.config().saved_logins.is_empty());
        }

        // Another server and back: nothing suggests that the user had logged out.
        for address in ["https://other.example", HTTPS] {
            app.shell.save_origin(origin(address)).unwrap();
            assert!(!app.snapshot().auto_login_paused && !app.config().auto_login_paused);
        }
        let mut app = app.connected();
        app.store.set_status(VaultStatus::Available);
        app.save();
        assert_eq!(app.config().saved_logins, [origin(HTTPS)]);
        assert_eq!(app.store.origins(), [HTTPS]);
    }
}

#[test]
fn a_first_login_that_was_not_written_does_not_keep_a_reset_unfinished() {
    for (status, error) in UNUSABLE {
        let dir = TempDir::new("login-rollback-reset");
        let mut app = Companion::new(&dir, HTTPS);
        app.sign_in(&login());
        app.store.set_status(status);
        assert_eq!(app.shell.accept_pending_save(), Err(SavedLoginError::Vault(error)));
        app.shell.begin_reset(&Activations::default()).unwrap();
        assert!(finish_reset(&app), "{status:?}");
        assert!(!reset::is_unfinished(&app.paths) && !app.paths.config_file().exists());
        let app = app.relaunch();
        assert!(!app.shell.setup_state().resetting);
        app.shell.save_origin(origin(HTTPS)).unwrap();
        assert!(app.shell.begin_connecting().is_ok());
    }
}

#[test]
fn a_saved_login_stays_known_when_updating_it_fails() {
    for (status, error) in UNUSABLE {
        let dir = TempDir::new("login-update-fails");
        let mut app = Companion::new(&dir, HTTPS);
        app.save();
        app.sign_in(&Credentials::new(USERNAME, "changed"));
        assert_eq!(app.offer(), PendingSaveOffer::Update);
        app.store.set_status(status);
        assert_eq!(app.shell.accept_pending_save(), Err(SavedLoginError::Vault(error)));
        assert_eq!(app.config().saved_logins, [origin(HTTPS)]);
        app.shell.read_vault();
        assert!(app.snapshot().has_saved_login);
        assert_eq!(app.shell.forget_saved_login(), Err(SavedLoginError::Vault(error)));
        assert_eq!(app.config().saved_logins, [origin(HTTPS)]);

        app.shell.begin_reset(&Activations::default()).unwrap();
        assert!(!finish_reset(&app));
        app.store.set_status(VaultStatus::Available);
        app.shell.begin_reset(&Activations::default()).unwrap();
        assert!(finish_reset(&app));
        assert_eq!(app.store.origins(), [""; 0]);
    }
}

#[test]
fn a_first_login_that_may_have_been_written_stays_recorded() {
    let dir = TempDir::new("login-maybe-written");
    let mut app = Companion::new(&dir, HTTPS);
    app.sign_in(&login());
    app.store.fail_with(Some(VaultError::Failed));
    assert_eq!(
        app.shell.accept_pending_save(),
        Err(SavedLoginError::Vault(VaultError::Failed))
    );
    assert_eq!(app.config().saved_logins, [origin(HTTPS)]);
    // That a second try certainly wrote nothing says nothing about the first.
    app.store.set_status(VaultStatus::Locked);
    assert_eq!(
        app.shell.accept_pending_save(),
        Err(SavedLoginError::Vault(VaultError::Locked))
    );
    assert_eq!(app.config().saved_logins, [origin(HTTPS)]);
    app.shell.read_vault();
    assert!(app.snapshot().has_saved_login);
    app.shell.begin_reset(&Activations::default()).unwrap();
    assert!(!finish_reset(&app));
}

/// Neither reading nor replacing the file works then.
fn obstruct(file: &Path) {
    fs::remove_file(file).unwrap();
    fs::create_dir_all(file.join("occupied")).unwrap();
}

#[test]
fn a_logout_that_could_not_be_recorded_is_recorded_later() {
    let dir = TempDir::new("login-unwritable");
    let mut app = Companion::new(&dir, HTTPS);
    obstruct(&app.paths.config_file());
    app.sign_out();
    let snapshot = app.snapshot();
    assert!(snapshot.auto_login_paused && snapshot.last_error.is_some());
    assert!(app.paths.login_pause().exists());
    fs::remove_dir_all(app.paths.config_file()).unwrap();
    app.get("/login");
    assert!(app.config().auto_login_paused);
    assert_eq!(app.snapshot().last_error, None);
    assert!(!app.paths.login_pause().exists());
}

/// Keeps the configuration from being replaced while it can still be read, until the returned
/// directory is deleted.
fn protect_config(paths: &Paths) -> PathBuf {
    let file = paths.config_file();
    let mut name = file.file_name().unwrap().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let in_the_way = file.with_file_name(name);
    fs::create_dir_all(in_the_way.join("occupied")).unwrap();
    in_the_way
}

/// Saved a login, then logged out while the configuration couldn't be replaced.
fn logged_out_unsaved(dir: &TempDir) -> (Companion, PathBuf) {
    let mut app = Companion::new(dir, HTTPS);
    app.save();
    assert_eq!(app.get("/login"), Some(login()));
    app.sign_in(&login());
    let in_the_way = protect_config(&app.paths);
    // Not even the answer of the server is needed.
    app.submit("/logout", &login());
    assert!(!app.config().auto_login_paused, "the file would allow signing in");
    assert!(app.paths.login_pause().exists());
    (app, in_the_way)
}

#[test]
fn a_logout_that_could_not_be_saved_lasts_across_an_immediate_restart() {
    let dir = TempDir::new("login-pause-restart");
    let (mut app, in_the_way) = logged_out_unsaved(&dir);
    for _ in 0..2 {
        app = app.relaunch();
        assert!(app.snapshot().auto_login_paused);
        app = app.connected();
        assert_eq!(app.get("/login"), None);
        assert!(app.paths.login_pause().exists() && !app.config().auto_login_paused);
        assert_eq!(app.store.origins(), [HTTPS], "logging out keeps the saved login");
    }

    // The next launch that can write catches up at once.
    fs::remove_dir_all(in_the_way).unwrap();
    let app = app.relaunch();
    assert!(app.config().auto_login_paused && !app.paths.login_pause().exists());
    assert_eq!(app.snapshot().last_error, None);
    let mut app = app.relaunch().connected();
    assert_eq!(app.get("/login"), None);
    app.sign_in(&login());
    assert_eq!(app.relaunch().connected().get("/login"), Some(login()));
}

#[test]
fn signing_in_by_hand_ends_a_logout_that_could_not_be_saved() {
    for writable in [true, false] {
        let dir = TempDir::new("login-pause-end");
        let (app, in_the_way) = logged_out_unsaved(&dir);
        let mut app = app.relaunch().connected();
        if writable {
            fs::remove_dir_all(&in_the_way).unwrap();
        }
        // What the file still says is right again, so it needn't be written.
        app.sign_in(&login());
        assert!(!app.snapshot().auto_login_paused && !app.config().auto_login_paused);
        assert!(!app.paths.login_pause().exists());
        assert_eq!(app.relaunch().connected().get("/login"), Some(login()));
    }
}

#[test]
fn a_noted_logout_counts_even_if_it_cannot_be_read_or_the_configuration_is_lost() {
    let dir = TempDir::new("login-pause-lost");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    // It can't be deleted either.
    fs::create_dir_all(app.paths.login_pause().join("occupied")).unwrap();
    let mut app = app.relaunch().connected();
    assert!(app.config().auto_login_paused);
    assert_eq!(app.get("/login"), None);
    app.sign_in(&login());
    assert!(!app.config().auto_login_paused);
    let app = app.relaunch();
    assert!(app.snapshot().auto_login_paused);

    fs::remove_file(app.paths.config_file()).unwrap();
    let app = app.relaunch();
    app.shell.save_origin(origin(HTTPS)).unwrap();
    assert!(app.config().auto_login_paused);
    assert_eq!(app.connected().get("/login"), None);
}

#[test]
fn a_reset_forgets_a_noted_logout() {
    let dir = TempDir::new("login-pause-reset");
    let (app, in_the_way) = logged_out_unsaved(&dir);
    let app = app.relaunch();
    app.shell.begin_reset(&Activations::default()).unwrap();
    // Nothing notes it again while the reset is running.
    app.shell.update_login(|login, _| login.forget());
    fs::remove_dir_all(in_the_way).unwrap();
    assert!(finish_reset(&app));
    assert!(!app.paths.login_pause().exists());
    let app = app.relaunch();
    app.shell.save_origin(origin(HTTPS)).unwrap();
    assert!(!app.snapshot().auto_login_paused && !app.config().auto_login_paused);
}

#[test]
fn a_forgotten_login_is_not_used_even_if_it_cannot_be_deleted() {
    let dir = TempDir::new("login-forget");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    app.store.set_status(VaultStatus::Locked);
    assert_eq!(
        app.shell.forget_saved_login(),
        Err(SavedLoginError::Vault(VaultError::Locked))
    );
    let snapshot = app.snapshot();
    assert!(snapshot.has_saved_login && snapshot.auto_login_paused);
    assert_eq!(snapshot.last_error, Some(VaultError::Locked.message()));
    app.store.set_status(VaultStatus::Available);
    assert_eq!(app.get("/login"), None);
    let mut app = app.relaunch().connected();
    assert_eq!(app.get("/login"), None);

    let snapshot = app.shell.forget_saved_login().unwrap();
    assert!(!snapshot.has_saved_login && snapshot.last_error.is_none());
    assert_eq!(app.store.origins(), [""; 0]);
    assert!(app.config().saved_logins.is_empty());
    // Once more changes nothing.
    assert_eq!(app.shell.forget_saved_login(), Ok(snapshot));

    // A pending offer goes as well.
    app.sign_in(&login());
    assert_eq!(app.offer(), PendingSaveOffer::Save);
    app.shell.forget_saved_login().unwrap();
    assert_eq!(app.offer(), PendingSaveOffer::None);
    assert_eq!(app.store.origins(), [""; 0]);
}

#[test]
fn each_server_keeps_its_own_login() {
    let dir = TempDir::new("login-servers");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    for other in ["https://cc.example:8443", "https://other.example", "http://cc.example"] {
        app.shell.save_origin(origin(other)).unwrap();
        assert!(!app.snapshot().has_saved_login, "{other}");
        assert_eq!(app.shell.read_vault(), None);
        assert!(!app.snapshot().has_saved_login, "{other}");
        assert!(!app.snapshot().auto_login_paused);
    }
    assert_eq!(app.config().saved_logins, [origin(HTTPS)]);

    // Whether the user had logged out there isn't known any more, so they sign in once.
    app.shell.save_origin(origin(HTTPS)).unwrap();
    let mut app = app.relaunch().connected();
    assert!(app.snapshot().has_saved_login);
    assert_eq!(app.get("/login"), None);
    app.sign_in(&login());
    assert_eq!(app.get("/login"), Some(login()));
    // Saving the same address again changes nothing.
    app.sign_out();
    app.shell.save_origin(origin(HTTPS)).unwrap();
    assert!(app.config().auto_login_paused);
}

#[test]
fn an_entry_that_the_configuration_does_not_know_is_found_and_recorded() {
    let dir = TempDir::new("login-unknown");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    fs::remove_file(app.paths.config_file()).unwrap();
    let app = app.relaunch();
    app.shell.save_origin(origin(HTTPS)).unwrap();
    assert!(!app.snapshot().has_saved_login);
    assert_eq!(app.shell.read_vault(), None);
    assert!(app.snapshot().has_saved_login);
    assert_eq!(app.config().saved_logins, [origin(HTTPS)]);
    // And the other way round, if the user deleted it outside of Companion.
    Vault::new(app.store.clone()).remove(HTTPS, true).unwrap();
    app.shell.read_vault();
    assert!(!app.snapshot().has_saved_login);
    assert!(app.config().saved_logins.is_empty());
}

#[test]
fn listeners_hear_of_every_change_once() {
    let dir = TempDir::new("login-listener");
    let mut app = Companion::new(&dir, HTTPS);
    let heard = Arc::new(Mutex::new(Vec::new()));
    let sink = heard.clone();
    app.shell.on_saved_login_change(move |snapshot| sink.lock().unwrap().push(snapshot.clone()));
    app.get("/projects");
    app.sign_in(&login());
    app.shell.accept_pending_save().unwrap();
    app.sign_out();
    app.shell.begin_reset(&Activations::default()).unwrap();
    let heard: Vec<_> = heard
        .lock()
        .unwrap()
        .iter()
        .map(|it| (it.pending_offer, it.has_saved_login, it.auto_login_paused))
        .collect();
    assert_eq!(
        heard,
        [
            (PendingSaveOffer::None, false, false),
            (PendingSaveOffer::Save, false, false),
            (PendingSaveOffer::None, true, false),
            (PendingSaveOffer::None, true, true),
            (PendingSaveOffer::None, false, false),
        ]
    );
}

#[test]
fn no_file_snapshot_or_message_contains_a_login() {
    let dir = TempDir::new("login-redaction");
    let mut app = Companion::new(&dir, HTTPS);
    let mut texts = Vec::new();
    app.submit("/login", &login());
    texts.push(format!("{:?} {}", app.snapshot(), serde_json::to_string(&app.snapshot()).unwrap()));
    app.end(&Companion::url("/login"), LoadOutcome::Responded(Some(401)));
    app.sign_in(&login());
    texts.push(format!("{:?} {}", app.snapshot(), serde_json::to_string(&app.snapshot()).unwrap()));
    app.store.fail_with(Some(VaultError::Failed));
    texts.push(format!("{0:?} {0}", app.shell.accept_pending_save().unwrap_err()));
    app.store.fail_with(None);
    app.shell.accept_pending_save().unwrap();
    texts.push(fs::read_to_string(app.paths.config_file()).unwrap());
    app.get("/login");
    app.sign_out();
    texts.push(format!("{:?}", app.config()));
    app.shell.begin_reset(&Activations::default()).unwrap();
    texts.push(fs::read_to_string(app.paths.reset_marker()).unwrap());
    texts.push(crate::diagnostics::logged().join("\n"));
    for text in texts {
        assert!(!text.contains(USERNAME) && !text.contains(PASSWORD), "{text}");
    }
    assert_eq!(
        serde_json::to_value(SavedLoginSnapshot::default()).unwrap(),
        serde_json::json!({
            "httpsEligible": false,
            "hasSavedLogin": false,
            "pendingOffer": "none",
            "autoLoginPaused": false,
            "vaultStatus": null,
            "lastError": null,
        })
    );
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// The parts of `finish_reset` that don't need windows.
fn finish_reset(app: &Companion) -> bool {
    let ended = Ended {
        social_poster: true,
        session: true,
        saved_logins: app.shell.remove_saved_logins(),
    };
    block_on(app.shell.conclude_reset(&Activations::default(), Duration::ZERO, ended))
}

#[test]
fn a_reset_removes_everything_companion_stored_and_nothing_else() {
    let dir = TempDir::new("login-reset");
    let project = dir.path().join("project/original.png");
    write(&project, "original");
    let mut app = Companion::new(&dir, "https://old.example");
    // A server that was used before, one after it, and one that Companion never knew.
    app.store.put("https://old.example", b"\x01\x01\0\0\0ab");
    app.shell.read_vault();
    app.store.put("https://unrelated.example", b"\x01\x01\0\0\0ab");
    app.shell.save_origin(origin(HTTPS)).unwrap();
    app = app.connected();
    app.save();
    app.sign_out();
    let paths = app.paths.clone();
    let stored = [
        paths.config_file(),
        paths.open_locally_mappings(),
        paths.social_trust(),
        paths.social_staging().join("0123456789abcdef/7/image.png"),
        paths.main_profile().join("EBWebView/Default/Network/Cookies"),
    ];
    for path in &stored[1..] {
        write(path, "{}");
    }
    write(&paths.legacy_import_marker(), "keep");

    app.shell.begin_reset(&Activations::default()).unwrap();
    assert!(finish_reset(&app));
    for path in &stored {
        assert!(!path.exists(), "{path:?}");
    }
    assert!(!paths.main_profile().exists() && !paths.social_staging().exists());
    assert!(!reset::is_unfinished(&paths));
    assert_eq!(fs::read_to_string(paths.legacy_import_marker()).unwrap(), "keep");
    assert_eq!(fs::read_to_string(&project).unwrap(), "original");
    assert_eq!(app.store.origins(), ["https://unrelated.example"]);

    // A fresh start, without the pause and without the earlier servers.
    let app = app.relaunch();
    assert_eq!(app.shell.begin_connecting().unwrap_err(), ConnectError::NotConfigured);
    app.shell.save_origin(origin(HTTPS)).unwrap();
    assert!(!app.config().auto_login_paused && app.config().saved_logins.is_empty());
}

#[test]
fn a_saved_login_that_stays_keeps_the_reset_unfinished_until_it_is_deleted() {
    for (status, error) in [
        (VaultStatus::Locked, VaultError::Locked),
        (VaultStatus::Unavailable, VaultError::Unavailable),
    ] {
        let dir = TempDir::new("login-reset-locked");
        let mut app = Companion::new(&dir, HTTPS);
        app.save();
        app.store.set_status(status);
        app.shell.begin_reset(&Activations::default()).unwrap();
        assert!(!finish_reset(&app));

        let target = VaultTarget {
            origin: origin(HTTPS),
            recorded: true,
        };
        let assert_unfinished = |app: &Companion| {
            assert_eq!(
                app.shell.setup_state().leftovers.unwrap(),
                [(Leftover::SavedLogin(error), None)]
            );
            assert!(!app.paths.config_file().exists());
            assert!(reset::is_unfinished(&app.paths));
            let unfinished = reset::unfinished(&app.paths);
            assert_eq!(unfinished.targets, std::slice::from_ref(&target));
            assert!(!unfinished.marker_unusable);
            assert_eq!(app.shell.begin_connecting().unwrap_err(), ConnectError::Resetting);
            assert!(app.shell.save_origin(origin(HTTPS)).is_err());
            assert_eq!(app.shell.read_vault(), None);
            assert!(!app.shell.may_capture(&Companion::url("/login")));
            assert_eq!(app.store.origins(), [HTTPS]);
        };
        assert_unfinished(&app);
        // "Retry reset" while nothing has changed.
        app.shell.begin_reset(&Activations::default()).unwrap();
        assert!(!finish_reset(&app));
        assert_unfinished(&app);
        // The next launch tries again by itself.
        let app = app.relaunch();
        assert!(app.shell.setup_state().resetting);
        assert!(!finish_reset(&app));
        assert_unfinished(&app);

        app.store.set_status(VaultStatus::Available);
        app.shell.begin_reset(&Activations::default()).unwrap();
        assert!(finish_reset(&app));
        assert_eq!(app.store.origins(), [""; 0]);
        assert!(!reset::is_unfinished(&app.paths));
        app.shell.save_origin(origin(HTTPS)).unwrap();
        assert!(app.shell.begin_connecting().is_ok());
    }
}

#[test]
fn a_computer_without_a_vault_can_still_be_reset() {
    let dir = TempDir::new("login-reset-no-vault");
    let mut app = Companion::new(&dir, HTTPS);
    app.store.set_status(VaultStatus::Unavailable);
    app.sign_in(&login());
    app.shell.begin_reset(&Activations::default()).unwrap();
    assert!(finish_reset(&app), "nothing was ever saved");
}

/// A version without saved logins may have been interrupted while it was resetting.
#[test]
fn an_empty_marker_takes_the_server_from_the_configuration_before_it_is_deleted() {
    for empty in ["", " \r\n", r#"{"savedLogins":[]}"#] {
        let dir = TempDir::new("login-reset-old-marker");
        let mut app = Companion::new(&dir, HTTPS);
        app.save();
        fs::write(app.paths.reset_marker(), empty).unwrap();
        let app = app.relaunch();
        app.store.set_status(VaultStatus::Locked);
        assert!(!finish_reset(&app));
        // The configuration is gone, so now the marker has to know the server.
        assert!(!app.paths.config_file().exists());
        let app = app.relaunch();
        app.store.set_status(VaultStatus::Available);
        assert!(finish_reset(&app));
        assert_eq!(app.store.origins(), [""; 0]);
        assert!(!reset::is_unfinished(&app.paths));
    }
}

/// A reset was interrupted while the vault was locked, and then its marker was damaged.
#[test]
fn a_marker_that_cannot_be_used_keeps_the_reset_unfinished_and_is_never_replaced() {
    let invalid_neighbour = format!(
        r#"{{"savedLogins":[{{"origin":"nonsense","recorded":true}},{{"origin":"{HTTPS}","recorded":true}}]}}"#
    );
    let truncated = format!(r#"{{"savedLogins":[{{"origin":"{HTTPS}""#);
    // Whether the login of the server is found nevertheless.
    for (damaged, found) in [
        (truncated.as_bytes(), false),
        (b"\xff\0".as_slice(), false),
        (invalid_neighbour.as_bytes(), true),
    ] {
        let dir = TempDir::new("login-reset-damaged-marker");
        let mut app = Companion::new(&dir, HTTPS);
        app.save();
        write(&app.paths.legacy_import_marker(), "keep");
        app.store.set_status(VaultStatus::Locked);
        app.shell.begin_reset(&Activations::default()).unwrap();
        assert!(!finish_reset(&app));
        fs::write(app.paths.reset_marker(), damaged).unwrap();

        let app = app.relaunch();
        app.store.set_status(VaultStatus::Available);
        let assert_unfinished = |app: &Companion| {
            assert_eq!(fs::read(app.paths.reset_marker()).unwrap(), damaged);
            let marker = Some(app.paths.reset_marker());
            assert_eq!(app.shell.setup_state().leftovers.unwrap(), [(Leftover::LoginRecord, marker)]);
            assert_eq!(app.store.origins().is_empty(), found);
            assert_eq!(app.shell.begin_connecting().unwrap_err(), ConnectError::Resetting);
            assert!(app.shell.save_origin(origin(HTTPS)).is_err());
        };
        assert_eq!(fs::read(app.paths.reset_marker()).unwrap(), damaged, "starting changes nothing");
        assert!(!finish_reset(&app));
        assert_unfinished(&app);
        app.shell.begin_reset(&Activations::default()).unwrap();
        assert_eq!(fs::read(app.paths.reset_marker()).unwrap(), damaged);
        assert!(!finish_reset(&app));
        assert_unfinished(&app);
        let app = app.relaunch();
        assert!(!finish_reset(&app));
        assert_unfinished(&app);

        // The user follows the advice.
        app.shell.vault.remove(HTTPS, true).unwrap();
        fs::remove_file(app.paths.reset_marker()).unwrap();
        app.shell.begin_reset(&Activations::default()).unwrap();
        assert!(finish_reset(&app));
        assert!(!reset::is_unfinished(&app.paths));
        let kept = fs::read_to_string(app.paths.legacy_import_marker()).unwrap();
        assert_eq!(kept, "keep");
    }
}

/// Holds up saving until the test allows it.
struct SlowStore {
    store: FakeStore,
    started: Mutex<mpsc::Sender<()>>,
    allowed: Mutex<mpsc::Receiver<()>>,
}

impl CredentialStore for SlowStore {
    fn status(&self) -> VaultStatus {
        self.store.status()
    }

    fn load(&self, key: &VaultKey) -> Result<Option<Payload>, VaultError> {
        self.store.load(key)
    }

    fn save(&self, key: &VaultKey, payload: &Payload) -> Result<(), VaultError> {
        self.started.lock().unwrap().send(()).unwrap();
        self.allowed.lock().unwrap().recv().unwrap();
        self.store.save(key, payload)
    }

    fn delete(&self, key: &VaultKey) -> Result<(), VaultError> {
        self.store.delete(key)
    }
}

/// Companion with an offered login and a [`SlowStore`], and the ends of its channels.
fn slow(dir: &TempDir) -> (Companion, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (started, has_started) = mpsc::channel();
    let (allow, allowed) = mpsc::channel();
    let mut app = Companion::new(dir, HTTPS);
    app.shell = Shell::new(
        dir.paths(),
        Vault::new(SlowStore {
            store: app.store.clone(),
            started: Mutex::new(started),
            allowed: Mutex::new(allowed),
        }),
    );
    let mut app = app.connected();
    app.sign_in(&login());
    (app, has_started, allow)
}

#[test]
fn another_server_during_a_failing_save_leaves_no_record_either() {
    for back in [false, true] {
        let dir = TempDir::new("login-rollback-race");
        let (app, has_started, allow) = slow(&dir);
        let shell = &app.shell;
        std::thread::scope(|scope| {
            let saving = scope.spawn(|| shell.accept_pending_save());
            has_started.recv().unwrap();
            shell.save_origin(origin("https://other.example")).unwrap();
            if back {
                shell.save_origin(origin(HTTPS)).unwrap();
            }
            app.store.set_status(VaultStatus::Locked);
            allow.send(()).unwrap();
            assert_eq!(saving.join().unwrap(), Err(SavedLoginError::Interrupted));
        });
        let expected = if back { HTTPS } else { "https://other.example" };
        assert_eq!(app.config().origin, origin(expected));
        assert!(app.config().saved_logins.is_empty());
        assert!(!app.snapshot().has_saved_login);
    }
}

#[test]
fn a_save_that_fails_during_a_reset_does_not_bring_the_configuration_back() {
    let dir = TempDir::new("login-rollback-reset-race");
    let (app, has_started, allow) = slow(&dir);
    let shell = &app.shell;
    std::thread::scope(|scope| {
        let saving = scope.spawn(|| shell.accept_pending_save());
        has_started.recv().unwrap();
        shell.begin_reset(&Activations::default()).unwrap();
        fs::remove_file(app.paths.config_file()).unwrap();
        app.store.set_status(VaultStatus::Locked);
        allow.send(()).unwrap();
        assert_eq!(saving.join().unwrap(), Err(SavedLoginError::Interrupted));
    });
    assert!(!app.paths.config_file().exists());
    // The reset had noted the login while it was being saved, and stays careful.
    assert!(!finish_reset(&app));
    app.store.set_status(VaultStatus::Available);
    app.shell.begin_reset(&Activations::default()).unwrap();
    assert!(finish_reset(&app));
}

#[test]
fn a_reset_also_removes_a_login_that_is_being_saved_meanwhile() {
    let dir = TempDir::new("login-reset-race");
    let (app, has_started, allow) = slow(&dir);
    let store = &app.store;
    let shell = &app.shell;
    std::thread::scope(|scope| {
        let saving = scope.spawn(|| shell.accept_pending_save());
        has_started.recv().unwrap();
        // Neither the page nor the reset waits for the vault.
        shell.update_login(|_, _| ());
        shell.begin_reset(&Activations::default()).unwrap();
        let removing = scope.spawn(|| shell.remove_saved_logins());
        allow.send(()).unwrap();
        assert_eq!(saving.join().unwrap(), Err(SavedLoginError::Interrupted));
        assert_eq!(removing.join().unwrap(), Ok(()));
    });
    assert_eq!(store.origins(), [""; 0]);
}

#[test]
fn the_state_of_an_attempt_is_visible_only_while_it_may_be_submitted() {
    let dir = TempDir::new("login-attempt");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    assert_eq!(app.shell.attempt_origin(MAIN), None);
    assert!(app.get("/login").is_some());
    assert!(app.shell.attempt_origin(MAIN).is_some());
    app.shell.update_login(|login, _| login.form_missing(MAIN));
    assert_eq!(app.shell.attempt_origin(MAIN), None);
    assert_eq!(
        app.shell.state().login.state(),
        LoginState::Suppressed(Suppression::FormChanged)
    );
    assert_eq!(app.get("/login"), None);
}

#[test]
fn a_logout_in_any_window_is_saved_before_its_request_leaves() {
    let dir = TempDir::new("login-logout-window");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    app.window = "main-2";
    assert_eq!(app.get("/login"), Some(login()));
    assert!(app.shell.attempt_origin("main-2").is_some());
    assert_eq!(app.shell.attempt_origin(MAIN), None, "the credentials are for one window");

    app.window = "main-3";
    app.navigation += 1;
    let target = Companion::url("/logout");
    app.request(&target);
    let submit = |login: &mut SavedLogin, origin: Option<&InstallOrigin>| {
        login.submitted("main-3", origin, &target)
    };
    assert!(app.shell.update_login(submit).0);
    assert!(app.config().auto_login_paused, "recorded before the server answers");
    assert_eq!(app.shell.attempt_origin("main-2"), None);
    let mut app = app.relaunch().connected();
    assert!(app.snapshot().auto_login_paused && app.snapshot().has_saved_login);
    assert_eq!(app.get("/login"), None);
}

#[test]
fn a_logout_in_any_window_is_noted_if_the_configuration_cannot_be_written() {
    let dir = TempDir::new("login-logout-noted-window");
    let mut app = Companion::new(&dir, HTTPS);
    app.save();
    let blocked = protect_config(&app.paths);
    app.window = "main-2";
    app.submit("/logout", &login());
    assert!(is_pause_noted(&app.paths));
    let mut app = app.relaunch().connected();
    assert_eq!(app.get("/login"), None);
    fs::remove_dir_all(blocked).unwrap();
}

/// A click that has to wait must not answer another question than the one on screen.
#[test]
fn an_answer_counts_only_for_the_offer_that_the_user_saw() {
    let dir = TempDir::new("saved-login-answer");
    let mut app = Companion::new(&dir, HTTPS);
    assert!(app.sign_in(&login()));
    let shell = &app.shell;
    for seen in [PendingSaveOffer::None, PendingSaveOffer::Update] {
        assert_eq!(shell.answer(SavedLoginAction::Accept(seen)).unwrap_err(), SavedLoginError::NothingPending);
        assert_eq!(shell.answer(SavedLoginAction::Dismiss(seen)).unwrap_err(), SavedLoginError::NothingPending);
    }
    let accept = shell.answer(SavedLoginAction::Accept(PendingSaveOffer::Save)).unwrap();
    let dismiss = shell.answer(SavedLoginAction::Dismiss(PendingSaveOffer::Save)).unwrap();

    // Another person signs in, which leads to an offer of the same kind.
    assert!(app.sign_in(&Credentials::new("someone-else", "other")));
    assert_eq!(app.shell.saved_login_snapshot().pending_offer, PendingSaveOffer::Save);
    assert_eq!(app.shell.perform(&accept), Err(SavedLoginError::NothingPending));
    assert_eq!(app.shell.perform(&dismiss), Err(SavedLoginError::NothingPending));
    let snapshot = app.shell.saved_login_snapshot();
    assert_eq!((snapshot.pending_offer, snapshot.has_saved_login), (PendingSaveOffer::Save, false));
    assert!(app.shell.vault.load(HTTPS).unwrap().is_none());

    // The same answer twice, as after a double click.
    let accept = app.shell.answer(SavedLoginAction::Accept(PendingSaveOffer::Save)).unwrap();
    assert_eq!(app.shell.perform(&accept), Ok(()));
    assert_eq!(app.shell.perform(&accept), Err(SavedLoginError::NothingPending));
}

#[test]
fn answers_end_with_the_server_or_a_reset() {
    let dir = TempDir::new("saved-login-answer-epoch");
    let mut app = Companion::new(&dir, HTTPS);
    assert!(app.sign_in(&login()));
    app.shell.accept_pending_save().unwrap();
    let forget = app.shell.answer(SavedLoginAction::Forget).unwrap();
    app.shell.save_origin(origin("https://other.example")).unwrap();
    assert_eq!(app.shell.perform(&forget), Err(SavedLoginError::Interrupted));
    assert!(app.shell.vault.load(HTTPS).unwrap().is_some());

    // Nothing can be asked for while the page isn't shown.
    app.shell.save_origin(origin(HTTPS)).unwrap();
    let app = app.connected();
    let forget = app.shell.answer(SavedLoginAction::Forget).unwrap();
    app.shell.begin_reset(&Activations::default()).unwrap();
    assert_eq!(app.shell.perform(&forget), Err(SavedLoginError::Interrupted));
    assert_eq!(app.shell.answer(SavedLoginAction::Forget).unwrap_err(), SavedLoginError::Interrupted);
}

#[test]
fn only_the_page_of_the_configured_server_learns_the_state() {
    let dir = TempDir::new("saved-login-page");
    let app = Companion::new(&dir, HTTPS);
    let page = |url: &str| Url::parse(url).unwrap();
    let own = page("https://cc.example/projects?x=1");
    let (told, snapshot) = app.shell.saved_login_for_main(Some(&own)).unwrap();
    assert_eq!((told, snapshot.https_eligible), (origin(HTTPS), true));
    for other in ["http://cc.example/", "https://cc.example:8443/", "https://evil.example/", "about:blank"] {
        assert!(app.shell.saved_login_for_main(Some(&page(other))).is_none(), "{other}");
    }
    assert!(app.shell.saved_login_for_main(None).is_none());
    app.shell.begin_reset(&Activations::default()).unwrap();
    assert!(app.shell.saved_login_for_main(Some(&own)).is_none());
}
