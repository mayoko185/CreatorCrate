//! Whole sessions against a server on this computer. A thread does for every window what its
//! page would do.

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use tauri::async_runtime::{JoinHandle, block_on};

use super::*;
use crate::activation::Activation;
use crate::lifecycle::{Lifecycle, Verdict, Work};
use crate::reset;
use crate::social::media::tests::project;
use crate::social::mock_server::{CreatorCrate, INTENT, SESSION, TOKEN, Trouble, asset};
use crate::social::poster::SocialPoster;
use crate::social::trust::TrustStore;
use crate::social::trust::tests::store;
use crate::test_dir::TempDir;

const LIMIT: Duration = Duration::from_secs(20);

/// What a page does by itself.
#[derive(Clone, Copy, PartialEq)]
enum Page {
    /// Loads and confirms.
    Works,
    /// Loads, but nothing after that.
    Hangs,
    /// Never loads.
    Blank,
    /// The system can't even create the window.
    Missing,
}

#[derive(Default)]
struct Seen {
    opened: Vec<SessionId>,
    closed: Vec<SessionId>,
    titles: Vec<String>,
    alerts: Vec<String>,
}

#[derive(Clone)]
struct Windows {
    page: Page,
    seen: Arc<Mutex<Seen>>,
    views: Arc<Mutex<Option<Views>>>,
}

impl Host for Windows {
    fn open(&self, session: &SessionId, wanted: Box<dyn Fn() -> bool + Send>) -> bool {
        if !wanted() || self.page == Page::Missing {
            return false;
        }
        self.seen.lock().unwrap().opened.push(session.clone());
        self.changed(session);
        true
    }

    fn changed(&self, session: &SessionId) {
        if self.page == Page::Blank {
            return;
        }
        let views = self.views.lock().unwrap().clone().unwrap();
        let (session, confirms) = (session.clone(), self.page == Page::Works);
        std::thread::spawn(move || {
            let snapshot = views.snapshot(&session);
            if confirms && matches!(snapshot, Ok(Snapshot::Publishing { .. })) {
                let _ = views.confirm_shown(&session);
            }
        });
    }

    fn rename(&self, _: &SessionId, title: &str) {
        self.seen.lock().unwrap().titles.push(title.into());
    }

    fn close(&self, session: &SessionId) {
        self.seen.lock().unwrap().closed.push(session.clone());
    }

    fn windows(&self) -> Vec<SessionId> {
        let seen = self.seen.lock().unwrap();
        seen.opened.iter().filter(|session| !seen.closed.contains(session)).cloned().collect()
    }

    fn alert(&self, text: &str) {
        self.seen.lock().unwrap().alerts.push(text.into());
    }
}

pub struct Setup {
    pub views: Views,
    pub poster: SocialPoster,
    pub trust: Arc<TrustStore>,
    pub dir: TempDir,
    seen: Arc<Mutex<Seen>>,
}

fn setup_with(name: &str, page: Page, time: Duration) -> Setup {
    let dir = TempDir::new(name);
    let trust = Arc::new(store(&dir));
    let poster = SocialPoster::new(dir.paths(), trust.clone());
    let windows = Windows {
        page,
        seen: Arc::default(),
        views: Arc::default(),
    };
    let views = Views::with(windows.clone(), time, time);
    *windows.views.lock().unwrap() = Some(views.clone());
    poster.attach(Arc::new(views.clone()));
    Setup {
        views,
        poster,
        trust,
        dir,
        seen: windows.seen,
    }
}

/// One session whose window can't be created, or not be closed, before [`Self::release`]. It
/// never sends or stores anything.
pub struct Stuck {
    pub poster: SocialPoster,
    system: Arc<StuckSystem>,
    running: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct StuckSystem(Mutex<StuckWindows>, Condvar);

#[derive(Default)]
struct StuckWindows {
    opens: bool,
    closes: bool,
    asked: bool,
    open: Vec<SessionId>,
}

impl Host for Arc<StuckSystem> {
    fn open(&self, session: &SessionId, wanted: Box<dyn Fn() -> bool + Send>) -> bool {
        self.0.lock().unwrap().asked = true;
        self.1.notify_all();
        let windows = self.0.lock().unwrap();
        let mut windows = self.1.wait_while(windows, |windows| !windows.opens).unwrap();
        let opened = wanted();
        windows.open.extend(opened.then(|| session.clone()));
        self.1.notify_all();
        opened
    }

    fn changed(&self, _: &SessionId) {}

    fn rename(&self, _: &SessionId, _: &str) {}

    fn close(&self, session: &SessionId) {
        let mut windows = self.0.lock().unwrap();
        if windows.closes {
            windows.open.retain(|open| open != session);
        }
    }

    fn windows(&self) -> Vec<SessionId> {
        self.0.lock().unwrap().open.clone()
    }

    fn alert(&self, _: &str) {
        panic!("the user has reset Companion");
    }
}

impl Stuck {
    pub fn while_opening(dir: &TempDir) -> Self {
        Self::new(dir, false)
    }

    pub fn while_closing(dir: &TempDir) -> Self {
        Self::new(dir, true)
    }

    /// Returns once the session has got that far.
    fn new(dir: &TempDir, opens: bool) -> Self {
        let system = Arc::new(StuckSystem::default());
        system.0.lock().unwrap().opens = opens;
        let poster = SocialPoster::new(dir.paths(), Arc::new(store(dir)));
        poster.attach(Arc::new(Views::new(system.clone())));
        let running = Some(poster.refuse_damaged(Work::unobserved()));
        let windows = system.0.lock().unwrap();
        let waiting = |it: &mut StuckWindows| if opens { it.open.is_empty() } else { !it.asked };
        let (windows, late) = system.1.wait_timeout_while(windows, LIMIT, waiting).unwrap();
        assert!(!late.timed_out());
        drop(windows);
        Self { poster, system, running }
    }

    /// From now on the system does what it is told. Waits until the session has ended, which a
    /// reset must have asked for.
    pub fn release(&mut self) {
        let mut windows = self.system.0.lock().unwrap();
        (windows.opens, windows.closes) = (true, true);
        drop(windows);
        self.system.1.notify_all();
        block_on(self.running.take().unwrap()).unwrap();
    }

    pub fn windows(&self) -> usize {
        self.system.windows().len()
    }
}

pub fn setup(name: &str) -> Setup {
    setup_with(name, Page::Works, LIMIT)
}

/// What the page of this session gets, as JSON.
pub fn json_of(views: &Views, session: &SessionId) -> Value {
    serde_json::to_value(views.snapshot(session).unwrap()).unwrap()
}

impl Setup {
    pub fn start(&self, link: &str) -> JoinHandle<()> {
        self.poster.start(Activation::parse(link).unwrap(), Work::unobserved())
    }

    /// The latest window.
    fn session(&self) -> SessionId {
        self.seen.lock().unwrap().opened.last().unwrap().clone()
    }

    /// Waits until the page of the latest window gets something with this phase.
    pub fn wait_for(&self, phase: &str) -> Value {
        let begun = Instant::now();
        loop {
            let session = self.seen.lock().unwrap().opened.last().cloned();
            let snapshot = session.and_then(|session| self.views.snapshot(&session).ok());
            if let Some(snapshot) = snapshot {
                let snapshot = serde_json::to_value(snapshot).unwrap();
                if snapshot["phase"] == phase {
                    return snapshot;
                }
            }
            assert!(begun.elapsed() < LIMIT, "{phase}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn answer(&self, question: &Value, decision: Decision) {
        let id = question["id"].as_str().unwrap();
        self.views.answer(&self.session(), id, decision).unwrap();
    }

    /// Trusts everything and returns the session once its post is ready.
    pub fn publish(&self, cc: &CreatorCrate) -> SessionId {
        self.trust.trust_server(&cc.server.origin()).unwrap();
        let before = self.seen.lock().unwrap().opened.len();
        let running = self.start(&cc.link());
        while self.seen.lock().unwrap().opened.len() == before {
            std::thread::sleep(Duration::from_millis(5));
        }
        let session = self.session();
        while !running.inner().is_finished() {
            if let Ok(Snapshot::Question { id, .. }) = self.views.snapshot(&session) {
                let _ = self.views.answer(&session, &id, Decision::AllowProject);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(self.views.ready_post(&session).is_ok(), "{:?}", self.views.snapshot(&session));
        session
    }

    /// Like the event of the window that it is gone.
    pub fn close(&self, session: &SessionId) {
        self.poster.cancel(session);
        self.views.closed(session);
    }
}

/// `a.png` is on this computer, `b 猫.txt` only on the server. X only has the second one.
pub fn post(dir: &TempDir) -> (CreatorCrate, PathBuf) {
    let (folder, named) = project(dir, "Item");
    let original = folder.join("final").join("a.png");
    let picture = crate::social::preview::tests::png(400, 200);
    fs::write(&original, &picture).unwrap();
    let at = Some(format!(r"{named}\final\a.png"));
    let mut text = asset(2, "b 猫.txt", 5, None);
    text["extension"] = "txt".into();
    text["mimeType"] = "text/plain".into();
    text["role"] = "attachment".into();
    let platforms = [
        ("bluesky", vec![text.clone()]),
        ("patreon", vec![text.clone(), asset(1, "a.png", picture.len(), at)]),
    ];
    let files: [(u64, &[u8]); 2] = [(1, &picture), (2, b"12345")];
    (CreatorCrate::new(&platforms, &files), original)
}

fn staged_files(dir: &TempDir) -> usize {
    let sessions = fs::read_dir(dir.paths().social_staging()).into_iter().flatten().flatten();
    sessions.count()
}

#[test]
fn a_session_asks_twice_and_then_shows_the_post() {
    let setup = setup("views-whole");
    let (cc, _) = post(&setup.dir);
    let origin = cc.server.origin().to_string();
    let running = setup.start(&cc.link());

    let question = setup.wait_for("question");
    assert_eq!((&question["server"], &question["folder"]), (&json!(origin), &Value::Null));
    assert_eq!(question["parent"], Value::Null);
    assert!(cc.log().is_empty(), "nothing is sent before the answer");
    let session = setup.session();
    for wrong in ["", "0", "-1", "99999999", "true"] {
        assert_eq!(setup.views.answer(&session, wrong, Decision::AllowServer), Err(Unknown));
    }
    let first = question["id"].as_str().unwrap();
    for wrong in [Decision::AllowProject, Decision::AllowParent] {
        assert_eq!(setup.views.answer(&session, first, wrong), Err(Unknown), "{wrong:?}");
    }
    setup.answer(&question, Decision::AllowServer);

    // The other permission is a question of its own, which the first answer can't give.
    let begun = Instant::now();
    let folder = loop {
        let next = setup.wait_for("question");
        if next["id"] != question["id"] {
            break next;
        }
        assert!(begun.elapsed() < LIMIT);
    };
    assert_eq!(folder["server"], origin.as_str());
    assert!(folder["folder"].as_str().unwrap().ends_with("Item"));
    assert!(folder["parent"].as_str().unwrap().ends_with("projects"));
    assert_eq!(setup.views.answer(&session, first, Decision::AllowProject), Err(Unknown));
    let second = folder["id"].as_str().unwrap();
    assert_eq!(setup.views.answer(&session, second, Decision::AllowServer), Err(Unknown));
    assert_eq!(cc.statuses(), ["staging", "staging"]);
    setup.answer(&folder, Decision::AllowParent);
    block_on(running).unwrap();

    let view = setup.wait_for("publishing");
    assert_eq!(view["ready"], true);
    assert_eq!((&view["release"], &view["title"]), (&json!(12), &json!("Title")));
    assert_eq!((&view["server"], &view["hasDownloads"]), (&json!(origin), &json!(true)));
    let platforms = view["platforms"].as_array().unwrap();
    assert_eq!(platforms.iter().map(|it| &it["id"]).collect::<Vec<_>>(), ["bluesky", "patreon"]);
    assert_eq!(platforms[0]["title"], Value::Null);
    assert_eq!(platforms[1]["title"], "Title");
    assert_eq!(
        platforms[1]["assets"],
        json!([
            { "id": "2", "name": "b 猫.txt", "role": "Attachment", "size": 5, "kind": "text",
              "local": false, "location": "final/b 猫.txt", "problem": null },
            { "id": "1", "name": "a.png", "role": "Primary", "kind": "image", "local": true,
              "size": crate::social::preview::tests::png(400, 200).len(),
              "location": "final/a.png", "problem": null },
        ])
    );
    assert_eq!(setup.seen.lock().unwrap().titles, ["Title"]);
    assert_eq!(cc.statuses(), ["ready", "ready"]);

    // Closing the window ends the use of the files, and changes nothing on the server.
    let requests = cc.log().len();
    assert!(setup.poster.is_active());
    setup.close(&session);
    assert!(!setup.poster.is_active() && !setup.views.any());
    assert_eq!((cc.statuses(), cc.log().len()), (vec!["ready".into(), "ready".into()], requests));
    assert_eq!(staged_files(&setup.dir), 1, "the browser may still read them");
}

#[test]
fn only_what_was_offered_can_be_allowed() {
    let server = InstallOrigin::parse("https://cc.example").unwrap();
    let folder = |parent: Option<&str>| Question::TrustFolder {
        server: server.clone(),
        folder: r"G:\000006-slug".into(),
        parent: parent.map(str::to_owned),
    };
    use Decision::*;
    let accepted = |question: &Question| -> Vec<Decision> {
        let all = [AllowServer, AllowParent, AllowProject, Decline].into_iter();
        all.filter(|decision| question.accepts(*decision)).collect()
    };
    assert_eq!(accepted(&Question::TrustServer { server: server.clone() }), [AllowServer, Decline]);
    assert_eq!(accepted(&folder(None)), [AllowProject, Decline]);
    assert_eq!(accepted(&folder(Some(r"G:\projects"))), [AllowParent, AllowProject, Decline]);
}

#[test]
fn the_server_hears_ready_only_after_the_page_has_confirmed() {
    let setup = setup_with("views-gate", Page::Hangs, LIMIT);
    let (cc, _) = post(&setup.dir);
    setup.trust.trust_server(&cc.server.origin()).unwrap();
    let running = setup.start(&cc.link());
    let question = setup.wait_for("question");
    let session = setup.session();
    assert_eq!(setup.views.confirm_shown(&session), Err(Unknown), "there is no post yet");
    setup.answer(&question, Decision::Decline);

    let view = setup.wait_for("publishing");
    assert_eq!(view["ready"], false);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(cc.statuses(), ["staging", "staging"]);
    assert!(setup.views.ready_post(&session).is_err(), "nothing can be dragged before");
    assert!(!cc.log().iter().skip(3).any(|line| line.starts_with("PATCH")));
    setup.views.confirm_shown(&session).unwrap();
    block_on(running).unwrap();
    assert_eq!(cc.statuses(), ["ready", "ready"]);
    assert_eq!(setup.wait_for("publishing")["ready"], true);
    // The denied folder was replaced by downloads.
    let local: Vec<_> = view["platforms"][1]["assets"].as_array().unwrap().iter().map(|it| &it["local"]).collect();
    assert_eq!(local, [false, false]);
}

#[test]
fn a_page_that_never_shows_the_post_fails_it() {
    let setup = setup_with("views-hangs", Page::Hangs, Duration::from_millis(400));
    let cc = CreatorCrate::new(&[("x", vec![]), ("bluesky", vec![])], &[]);
    setup.trust.trust_server(&cc.server.origin()).unwrap();
    block_on(setup.start(&cc.link())).unwrap();
    assert!(!cc.statuses().contains(&"ready".into()) && !cc.statuses().contains(&"staging".into()));
    let seen = setup.seen.lock().unwrap();
    assert_eq!((seen.closed.len(), seen.alerts.len()), (1, 1));
    assert!(seen.alerts[0].contains("manual_companion_unavailable"));
    assert!(!setup.views.any());
}

#[test]
fn a_failure_without_a_window_is_never_silent() {
    for page in [Page::Missing, Page::Blank] {
        let setup = setup_with("views-no-window", page, Duration::from_millis(200));
        let (cc, _) = post(&setup.dir);
        setup.trust.trust_server(&cc.server.origin()).unwrap();
        block_on(setup.start(&cc.link())).unwrap();
        block_on(setup.start(&cc.link().replace("v=2", "v=1"))).unwrap();
        assert!(cc.log().is_empty(), "the link stays unused");
        let seen = setup.seen.lock().unwrap();
        assert_eq!(seen.alerts.len(), 2);
        assert!(seen.alerts[0].contains("window couldn’t be opened"));
        assert!(seen.alerts[1].contains("unsupported_social_workflow"));
        for alert in &seen.alerts {
            assert!(!alert.contains(&INTENT[..8]) && !alert.contains("127.0.0.1"), "{alert}");
        }
        assert!(!setup.views.any() && !setup.poster.is_active());
    }
}

#[test]
fn closing_the_window_cancels_whatever_is_not_ready() {
    // While the question about the server is open: the server learns nothing at all.
    let setup = setup("views-close");
    let (cc, _) = post(&setup.dir);
    let running = setup.start(&cc.link());
    setup.wait_for("question");
    setup.close(&setup.session());
    block_on(running).unwrap();
    assert!(cc.log().is_empty() && setup.trust.list().unwrap().0.is_empty());

    // While the question about the folder is open.
    setup.trust.trust_server(&cc.server.origin()).unwrap();
    let running = setup.start(&cc.link());
    setup.wait_for("question");
    setup.close(&setup.session());
    block_on(running).unwrap();
    assert_eq!(cc.statuses(), ["cancelled", "cancelled"]);

    // While a file is being downloaded.
    let (cc, _) = post(&setup.dir);
    setup.trust.trust_server(&cc.server.origin()).unwrap();
    cc.trouble("GET", "2", Trouble::Stall);
    let running = setup.start(&cc.link());
    let begun = Instant::now();
    while !cc.log().contains(&"GET /assets/2".to_owned()) {
        assert!(begun.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(5));
    }
    let preparing = setup.wait_for("preparing");
    assert_eq!(preparing["step"], "Downloading files");
    assert_eq!((&preparing["done"], &preparing["total"]), (&json!(0), &json!(3)));
    setup.close(&setup.session());
    block_on(running).unwrap();
    assert!(begun.elapsed() < LIMIT);
    assert_eq!(cc.statuses(), ["cancelled", "cancelled"]);
    assert!(cc.state.lock().unwrap().details.is_empty());
    assert_eq!(staged_files(&setup.dir), 0);
    assert!(setup.seen.lock().unwrap().alerts.is_empty(), "the user knows");
    assert!(!setup.views.any());
}

#[test]
fn closing_the_window_before_it_confirms_cancels_too() {
    let setup = setup_with("views-close-late", Page::Hangs, LIMIT);
    let cc = CreatorCrate::new(&[("x", vec![]), ("patreon", vec![])], &[]);
    setup.trust.trust_server(&cc.server.origin()).unwrap();
    let running = setup.start(&cc.link());
    setup.wait_for("publishing");
    setup.close(&setup.session());
    block_on(running).unwrap();
    assert_eq!(cc.statuses(), ["cancelled", "cancelled"]);
    assert!(setup.seen.lock().unwrap().alerts.is_empty());
}

#[test]
fn a_server_that_is_declined_learns_nothing() {
    let setup = setup("views-declined");
    let (cc, _) = post(&setup.dir);
    let running = setup.start(&cc.link());
    setup.answer(&setup.wait_for("question"), Decision::Decline);
    block_on(running).unwrap();
    let failed = setup.wait_for("failed");
    assert_eq!(failed["report"]["code"], "server_origin_denied");
    assert_eq!(failed["report"]["classification"], "trust");
    assert_eq!(failed["server"], cc.server.origin().to_string());
    assert!(cc.log().is_empty());
}

#[test]
fn failures_are_shown_with_a_report() {
    let setup = setup("views-failed");
    let missing = asset(3, "c.png", 5, None);
    let cc = CreatorCrate::new(&[("patreon", vec![]), ("x", vec![missing])], &[]);
    setup.trust.trust_server(&cc.server.origin()).unwrap();
    block_on(setup.start(&cc.link())).unwrap();
    let report = &setup.wait_for("failed")["report"];
    assert_eq!(
        [&report["code"], &report["classification"], &report["phase"], &report["platform"]],
        ["media_unavailable", "media", "Downloading files", "X"]
    );
    let text = setup.views.report(&setup.session()).unwrap();
    assert_eq!(report["text"], text.as_str());
    assert!(setup.views.post(&setup.session()).is_err());

    let retired = cc.link().replace("v=2", "v=1");
    block_on(setup.start(&retired)).unwrap();
    let failed = setup.wait_for("failed");
    assert_eq!(failed["report"]["code"], "unsupported_social_workflow");
    assert_eq!((&failed["server"], &failed["report"]["platform"]), (&Value::Null, &Value::Null));
}

#[test]
fn no_page_ever_gets_a_token_or_a_path() {
    let setup = setup("views-secrets");
    let (cc, original) = post(&setup.dir);
    let mut texts = Vec::new();
    let session = setup.publish(&cc);
    texts.push(json_of(&setup.views, &session).to_string());
    // The link was used, so this one fails.
    block_on(setup.start(&cc.link())).unwrap();
    texts.push(setup.wait_for("failed").to_string());
    texts.push(setup.views.report(&setup.session()).unwrap());
    fs::write(&original, "changed").unwrap();
    texts.push(json_of(&setup.views, &session).to_string());
    let folder = setup.dir.path().file_name().unwrap().to_str().unwrap();
    for text in texts {
        for secret in [&INTENT[..8], &TOKEN[..8], SESSION, folder, session.as_str(), "intent="] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
}

#[test]
fn files_that_disappear_are_told_apart_and_come_back() {
    let setup = setup("views-problems");
    let (cc, original) = post(&setup.dir);
    let session = setup.publish(&cc);
    let content = fs::read(&original).unwrap();
    let problem = |id: usize| {
        let view = json_of(&setup.views, &session);
        view["platforms"][1]["assets"][id]["problem"].clone()
    };
    let requests = cc.log().len();
    assert_eq!([problem(0), problem(1)], [Value::Null, Value::Null]);
    fs::write(&original, "changed").unwrap();
    assert_eq!([problem(0), problem(1)], [Value::Null, json!("Changed")]);
    fs::remove_file(&original).unwrap();
    assert_eq!(problem(1), "Missing");
    fs::write(&original, content).unwrap();
    assert_eq!(problem(1), Value::Null);
    assert_eq!(cc.log().len(), requests, "nothing is downloaded for this");
}

#[test]
fn sessions_run_side_by_side_and_a_reset_closes_all_windows() {
    let setup = setup("views-reset");
    let (first, _) = post(&setup.dir);
    let (second, _) = post(&setup.dir);
    let (third, original) = post(&setup.dir);
    let shown = setup.publish(&first);
    setup.trust.trust_server(&second.server.origin()).unwrap();
    second.trouble("GET", "2", Trouble::Stall);
    let stalled = setup.start(&second.link());
    let begun = Instant::now();
    while !second.log().contains(&"GET /assets/2".to_owned()) {
        assert!(begun.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(5));
    }
    let asking = setup.start(&third.link());
    setup.wait_for("question");
    assert_eq!(setup.views.sessions().len(), 3);
    assert!(setup.views.ready_post(&shown).is_ok(), "the others don't hold it up");

    reset::mark(&setup.dir.paths(), &[]).unwrap();
    assert!(setup.poster.stop_all(LIMIT));
    assert!(!setup.views.any() && !setup.poster.is_active());
    block_on(stalled).unwrap();
    block_on(asking).unwrap();
    let seen = setup.seen.lock().unwrap();
    assert_eq!((seen.opened.len(), seen.closed.len(), seen.alerts.len()), (3, 3, 0));
    assert_eq!(first.statuses(), ["ready", "ready"]);
    assert_eq!(second.statuses(), ["cancelled", "cancelled"]);
    assert!(third.log().is_empty());
    assert_eq!(block_on(reset::remove_local_state(&setup.dir.paths(), Duration::ZERO)), []);
    assert!(original.exists());
}

#[test]
fn a_window_that_a_reset_no_longer_wants_is_not_created() {
    struct Late(Mutex<Option<Views>>);
    impl Host for Arc<Late> {
        fn open(&self, _: &SessionId, wanted: Box<dyn Fn() -> bool + Send>) -> bool {
            self.0.lock().unwrap().as_ref().unwrap().close_all();
            wanted()
        }
        fn changed(&self, _: &SessionId) {}
        fn rename(&self, _: &SessionId, _: &str) {}
        fn close(&self, _: &SessionId) {}
        fn windows(&self) -> Vec<SessionId> {
            Vec::new()
        }
        fn alert(&self, _: &str) {
            panic!("the user has reset Companion");
        }
    }
    let late = Arc::new(Late(Mutex::default()));
    let views = Views::with(late.clone(), LIMIT, LIMIT);
    *late.0.lock().unwrap() = Some(views.clone());
    assert_eq!(views.open(&SessionId::random(), None), Err(Failure::Cancelled));
    assert!(!views.any());
}

/// What `shell::exiting` asks, with these windows.
fn ask(setup: &Setup, lifecycle: &Lifecycle) -> Verdict {
    lifecycle.ask_to_end(setup.views.any(), setup.poster.is_active())
}

#[test]
fn a_link_keeps_companion_running_until_its_window_does() {
    let setup = setup("views-alone");
    let (cc, _) = post(&setup.dir);
    let lifecycle = Lifecycle::default();
    lifecycle.started();
    let link = Activation::parse(&cc.link()).unwrap();
    let running = setup.poster.start(link, lifecycle.begin());
    assert_eq!(ask(&setup, &lifecycle), Verdict::Stay);
    setup.wait_for("question");
    assert_eq!(ask(&setup, &lifecycle), Verdict::Stay);
    // The session goes on, but only the window counts from here.
    let begun = Instant::now();
    while lifecycle.ask_to_end(false, true) != Verdict::Settle {
        assert!(begun.elapsed() < LIMIT, "the work must end when there is a window");
        std::thread::sleep(Duration::from_millis(5));
    }
    lifecycle.settled();
    assert_eq!(ask(&setup, &lifecycle), Verdict::Stay, "the window is still open");

    setup.close(&setup.session());
    assert!(setup.poster.wind_down(LIMIT));
    assert_eq!(ask(&setup, &lifecycle), Verdict::End);
    block_on(running).unwrap();
    assert!(cc.log().is_empty());
}

#[test]
fn a_link_whose_window_never_works_does_not_leave_companion_behind() {
    for page in [Page::Missing, Page::Blank] {
        let setup = setup_with("views-alone-missing", page, Duration::from_millis(100));
        let (cc, _) = post(&setup.dir);
        let lifecycle = Lifecycle::default();
        lifecycle.started();
        let link = Activation::parse(&cc.link()).unwrap();
        block_on(setup.poster.start(link, lifecycle.begin())).unwrap();
        let alerts = setup.seen.lock().unwrap().alerts.clone();
        assert_eq!(alerts.len(), 1);
        assert!(!alerts[0].contains(INTENT));
        assert_eq!(ask(&setup, &lifecycle), Verdict::End);
    }
}
