use std::fs;

use tauri::async_runtime::block_on;

use super::*;
use crate::activation::Activations;
use crate::config::{self, Config, Loaded};
use crate::guard::MAIN;
use crate::origin::InstallOrigin;
use crate::reset;
use crate::shell::Ended;
use crate::test_dir::TempDir;
use crate::vault::Vault;
use crate::vault::fake::FakeStore;

const SECOND: &str = "main-2";
/// What a maximized window has on a screen with 1920 × 1080 pixels.
const FULL: (u32, u32) = (1920, 1040);

fn origin() -> InstallOrigin {
    InstallOrigin::parse("https://cc.example").unwrap()
}

fn normal(width: u32, height: u32) -> WindowSize {
    WindowSize { width, height, maximized: false }
}

fn maximized(width: u32, height: u32) -> WindowSize {
    WindowSize { width, height, maximized: true }
}

/// What a launch starts with that finds this configuration.
fn launched(dir: &TempDir, main_window: Option<WindowSize>) -> Shell {
    dir.paths().create().unwrap();
    let config = Config { main_window, ..Config::new(origin()) };
    config::save(&dir.paths().config_file(), &config).unwrap();
    Shell::new(dir.paths(), Vault::new(FakeStore::default()))
}

/// The window opens as Companion wants it to, but the user can't have changed it yet.
fn open(shell: &Shell, label: &str, opener: Option<&str>) {
    let size = shell.size_to_open(opener);
    let state = &mut *shell.state();
    state.phase = Phase::Connected;
    state.mains.opened(label, &origin());
    state.mains.follow_size(label, Track::new(size, (size.width, size.height)));
}

/// Like [`open`], and it is there by now.
fn settled(shell: &Shell, label: &str, opener: Option<&str>) {
    open(shell, label, opener);
    let size = shell.size_to_open(opener);
    let size = if opener.is_none() { shell.state().mains.track(label).unwrap().size } else { size };
    let look = if size.maximized { maximized(FULL.0, FULL.1) } else { size };
    shell.window_settles(label, look);
}

/// What the next launch would find.
fn on_disk(dir: &TempDir) -> Config {
    match config::load(&dir.paths().config_file()) {
        Loaded::Configured(config) => config,
        other => panic!("{other:?}"),
    }
}

fn surface(width: u32, height: u32) -> Surface {
    Surface {
        visible: true,
        minimized: false,
        maximized: false,
        fullscreen: false,
        lowered: false,
        size: PhysicalSize::new(width, height),
        scale: 1.0,
    }
}

#[test]
fn a_size_is_told_in_css_pixels() {
    for (width, height, scale, expected) in [
        (1000, 700, 1.0, normal(1000, 700)),
        (1250, 875, 1.25, normal(1000, 700)),
        (1500, 1050, 1.5, normal(1000, 700)),
        (2000, 1400, 2.0, normal(1000, 700)),
    ] {
        assert_eq!(Surface { scale, ..surface(width, height) }.look(), Some(expected), "{scale}");
    }
    // It never drifts, however often a window is closed and opened.
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 3.0] {
        for length in 480..1500_u32 {
            let pixels = (f64::from(length) * scale).round() as u32;
            let look = Surface { scale, ..surface(pixels, pixels) }.look();
            assert_eq!(look, Some(normal(length, length)), "{length} {scale}");
        }
    }
    for lowered in [false, true] {
        let full = Surface { maximized: true, lowered, ..surface(FULL.0, FULL.1) };
        assert_eq!(full.look(), Some(maximized(FULL.0, FULL.1)));
    }
}

#[test]
fn a_window_that_nobody_sees_as_it_is_says_nothing() {
    let usual = || surface(1000, 700);
    for (nothing, why) in [
        (Surface { visible: false, ..usual() }, "hidden"),
        (Surface { minimized: true, ..usual() }, "minimized"),
        (Surface { minimized: true, maximized: true, ..usual() }, "minimized, and maximized before"),
        (Surface { fullscreen: true, ..usual() }, "full screen"),
        (Surface { fullscreen: true, maximized: true, ..usual() }, "full screen, and maximized before"),
        (Surface { lowered: true, ..usual() }, "with a title bar, which the user hasn't asked for"),
        (surface(0, 0), "no size"),
        (surface(1000, 0), "no height"),
        (surface(u32::MAX, 700), "too large"),
        (Surface { scale: 0.0, ..usual() }, "scale 0"),
        (Surface { scale: -1.0, ..usual() }, "negative scale"),
        (Surface { scale: f64::NAN, ..usual() }, "no scale"),
        (Surface { scale: f64::INFINITY, ..usual() }, "infinite scale"),
        (Surface { scale: 1e-300, ..usual() }, "tiny scale"),
    ] {
        assert_eq!(nothing.look(), None, "{why}");
    }
}

#[test]
fn a_maximized_window_remembers_what_it_goes_back_to() {
    let mut track = Track::new(WindowSize::DEFAULT, (1280, 860));
    track.settle(normal(1280, 860));
    track.observe(maximized(FULL.0, FULL.1));
    // Nobody has changed it before.
    assert_eq!(track.size(), maximized(1280, 860));
    track.observe(normal(1280, 860));
    track.observe(normal(1000, 700));
    track.observe(maximized(FULL.0, FULL.1));
    // On another monitor.
    track.observe(maximized(2560, 1400));
    assert_eq!(track.size(), maximized(1000, 700));
    track.observe(normal(1000, 700));
    assert_eq!(track.size(), normal(1000, 700));
}

/// On X11, the size may come before the news that the window is maximized.
#[test]
fn a_size_that_belongs_to_maximizing_is_not_one_to_go_back_to() {
    let mut track = Track::new(normal(1000, 700), (1000, 700));
    track.settle(normal(1000, 700));
    track.observe(normal(1100, 720));
    track.observe(normal(FULL.0, FULL.1));
    track.observe(maximized(FULL.0, FULL.1));
    assert_eq!(track.size(), maximized(1100, 720));
    // And back, in the other order.
    track.observe(normal(FULL.0, FULL.1));
    track.observe(normal(1100, 720));
    assert_eq!(track.size(), normal(1100, 720));
}

/// With Openbox, the news come first, in both directions.
#[test]
fn news_before_the_size_change_nothing_either() {
    let full = |is_maximized| WindowSize { maximized: is_maximized, ..normal(FULL.0, FULL.1) };
    let mut track = Track::new(maximized(1100, 740), (1100, 740));
    track.settle(full(true));
    for turn in 0..4 {
        // Some of these come more than once.
        for look in [full(false), full(false), normal(1100, 740), normal(1100, 740)] {
            track.observe(look);
            assert_eq!(track.size(), normal(1100, 740), "{turn}: {look:?}");
        }
        for look in [maximized(1100, 740), maximized(1100, 740), full(true), full(true)] {
            track.observe(look);
        }
        assert_eq!(track.size(), maximized(1100, 740), "{turn}");
    }

    // The user has dragged an edge before that, so there is an older size.
    track.observe(full(false));
    for look in [normal(1100, 740), normal(1010, 700), normal(1000, 690)] {
        track.observe(look);
    }
    track.observe(maximized(1000, 690));
    track.observe(full(true));
    assert_eq!(track.size(), maximized(1000, 690));
    // Restored before it was larger.
    track.observe(full(false));
    track.observe(normal(1000, 690));
    track.observe(normal(990, 680));
    track.observe(maximized(990, 680));
    track.observe(normal(990, 680));
    assert_eq!(track.size(), normal(990, 680));
}

/// A maximized window that gets another size much later is on another monitor. That tells nothing about
/// what came first back then.
#[test]
fn another_monitor_later_is_not_a_late_size() {
    let mut track = Track::new(normal(1000, 700), (1000, 700));
    track.settle(normal(1000, 700));
    let began = Instant::now();
    track.observe_at(normal(1100, 720), began);
    track.observe_at(normal(FULL.0, FULL.1), began);
    track.observe_at(maximized(FULL.0, FULL.1), began);
    track.observe_at(maximized(2560, 1400), began + RESIZED_WITHIN);
    assert_eq!(track.size(), maximized(1100, 720));
    track.observe_at(normal(1100, 720), began + 2 * RESIZED_WITHIN);
    assert_eq!(track.size(), normal(1100, 720));
}

#[test]
fn how_a_window_opens_is_not_what_the_user_wants() {
    let wanted = maximized(1000, 700);
    let mut track = Track::new(wanted, (1000, 700));
    // Whatever the system does with it until it is there.
    for passing in [normal(1000, 700), normal(1280, 860), normal(480, 400), maximized(FULL.0, FULL.1)] {
        track.observe(passing);
        assert_eq!(track.size(), wanted, "{passing:?}");
    }
    track.settle(maximized(FULL.0, FULL.1));
    assert_eq!(track.size(), wanted);
    // Only once.
    track.settle(normal(500, 500));
    assert_eq!(track.size(), wanted);
    track.observe(normal(1000, 700));
    assert_eq!(track.size(), normal(1000, 700));
}

/// The next launch may have the large screen again.
#[test]
fn a_window_that_had_to_become_smaller_keeps_its_size_until_the_user_changes_it() {
    for maximized in [false, true] {
        let wanted = WindowSize { maximized, ..normal(1900, 1000) };
        let mut track = Track::new(wanted, (1366, 728));
        track.settle(if maximized { WindowSize { maximized, ..normal(1366, 768) } } else { normal(1366, 728) });
        if maximized {
            // On X11, it may hear of that before it is smaller.
            track.observe(normal(1366, 768));
        }
        track.observe(normal(1366, 728));
        assert_eq!(track.size(), normal(1900, 1000));
        track.observe(normal(1200, 700));
        assert_eq!(track.size(), normal(1200, 700));
    }
}

#[test]
fn the_first_window_opens_like_the_last_one_and_all_others_like_the_one_beside_them() {
    let dir = TempDir::new("size-open");
    assert_eq!(launched(&dir, None).size_to_open(None), WindowSize::DEFAULT);
    let shell = launched(&dir, Some(maximized(1000, 700)));
    assert_eq!(shell.size_to_open(None), maximized(1000, 700));
    settled(&shell, MAIN, None);
    // Not maximized, but as large as the other one will be again.
    assert_eq!(shell.size_to_open(Some(MAIN)), normal(1000, 700));
    settled(&shell, SECOND, Some(MAIN));
    shell.window_looks(SECOND, normal(900, 600));
    assert_eq!(shell.size_to_open(Some(SECOND)), normal(900, 600));
    assert_eq!(shell.size_to_open(Some(MAIN)), normal(1000, 700));
    // The one that has asked for it is gone, but it isn't the first one.
    assert_eq!(shell.size_to_open(None), normal(900, 600));
    assert_eq!(shell.size_to_open(Some("main-7")), normal(900, 600));
}

#[test]
fn the_window_that_was_used_last_decides() {
    let dir = TempDir::new("size-owner");
    let shell = launched(&dir, None);
    settled(&shell, MAIN, None);
    // Nobody has changed anything, so there is nothing to save.
    assert_eq!(shell.window_focused(MAIN), None);
    assert_eq!(shell.state().main_window, None);
    let remembered = |shell: &Shell| shell.state().main_window;

    assert!(shell.window_looks(MAIN, normal(1000, 700)).is_some());
    settled(&shell, SECOND, Some(MAIN));
    assert!(shell.window_looks(SECOND, normal(900, 600)).is_some());
    assert_eq!(remembered(&shell), Some(normal(900, 600)));
    // One behind it, for example because its monitor is gone.
    assert_eq!(shell.window_looks(MAIN, normal(700, 500)), None);
    assert_eq!(remembered(&shell), Some(normal(900, 600)));
    assert!(shell.window_focused(MAIN).is_some());
    assert_eq!(remembered(&shell), Some(normal(700, 500)));
    // Neither do other windows matter.
    for other in ["setup", "social-0123456789abcdef0123456789abcdef", "main-9", "dialog-1", "media-1"] {
        assert_eq!(shell.window_looks(other, normal(555, 555)), None, "{other}");
        assert_eq!(shell.window_focused(other), None, "{other}");
    }
    assert_eq!(remembered(&shell), Some(normal(700, 500)));

    // The last one that closes has the last word.
    shell.window_closes(MAIN, Some(normal(700, 500)));
    assert_eq!(on_disk(&dir).main_window, Some(normal(700, 500)));
    shell.main_closed(MAIN);
    shell.window_closes(SECOND, Some(maximized(FULL.0, FULL.1)));
    assert_eq!(on_disk(&dir).main_window, Some(maximized(900, 600)));
}

/// Setup or recovery is shown, or nothing yet.
#[test]
fn nothing_is_remembered_while_creatorcrate_is_not_shown() {
    let dir = TempDir::new("size-connected");
    let shell = launched(&dir, Some(normal(1000, 700)));
    settled(&shell, MAIN, None);
    shell.state().phase = Phase::Idle;
    assert_eq!(shell.window_looks(MAIN, normal(900, 600)), None);
    shell.window_closes(MAIN, Some(normal(900, 600)));
    assert_eq!(on_disk(&dir).main_window, Some(normal(1000, 700)));
    // What the user has done meanwhile counts as soon as it is.
    shell.state().phase = Phase::Connected;
    assert!(shell.window_settles(MAIN, normal(900, 600)).is_some());
    assert_eq!(shell.state().main_window, Some(normal(900, 600)));
}

#[test]
fn only_the_latest_change_is_saved_after_a_while() {
    let dir = TempDir::new("size-later");
    let shell = launched(&dir, None);
    settled(&shell, MAIN, None);
    let first = shell.window_looks(MAIN, normal(1000, 700)).unwrap();
    let second = shell.window_looks(MAIN, normal(1001, 701)).unwrap();
    assert!(second > first);
    assert_eq!(shell.window_looks(MAIN, normal(1001, 701)), None, "nothing new");
    assert_eq!(shell.save_window_size_of(first), None);
    assert_eq!(on_disk(&dir).main_window, None);
    assert_eq!(shell.save_window_size_of(second), Some(true));
    assert_eq!(on_disk(&dir).main_window, Some(normal(1001, 701)));

    // What is in the file already isn't written again.
    let file = dir.paths().config_file();
    fs::write(&file, "untouched").unwrap();
    assert_eq!(shell.save_window_size_of(second), Some(true));
    shell.save_window_size();
    assert_eq!(fs::read_to_string(&file).unwrap(), "untouched");
}

#[test]
fn a_save_that_fails_can_be_tried_again() {
    let dir = TempDir::new("size-again");
    let file = dir.paths().config_file();
    let shell = launched(&dir, None);
    settled(&shell, MAIN, None);
    let revision = shell.window_looks(MAIN, normal(1000, 700)).unwrap();
    // A directory in the file's place fails the save on every platform.
    fs::remove_file(&file).unwrap();
    fs::create_dir_all(file.join("occupied")).unwrap();
    assert_eq!(shell.save_window_size_of(revision), Some(false));
    fs::remove_dir_all(&file).unwrap();
    assert_eq!(shell.save_window_size_of(revision), Some(true));
    assert_eq!(on_disk(&dir).main_window, Some(normal(1000, 700)));
}

#[test]
fn a_window_that_closes_does_not_wait() {
    let dir = TempDir::new("size-close");
    // Also if the system can't tell any more, or if it is minimized.
    for (look, expected) in [
        (Some(normal(900, 600)), normal(900, 600)),
        (Some(maximized(FULL.0, FULL.1)), maximized(1000, 700)),
        (None, normal(1000, 700)),
    ] {
        let shell = launched(&dir, None);
        settled(&shell, MAIN, None);
        shell.window_looks(MAIN, normal(1000, 700)).unwrap();
        assert_eq!(on_disk(&dir).main_window, None);
        shell.window_closes(MAIN, look);
        assert_eq!(on_disk(&dir).main_window, Some(expected), "{look:?}");
    }
    // One that was maximized and then minimized.
    let shell = launched(&dir, None);
    settled(&shell, MAIN, None);
    shell.window_looks(MAIN, maximized(FULL.0, FULL.1)).unwrap();
    shell.window_closes(MAIN, None);
    assert_eq!(on_disk(&dir).main_window, Some(maximized(1280, 860)));
}

#[test]
fn a_reset_forgets_the_size_and_no_late_save_brings_the_file_back() {
    let dir = TempDir::new("size-reset");
    let file = dir.paths().config_file();
    let shell = launched(&dir, None);
    fs::write(dir.paths().legacy_import_marker(), "").unwrap();
    settled(&shell, MAIN, None);
    shell.state().detached_dialogs_enabled = false;
    let late = shell.window_looks(MAIN, maximized(FULL.0, FULL.1)).unwrap();
    let activations = Activations::default();

    // Every moment at which it could come, with its own number and with the latest.
    let try_all = |when: &str| {
        let latest = shell.state().size_revision;
        assert!(latest > late, "{when}");
        assert_eq!(shell.save_window_size_of(late), None, "{when}");
        shell.save_window_size_of(latest);
        shell.save_window_size();
        // The window still is there for a moment.
        assert_eq!(shell.window_looks(MAIN, normal(700, 500)), None, "{when}");
        assert_eq!(shell.window_focused(MAIN), None, "{when}");
        shell.window_closes(MAIN, Some(normal(700, 500)));
        assert_eq!(shell.state().main_window, None, "{when}");
        assert!(shell.state().detached_dialogs_enabled, "{when}");
    };
    let conclude = |session| {
        let ended = Ended { social_poster: true, session, saved_logins: Ok(()) };
        block_on(shell.conclude_reset(&activations, Duration::ZERO, ended))
    };

    shell.begin_reset(&activations).unwrap();
    fs::remove_file(&file).unwrap();
    try_all("resetting");
    assert!(!file.exists());
    assert!(!conclude(false));
    try_all("unfinished");
    assert!(!file.exists());
    shell.begin_reset(&activations).unwrap();
    assert!(conclude(true));
    try_all("complete");
    assert!(!file.exists() && !reset::is_unfinished(&dir.paths()));
    assert!(dir.paths().legacy_import_marker().exists());

    // Everything is as usual with the next server.
    shell.save_origin(origin()).unwrap();
    assert_eq!(on_disk(&dir), Config::new(origin()));
    shell.main_closed(MAIN);
    assert_eq!(shell.size_to_open(None), WindowSize::DEFAULT);
}

/// Setup on the first launch, and a launch for nothing but a link.
#[test]
fn without_an_install_url_no_file_appears() {
    let dir = TempDir::new("size-unconfigured");
    dir.paths().create().unwrap();
    let shell = Shell::new(dir.paths(), Vault::new(FakeStore::default()));
    assert_eq!(shell.size_to_open(None), WindowSize::DEFAULT);
    shell.window_focused("setup");
    shell.window_closes("setup", Some(normal(600, 690)));
    shell.save_window_size();
    shell.save_window_size_of(0);
    assert!(!dir.paths().config_file().exists());
    assert!(!reset::has_local_state(&dir.paths()));
}

#[test]
fn the_size_outlasts_a_logout_and_another_install_url() {
    let dir = TempDir::new("size-logout");
    let shell = launched(&dir, None);
    settled(&shell, MAIN, None);
    shell.window_looks(MAIN, normal(1000, 700)).unwrap();
    // Everything that is saved contains it, whatever it was saved for.
    let logout = "https://cc.example/logout".parse().unwrap();
    shell.update_login(|login, origin| login.submitted(MAIN, origin, &logout));
    let saved = on_disk(&dir);
    assert!(saved.auto_login_paused);
    assert_eq!(saved.main_window, Some(normal(1000, 700)));
    shell.save_origin(InstallOrigin::parse("https://other.example").unwrap()).unwrap();
    assert_eq!(on_disk(&dir).main_window, Some(normal(1000, 700)));
}

/// The builder has no getters, so this reads how it is used.
#[test]
fn the_first_window_is_only_seen_once_it_is_maximized() {
    let source = include_str!("../../windows.rs");
    let create = source.split_once("\npub(super) fn create(").unwrap().1.split_once("\n}\n").unwrap().0;
    let at = |part: &str| create.find(part).unwrap_or_else(|| panic!("{part}"));
    assert!(at(".visible(visible && !shown_later)") < at("placement::prepare(main, &place).build()"));
    assert!(at("placement::prepare(main, &place).build()") < at("bring_forward(&window);"));
    // It isn't followed before that, and nothing can happen to it before Companion knows what it wants.
    assert!(at("bring_forward(&window);") < at("size::shown(app, label);"));
    assert!(at("mains.follow_size(label, ") < at("WebviewWindowBuilder::new("));
    // Social Poster and Companion's other windows have nothing to do with this.
    for other in [include_str!("../../../social/window.rs"), include_str!("../../../detached.rs"), include_str!("../../../media.rs")] {
        for never in ["main_window", "WindowSize", "size::"] {
            assert!(!other.contains(never), "{never}");
        }
    }
}
