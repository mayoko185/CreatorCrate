use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use serde_json::Value;
use tauri::async_runtime::block_on;

use super::*;
use crate::diagnostics::logged;
use crate::social::api::Content;
use crate::social::failure::{Lapse, Lifetime, MediaFailure};
use crate::social::media::MediaProvenance::{self, Local, Staged};
use crate::social::media::tests::project;
use crate::social::mock_server::{CreatorCrate, INTENT, SESSION, TOKEN, Trouble, asset};
use crate::social::request::LinkError;
use crate::origin::InstallOrigin;
use crate::social::session::{Decision, Prepared, Question, Reply, Step};
use crate::social::state::Platform;
use crate::social::trust::tests::store;
use crate::test_dir::TempDir;

const LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq)]
enum Event {
    AskedServer,
    AskedFolder(String),
    Files(usize, usize),
    Presented,
    Ready,
    Failed(Failure),
    ClosedAll,
    /// Shown without a window.
    Alert(Failure),
}

/// Answers questions with `decide`, or not at all if that returns `None`.
struct Window {
    events: Sender<Event>,
    decide: Box<dyn Fn(&Question) -> Option<Decision> + Send + Sync>,
    on_step: Box<dyn Fn(Step) + Send + Sync>,
    opens: bool,
    /// Why no window appears.
    appears: Option<Failure>,
    blamed: Mutex<Option<Platform>>,
    open: Mutex<Vec<Arc<Prepared>>>,
    unanswered: Mutex<Vec<Reply>>,
    seen: Mutex<Vec<SessionId>>,
}

impl Presenter for Window {
    fn ask(&self, session: &SessionId, question: Question, reply: Reply) {
        self.seen.lock().unwrap().push(session.clone());
        let event = match &question {
            Question::TrustServer { .. } => Event::AskedServer,
            Question::TrustFolder { folder, parent, .. } => {
                assert!(folder.starts_with(&**parent.as_ref().unwrap()), "the server names its folder");
                Event::AskedFolder(folder.clone())
            }
        };
        self.events.send(event).unwrap();
        match (self.decide)(&question) {
            Some(decision) => reply.decide(decision),
            None => self.unanswered.lock().unwrap().push(reply),
        }
    }

    fn progress(&self, session: &SessionId, step: Step) {
        self.seen.lock().unwrap().push(session.clone());
        (self.on_step)(step);
        if let Step::Files { done, total } = step {
            self.events.send(Event::Files(done, total)).unwrap();
        }
    }

    fn present(&self, prepared: Arc<Prepared>) -> bool {
        self.events.send(Event::Presented).unwrap();
        if self.opens {
            self.open.lock().unwrap().push(prepared);
        }
        self.opens
    }

    fn ready(&self, _: &SessionId) {
        self.events.send(Event::Ready).unwrap();
    }

    fn open(&self, _: &SessionId, _: Option<&InstallOrigin>) -> Result<(), Failure> {
        self.appears.map_or(Ok(()), Err)
    }

    fn alert(&self, failure: Failure) {
        self.events.send(Event::Alert(failure)).unwrap();
    }

    fn failed(&self, _: &SessionId, failure: Failure, platform: Option<Platform>) {
        *self.blamed.lock().unwrap() = platform;
        self.events.send(Event::Failed(failure)).unwrap();
    }

    fn close_all(&self) {
        self.open.lock().unwrap().clear();
        self.events.send(Event::ClosedAll).unwrap();
    }

    fn all_closed(&self) -> bool {
        self.open.lock().unwrap().is_empty()
    }
}

struct Setup {
    poster: SocialPoster,
    window: Arc<Window>,
    events: Receiver<Event>,
    trust: Arc<TrustStore>,
    dir: TempDir,
}

/// Allows no more than what the post needs.
fn allow(question: &Question) -> Option<Decision> {
    Some(match question {
        Question::TrustServer { .. } => Decision::AllowServer,
        Question::TrustFolder { .. } => Decision::AllowProject,
    })
}

fn setup_with(name: &str, change: impl FnOnce(&mut Window)) -> Setup {
    let dir = TempDir::new(name);
    let trust = Arc::new(store(&dir));
    let poster = SocialPoster::new(dir.paths(), trust.clone());
    let (sender, events) = mpsc::channel();
    let mut window = Window {
        events: sender,
        decide: Box::new(allow),
        on_step: Box::new(|_| {}),
        opens: true,
        appears: None,
        blamed: Mutex::default(),
        open: Mutex::default(),
        unanswered: Mutex::default(),
        seen: Mutex::default(),
    };
    change(&mut window);
    let window = Arc::new(window);
    poster.attach(window.clone());
    Setup {
        poster,
        window,
        events,
        trust,
        dir,
    }
}

fn setup(name: &str) -> Setup {
    setup_with(name, |_| {})
}

impl Setup {
    fn start(&self, link: &str) -> JoinHandle<()> {
        self.poster.start(Activation::parse(link).unwrap(), Work::unobserved())
    }

    /// Runs a link to its end and returns what the window was told, without the progress.
    fn finish(&self, link: &str) -> Vec<Event> {
        block_on(self.start(link)).unwrap();
        self.events.try_iter().filter(|it| !matches!(it, Event::Files(..))).collect()
    }

    fn wait_for(&self, expected: &Event) {
        while self.events.recv_timeout(LIMIT).unwrap() != *expected {}
    }

    fn prepared(&self) -> Arc<Prepared> {
        self.window.open.lock().unwrap().last().unwrap().clone()
    }

    fn staged_files(&self) -> Vec<PathBuf> {
        files_below(&self.dir.paths().social_staging())
    }
}

fn files_below(path: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(path).into_iter().flatten().flatten() {
        if entry.file_type().unwrap().is_dir() {
            files.extend(files_below(&entry.path()));
        } else {
            files.push(entry.path());
        }
    }
    files
}

/// A project on this computer with `a.png`, and a server that also has `b.png`.
fn post(dir: &TempDir) -> (CreatorCrate, PathBuf) {
    let (folder, named) = project(dir, "Item");
    let original = folder.join("final").join("a.png");
    fs::write(&original, "original").unwrap();
    let at = |name: &str| Some(format!(r"{named}\final\{name}"));
    let assets: Vec<Value> = vec![
        asset(1, "a.png", 8, at("a.png")),
        asset(2, "b 猫.png", 5, at("b 猫.png")),
    ];
    let platforms = [("patreon", assets.clone()), ("x", assets)];
    let files: [(u64, &[u8]); 2] = [(1, b"original"), (2, b"12345")];
    (CreatorCrate::new(&platforms, &files), original)
}

const STAGING: [&str; 3] = [
    "POST /social-prep/redeem",
    "PATCH /platforms/patreon",
    "PATCH /platforms/x",
];

#[test]
fn a_link_becomes_a_post_that_is_ready() {
    let setup = setup("poster-ready");
    let (cc, original) = post(&setup.dir);
    let events = setup.finish(&cc.link());
    assert!(matches!(
        events.as_slice(),
        [Event::AskedServer, Event::AskedFolder(folder), Event::Presented, Event::Ready]
            if folder.ends_with("Item")
    ));
    assert_eq!(cc.statuses(), ["ready", "ready"]);
    let mut expected = STAGING.to_vec();
    expected.extend(["GET /assets/2", "PATCH /platforms/patreon", "PATCH /platforms/x"]);
    assert_eq!(cc.log(), expected, "staging before the first file, ready after the last");

    let prepared = setup.prepared();
    assert_eq!(prepared.release, 12);
    assert_eq!(prepared.server(), &cc.server.origin());
    let Content { title, body, .. } = &prepared.contents[1];
    assert_eq!((&**title, &**body), ("Title", "Line 1\r\nLine 2 🎨"));
    let provenance = |id| prepared.provenance(id);
    assert_eq!([provenance(1), provenance(2), provenance(3)], [Some(Local), Some(Staged), None]);
    let files = prepared.files(&[2, 1]).unwrap();
    assert_eq!(fs::read(&files[0]).unwrap(), b"12345");
    assert_eq!(files[0].file_name().unwrap(), "b 猫.png");
    assert_eq!(fs::canonicalize(&files[1]).unwrap(), fs::canonicalize(&original).unwrap());
    assert!(prepared.publishing.path().ends_with(SESSION));
    let label = prepared.id.window_label();
    assert!(label.starts_with("social-") && !label.contains(SESSION));

    // Downloads stay after the window has closed, and originals always do.
    setup.window.open.lock().unwrap().clear();
    drop(prepared);
    assert!(files[0].exists() && original.exists());
    assert!(setup.poster.stop_all(Duration::ZERO));
    assert_eq!(setup.events.try_recv(), Ok(Event::ClosedAll));

    // What the user allowed one server doesn't count for another.
    let (again, _) = post(&setup.dir);
    setup.trust.trust_server(&again.server.origin()).unwrap();
    let events = setup.finish(&again.link());
    assert!(matches!(events[0], Event::AskedFolder(_)), "{events:?}");
}

#[test]
fn permissions_are_asked_for_once() {
    let setup = setup("poster-once");
    let (_, named) = project(&setup.dir, "Item");
    let (cc, _) = post(&setup.dir);
    setup.finish(&cc.link());
    let (servers, folders) = setup.trust.list().unwrap();
    assert_eq!(servers, [cc.server.origin().to_string()]);
    assert_eq!(folders.len(), 1);
    assert!(folders[0].folder.ends_with("Item") && named.ends_with("Item"));
    // The link was used, but nothing is asked again.
    assert_eq!(setup.finish(&cc.link()), [Event::Failed(Failure::InvalidIntent)]);
}

#[test]
fn a_server_that_is_not_trusted_learns_nothing() {
    for decision in [Some(Decision::Decline), None] {
        let setup = setup_with("poster-denied", |window| {
            window.decide = Box::new(move |_| decision);
        });
        let (cc, _) = post(&setup.dir);
        let running = setup.start(&cc.link());
        setup.wait_for(&Event::AskedServer);
        // The window was closed without an answer.
        setup.window.unanswered.lock().unwrap().clear();
        if decision.is_none() {
            // It may have arrived only just now.
            std::thread::sleep(Duration::from_millis(50));
            setup.window.unanswered.lock().unwrap().clear();
        }
        block_on(running).unwrap();
        setup.wait_for(&Event::Failed(Failure::ServerNotTrusted));
        assert!(cc.log().is_empty());
        assert_eq!(setup.trust.list().unwrap(), (vec![], vec![]));
    }
}

#[test]
fn files_of_a_denied_folder_are_downloaded_instead() {
    let setup = setup_with("poster-folder-denied", |window| {
        window.decide = Box::new(|question| match question {
            Question::TrustServer { .. } => Some(Decision::AllowServer),
            Question::TrustFolder { .. } => Some(Decision::Decline),
        });
    });
    let (cc, original) = post(&setup.dir);
    fs::write(original.with_file_name("b 猫.png"), "54321").unwrap();
    let events = setup.finish(&cc.link());
    let asked = events.iter().filter(|it| matches!(it, Event::AskedFolder(_))).count();
    assert_eq!(asked, 1, "one question for a folder is enough");
    assert_eq!(events.last(), Some(&Event::Ready));
    let prepared = setup.prepared();
    let provenance: Vec<Option<MediaProvenance>> = [1, 2].map(|id| prepared.provenance(id)).into();
    assert_eq!(provenance, [Some(Staged), Some(Staged)]);
    assert!(setup.trust.list().unwrap().1.is_empty());
    assert_eq!(fs::read(prepared.files(&[2]).unwrap().remove(0)).unwrap(), b"12345");
}

/// The one platform of a post whose only file is `a.png` of the project `name`.
fn post_of(dir: &TempDir, name: &str) -> [(&'static str, Vec<Value>); 1] {
    let (folder, named) = project(dir, name);
    fs::write(folder.join("final").join("a.png"), "original").unwrap();
    [("x", vec![asset(1, "a.png", 8, Some(format!(r"{named}\final\a.png")))])]
}

fn folders(setup: &Setup) -> Vec<(String, String)> {
    let named = |path: &str| path.rsplit(['/', '\\']).next().unwrap().to_owned();
    let folders = setup.trust.list().unwrap().1.into_iter();
    folders.map(|it| (it.server, named(&it.folder))).collect()
}

#[test]
fn allowing_the_folder_of_all_projects_is_enough_for_all_of_them() {
    let setup = setup_with("poster-parent", |window| {
        window.decide = Box::new(|question| {
            Some(match question {
                Question::TrustServer { .. } => Decision::AllowServer,
                Question::TrustFolder { .. } => Decision::AllowParent,
            })
        });
    });
    let files: [(u64, &[u8]); 1] = [(1, b"original")];
    let cc = CreatorCrate::new(&post_of(&setup.dir, "000001-alpha"), &files);
    let own = cc.server.origin().to_string();
    let events = setup.finish(&cc.link());
    assert!(matches!(&events[1], Event::AskedFolder(folder) if folder.ends_with("000001-alpha")));
    assert_eq!(events.last(), Some(&Event::Ready));
    assert_eq!(setup.prepared().provenance(1), Some(Local));
    assert_eq!(folders(&setup), [(own.clone(), "projects".into())]);

    // Nothing is asked for the next project.
    cc.renew(&post_of(&setup.dir, "000002-beta"), &files);
    assert_eq!(setup.finish(&cc.link()), [Event::Presented, Event::Ready]);
    assert_eq!(setup.prepared().provenance(1), Some(Local));
    assert!(setup.prepared().files(&[1]).is_ok());

    // Another server can't use any of them.
    let other = CreatorCrate::new(&post_of(&setup.dir, "000002-beta"), &files);
    let events = setup.finish(&other.link());
    assert!(matches!(events[1], Event::AskedFolder(_)), "{events:?}");

    // Withdrawn trust counts for a post that is open already.
    let entry = setup.trust.list().unwrap().1.into_iter().find(|it| it.server == own).unwrap();
    let first = setup.window.open.lock().unwrap()[0].clone();
    assert!(first.files(&[1]).is_ok());
    setup.trust.remove_folder(&entry).unwrap();
    assert_eq!(first.files(&[1]), Err((1, MediaFailure::FolderNotTrusted)));
}

#[test]
fn allowing_only_one_project_leaves_the_others() {
    let setup = setup("poster-project");
    let files: [(u64, &[u8]); 1] = [(1, b"original")];
    let cc = CreatorCrate::new(&post_of(&setup.dir, "000001-alpha"), &files);
    let own = cc.server.origin().to_string();
    setup.finish(&cc.link());
    assert_eq!(folders(&setup), [(own.clone(), "000001-alpha".into())]);
    cc.renew(&post_of(&setup.dir, "000002-beta"), &files);
    let events = setup.finish(&cc.link());
    assert!(matches!(events[0], Event::AskedFolder(_)), "{events:?}");
    assert_eq!(folders(&setup), [(own.clone(), "000001-alpha".into()), (own, "000002-beta".into())]);
}

#[test]
fn a_folder_that_has_changed_before_the_answer_is_not_trusted() {
    let dir = TempDir::new("poster-swapped-outside");
    let outside = dir.path().to_owned();
    let place = Arc::new(Mutex::new(PathBuf::new()));
    let projects = place.clone();
    let setup = setup_with("poster-swapped", |window| {
        window.decide = Box::new(move |question| {
            Some(match question {
                Question::TrustServer { .. } => Decision::AllowServer,
                Question::TrustFolder { .. } => {
                    // What the user sees is no longer what is there.
                    let projects = projects.lock().unwrap().clone();
                    fs::rename(&projects, projects.with_file_name("moved")).unwrap();
                    crate::test_dir::link_folder(&outside, &projects);
                    Decision::AllowParent
                }
            })
        });
    });
    *place.lock().unwrap() = setup.dir.path().join("projects");
    let cc = CreatorCrate::new(&post_of(&setup.dir, "000001-alpha"), &[(1, b"original")]);
    assert_eq!(setup.finish(&cc.link()).last(), Some(&Event::Ready));
    assert_eq!(setup.prepared().provenance(1), Some(Staged));
    assert_eq!(folders(&setup), []);
}

#[test]
fn a_missing_file_fails_its_platform_and_cancels_the_others() {
    let setup = setup("poster-missing");
    let (_, original) = post(&setup.dir);
    let named = setup.dir.path().join("nowhere");
    let platforms = [
        ("patreon", vec![asset(2, "b.png", 5, None)]),
        ("x", vec![asset(3, "c.png", 5, Some(named.display().to_string()))]),
        ("bluesky", vec![]),
    ];
    let cc = CreatorCrate::new(&platforms, &[(2, b"12345")]);
    let failure = Failure::Media(MediaFailure::Unavailable);
    assert_eq!(setup.finish(&cc.link()), [Event::AskedServer, Event::Failed(failure)]);
    assert_eq!(cc.statuses(), ["cancelled", "failed", "cancelled"]);
    assert_eq!(cc.state.lock().unwrap().details, ["media_unavailable"]);
    assert_eq!(*setup.window.blamed.lock().unwrap(), Some(Platform::X), "the user learns the same");
    assert!(setup.staged_files().is_empty(), "nothing of a failed session stays");
    assert_eq!(fs::read(original).unwrap(), b"original");
    assert!(setup.poster.stop_all(Duration::ZERO));
}

#[test]
fn cancelling_ends_a_download_and_the_preparation() {
    let setup = setup("poster-cancel");
    let (cc, original) = post(&setup.dir);
    cc.trouble("GET", "2", Trouble::Stall);
    let begun = Instant::now();
    let running = setup.start(&cc.link());
    while !cc.log().contains(&"GET /assets/2".to_owned()) {
        assert!(begun.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(10));
    }
    let session = setup.window.seen.lock().unwrap()[0].clone();
    setup.poster.cancel(&session);
    block_on(running).unwrap();
    assert!(begun.elapsed() < LIMIT);
    setup.wait_for(&Event::Failed(Failure::Cancelled));
    assert_eq!(cc.statuses(), ["cancelled", "cancelled"]);
    assert!(cc.state.lock().unwrap().details.is_empty());
    assert!(setup.staged_files().is_empty());
    assert_eq!(fs::read(original).unwrap(), b"original");
}

#[test]
fn cancelling_does_not_wait_for_an_answer_of_the_user() {
    let setup = setup_with("poster-cancel-question", |window| {
        window.decide = Box::new(|question| match question {
            Question::TrustServer { .. } => Some(Decision::AllowServer),
            Question::TrustFolder { .. } => None,
        });
    });
    let (cc, _) = post(&setup.dir);
    let running = setup.start(&cc.link());
    while !matches!(setup.events.recv_timeout(LIMIT).unwrap(), Event::AskedFolder(_)) {}
    let session = setup.window.seen.lock().unwrap()[0].clone();
    setup.poster.cancel(&session);
    block_on(running).unwrap();
    setup.wait_for(&Event::Failed(Failure::Cancelled));
    assert_eq!(cc.statuses(), ["cancelled", "cancelled"]);
}

#[test]
fn without_a_window_a_link_stays_unused() {
    let setup = setup("poster-no-window");
    let (cc, _) = post(&setup.dir);
    let poster = SocialPoster::new(setup.dir.paths(), setup.trust.clone());
    setup.trust.trust_server(&cc.server.origin()).unwrap();
    block_on(poster.start(Activation::parse(&cc.link()).unwrap(), Work::unobserved())).unwrap();
    assert!(cc.log().is_empty());
    assert_eq!(setup.finish(&cc.link()).last(), Some(&Event::Ready));
}

#[test]
fn retired_and_damaged_links_are_reported_without_any_request() {
    let setup = setup("poster-links");
    let (cc, _) = post(&setup.dir);
    let retired = cc.link().replace("v=2", "v=1");
    let failure = Failure::Link(LinkError::RetiredWorkflow);
    assert_eq!(setup.finish(&retired), [Event::Failed(failure)]);
    let damaged = format!("{}&x=1", cc.link());
    let failure = Failure::Link(LinkError::UnknownParameter);
    assert_eq!(setup.finish(&damaged), [Event::Failed(failure)]);
    assert!(cc.log().is_empty());
    let expected = "Social Poster link refused: unsupported_social_workflow";
    assert!(logged().iter().any(|line| line == expected));
}

#[test]
fn a_link_is_not_used_if_its_window_never_appears() {
    for (reason, alerts) in [
        (Failure::NotPresented, vec![Event::Alert(Failure::NotPresented)]),
        // The user has closed it, so they know.
        (Failure::Cancelled, vec![]),
    ] {
        let setup = setup_with("poster-no-window-at-all", |window| window.appears = Some(reason));
        let (cc, _) = post(&setup.dir);
        setup.trust.trust_server(&cc.server.origin()).unwrap();
        assert_eq!(setup.finish(&cc.link()), alerts);
        assert!(cc.log().is_empty());
        assert!(!setup.poster.is_active());
        if reason == Failure::NotPresented {
            // What is wrong with the link is more useful than that the window is missing.
            let retired = cc.link().replace("v=2", "v=1");
            let failure = Failure::Link(LinkError::RetiredWorkflow);
            assert_eq!(setup.finish(&retired), [Event::Alert(failure)]);
        }
    }
}

#[test]
fn a_link_that_cannot_be_read_at_all_is_reported() {
    let setup = setup("poster-damaged");
    block_on(setup.poster.refuse_damaged(Work::unobserved())).unwrap();
    let failure = Failure::Link(LinkError::MalformedParameter);
    assert_eq!(setup.events.try_iter().collect::<Vec<_>>(), [Event::Failed(failure)]);
    reset::mark(&setup.dir.paths(), &[]).unwrap();
    block_on(setup.poster.refuse_damaged(Work::unobserved())).unwrap();
    assert!(setup.events.try_iter().next().is_none(), "no window opens during a reset");
}

#[test]
fn every_session_has_its_own_unpredictable_window_label() {
    let labels: std::collections::HashSet<_> =
        (0..1000).map(|_| SessionId::random().window_label()).collect();
    assert_eq!(labels.len(), 1000);
    let id = SessionId::random();
    assert_eq!(SessionId::of_window(&id.window_label()), Some(id.clone()));
    for label in [
        "main",
        "setup",
        "social-",
        "social-proof",
        "social-0123456789ABCDEF0123456789ABCDEF",
        id.as_str(),
        &format!("Social-{}", id.as_str()),
        &format!("social-{}0", id.as_str()),
        &format!("social-social-{}", id.as_str()),
    ] {
        assert_eq!(SessionId::of_window(label), None, "{label}");
    }
}

#[test]
fn a_window_that_does_not_open_fails_the_preparation() {
    let setup = setup_with("poster-no-present", |window| window.opens = false);
    let (cc, _) = post(&setup.dir);
    let events = setup.finish(&cc.link());
    assert_eq!(events.last(), Some(&Event::Failed(Failure::NotPresented)));
    // Like the older helper, this blames the platform whose files were checked last.
    assert_eq!(cc.statuses(), ["cancelled", "failed"]);
    assert_eq!(cc.state.lock().unwrap().details, ["manual_companion_unavailable"]);
    assert!(setup.staged_files().is_empty());
}

#[test]
fn rights_that_end_during_the_preparation_are_reported_as_such() {
    let setup = setup("poster-expired");
    let (cc, _) = post(&setup.dir);
    cc.trouble("GET", "2", Trouble::Refuse(401, "media_token_expired"));
    let expired = Failure::Capability(Lifetime::Preparation, Lapse::Expired);
    assert_eq!(setup.finish(&cc.link()).last(), Some(&Event::Failed(expired)));
    assert!(setup.staged_files().is_empty());

    // Another window has prepared the post again just before the last step.
    let (cc, _) = post(&setup.dir);
    let mut ready = 0;
    cc.trouble("PATCH", "x", Trouble::Refuse(409, "attempt_superseded"));
    let superseded = Failure::Capability(Lifetime::Preparation, Lapse::Superseded);
    let events = setup.finish(&cc.link());
    ready += events.iter().filter(|it| **it == Event::Ready).count();
    assert_eq!((events.last(), ready), (Some(&Event::Failed(superseded)), 0));
}

#[test]
fn a_platform_that_is_ready_stays_ready_if_a_later_one_fails() {
    let setup = setup_with("poster-half-ready", |_| {});
    let platforms = [("patreon", vec![]), ("x", vec![])];
    let cc = CreatorCrate::new(&platforms, &[]);
    let state = cc.state.clone();
    let window = Arc::new(Window {
        events: setup.window.events.clone(),
        decide: Box::new(allow),
        on_step: Box::new(move |step| {
            // Both are staging by now, so this hits the last step.
            if let Step::Files { .. } = step {
                let refuse = Trouble::Refuse(422, "invalid_status_transition");
                state.lock().unwrap().troubles.push(("PATCH", "x".into(), refuse));
            }
        }),
        opens: true,
        appears: None,
        blamed: Mutex::default(),
        open: Mutex::default(),
        unanswered: Mutex::default(),
        seen: Mutex::default(),
    });
    setup.poster.attach(window);
    let events = setup.finish(&cc.link());
    assert_eq!(events.last(), Some(&Event::Failed(Failure::InvalidTransition)));
    assert_eq!(cc.statuses(), ["ready", "failed"]);
    assert_eq!(cc.state.lock().unwrap().details, ["invalid_status_transition"]);
}

#[test]
fn a_download_that_disappears_is_repeated_and_a_changed_original_is_not_used() {
    let dir_name = "poster-recheck";
    let staging = TempDir::new(dir_name).paths().social_staging();
    let setup = setup_with(dir_name, |window| {
        window.on_step = Box::new(move |step| {
            if matches!(step, Step::Files { done, total } if done == total) {
                for file in files_below(&staging) {
                    if file.extension().is_some_and(|it| it == "png") {
                        fs::remove_file(file).unwrap();
                    }
                }
            }
        });
    });
    let (cc, original) = post(&setup.dir);
    assert_eq!(setup.finish(&cc.link()).last(), Some(&Event::Ready));
    let downloads = cc.log().iter().filter(|it| *it == "GET /assets/2").count();
    assert_eq!(downloads, 2);

    let prepared = setup.prepared();
    let staged = prepared.files(&[1, 2]).unwrap().remove(1);
    fs::write(&original, "changed!!").unwrap();
    assert_eq!(prepared.files(&[2, 1]), Err((1, MediaFailure::SizeMismatch)));
    assert_eq!(fs::read(&original).unwrap(), b"changed!!");
    fs::write(&original, "original").unwrap();
    let (_, folders) = setup.trust.list().unwrap();
    setup.trust.remove_folder(&folders[0]).unwrap();
    assert_eq!(prepared.files(&[1]), Err((1, MediaFailure::FolderNotTrusted)));
    assert_eq!(prepared.files(&[9]), Err((9, MediaFailure::Missing)));

    // After the last platform is ready, the server doesn't give out files any more, so nothing
    // even tries to download them.
    let requests = cc.log().len();
    fs::remove_file(&staged).unwrap();
    assert_eq!(prepared.files(&[2]), Err((2, MediaFailure::Missing)));
    assert_eq!(cc.log().len(), requests);
}

#[test]
fn a_reset_ends_every_session_and_leaves_nothing_open() {
    let setup = setup("poster-reset");
    let (shown, original) = post(&setup.dir);
    setup.finish(&shown.link());
    let staged = setup.prepared().files(&[2]).unwrap().remove(0);
    let (stalled, _) = post(&setup.dir);
    stalled.trouble("GET", "2", Trouble::Stall);
    let running = setup.start(&stalled.link());
    let begun = Instant::now();
    while !stalled.log().contains(&"GET /assets/2".to_owned()) {
        assert!(begun.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(10));
    }

    let paths = setup.dir.paths();
    reset::mark(&paths, &[]).unwrap();
    assert!(setup.poster.stop_all(LIMIT));
    // The reset deletes the permissions next, and nothing could be sent after that.
    assert_eq!(stalled.statuses(), ["cancelled", "cancelled"]);
    block_on(running).unwrap();
    setup.wait_for(&Event::Failed(Failure::Cancelled));
    assert_eq!(shown.statuses(), ["ready", "ready"]);
    assert!(staged.exists(), "deleting is up to the reset");
    assert_eq!(block_on(reset::remove_local_state(&paths, Duration::ZERO)), []);
    assert!(!paths.social_staging().exists() && !paths.social_trust().exists());
    assert_eq!(fs::read(original).unwrap(), b"original");

    // Nothing begins before the reset is over.
    let (late, _) = post(&setup.dir);
    assert_eq!(setup.finish(&late.link()), []);
    assert!(late.log().is_empty());
    assert!(!paths.social_staging().exists());
}

#[test]
fn sessions_do_not_wait_for_each_other() {
    let setup = setup("poster-parallel");
    let (stalled, _) = post(&setup.dir);
    stalled.trouble("POST", "redeem", Trouble::Stall);
    let running = setup.start(&stalled.link());
    let others: Vec<_> = (0..6).map(|_| post(&setup.dir).0).collect();
    let started: Vec<_> = others.iter().map(|cc| setup.start(&cc.link())).collect();
    for session in started {
        block_on(session).unwrap();
    }
    for cc in &others {
        assert_eq!(cc.statuses(), ["ready", "ready"]);
    }
    assert_eq!(stalled.statuses(), ["pending", "pending"]);
    assert!(!setup.poster.stop_all(Duration::ZERO) || stalled.log().len() == 1);
    block_on(running).unwrap();
}

#[test]
fn no_message_contains_a_token_or_path() {
    let setup = setup("poster-messages");
    let (cc, _) = post(&setup.dir);
    setup.finish(&cc.link());
    setup.finish(&cc.link());
    let folder = setup.dir.path().file_name().unwrap().to_str().unwrap().to_owned();
    let messages = logged();
    for expected in [
        "Social Poster session ready",
        "Social Poster session ended: invalid_intent",
    ] {
        assert!(messages.iter().any(|line| line == expected), "{expected}");
    }
    for line in messages {
        for secret in [&INTENT[..12], &TOKEN[..12], SESSION, &folder] {
            assert!(!line.contains(secret), "{line}");
        }
    }
}
