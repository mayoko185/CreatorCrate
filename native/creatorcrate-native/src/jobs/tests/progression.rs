//! Bounded progression ("Bounded progression" in the engine's
//! documentation): of requests that exclude each other the older is passed at
//! most once, whatever it waits for; requests that do not concern it, in its
//! project or another, are never held back; and a job whose client keeps it at
//! its gate keeps nothing from any other.
//!
//! Every negative is the engine's own judgement under its lock
//! ([`Engine::eligible`], [`Engine::startable`], [`Engine::passed`]), never a
//! quiet period.

use super::*;

/// Outcome units enough for every waiter, so only authority decides.
fn roomy(threads: usize) -> Engine {
    engine_with(threads, 32, capacities(32, 100, 0))
}

/// A phased participant ([`driven`]) with one outcome unit, authorized.
struct Party {
    id: u64,
    acts: Sender<Act>,
}

impl Party {
    fn enter(engine: &Engine, events: &Sender<String>, submission: u64, name: &'static str, footprint: Arc<dyn Footprint>) -> Party {
        let (acts, acts_rx) = mpsc::channel();
        let project: &'static str = if footprint.binding().project == "q" { "q" } else { "p" };
        let id = engine.submit_gated(submission, project, driven(footprint, 1, name, events.clone(), acts_rx)).unwrap().id;
        authorize_gated(engine, id);
        Party { id, acts }
    }

    fn act(&self, act: Act) {
        self.acts.send(act).unwrap();
    }

    fn end(self, engine: &Engine) {
        self.act(Act::End);
        wait_for_state(engine, self.id, JobState::Succeeded);
    }
}

fn next(events: &Receiver<String>) -> String {
    events.recv_timeout(WAIT).unwrap()
}

fn granted(events: &Receiver<String>, name: &str) {
    assert_eq!(next(events), format!("{name} prepared"));
    assert_eq!(next(events), format!("{name} held 1"));
}

fn reads(project: &'static str, path: &'static str) -> Arc<dyn Footprint> {
    Paths::new(project, &[path], &[]).shared()
}

fn waits(engine: &Engine, id: u64) {
    eventually("it waits for authority", || engine.eligible(id) == Some(false));
}

/// Case A: a job queued for its project's grant is passed by one newer
/// footprint of the project and by no further one, however many arrive; what
/// arrives in another project goes on meanwhile, and no waiter has a worker.
/// The held-back ones are granted together once the older job has settled.
#[test]
fn a_job_queued_for_its_projects_grant_is_passed_by_one_newer_footprint_at_most() {
    let engine = roomy(6);
    let (events_tx, events) = mpsc::channel();
    let holder = Party::enter(&engine, &events_tx, 1, "holder", reads("p", "a.png"));
    granted(&events, "holder");
    let (older, older_gate) = gated();
    let older = engine.submit(2, "p", older).unwrap().id;
    assert_eq!(engine.passed(older), Some(false));
    let first = Party::enter(&engine, &events_tx, 3, "first", reads("p", "b.png"));
    granted(&events, "first");
    assert_eq!(engine.passed(older), Some(true));

    let names = ["n0", "n1", "n2", "n3"];
    let later: Vec<Party> = names
        .iter()
        .enumerate()
        .map(|(n, name)| {
            let party = Party::enter(&engine, &events_tx, 10 + n as u64, name, reads("p", "c.png"));
            assert_eq!(next(&events), format!("{name} prepared"));
            waits(&engine, party.id);
            party
        })
        .collect();
    let elsewhere = Party::enter(&engine, &events_tx, 20, "elsewhere", reads("q", "c.png"));
    granted(&events, "elsewhere");
    elsewhere.end(&engine);
    eventually("only the two holders have a worker", || engine.slots_in_use() == 2);

    holder.end(&engine);
    assert_eq!(engine.startable(older), Some(false), "the first newer one still holds its footprint");
    first.end(&engine);
    older_gate.wait_started();
    assert_eq!(engine.authority(older), Some((true, None)));
    assert_eq!(engine.passed(older), Some(false), "it waits no longer");
    for party in &later {
        assert_eq!(engine.eligible(party.id), Some(false), "the older job runs under the grant");
    }
    older_gate.finish(Ok(()));
    wait_for_state(&engine, older, JobState::Succeeded);
    let mut held: Vec<String> = later.iter().map(|_| next(&events)).collect();
    held.sort_unstable();
    assert_eq!(held, names.map(|name| format!("{name} held 1")));
    later.into_iter().for_each(|party| party.end(&engine));
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// Case B: a waiter for a footprint that lacks capacity while no one holds its
/// project is passed by one newer job under the project's grant and by no
/// further one; with its capacity back it is served before them. A granted job
/// of another project is not held back by it.
#[test]
fn a_waiter_for_a_footprint_is_passed_by_one_newer_granted_job_at_most() {
    let engine = engine_with(4, 32, capacities(32, 10, 0));
    let ledger = Arc::clone(engine.resources());
    let taken = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(10))]).unwrap();
    let (events_tx, events) = mpsc::channel();
    let waiter = Party::enter(&engine, &events_tx, 1, "waiter", reads("p", "a.png"));
    assert_eq!(next(&events), "waiter prepared");
    eventually("it waits for capacity", || engine.continuations().0 == 1);

    let (first, first_gate) = gated();
    let first = engine.submit(2, "p", first).unwrap().id;
    first_gate.wait_started();
    assert_eq!(engine.passed(waiter.id), Some(true));
    assert_eq!(engine.eligible(waiter.id), Some(false));
    first_gate.finish(Ok(()));
    wait_for_state(&engine, first, JobState::Succeeded);

    let queued: Vec<_> = (0..4)
        .map(|n| {
            let (body, gate) = gated();
            let id = engine.submit(10 + n, "p", body).unwrap().id;
            assert_eq!(engine.project_free_for(id), Some(true), "nothing of the project is held");
            assert_eq!(engine.startable(id), Some(false), "but an older waiter was passed");
            (id, gate)
        })
        .collect();
    let (other, other_gate) = gated();
    let other = engine.submit(20, "q", other).unwrap().id;
    other_gate.wait_started();
    other_gate.finish(Ok(()));
    wait_for_state(&engine, other, JobState::Succeeded);
    assert!(queued.iter().all(|(id, _)| state(&engine, *id) == JobState::Queued));

    drop(taken);
    assert_eq!(next(&events), "waiter held 1");
    assert!(queued.iter().all(|(id, _)| state(&engine, *id) == JobState::Queued));
    waiter.end(&engine);
    for (id, gate) in queued {
        gate.wait_started();
        gate.finish(Ok(()));
        wait_for_state(&engine, id, JobState::Succeeded);
    }
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// Case C: a reader that waits for a held write is passed by one newer writer
/// of what it reads and by no further one, each held back from the moment it
/// asks, by the writes it only plans. Work on other files of the same project,
/// reading or writing, is granted at once throughout.
#[test]
fn a_reader_waiting_for_a_held_write_is_passed_by_one_newer_writer_at_most() {
    let engine = roomy(8);
    let (events_tx, events) = mpsc::channel();
    let writes = |path: &'static str| Paths::new("p", &[], &[(path, false)]).shared();
    let holder = Party::enter(&engine, &events_tx, 1, "holder", writes("shared.png"));
    granted(&events, "holder");
    holder.act(Act::Claim(0));
    assert_eq!(next(&events), "holder claim 0 Ok(())");
    let reader = Party::enter(&engine, &events_tx, 2, "reader", reads("p", "shared.png"));
    assert_eq!(next(&events), "reader prepared");
    waits(&engine, reader.id);
    assert_eq!(engine.passed(reader.id), Some(false), "what was held before it asked passes nobody");

    let first = Party::enter(&engine, &events_tx, 3, "first", writes("Shared.png"));
    granted(&events, "first");
    first.act(Act::Claim(0));
    assert_eq!(next(&events), "first claim 0 Ok(())");
    assert_eq!(engine.passed(reader.id), Some(true));

    let names = ["n0", "n1", "n2"];
    let later: Vec<Party> = names
        .iter()
        .enumerate()
        .map(|(n, name)| {
            let party = Party::enter(&engine, &events_tx, 10 + n as u64, name, writes("shared.png"));
            assert_eq!(next(&events), format!("{name} prepared"));
            waits(&engine, party.id);
            party
        })
        .collect();
    for (submission, name, footprint) in [
        (20, "other file", writes("other.png")),
        (21, "other reader", reads("p", "third.png")),
        (22, "other project", Paths::new("q", &[], &[("shared.png", false)]).shared()),
    ] {
        let party = Party::enter(&engine, &events_tx, submission, name, footprint);
        granted(&events, name);
        party.end(&engine);
    }

    holder.end(&engine);
    assert_eq!(engine.eligible(reader.id), Some(false), "the first newer writer holds its claim");
    first.end(&engine);
    // The reader is served, and with it the writers, whose steps may report
    // before its own: a write they have not claimed excludes nothing.
    let mut held: Vec<String> = (0..=later.len()).map(|_| next(&events)).collect();
    held.sort_unstable();
    assert_eq!(held, ["n0", "n1", "n2", "reader"].map(|name| format!("{name} held 1")));
    later[0].act(Act::Claim(0));
    let refused = next(&events);
    assert!(refused.contains(&format!("Conflict {{ job: {} }}", reader.id)), "{refused}");
    reader.end(&engine);
    later[0].act(Act::Claim(0));
    assert_eq!(next(&events), "n0 claim 0 Ok(())");
    later.into_iter().for_each(|party| party.end(&engine));
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// The other way round: a write claim that waits for a reader is passed by one
/// newer reader of its entry and by no further one.
#[test]
fn a_claim_waiting_for_a_reader_is_passed_by_one_newer_reader_at_most() {
    let engine = roomy(8);
    let (events_tx, events) = mpsc::channel();
    let holder = Party::enter(&engine, &events_tx, 1, "holder", reads("p", "x.png"));
    granted(&events, "holder");
    let writer = Party::enter(&engine, &events_tx, 2, "writer", Paths::new("p", &[], &[("x.png", false)]).shared());
    granted(&events, "writer");
    writer.act(Act::WaitClaim(0));
    eventually("the claim waits", || engine.authority_waiters().0 == 1);
    let first = Party::enter(&engine, &events_tx, 3, "first", reads("p", "x.png"));
    granted(&events, "first");
    assert_eq!(engine.passed(writer.id), Some(true));
    let later = Party::enter(&engine, &events_tx, 4, "later", reads("p", "x.png"));
    assert_eq!(next(&events), "later prepared");
    waits(&engine, later.id);
    let other = Party::enter(&engine, &events_tx, 5, "other", reads("p", "y.png"));
    granted(&events, "other");
    holder.end(&engine);
    assert_eq!(engine.authority_waiters().0, 1);
    first.end(&engine);
    assert_eq!(next(&events), "writer Claimed");
    assert_eq!(engine.eligible(later.id), Some(false), "now the write is held");
    writer.end(&engine);
    assert_eq!(next(&events), "later held 1");
    later.end(&engine);
    other.end(&engine);
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// A holder's own claims are never held back for a waiter, which may be
/// waiting for that very job: neither could go on.
#[test]
fn a_waiter_that_was_passed_never_holds_back_a_job_that_holds_authority() {
    let engine = roomy(6);
    let (events_tx, events) = mpsc::channel();
    let holder = Party::enter(
        &engine,
        &events_tx,
        1,
        "holder",
        Paths::new("p", &[], &[("a.png", false), ("b.png", false), ("c.png", false)]).shared(),
    );
    granted(&events, "holder");
    holder.act(Act::Claim(0));
    assert_eq!(next(&events), "holder claim 0 Ok(())");
    let reader = Party::enter(&engine, &events_tx, 2, "reader", Paths::new("p", &["a.png", "b.png", "c.png"], &[]).shared());
    assert_eq!(next(&events), "reader prepared");
    waits(&engine, reader.id);
    holder.act(Act::Claim(1));
    assert_eq!(next(&events), "holder claim 1 Ok(())");
    assert_eq!(engine.passed(reader.id), Some(true));
    holder.act(Act::Claim(2));
    assert_eq!(next(&events), "holder claim 2 Ok(())");
    holder.end(&engine);
    assert_eq!(next(&events), "reader held 1");
    reader.end(&engine);
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// A name of a project held at once, as a change of an asset's file holds its.
#[cfg(target_os = "linux")]
struct Held(&'static str, &'static str);

#[cfg(target_os = "linux")]
impl Footprint for Held {
    fn binding(&self) -> Binding<'_> {
        Binding { project: self.0, root: "projects", directory: self.0, names: crate::durable::Names::Folded }
    }

    fn reads(&self, _: &str, _: bool, _: crate::durable::Names) -> bool {
        false
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        visit(self.1, true)
    }

    fn planned(&self, _: usize) -> Option<(&str, bool)> {
        None
    }

    fn hold_write(&self, _: &Engaged, _: usize, _: bool) {}

    fn release_reads(&self, _: &Engaged) {}
}

/// An immediate engagement never waits: it is given or refused at once. One
/// that would pass a waiter a second time is refused, as where the name is
/// held; one of another name of the project is given; and once the waiter was
/// served the name is free again.
#[cfg(target_os = "linux")]
#[test]
fn an_immediate_engagement_passes_an_older_waiter_once_and_is_refused_at_once_after_that() {
    let engine = roomy(6);
    let (events_tx, events) = mpsc::channel();
    let holder = Party::enter(&engine, &events_tx, 1, "holder", Paths::new("p", &[], &[("a.png", false)]).shared());
    granted(&events, "holder");
    holder.act(Act::Claim(0));
    assert_eq!(next(&events), "holder claim 0 Ok(())");
    let reader = Party::enter(&engine, &events_tx, 2, "reader", reads("p", "a.png"));
    assert_eq!(next(&events), "reader prepared");
    waits(&engine, reader.id);
    let submission = std::cell::Cell::new(10);
    let engage = |name: &'static str| {
        submission.set(submission.get() + 1);
        let (told_tx, told) = mpsc::channel();
        let engaging = phased(move |execution, completion| {
            drop(completion);
            told_tx.send(execution.engage(Arc::new(Held("p", name)), "no grant")).unwrap();
            Ok(None)
        });
        let id = engine.submit_gated(submission.get(), "changes", engaging).unwrap().id;
        authorize_gated(&engine, id);
        let engaged = told.recv_timeout(WAIT).unwrap();
        wait_for_state(&engine, id, JobState::Succeeded);
        engaged
    };
    assert!(engage("a.png"), "two writes exclude each other only at their admission");
    assert_eq!(engine.passed(reader.id), Some(true));
    assert!(!engage("a.png"));
    assert!(!engage("A.png"));
    assert!(engage("b.png"), "another name of the same project");
    holder.end(&engine);
    assert_eq!(next(&events), "reader held 1");
    assert!(!engage("a.png"), "it is read now");
    reader.end(&engine);
    assert!(engage("a.png"));
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// A change of an asset's file as the engine sees it: admitted under one label
/// for all projects, it claims a name of `project` at once or not at all, and
/// holds it until it gives it up or ends.
#[cfg(target_os = "linux")]
struct Change {
    id: u64,
    engaged: bool,
    /// Given up while the job goes on, or, once dropped, as the job ends.
    give_up: Sender<Sender<()>>,
}

#[cfg(target_os = "linux")]
impl Change {
    fn enter(engine: &Engine, submission: u64, project: &'static str, name: &'static str) -> Change {
        let (told_tx, told) = mpsc::channel();
        let (give_up, giving_up) = mpsc::channel::<Sender<()>>();
        let changing = phased(move |execution, completion| {
            drop(completion);
            told_tx.send(execution.engage(Arc::new(Held(project, name)), "no grant")).unwrap();
            while let Ok(given_up) = giving_up.recv_timeout(WAIT) {
                execution.release_footprint();
                given_up.send(()).unwrap();
            }
            Ok(None)
        });
        let id = engine.submit_gated(submission, "asset-change", changing).unwrap().id;
        authorize_gated(engine, id);
        Change { id, engaged: told.recv_timeout(WAIT).unwrap(), give_up }
    }

    /// One that is over at once, whether it was given its name or not.
    fn attempt(engine: &Engine, submission: u64, project: &'static str, name: &'static str) -> bool {
        let change = Change::enter(engine, submission, project, name);
        let engaged = change.engaged;
        change.end(engine);
        engaged
    }

    fn give_up(&self) {
        let (given_up_tx, given_up) = mpsc::channel();
        self.give_up.send(given_up_tx).unwrap();
        given_up.recv_timeout(WAIT).unwrap();
    }

    fn end(self, engine: &Engine) {
        drop(self.give_up);
        wait_for_state(engine, self.id, JobState::Succeeded);
    }
}

/// A name claimed in a project keeps a job from that project's grant, queued or
/// authorized at its gate, whatever the claiming job was admitted under, and a
/// granted job keeps the name from being claimed: the two never act at once.
/// The waiter starts as the claim ends, given up or with its job, and another
/// project's job does not wait at all.
#[cfg(target_os = "linux")]
#[test]
fn a_claim_under_another_label_and_the_grant_of_its_project_exclude_each_other() {
    for (at_gate, with_job) in [(false, false), (false, true), (true, false), (true, true)] {
        let engine = roomy(6);
        let change = Change::enter(&engine, 1, "p", "a.png");
        assert!(change.engaged);
        assert_eq!(engine.authority(change.id), Some((false, Some(true))));
        let grant = |submission: u64, project: &str| {
            let (started_tx, started) = mpsc::channel();
            let (release, released) = mpsc::channel::<()>();
            let run = move || {
                started_tx.send(()).unwrap();
                let _ = released.recv_timeout(WAIT);
            };
            let id = if at_gate {
                let mut run = Some(run);
                let starting = stepped(move |_, completion| {
                    drop(completion);
                    run.take().unwrap()();
                    Ok(None)
                });
                let id = engine.submit_gated(submission, project, starting).unwrap().id;
                authorize_gated(&engine, id);
                id
            } else {
                let body = work(move |_| {
                    run();
                    Ok(())
                });
                engine.submit(submission, project, body).unwrap().id
            };
            (id, started, release)
        };
        let (waiter, started, release) = grant(2, "p");
        assert_eq!(engine.project_free_for(waiter), Some(false));
        assert_eq!(engine.startable(waiter), Some(false));
        let (elsewhere, elsewhere_started, elsewhere_release) = grant(3, "q");
        elsewhere_started.recv_timeout(WAIT).unwrap();
        drop(elsewhere_release);
        wait_for_state(&engine, elsewhere, JobState::Succeeded);
        assert_eq!(engine.authority(waiter), Some((false, None)), "it does not act beside the claim");
        assert!(started.try_recv().is_err());

        let change = if with_job {
            change.end(&engine);
            None
        } else {
            change.give_up();
            Some(change)
        };
        started.recv_timeout(WAIT).unwrap();
        assert_eq!(engine.authority(waiter), Some((true, None)));
        assert!(!Change::attempt(&engine, 4, "p", "b.png"), "nothing of the project is claimed beside the grant");
        assert!(Change::attempt(&engine, 5, "q", "b.png"));
        drop(release);
        wait_for_state(&engine, waiter, JobState::Succeeded);
        assert!(Change::attempt(&engine, 6, "p", "b.png"));
        if let Some(change) = change {
            change.end(&engine);
        }
        assert!(engine.join().settled());
        assert_nothing_in_use(&engine);
    }
}

/// Claims that follow one another, each begun before the last has ended, do not
/// keep a job from its project's grant for ever: one passes it, whatever its
/// name, and the further ones are refused until it was served. Those of another
/// project are given throughout.
#[cfg(target_os = "linux")]
#[test]
fn a_job_waiting_for_its_projects_grant_is_passed_by_one_claim_under_another_label_at_most() {
    let engine = roomy(8);
    let holder = Change::enter(&engine, 1, "p", "a.png");
    assert!(holder.engaged);
    let (older, gate) = gated();
    let older = engine.submit(2, "p", older).unwrap().id;
    assert_eq!(engine.passed(older), Some(false), "what was held before it asked passes nobody");
    assert!(Change::attempt(&engine, 3, "q", "a.png"));
    assert_eq!(engine.passed(older), Some(false), "nor does a claim in another project");
    let first = Change::enter(&engine, 4, "p", "b.png");
    assert!(first.engaged);
    assert_eq!(engine.passed(older), Some(true));

    let mut submission = 10;
    let mut refused = |when: &str| {
        for name in ["a.png", "c.png", "d.png"] {
            assert!(!Change::attempt(&engine, submission, "p", name), "{name} {when}");
            assert!(Change::attempt(&engine, submission + 1, "q", name), "{name} elsewhere {when}");
            submission += 2;
        }
    };
    refused("while both are held");
    holder.end(&engine);
    refused("while the one that passed it is held");
    assert_eq!(engine.startable(older), Some(false));
    first.end(&engine);
    gate.wait_started();
    assert_eq!(engine.passed(older), Some(false), "it waits no longer");
    refused("under the grant");
    gate.finish(Ok(()));
    wait_for_state(&engine, older, JobState::Succeeded);
    assert!(Change::attempt(&engine, 100, "p", "c.png"));
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// Background work, which takes no grant, enters a project beside a claim of
/// one of its names and is not told that the project is taken: what it does is
/// decided by claims of its own.
#[cfg(target_os = "linux")]
#[test]
fn background_work_goes_on_beside_a_claim_of_a_single_name() {
    let engine = production(4);
    let change = Change::enter(&engine, 1, "p", "a.png");
    assert!(change.engaged);
    let (told_tx, told) = mpsc::channel();
    let step = move |execution: &Execution<'_>, completion| {
        drop(completion);
        let claimed = |name| {
            let claimed = execution.engage(Arc::new(Held("p", name)), "no grant");
            execution.release_footprint();
            claimed
        };
        told_tx.send((execution.granted("p"), claimed("b.png"))).unwrap();
        Ok(None)
    };
    let background = engine.enter_background("p", Box::new(Stepped { step })).unwrap();
    assert_eq!(told.recv_timeout(WAIT).unwrap(), (false, true));
    wait_for_state(&engine, background, JobState::Succeeded);
    change.end(&engine);
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// Category directories of project `p`, read or vacated, as the jobs of a
/// category claim them: naming no project, beside a grant that is the category's
/// alone.
fn directories(reads: &[&'static str], vacates: &[(&'static str, bool)]) -> Arc<dyn Footprint> {
    let mut paths = Paths::new("", reads, vacates);
    paths.directory = "p";
    paths.shared()
}

/// A job under the grant `lane`, narrower than its project's, that waits for
/// `first` and then for each wait it is sent, giving up what it held before,
/// and ends once no more can come. Each completion is reported.
fn beside_a_grant(engine: &Engine, submission: u64, lane: &str, name: &'static str, first: Wait, events: &Sender<String>) -> (u64, Sender<Wait>) {
    let (waits, further) = mpsc::channel();
    let events = events.clone();
    let mut first = Some(first);
    let job = stepped(move |execution, completion| {
        if let Some(first) = first.take() {
            drop(completion);
            return Ok(Some(first));
        }
        let told = match completion {
            Completion::Reserved(_) => "reads".to_owned(),
            other => format!("{other:?}"),
        };
        events.send(format!("{name} {told}")).unwrap();
        let next = further.recv_timeout(WAIT).ok();
        if next.is_some() {
            execution.release_footprint();
        }
        Ok(next)
    });
    let id = engine.submit_gated(submission, lane, job).unwrap().id;
    authorize_gated(engine, id);
    (id, waits)
}

fn reading(paths: &[&'static str]) -> Wait {
    Wait::Authorize { needs: Vec::new(), footprint: directories(paths, &[]) }
}

fn vacating(path: &'static str) -> Wait {
    Wait::Claim { index: 0, footprint: Some(directories(&[], &[(path, true)])) }
}

/// A write claim that waits for a reader under a grant narrower than its
/// project's is passed by one newer such reader and by no further one: that
/// grant covers nothing of what the reader asks for. Held back are one that
/// asks anew and one that waited for something else until then. Other
/// directories are read and vacated meanwhile.
#[test]
fn a_claim_is_passed_by_one_newer_reader_beside_a_narrower_grant_at_most() {
    let engine = roomy(10);
    let (events_tx, events) = mpsc::channel();
    let enter = |submission, lane, name, wait| beside_a_grant(&engine, submission, lane, name, wait, &events_tx);
    let (held, holder) = enter(1, "category-enable:p:1", "holder", reading(&["c"]));
    assert_eq!(next(&events), "holder reads");
    let (elsewhere, other_writer) = enter(2, "category:p:8", "other writer", vacating("x"));
    assert_eq!(next(&events), "other writer Claimed");
    let (writer, writing) = enter(3, "category:p:c", "writer", vacating("c"));
    eventually("the claim waits", || engine.authority_waiters().0 == 1);
    assert_eq!(engine.passed(writer), Some(false));
    let (both, reading_both) = enter(4, "category-enable:p:2", "both", reading(&["c", "x"]));
    waits(&engine, both);

    let (_, first) = enter(5, "category-enable:p:3", "first", reading(&["C"]));
    assert_eq!(next(&events), "first reads");
    assert_eq!(engine.passed(writer), Some(true));
    let (later, reading_later) = enter(6, "category-enable:p:c", "later", reading(&["c"]));
    waits(&engine, later);
    assert_eq!(engine.authority(later), Some((true, None)), "it has its own grant");
    // What excluded this one is given up: now it is held back as the other is.
    drop(other_writer);
    wait_for_state(&engine, elsewhere, JobState::Succeeded);
    assert_eq!(engine.eligible(both), Some(false));
    for (submission, lane, name, wait, told) in [
        (7, "category-enable:p:d", "other reader", reading(&["d"]), "other reader reads"),
        (8, "category:p:e", "another writer", vacating("e"), "another writer Claimed"),
    ] {
        let (id, end) = enter(submission, lane, name, wait);
        assert_eq!(next(&events), told);
        drop(end);
        wait_for_state(&engine, id, JobState::Succeeded);
    }

    drop(holder);
    wait_for_state(&engine, held, JobState::Succeeded);
    assert_eq!(engine.authority_waiters().0, 1, "the one that passed it still reads");
    assert_eq!((engine.eligible(both), engine.eligible(later)), (Some(false), Some(false)));
    drop(first);
    assert_eq!(next(&events), "writer Claimed");
    assert_eq!((engine.eligible(both), engine.eligible(later)), (Some(false), Some(false)), "now the write is held");
    drop(writing);
    let mut read = [next(&events), next(&events)];
    read.sort_unstable();
    assert_eq!(read, ["both reads", "later reads"]);
    drop((reading_both, reading_later));
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// A job under a narrower grant that asks again is never held back for a waiter
/// for that same grant, though it passes it each time: the waiter waits for
/// this very job, and neither could go on.
#[test]
fn a_reader_beside_its_own_grant_is_never_held_back_for_a_waiter_for_that_grant() {
    let engine = roomy(6);
    let (events_tx, events) = mpsc::channel();
    let lane = "category-enable:p:c";
    let (_, asks) = beside_a_grant(&engine, 1, lane, "reader", reading(&["c"]), &events_tx);
    assert_eq!(next(&events), "reader reads");
    let (queued, gate) = gated();
    let queued = engine.submit(2, lane, queued).unwrap().id;
    let (starting, end) = beside_a_grant(&engine, 3, lane, "next", reading(&["c"]), &events_tx);
    assert_eq!(engine.startable(starting), Some(false));
    for _ in 0..3 {
        asks.send(reading(&["c"])).unwrap();
        assert_eq!(next(&events), "reader reads");
        assert_eq!((engine.passed(queued), engine.passed(starting)), (Some(true), Some(true)));
    }
    drop((asks, end));
    gate.wait_started();
    gate.finish(Ok(()));
    assert_eq!(next(&events), "next reads");
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// A waiter that was passed and gives up, by a stop, lets go of whoever was
/// held back for it at once; so does its session's retirement, which ends them
/// all and leaves nothing.
#[test]
fn a_waiter_that_gives_up_holds_nobody_back_any_longer() {
    let engine = roomy(10);
    let (events_tx, events) = mpsc::channel();
    let holder = Party::enter(&engine, &events_tx, 1, "holder", reads("p", "a.png"));
    granted(&events, "holder");
    // Queued for the grant, then stopped.
    let (queued, _queued_gate) = gated();
    let queued = engine.submit(2, "p", queued).unwrap().id;
    let first = Party::enter(&engine, &events_tx, 3, "first", reads("p", "b.png"));
    granted(&events, "first");
    let second = Party::enter(&engine, &events_tx, 4, "second", reads("p", "c.png"));
    assert_eq!(next(&events), "second prepared");
    waits(&engine, second.id);
    engine.cancel(queued).unwrap();
    assert_eq!(next(&events), "second held 1");
    // A reader waiting for a held write, then stopped.
    let writer = Party::enter(&engine, &events_tx, 5, "writer", Paths::new("p", &[], &[("w.png", false)]).shared());
    granted(&events, "writer");
    writer.act(Act::Claim(0));
    assert_eq!(next(&events), "writer claim 0 Ok(())");
    let reader = Party::enter(&engine, &events_tx, 6, "reader", reads("p", "w.png"));
    assert_eq!(next(&events), "reader prepared");
    waits(&engine, reader.id);
    let passing = Party::enter(&engine, &events_tx, 7, "passing", Paths::new("p", &[], &[("w.png", false)]).shared());
    granted(&events, "passing");
    passing.act(Act::Claim(0));
    assert_eq!(next(&events), "passing claim 0 Ok(())");
    let kept = Party::enter(&engine, &events_tx, 8, "kept", Paths::new("p", &[], &[("w.png", false)]).shared());
    assert_eq!(next(&events), "kept prepared");
    waits(&engine, kept.id);
    engine.cancel(reader.id).unwrap();
    let mut told = [next(&events), next(&events)];
    told.sort_unstable();
    assert_eq!(told, ["kept held 1", "reader Stopped"]);
    reader.act(Act::End);
    wait_for_state(&engine, reader.id, JobState::Cancelled);
    // Retirement, with one passed and one held back for it.
    let last = Party::enter(&engine, &events_tx, 9, "last", reads("p", "w.png"));
    assert_eq!(next(&events), "last prepared");
    waits(&engine, last.id);
    kept.act(Act::Claim(0));
    assert_eq!(next(&events), "kept claim 0 Ok(())");
    assert_eq!(engine.passed(last.id), Some(true));
    let behind = Party::enter(&engine, &events_tx, 10, "behind", Paths::new("p", &[], &[("w.png", false)]).shared());
    assert_eq!(next(&events), "behind prepared");
    waits(&engine, behind.id);
    engine.shutdown_within(Duration::from_secs(30));
    let mut ended = [next(&events), next(&events)];
    ended.sort_unstable();
    assert_eq!(ended, ["behind Retired", "last Retired"]);
    for party in [&holder, &first, &second, &writer, &passing, &kept, &last, &behind] {
        party.act(Act::End);
    }
    let retired = engine.join_by(Instant::now() + WAIT);
    assert!(retired.settled() && retired.complete(), "{retired:?}");
    assert_eq!(engine.continuations(), (0, 0, 0, 0));
    assert_nothing_in_use(&engine);
}

/// A footprint given up to wait for something else is judged, when it is asked
/// for again, by the reads it will hold, not as it was left.
#[test]
fn a_footprint_asked_for_again_waits_for_a_write_claimed_meanwhile() {
    let engine = roomy(4);
    let (events_tx, events) = mpsc::channel::<String>();
    let (go_tx, go) = mpsc::channel::<()>();
    let footprint = reads("p", "x.png");
    let told = events_tx.clone();
    let mut held = 0;
    let again = engine
        .submit_gated(
            1,
            "p",
            phased(move |execution, completion| {
                let wait = Wait::Authorize { needs: Vec::new(), footprint: Arc::clone(&footprint) };
                match completion {
                    Completion::Authorized(_) => Ok(Some(wait)),
                    Completion::Reserved(_) if held == 0 => {
                        held = 1;
                        execution.release_footprint();
                        told.send("given up".to_owned()).unwrap();
                        go.recv_timeout(WAIT).map_err(|error| error.to_string())?;
                        Ok(Some(wait))
                    }
                    Completion::Reserved(_) => {
                        told.send("held again".to_owned()).unwrap();
                        Ok(None)
                    }
                    other => Err(format!("unexpected {other:?}")),
                }
            }),
        )
        .unwrap()
        .id;
    authorize_gated(&engine, again);
    assert_eq!(next(&events), "given up");
    let writer = Party::enter(&engine, &events_tx, 2, "writer", Paths::new("p", &[], &[("x.png", false)]).shared());
    granted(&events, "writer");
    writer.act(Act::Claim(0));
    assert_eq!(next(&events), "writer claim 0 Ok(())");
    go_tx.send(()).unwrap();
    waits(&engine, again);
    writer.end(&engine);
    assert_eq!(next(&events), "held again");
    wait_for_state(&engine, again, JobState::Succeeded);
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// A gated continuation whose decoding needs what most production kinds
/// declare ([`crate::specification::archive_claim`]). Its first step reports
/// what it holds of the specification capacity and whether it has its
/// project's grant, and ends once `release` does.
struct Decoding {
    phased: bool,
    name: &'static str,
    told: Sender<(&'static str, Need, bool)>,
    release: Receiver<()>,
}

impl Continuation for Decoding {
    fn kind(&self) -> &'static str {
        "decoding"
    }

    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn specification_claim(&self, declared: Declared) -> u64 {
        crate::specification::archive_claim(declared.bytes)
    }

    fn phased(&self) -> bool {
        self.phased
    }

    fn resume(self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let Completion::Authorized(specification) = completion else {
            return Next::Done(Err(format!("unexpected {completion:?}")));
        };
        let held = specification.reservation.as_ref().map_or(Need::default(), |held| held.holds(Resource::Specifications));
        let granted = execution.shared.lock().jobs.get(&execution.id).is_some_and(|job| job.grant);
        self.told.send((self.name, held, granted)).unwrap();
        let _ = self.release.recv_timeout(WAIT);
        drop(specification);
        Next::Done(Ok(()))
    }
}

/// Production's limits, but for the workers.
fn production(execution_threads: usize) -> Engine {
    Engine::new(Limits { execution_threads, ..Limits::production() }).unwrap()
}

type Told = (&'static str, Need, bool);

fn decoding(engine: &Engine, submission: u64, grant: &str, phased: bool, name: &'static str, told: &Sender<Told>) -> (u64, Sender<()>) {
    let (release, release_rx) = mpsc::channel();
    let work = Work::Continuation(Box::new(Decoding { phased, name, told: told.clone(), release: release_rx }));
    (engine.submit_gated(submission, grant, work).unwrap().id, release)
}

/// However many clients keep their jobs waiting at their gates, those jobs
/// hold no authority, no worker and so little of the specification capacity
/// that the largest specification production admits is still received, claimed
/// and decoded, and jobs under the same grant start, run and settle beside
/// them. A job takes its grant only as its client authorizes it.
#[test]
fn jobs_kept_waiting_by_their_clients_keep_nothing_from_any_other() {
    let limits = Limits::production();
    let capacities = super::super::capacities(&limits);
    let started = capacities.get(Resource::Continuations);
    let share = capacities.get(Resource::Specifications);
    let open = (started.total.count - started.protected.count) as u64;
    let claim = crate::specification::archive_claim;
    assert!(
        open * claim(GATE_SPECIFICATION_BYTES) + claim(limits.specification_bytes) <= share.total.bytes - share.protected.bytes,
        "every gate that can be open leaves the largest claim free"
    );

    let engine = production(4);
    let (told_tx, told) = mpsc::channel();
    let mut withheld = Vec::new();
    for n in 0..open - 4 {
        // Production's grants differ; one grant for all is the hardest case.
        let job = decoding(&engine, n + 1, "p", n % 2 == 0, "withheld", &told_tx);
        waiting_token(&engine, job.0);
        assert_eq!(engine.authority(job.0), Some((false, (n % 2 == 0).then_some(false))));
        withheld.push(job);
    }
    assert_eq!(engine.slots_in_use(), 0);
    let held = specifications(&engine);
    assert_eq!(held, Need::new(withheld.len(), withheld.len() as u64 * claim(GATE_SPECIFICATION_BYTES)));

    // Work under the same grant that never had a gate.
    let (plain, plain_gate) = gated();
    let plain = engine.submit(1_000, "p", plain).unwrap().id;
    plain_gate.wait_started();
    plain_gate.finish(Ok(()));
    wait_for_state(&engine, plain, JobState::Succeeded);
    // A gated one, whose client goes on.
    let (small, release_small) = decoding(&engine, 1_001, "p", false, "small", &told_tx);
    authorize_gated(&engine, small);
    assert_eq!(told.recv_timeout(WAIT).unwrap(), ("small", Need::new(1, claim(2)), true));
    assert_eq!(engine.authority(small), Some((true, None)));
    // The largest one, beside it.
    let (large, release_large) = decoding(&engine, 1_002, "p", true, "large", &told_tx);
    let token = waiting_token(&engine, large);
    let bytes = vec![b' '; limits.specification_bytes];
    let declared = Declared { bytes: bytes.len(), paths: 1 };
    engine.proceed(large, &token, Some(declared), 0, &bytes, true).unwrap();
    assert_eq!(told.recv_timeout(WAIT).unwrap(), ("large", Need::new(1, claim(bytes.len())), false));
    drop((release_small, release_large));
    for id in [small, large] {
        wait_for_state(&engine, id, JobState::Succeeded);
    }
    assert_eq!(specifications(&engine), held);

    // Abandoned or authorized late, they end like any other.
    let (late, release_late) = withheld.swap_remove(1);
    authorize_gated(&engine, late);
    assert_eq!(told.recv_timeout(WAIT).unwrap(), ("withheld", Need::new(1, claim(2)), true));
    drop(release_late);
    wait_for_state(&engine, late, JobState::Succeeded);
    for (id, _) in &withheld {
        assert_eq!(engine.abandon(*id).unwrap().state, JobState::Cancelled);
    }
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// A gated job that starts with its project's grant waits for it only once it
/// is authorized, holding no worker; until its first step it can be stopped,
/// and has then done nothing, but no longer abandoned, as its execution was
/// accepted. Jobs under one grant run one after the other, in the order their
/// clients authorized them.
#[test]
fn a_gated_job_takes_its_grant_only_once_authorized_and_in_the_order_of_that() {
    let engine = production(4);
    let (told_tx, told) = mpsc::channel();
    let ids: Vec<_> = ["a", "b", "c", "d"]
        .into_iter()
        .enumerate()
        .map(|(n, name)| decoding(&engine, n as u64 + 1, "p", false, name, &told_tx))
        .collect();
    let [(a, release_a), (b, release_b), (c, release_c), (d, release_d)] = <[_; 4]>::try_from(ids).unwrap();
    for id in [a, b, c, d] {
        waiting_token(&engine, id);
        assert_eq!(engine.authority(id), Some((false, None)));
    }
    authorize_gated(&engine, c);
    assert_eq!(told.recv_timeout(WAIT).unwrap().0, "c");
    assert_eq!(engine.authority(c), Some((true, None)));
    for id in [d, b, a] {
        authorize_gated(&engine, id);
        assert_eq!(engine.eligible(id), Some(false), "c holds the grant");
        assert_eq!(engine.authority(id), Some((false, None)));
        let snapshot = engine.status(id).unwrap();
        assert_eq!((snapshot.state, snapshot.gate), (JobState::Running, Some(GateView::Authorized)));
    }
    assert_eq!(engine.slots_in_use(), 1);
    assert!(matches!(engine.abandon(d), Err(AbandonRefused::Accepted)));
    let stopped = engine.cancel(d).unwrap();
    assert_eq!((stopped.state, stopped.gate), (JobState::Cancelled, Some(GateView::Closed)));
    drop(release_c);
    assert_eq!(told.recv_timeout(WAIT).unwrap().0, "b");
    assert_eq!(engine.eligible(a), Some(false));
    // The session's end closes the gate of the one that has not started.
    engine.shutdown_within(Duration::from_secs(30));
    assert_eq!(state(&engine, a), JobState::Cancelled);
    assert_eq!(engine.status(a).unwrap().gate, Some(GateView::Closed));
    drop((release_a, release_b, release_d));
    let retired = engine.join_by(Instant::now() + WAIT);
    assert!(retired.settled() && retired.complete(), "{retired:?}");
    assert!(told.try_recv().is_err(), "neither of the two stopped ones ran");
    assert_nothing_in_use(&engine);
}

/// A job authorized at its gate that waits for its project's grant is passed
/// at most once too, by a footprint of the project as by another grant.
#[test]
fn a_gated_job_waiting_for_its_grant_is_passed_by_one_newer_footprint_at_most() {
    let engine = roomy(6);
    let (events_tx, events) = mpsc::channel();
    let holder = Party::enter(&engine, &events_tx, 1, "holder", reads("p", "a.png"));
    granted(&events, "holder");
    let (ran_tx, ran) = mpsc::channel();
    let starting = stepped(move |_, completion| {
        ran_tx.send(matches!(completion, Completion::Authorized(_))).unwrap();
        Ok(None)
    });
    let starting = engine.submit_gated(2, "p", starting).unwrap().id;
    waiting_token(&engine, starting);
    let before = Party::enter(&engine, &events_tx, 3, "before", reads("p", "b.png"));
    granted(&events, "before");
    assert_eq!(engine.passed(starting), Some(false), "at its gate it waits for nothing of the project");
    authorize_gated(&engine, starting);
    assert_eq!(engine.eligible(starting), Some(false));
    let first = Party::enter(&engine, &events_tx, 4, "first", reads("p", "c.png"));
    granted(&events, "first");
    assert_eq!(engine.passed(starting), Some(true));
    let later = Party::enter(&engine, &events_tx, 5, "later", reads("p", "d.png"));
    assert_eq!(next(&events), "later prepared");
    waits(&engine, later.id);
    for party in [holder, before, first] {
        assert!(ran.try_recv().is_err());
        party.end(&engine);
    }
    assert!(ran.recv_timeout(WAIT).unwrap());
    wait_for_state(&engine, starting, JobState::Succeeded);
    assert_eq!(next(&events), "later held 1");
    later.end(&engine);
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// Two specifications whose claims do not fit at once: both are received
/// whole, neither client is refused a page, and the second waits for its claim
/// after it was authorized, holding only what covers its buffer, no worker and
/// no authority. A stop of a further one gives everything back.
#[test]
fn a_large_specification_waits_for_its_claim_after_its_authorization() {
    let engine = production(4);
    let (told_tx, told) = mpsc::channel();
    let size = Limits::production().specification_bytes;
    let claim = crate::specification::archive_claim(size);
    let buffer = crate::specification::allocation(size as u64);
    let bytes = vec![b' '; size];
    let mut waiting = Vec::new();
    for (n, name) in ["first", "second", "third"].into_iter().enumerate() {
        let (id, release) = decoding(&engine, n as u64 + 1, "p", n == 1, name, &told_tx);
        let token = waiting_token(&engine, id);
        engine.proceed(id, &token, Some(Declared { bytes: size, paths: 1 }), 0, &bytes[..size / 2], false).unwrap();
        engine.proceed(id, &token, None, size / 2, &bytes[size / 2..], true).unwrap();
        waiting.push((id, release));
    }
    let third = waiting.pop().unwrap();
    let second = waiting.pop().unwrap();
    let first = waiting.pop().unwrap();
    assert_eq!(told.recv_timeout(WAIT).unwrap(), ("first", Need::new(1, claim), true));
    assert_eq!(specifications(&engine), Need::new(1, claim + 2 * buffer));
    assert_eq!(engine.continuations().0, 2);
    assert_eq!(engine.slots_in_use(), 1);
    assert_eq!(engine.cancel(third.0).unwrap().state, JobState::Cancelled);
    assert_eq!(specifications(&engine), Need::new(1, claim + buffer));
    // Small ones go on beside them.
    let (small, release_small) = decoding(&engine, 10, "q", false, "small", &told_tx);
    authorize_gated(&engine, small);
    assert_eq!(told.recv_timeout(WAIT).unwrap().0, "small");
    drop(release_small);
    drop(first.1);
    assert_eq!(told.recv_timeout(WAIT).unwrap(), ("second", Need::new(1, claim), false));
    drop(second.1);
    for id in [first.0, second.0, small] {
        wait_for_state(&engine, id, JobState::Succeeded);
    }
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}

/// Scans whose clients keep them at their gates do not count among those that
/// may run at once, which are still bounded once they are authorized; one lane
/// still runs one scan at a time.
#[test]
fn scans_kept_waiting_by_their_clients_leave_the_others_their_turn() {
    let engine = production(4);
    let bound = concurrent_scans(4);
    let (told_tx, told) = mpsc::channel();
    let lane = |n: usize| format!("{SCAN_LANE}{n}");
    let mut withheld: Vec<_> = (0..bound + 2).map(|n| decoding(&engine, n as u64 + 1, &lane(n), false, "withheld", &told_tx)).collect();
    for (id, _) in &withheld {
        waiting_token(&engine, *id);
    }
    let mut running = Vec::new();
    for n in 0..bound {
        let scan = decoding(&engine, 20 + n as u64, &lane(n), false, "scan", &told_tx);
        authorize_gated(&engine, scan.0);
        assert_eq!(told.recv_timeout(WAIT).unwrap().0, "scan");
        running.push(scan);
    }
    let (over, release_over) = withheld.pop().unwrap();
    authorize_gated(&engine, over);
    assert_eq!(engine.eligible(over), Some(false), "as many run as may");
    let (id, release) = running.pop().unwrap();
    drop(release);
    wait_for_state(&engine, id, JobState::Succeeded);
    assert_eq!(told.recv_timeout(WAIT).unwrap().0, "withheld");
    drop(release_over);
    wait_for_state(&engine, over, JobState::Succeeded);
    // The lane of a scan that runs.
    let (same, _release_same) = withheld.swap_remove(0);
    authorize_gated(&engine, same);
    assert_eq!(engine.eligible(same), Some(false), "its lane is taken");
    engine.cancel(same).unwrap();
    for (id, release) in running {
        drop(release);
        wait_for_state(&engine, id, JobState::Succeeded);
    }
    for (id, _) in &withheld {
        engine.abandon(*id).unwrap();
    }
    assert!(engine.join().settled());
    assert_nothing_in_use(&engine);
}
