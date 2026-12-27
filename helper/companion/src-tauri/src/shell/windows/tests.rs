use std::fs;
use std::path::PathBuf;

use tauri::async_runtime::block_on;

use super::*;
use crate::activation::Activations;
use crate::config::{self, Config};
use crate::connection::{LoadFailure, LoadOutcome};
use crate::credentials::Credentials;
use crate::guard::{MAIN, MAX_MAIN_WINDOWS, SETUP};
use crate::lifecycle::Verdict;
use crate::login::State as LoginState;
use crate::reset::Leftover;
use crate::shell::{ConnectError, Ended, Home, counts_as_open};
use crate::test_dir::TempDir;
use crate::vault::Vault;
use crate::vault::fake::FakeStore;

const SECOND: &str = "main-2";
const THIRD: &str = "main-3";
const DIALOG: &str = "dialog-0123456789abcdef0123456789abcdef";
const SOCIAL: &str = "social-0123456789abcdef0123456789abcdef";
const MEDIA: &str = "media-0123456789abcdef0123456789abcdef";

fn origin() -> InstallOrigin {
    InstallOrigin::parse("https://cc.example").unwrap()
}

fn url(value: &str) -> Url {
    Url::parse(value).unwrap()
}

/// `labels` as they have been opened, one after the other.
fn open(labels: &[&str]) -> Mains {
    let mut mains = Mains::default();
    for label in labels {
        mains.opened(label, &origin());
    }
    mains
}

/// Companion shows CreatorCrate in `labels`.
fn connected(dir: &TempDir, labels: &[&str]) -> Shell {
    dir.paths().create().unwrap();
    let config =
        Config { origin: origin(), auto_login_paused: false, saved_logins: vec![origin()] };
    config::save(&dir.paths().config_file(), &config).unwrap();
    let shell = Shell::new(dir.paths(), Vault::new(FakeStore::default()));
    let mut state = shell.state();
    state.phase = Phase::Connected;
    state.mains = open(labels);
    drop(state);
    shell
}

#[test]
fn labels_are_counted_up_to_the_limit_and_used_again() {
    let mut mains = Mains::default();
    for number in 1..=MAX_MAIN_WINDOWS {
        let label = mains.next_label().unwrap();
        let expected = if number == 1 { MAIN.to_owned() } else { format!("main-{number}") };
        assert_eq!(label, expected);
        mains.opened(&label, &origin());
    }
    assert_eq!((mains.next_label(), mains.labels().len()), (None, 12));
    // Also that of the first window, which is like all others.
    for free in ["main-7", MAIN, "main-12"] {
        mains.closed(free);
        assert_eq!(mains.next_label().as_deref(), Some(free));
        mains.opened(free, &origin());
        assert_eq!(mains.next_label(), None);
    }
    mains.closed("main-9");
    mains.closed(SECOND);
    assert_eq!(mains.next_label().as_deref(), Some(SECOND), "the first one that is free");
}

#[test]
fn the_window_used_last_is_known_whatever_opens_and_closes() {
    let mut mains = Mains::default();
    assert_eq!(mains.latest(), None);
    mains = open(&[MAIN, SECOND, THIRD]);
    assert_eq!(mains.latest(), Some(THIRD), "a new one is in front");
    mains.focused(MAIN);
    mains.focused(SECOND);
    assert_eq!(mains.labels(), [SECOND, MAIN, THIRD]);
    // Others don't matter.
    for other in [SETUP, SOCIAL, DIALOG, "main-4", ""] {
        mains.focused(other);
        mains.closed(other);
    }
    assert_eq!(mains.labels(), [SECOND, MAIN, THIRD]);

    mains.closed(THIRD);
    assert_eq!(mains.latest(), Some(SECOND), "one behind it has closed");
    mains.closed(SECOND);
    assert_eq!(mains.latest(), Some(MAIN), "the one before it");
    mains.closed(MAIN);
    assert_eq!(mains.latest(), None);
    assert_eq!(mains.next_label().as_deref(), Some(MAIN));
}

/// What `relaunched` and `show_home` decide with.
#[test]
fn an_ordinary_launch_leads_to_the_window_used_last_or_opens_one() {
    let visible = |labels: &'static [&str]| move |label: &str| labels.contains(&label);
    let mut mains = open(&[MAIN, SECOND, THIRD]);
    mains.focused(SECOND);
    assert_eq!(in_use(mains.labels(), visible(&[MAIN, SECOND, THIRD])).as_deref(), Some(SECOND));
    mains.closed(SECOND);
    assert_eq!(in_use(mains.labels(), visible(&[MAIN, THIRD])).as_deref(), Some(THIRD));
    // `main` itself may be gone.
    mains.closed(MAIN);
    assert_eq!(in_use(mains.labels(), visible(&[THIRD])).as_deref(), Some(THIRD));
    // All of them are hidden during recovery.
    assert_eq!(in_use(mains.labels(), visible(&[SETUP])).as_deref(), Some(SETUP));
    assert_eq!(in_use(Vec::new(), visible(&[SETUP])).as_deref(), Some(SETUP));
    assert_eq!(in_use(mains.labels(), visible(&[])), None);

    // Then one opens: `main` with a server, and `setup` without one.
    let dir = TempDir::new("windows-home");
    let shell = connected(&dir, &[]);
    assert_eq!(in_use(shell.mains(), visible(&[])), None);
    let Home::Main(attempt) = shell.home() else {
        panic!("no attempt");
    };
    assert_eq!(shell.begin_loading(attempt.id).as_deref(), Some(MAIN));
    let dir = TempDir::new("windows-home-setup");
    dir.paths().create().unwrap();
    let shell = Shell::new(dir.paths(), Vault::new(FakeStore::default()));
    assert!(matches!(shell.home(), Home::Setup));
}

#[test]
fn another_window_opens_only_for_the_configured_server() {
    let dir = TempDir::new("windows-admit");
    let shell = connected(&dir, &[MAIN]);
    let admit = |target: &str, opener| shell.admit_main_window(&url(target), opener);
    for target in ["https://cc.example/", "https://CC.example:443/projects/1?tab=files#a", "https://cc.example/login"] {
        for (opener, kept) in [(Some(MAIN), Some(MAIN)), (None, None), (Some("main-9"), None), (Some(SETUP), None)] {
            let expected = Opening::New {
                label: SECOND.into(),
                origin: origin(),
                opener: kept.map(str::to_owned),
            };
            assert_eq!(admit(target, opener), Ok(expected), "{target}");
        }
    }
    for foreign in [
        "http://cc.example/",
        "https://cc.example:8443/",
        "https://sub.cc.example/",
        "https://cc.example.evil.example/",
        "https://cc.example@evil.example/",
        "https://user@cc.example/",
        "https://user:password@cc.example/",
        "blob:https://cc.example/0123",
        "about:blank",
        "data:text/html,hi",
        "javascript:alert(1)",
        "file:///C:/Windows/win.ini",
        "http://tauri.localhost/index.html",
        "tauri://localhost/index.html",
        "creatorcrate-open://open?v=2",
        "creatorcrate-companion:reset?0123456789abcdef0123456789abcdef",
        "mailto:someone@cc.example",
    ] {
        assert_eq!(admit(foreign, Some(MAIN)), Err(OpenRefusal::ForeignAddress), "{foreign}");
    }
    assert_eq!(shell.mains(), [MAIN], "deciding changes nothing");
}

#[test]
fn no_other_window_opens_before_setup_during_recovery_or_a_reset() {
    let target = url("https://cc.example/projects");
    let dir = TempDir::new("windows-refused-setup");
    dir.paths().create().unwrap();
    let shell = Shell::new(dir.paths(), Vault::new(FakeStore::default()));
    assert_eq!(shell.admit_main_window(&target, None), Err(OpenRefusal::NotConfigured));

    let dir = TempDir::new("windows-refused");
    let shell = connected(&dir, &[MAIN]);
    let refusal = |shell: &Shell| shell.admit_main_window(&target, Some(MAIN)).unwrap_err();
    let failed = LoadOutcome::Failed(LoadFailure::Offline);
    assert!(shell.load_ended(MAIN, Some(&target), failed));
    assert_eq!(refusal(&shell), OpenRefusal::NotConnected);
    let attempt = shell.begin_connecting().unwrap();
    assert_eq!(refusal(&shell), OpenRefusal::NotConnected);
    assert!(shell.end_connecting(attempt.id, Ok(())));
    assert!(shell.admit_main_window(&target, None).is_ok());

    let activations = Activations::default();
    shell.begin_reset(&activations).unwrap();
    assert_eq!(refusal(&shell), OpenRefusal::Resetting);
    assert!(!shell.end_reset(&activations, vec![Leftover::Profile]));
    assert_eq!(refusal(&shell), OpenRefusal::Resetting);
    let relaunched = Shell::new(dir.paths(), Vault::new(FakeStore::default()));
    assert_eq!(refusal(&relaunched), OpenRefusal::Resetting);

    // Only the file says so.
    let dir = TempDir::new("windows-refused-marker");
    let shell = connected(&dir, &[MAIN]);
    reset::mark(&dir.paths(), &[]).unwrap();
    assert_eq!(refusal(&shell), OpenRefusal::Resetting);
}

#[test]
fn at_the_limit_the_window_used_last_comes_forward() {
    let dir = TempDir::new("windows-limit");
    let labels: Vec<_> = guard::main_labels().collect();
    let labels: Vec<_> = labels.iter().map(String::as_str).collect();
    let shell = connected(&dir, &labels);
    let target = url("https://cc.example/");
    shell.state().mains.focused("main-5");
    for _ in 0..3 {
        let full = shell.admit_main_window(&target, Some(MAIN));
        assert_eq!(full, Ok(Opening::Full("main-5".into())));
        assert_eq!(shell.mains().len(), MAX_MAIN_WINDOWS);
    }
    // An address that isn't allowed doesn't even do that.
    let foreign = shell.admit_main_window(&url("https://evil.example/"), None);
    assert_eq!(foreign, Err(OpenRefusal::ForeignAddress));
    shell.main_closed("main-5");
    assert!(matches!(
        shell.admit_main_window(&target, None),
        Ok(Opening::New { label, .. }) if label == "main-5"
    ));
}

#[test]
fn recovery_loads_only_what_had_failed() {
    let dir = TempDir::new("windows-recovery");
    let shell = connected(&dir, &[MAIN, SECOND, THIRD]);
    shell.state().mains.focused(MAIN);
    let page = url("https://cc.example/projects");
    let failed = LoadOutcome::Failed(LoadFailure::Unreachable);
    assert!(!shell.load_ended(THIRD, Some(&page), LoadOutcome::Cancelled));
    assert!(shell.load_ended(SECOND, Some(&page), failed), "all windows give way to setup");
    // Another one that was loading fails, too, but recovery begins only once.
    assert!(!shell.load_ended(THIRD, Some(&page), failed));
    assert_eq!(shell.state().mains.failed(), [THIRD, SECOND]);

    // The page in `main` may contain something that isn't saved, so it stays.
    let attempt = shell.begin_connecting().unwrap();
    assert_eq!(shell.begin_loading(attempt.id).as_deref(), Some(THIRD));
    assert_eq!(shell.loading(), Some((attempt.id, THIRD.into())));
    assert!(shell.end_connecting(attempt.id, Err(LoadFailure::TimedOut)));
    assert_eq!(shell.state().mains.failed(), [THIRD, SECOND]);

    let attempt = shell.begin_connecting().unwrap();
    shell.begin_loading(attempt.id);
    assert!(shell.end_connecting(attempt.id, Ok(())));
    assert_eq!(shell.state().mains.failed(), [SECOND], "it still has to be loaded");
    assert!(!shell.load_ended(SECOND, Some(&page), LoadOutcome::Responded(Some(200))));
    assert!(shell.state().mains.failed().is_empty());
}

#[test]
fn another_server_replaces_every_window() {
    let mut mains = open(&[MAIN, SECOND]);
    assert!(mains.outdated(&origin()).is_empty());
    let other = InstallOrigin::parse("https://other.example").unwrap();
    assert_eq!(mains.outdated(&other), [SECOND, MAIN]);
    mains.opened(THIRD, &other);
    assert_eq!(mains.outdated(&other), [SECOND, MAIN]);
    assert_eq!(mains.outdated(&origin()), [THIRD]);
}

#[test]
fn a_logout_leaves_the_window_where_it_happened() {
    let mut mains = open(&[MAIN, SECOND, THIRD]);
    assert_eq!(mains.others_than(SECOND), [THIRD, MAIN]);
    assert_eq!(mains.others_than(MAIN), [THIRD, SECOND]);
    // It was closed in the same moment. One still has to stay.
    mains.focused(MAIN);
    mains.closed(SECOND);
    assert_eq!(mains.others_than(SECOND), [THIRD]);
    assert!(open(&[SECOND]).others_than(SECOND).is_empty());
    assert!(open(&[]).others_than(MAIN).is_empty());

    // First it is saved, then everything else closes, dialogs included.
    let shell = include_str!("../../shell.rs");
    let (_, submitted) = shell.split_once("            Event::Submitted { target } => {\n").unwrap();
    let submitted = submitted.split_once("Event::Credentials").unwrap().0;
    let at = |part: &str| submitted.find(part).unwrap_or_else(|| panic!("{part}"));
    assert!(at("login.submitted(&self.label, origin, &target)") < at("if logs_out {"));
    assert!(at("if logs_out {") < at("keep_only(&self.app, &self.label);"));
    let (_, keep) = shell.split_once("\nfn keep_only(").unwrap();
    let keep = keep.split_once("\n}\n").unwrap().0;
    assert!(keep.contains("detached::close_all(app);"));
    assert!(keep.contains("media::end_with_session(app);"));
    assert!(keep.contains("mains.others_than(&label);") && keep.contains("other.destroy();"));
}

#[test]
fn a_closed_window_ends_its_own_login_and_the_last_one_everything() {
    let dir = TempDir::new("windows-login");
    let shell = connected(&dir, &[MAIN, SECOND]);
    let page = url("https://cc.example/login");
    let someone = || Some(Credentials::new("someone", "password"));
    let attempt = |label: &str| {
        shell.update_login(|login, origin| {
            login.requested(label, origin, 1, &page);
            login.ended(label, origin, 1, Some(&page), LoadOutcome::Responded(Some(200)));
        });
        assert!(shell.page_ready(label));
        let status = crate::vault::VaultStatus::Available;
        shell.update_login(|login, _| login.vault_answered(Ok(someone()), status)).0.unwrap().0
    };
    assert_eq!(attempt(SECOND), SECOND);
    assert!(shell.attempt_origin(SECOND).is_some() && shell.attempt_origin(MAIN).is_none());
    shell.main_closed(SECOND);
    assert_eq!(shell.mains(), [MAIN]);
    assert_eq!(shell.state().login.attempting_window(), None);
    assert_ne!(shell.state().login.state(), LoginState::Attempting);

    // An offer waits for an answer in the windows that are left.
    let projects = url("https://cc.example/projects");
    shell.update_login(|login, origin| {
        login.requested(MAIN, origin, 2, &page);
        login.submitted(MAIN, origin, &page);
        login.captured(MAIN, someone());
        login.requested(MAIN, origin, 2, &projects);
        assert!(login.ended(MAIN, origin, 2, Some(&projects), LoadOutcome::Responded(Some(200))));
    });
    shell.read_vault();
    shell.state().mains.opened(SECOND, &origin());
    shell.main_closed(MAIN);
    assert!(shell.state().login.offered().is_some());
    shell.main_closed(SECOND);
    assert!(shell.state().login.offered().is_none(), "nobody could answer it");
}

/// A login is saved, and `main` shows the login page. It is held back, because the one in `main-2`
/// is still arriving: its form isn't there yet if it has `answered`, and otherwise not even the page.
fn held_back(dir: &TempDir, answered: bool) -> Shell {
    let shell = connected(dir, &[MAIN, SECOND]);
    let saved = Credentials::new("someone", "password");
    shell.vault.save(&origin().to_string(), &saved).unwrap();
    let page = url("https://cc.example/login");
    let request = |label: &str| {
        shell.update_login(|login, origin| login.requested(label, origin, 1, &page)).1
    };
    let answer = |label: &str| {
        let answered = LoadOutcome::Responded(Some(200));
        shell.update_login(|login, origin| login.ended(label, origin, 1, Some(&page), answered)).1
    };
    assert!(!request(MAIN) && !answer(MAIN) && !request(SECOND));
    assert!(!answered || !answer(SECOND));
    assert!(shell.page_ready(MAIN));
    assert!(shell.read_vault().is_none(), "held back");
    assert_eq!(shell.state().login.state(), LoginState::Armed);
    shell
}

#[test]
fn closing_a_window_wakes_the_login_page_that_waited_for_it() {
    for answered in [false, true] {
        let dir = TempDir::new("windows-wake-closed");
        let shell = held_back(&dir, answered);
        assert!(shell.main_closed(SECOND), "the vault has to be read again");
        assert_eq!(shell.read_vault().unwrap().0, MAIN);
        assert!(shell.attempt_origin(MAIN).is_some());
        assert!(!shell.main_closed(MAIN));

        // Even if the last one still waits for the vault, nobody is left who needs it.
        let dir = TempDir::new("windows-wake-last");
        let shell = held_back(&dir, answered);
        assert!(shell.main_closed(SECOND));
        assert!(!shell.main_closed(MAIN));
        assert!(shell.read_vault().is_none());
    }

    let shell = include_str!("../../shell.rs");
    let (_, closed) = shell.split_once("\npub fn closed(").unwrap();
    let closed = closed.split_once("\n}\n").unwrap().0;
    let (_, wanted) = closed.split_once("if app.state::<Shell>().main_closed(label) {").unwrap();
    assert!(wanted.trim_start().starts_with("read_vault(app);"));
}

#[test]
fn leaving_an_arriving_login_page_wakes_the_one_that_waited_for_it() {
    for answered in [false, true] {
        let dir = TempDir::new("windows-wake-left");
        let shell = held_back(&dir, answered);
        let projects = url("https://cc.example/projects");
        let ((), wanted) =
            shell.update_login(|login, origin| login.requested(SECOND, origin, 2, &projects));
        assert!(wanted, "before the other page has arrived");
        assert_eq!(shell.read_vault().unwrap().0, MAIN);
        assert!(shell.attempt_origin(MAIN).is_some());
    }

    // What the window reports goes through the function that reads the vault then.
    let shell = include_str!("../../shell.rs");
    let (_, event) = shell.split_once("            Event::Requested {\n").unwrap();
    let event = event.split_once("Event::Submitted").unwrap().0;
    assert!(event.contains("self.update_login(|login, origin| login.requested("));
    let (_, observer) = shell.split_once("\nimpl MainObserver {").unwrap();
    assert!(observer.split_once("\n}\n").unwrap().0.contains("update_login(&self.app, update)"));
    let (_, update) = shell.split_once("\nfn update_login<T>(").unwrap();
    let update = update.split_once("\n}\n").unwrap().0;
    let (_, wanted) = update.split_once("if wanted {").unwrap();
    assert!(wanted.trim_start().starts_with("read_vault(app);"));
}

/// Hidden windows don't keep Companion running, and every visible one does.
#[test]
fn companion_runs_until_the_last_window_of_any_kind_has_closed() {
    for label in guard::main_labels() {
        assert!(counts_as_open(&label, || true) && !counts_as_open(&label, || false), "{label}");
    }
    for label in [SETUP, SOCIAL, MEDIA, "main-13"] {
        assert!(counts_as_open(label, || panic!("not asked")), "{label}");
    }

    let lifecycle = Lifecycle::default();
    lifecycle.started();
    // A video or a viewer is the last one here, long after every window of CreatorCrate.
    let mut windows = vec![MAIN, SECOND, "main-12", SOCIAL, SETUP, MEDIA];
    let ask = |windows: &[&str]| {
        lifecycle.ask_to_end(windows.iter().any(|label| counts_as_open(label, || true)), false)
    };
    // In whichever order: `main` is no more important than the others.
    while windows.len() > 1 {
        windows.remove(0);
        assert_eq!(ask(&windows), Verdict::Stay, "{windows:?}");
    }
    // A window that opens after the last one has closed, or a link, or a message.
    let work = lifecycle.begin();
    assert_eq!(ask(&[]), Verdict::Stay);
    assert_eq!(ask(&[THIRD]), Verdict::Stay);
    drop(work);
    assert_eq!(ask(&[THIRD]), Verdict::Stay);
    assert_eq!(ask(&[]), Verdict::End);
}

const EVERY_WINDOW: [&str; 6] = [MAIN, SECOND, THIRD, DIALOG, "dialog-2", MEDIA];

fn labels() -> HashSet<String> {
    EVERY_WINDOW.map(str::to_owned).into()
}

#[test]
fn a_reset_waits_for_every_window_that_uses_the_profile() {
    for label in guard::main_labels().chain([DIALOG.to_owned(), MEDIA.to_owned()]) {
        assert!(uses_main_profile(&label), "{label}");
    }
    // `setup` shows the progress, and Social Poster closes its own.
    for label in [SETUP, SOCIAL, "main-13", ""] {
        assert!(!uses_main_profile(label), "{label}");
    }

    let short = Duration::from_millis(50);
    for stays in EVERY_WINDOW {
        let gone = all_gone(labels(), |label| label == stays, short);
        assert!(!block_on(gone), "{stays} is still there");
    }
    assert!(block_on(all_gone(HashSet::new(), |_| true, short)), "there was none");
    // They may all have been on their way out already, and gone before anybody looks.
    assert!(block_on(all_gone(labels(), |_| false, Duration::ZERO)));
}

#[test]
fn a_reset_deletes_the_profile_only_after_the_last_window() {
    let dir = TempDir::new("windows-reset");
    let shell = connected(&dir, &[MAIN, SECOND, THIRD]);
    let paths = dir.paths();
    let activations = Activations::default();
    let write = |path: PathBuf| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "kept").unwrap();
        path
    };
    let session = write(paths.main_profile().join("EBWebView/Default/Network/Cookies"));
    let local = write(paths.local_profile().join("EBWebView/Local State"));
    let imported = write(paths.legacy_import_marker());
    shell.begin_reset(&activations).unwrap();
    assert_eq!(shell.begin_connecting().unwrap_err(), ConnectError::Resetting);

    let there = std::sync::Mutex::new(labels());
    let conclude = async {
        let exists = |label: &str| there.lock().unwrap().contains(label);
        let session_ended = all_gone(labels(), exists, Duration::from_secs(30)).await;
        let ended =
            Ended { social_poster: true, session: session_ended, saved_logins: shell.remove_saved_logins() };
        shell.conclude_reset(&activations, Duration::ZERO, ended).await
    };
    let complete = std::thread::scope(|scope| {
        scope.spawn(|| {
            for label in EVERY_WINDOW {
                std::thread::sleep(Duration::from_millis(10));
                assert!(session.exists(), "{label} still uses it");
                if guard::is_main_label(label) {
                    shell.main_closed(label);
                }
                there.lock().unwrap().remove(label);
            }
        });
        block_on(conclude)
    });
    assert!(complete);
    assert!(!paths.main_profile().exists() && shell.mains().is_empty());
    for kept in [local, imported] {
        assert_eq!(fs::read_to_string(&kept).unwrap(), "kept", "{kept:?}");
    }
}

#[test]
fn a_window_that_stays_keeps_the_reset_unfinished() {
    let dir = TempDir::new("windows-reset-stuck");
    let shell = connected(&dir, &[MAIN, SECOND]);
    let activations = Activations::default();
    shell.begin_reset(&activations).unwrap();
    let ended = Ended { social_poster: true, session: false, saved_logins: Ok(()) };
    assert!(!block_on(shell.conclude_reset(&activations, Duration::ZERO, ended)));
    let leftovers = shell.setup_state().leftovers.unwrap();
    assert_eq!(leftovers, [(Leftover::Session, None)]);
    let refused = shell.admit_main_window(&url("https://cc.example/"), None);
    assert_eq!(refused, Err(OpenRefusal::Resetting));
}

/// The real windows are only closed by the function that this test reads.
#[test]
fn the_reset_closes_all_windows_before_it_deletes_anything() {
    let shell = include_str!("../../shell.rs");
    let (_, finish) = shell.split_once("\nasync fn finish_reset(").unwrap();
    let finish = finish.split_once("\n}\n").unwrap().0;
    let at = |part: &str| finish.find(part).unwrap_or_else(|| panic!("{part}"));
    assert!(at("social_poster.stop_all(SOCIAL_TIMEOUT)") < at("windows::close(app, windows::uses_main_profile).await"));
    assert!(at("windows::close(app, windows::uses_main_profile).await") < at("platform::forget_session("));
    assert!(at("platform::forget_session(") < at(".conclude_reset("));
    assert_eq!(shell.matches("windows::close(").count(), 2, "the other one is for another server");

    // Those with a video or pictures come first, because their session ends.
    let (_, reset) = shell.split_once("\npub async fn reset(").unwrap();
    let reset = reset.split_once("\n}\n").unwrap().0;
    let at = |part: &str| reset.find(part).unwrap_or_else(|| panic!("{part}"));
    assert!(at(".begin_reset(") < at("media::close_and_wait(app, |_| true).await;"));
    assert!(at("media::close_and_wait(app, |_| true).await;") < at("sign_out(app, &origin).await"));
    assert!(at("sign_out(app, &origin).await") < at("finish_reset(app, reset::PATIENCE).await"));
    let (_, outdated) = shell.split_once("\nasync fn close_outdated_mains(").unwrap();
    let outdated = outdated.split_once("\n}\n").unwrap().0;
    assert!(outdated.contains("media::close_and_wait(app, move |shown| *shown != current).await;"));
    // Waiting ends when the system says that a window is destroyed.
    let (_, gone) = include_str!("../windows.rs").split_once("async fn wait_until_gone(").unwrap();
    assert!(gone.split_once("\n}\n").unwrap().0.contains("|| media::exists(app, label)"));
    let (_, closed) = shell.split_once("\npub fn closed(").unwrap();
    assert!(closed.split_once("\n}\n").unwrap().0.contains("crate::media::closed(app, label);"));
    assert!(include_str!("../../lib.rs").contains("WindowEvent::Destroyed => {\n                shell::closed("));
}

/// Another launch finds no window of CreatorCrate then, and opens one. The others stay.
#[test]
fn a_launch_beside_a_video_alone_opens_creatorcrate() {
    let dir = TempDir::new("windows-relaunch-media");
    let shell = connected(&dir, &[MAIN]);
    assert_eq!(in_use(shell.mains(), |label| label == MAIN).as_deref(), Some(MAIN));
    shell.main_closed(MAIN);
    assert_eq!(in_use(shell.mains(), |label| label == MEDIA), None);
    assert!(matches!(shell.home(), Home::Main(_)));
    // Neither does a link in there need one.
    let dir = TempDir::new("windows-link-media");
    let shell = connected(&dir, &[MAIN]);
    shell.main_closed(MAIN);
    let target = url("https://cc.example/projects/1/assets/2");
    let opening = shell.admit_main_window(&target, None).unwrap();
    assert_eq!(opening, Opening::New { label: MAIN.into(), origin: origin(), opener: None });
}

#[test]
fn every_window_has_the_title_of_its_own_page() {
    let mut mains = open(&[MAIN, SECOND]);
    let page = |number| url(&format!("https://cc.example/projects/{number}"));
    let title = |mains: &Mains, label: &str, address: Option<&Url>| mains.title(label, address).unwrap().to_owned();
    assert_eq!(title(&mains, MAIN, Some(&page(1))), TITLE, "a new one");
    for (label, number, heading) in [(MAIN, 1, "Winter Comic"), (SECOND, 2, "Summer\nSketches")] {
        mains.page_shown(label, Some(&page(number)), true);
        mains.set_heading(label, heading);
        mains.page_ready(label);
    }
    assert_eq!(title(&mains, MAIN, Some(&page(1))), "Winter Comic — CreatorCrate Companion");
    assert_eq!(title(&mains, SECOND, Some(&page(2))), "Summer Sketches — CreatorCrate Companion");
    // Nobody can name a window that doesn't exist.
    mains.set_heading(THIRD, "Hacked");
    assert_eq!(mains.title(THIRD, Some(&page(3))), None);

    // Companion Settings and the login page, also before the page says so.
    for address in ["https://cc.example/projects/1#companion-settings", "https://cc.example/login?next=%2F"] {
        assert_eq!(title(&mains, MAIN, Some(&url(address))), TITLE);
    }
    assert_eq!(title(&mains, MAIN, None), TITLE);
    assert_eq!(title(&mains, MAIN, Some(&page(1))), "Winter Comic — CreatorCrate Companion", "and back");
}

#[test]
fn a_page_without_a_heading_does_not_keep_that_of_the_one_before() {
    let mut mains = open(&[MAIN]);
    let page = url("https://cc.example/projects");
    let title = |mains: &Mains| mains.title(MAIN, Some(&page)).unwrap().to_owned();
    mains.page_shown(MAIN, Some(&page), true);
    mains.set_heading(MAIN, "Projects");
    let projects = "Projects — CreatorCrate Companion";

    // It doesn't flicker while the next page arrives, and that says nothing in the end.
    mains.page_shown(MAIN, Some(&page), true);
    assert_eq!(title(&mains), projects);
    mains.page_ready(MAIN);
    assert_eq!(title(&mains), TITLE);
    // A page can also be late.
    mains.set_heading(MAIN, "Projects");
    mains.page_ready(MAIN);
    assert_eq!(title(&mains), projects);
    mains.set_heading(MAIN, "");
    assert_eq!(title(&mains), TITLE);
    // An error page, one of another server, and none at all.
    mains.set_heading(MAIN, "Projects");
    mains.page_shown(MAIN, None, false);
    assert_eq!(title(&mains), TITLE);
    assert_eq!(mains.document(MAIN), None);

    // Another window with the same label starts anew.
    mains.set_heading(MAIN, "Projects");
    mains.closed(MAIN);
    mains.opened(MAIN, &origin());
    assert_eq!(title(&mains), TITLE);
}

/// See `Observer::opens_in_window`.
#[test]
fn the_script_can_keep_one_link_in_its_window() {
    let mut mains = open(&[MAIN, SECOND]);
    let now = Instant::now();
    assert!(!mains.takes_stay(MAIN, now));
    mains.stay(MAIN, now);
    assert!(!mains.takes_stay(SECOND, now), "only in that window");
    assert!(mains.takes_stay(MAIN, now + STAY_FOR));
    assert!(!mains.takes_stay(MAIN, now), "only once");
    mains.stay(MAIN, now);
    assert!(!mains.takes_stay(MAIN, now + STAY_FOR + Duration::from_millis(1)), "not a later one");
    assert!(!mains.takes_stay(MAIN, now));
}

/// See `Aside::MenuOpens`.
#[test]
fn what_the_script_tells_about_a_menu_is_for_that_one_only() {
    let mut mains = open(&[MAIN, SECOND]);
    assert_eq!(mains.takes_menu_link(MAIN), None);
    mains.menu_opens(MAIN, "https://cc.example/1".into());
    assert_eq!(mains.takes_menu_link(SECOND), None, "only in that window");
    mains.menu_opens(MAIN, "https://cc.example/2".into());
    assert_eq!(mains.takes_menu_link(MAIN).as_deref(), Some("https://cc.example/2"), "the latest");
    assert_eq!(mains.takes_menu_link(MAIN), None, "only once");
    // Another window with the same label starts anew.
    mains.menu_opens(MAIN, String::new());
    mains.closed(MAIN);
    mains.opened(MAIN, &origin());
    assert_eq!(mains.takes_menu_link(MAIN), None);
    mains.menu_opens("main-3", String::new());
    assert_eq!(mains.takes_menu_link("main-3"), None);
}

/// Nothing but these may open a window, because `open_main_window` doesn't ask what the user wants.
#[test]
fn only_what_the_user_does_opens_another_window() {
    let shell = include_str!("../../shell.rs").split("\n#[cfg(test)]\nmod tests {").next().unwrap();
    assert_eq!(shell.matches("open_main_window(").count(), 1);
    let (_, beside) = shell.split_once("\nfn open_beside(").unwrap();
    assert!(beside.split_once("\n}\n").unwrap().0.contains("open_main_window(app, target, Some("));
    // A keyed request of the script, a click that WebKitGTK reports, and Ctrl+N.
    assert_eq!(shell.matches("open_beside(").count(), 4);
    for caller in [
        "Popup::Window(target) => {\n            open_beside(app, label, &target);",
        "&& origin.is_some_and(|origin| guard::may_open_in_window(&origin, target))\n            && open_beside(&self.app, &self.label, target)",
        "if let Some(origin) = origin.filter(|_| answer == \"false\") {\n                open_beside(&asked, &label, origin.url());",
    ] {
        assert_eq!(shell.matches(caller).count(), 1, "{caller}");
    }
    // A link in a window that shows something on its own.
    let media = include_str!("../media.rs");
    assert_eq!(media.matches("open_beside(").count() + media.matches("open_main_window(").count(), 0);
    assert_eq!(media.matches("open_at_once(").count(), 1);
    assert_eq!(shell.matches("open_at_once(").count(), 0);
    let (_, follow) = media.split_once("\npub fn follow_media_link(").unwrap();
    let follow = follow.split_once("\n}\n").unwrap().0;
    let (_, allowed) = follow.split_once("if guard::may_open_in_window(origin, target) {").unwrap();
    assert!(allowed.contains("windows::open_at_once(app, target.clone(), latest.as_deref());"));
    // The windows that are open already keep their pages.
    assert!(!media.contains(".navigate("));
}

/// The window with the link closes if this returns `Ok(true)`, so the user must have another one then.
#[test]
fn another_window_only_counts_as_open_once_it_exists() {
    let source = include_str!("../windows.rs");
    let (_, open) = source.split_once("\npub(super) fn open_at_once(").unwrap();
    let open = open.split_once("\n}\n").unwrap().0;
    let (new, full) = open.split_once("Opening::Full(label) => {").unwrap();
    let (before, created) = new.split_once("if let Err(error) = create(").unwrap();
    assert!(before.contains(".admit_main_window(&target, opener);") && before.contains("))?"));
    assert!(created.contains("return Ok(false);\n            }\n") && created.contains("Ok(true)"));
    assert!(full.contains("bring_forward(&window);") && full.contains("Ok(false)"));
    assert_eq!(open.matches("Ok(true)").count(), 1);
    // Nor does a refusal, or a link that leads to the browser or another program.
    let (_, follow) = include_str!("../media.rs").split_once("\npub fn follow_media_link(").unwrap();
    let follow = follow.split_once("\n}\n").unwrap().0;
    assert!(follow.contains("return opened.unwrap_or(false);") && follow.trim_end().ends_with("false"));
}

/// What a section of Companion Settings shows is the same everywhere, but only the window where the user
/// has asked for something says how that went.
#[test]
fn every_window_hears_what_has_changed_and_one_how_it_went() {
    use crate::settings_entry::{Message, SavedLoginAction};
    use crate::shell::{ActionResult, SavedLoginSnapshot, SavedLoginView, addressed};

    let mains = || vec![MAIN.to_owned(), SECOND.to_owned(), THIRD.to_owned()];
    let snapshot = SavedLoginSnapshot { https_eligible: true, ..Default::default() };
    let login = |result| Message::SavedLogin(SavedLoginView { snapshot: snapshot.clone(), result });
    let forgotten = || Some(ActionResult::new(SavedLoginAction::Forget, Ok(())));
    let told = addressed(mains(), Some(SECOND), login(forgotten()));
    // The answer comes last, after the news that the page shows it with.
    let expected =
        [(MAIN.into(), login(None)), (THIRD.into(), login(None)), (SECOND.into(), login(forgotten()))];
    assert_eq!(told, expected);
    // Without anybody who has asked, all hear the same.
    let told = addressed(mains(), None, login(forgotten()));
    assert_eq!(told.len(), 3);
    assert!(told.iter().all(|(_, it)| *it == login(None)));

    // These belong to one window.
    let own = [
        || Message::Open,
        || Message::WindowState { maximized: true },
        || Message::ResetFailed { message: "x" },
    ];
    for own in own {
        assert_eq!(addressed(mains(), Some(MAIN), own()), [(MAIN.to_owned(), own())]);
        assert!(addressed(mains(), None, own()).is_empty());
    }
    // The window may have closed since. Then `tell` finds nobody.
    assert_eq!(addressed(Vec::new(), Some(SECOND), login(None)).len(), 1);
}
