//! NAA-RQ1-D01 to D05 through the actual transport, acceptance boundary,
//! engine and authentication owner: a job whose authorizing page is refused
//! because its session was revoked is abandoned by its exact live delivery
//! owner alone, without renewed authority; nothing revives it; its grant
//! serves the next job at once; accepted execution is never abandoned.

use super::*;
use crate::jobs::{GateView, JobState};

fn waiting(world: &World, job: u64) -> String {
    crate::archive::tests::waiting_token(&world.engine, job)
}

/// The token of a legacy body the client may execute.
fn executing(world: &World, job: u64) -> String {
    let current = || match world.engine.status(job).unwrap().gate {
        Some(GateView::Executing { token }) => Some(token),
        _ => None,
    };
    wait_for("the legacy body may execute", || current().is_some());
    current().unwrap()
}

fn state(world: &World, job: u64) -> JobState {
    world.engine.status(job).unwrap().state
}

fn under(mut request: Value, held: &Held) -> Value {
    request["authority"] = held.auth_id.into();
    request["authority_owner"] = json!(held.owner);
    request
}

fn page(job: u64, owner: &str, token: &str) -> Value {
    json!({ "type": "job_proceed", "job_id": job, "owner": owner, "token": token, "offset": 0, "proceed": true })
}

fn abandon(job: u64, owner: Value) -> Value {
    json!({ "type": "job_abandon", "job_id": job, "owner": owner })
}

struct Login {
    token: String,
    csrf: String,
}

impl Peer {
    fn login(&mut self) -> Login {
        let issued = self.complete("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) }));
        let token = issued["token"].as_str().unwrap().to_owned();
        let csrf = self.complete("lookup", json!({ "token": inline(&units(&token)) }))["csrf_token"].as_str().unwrap().to_owned();
        Login { token, csrf }
    }

    fn logout(&mut self, login: &Login) {
        assert_eq!(self.complete("logout", json!({ "token": inline(&units(&login.token)) }))["outcome"], "logged_out");
    }

    /// Submits job `submission` under fresh authority; its id and owner.
    fn admitted(&mut self, login: &Login, submission: u64) -> (u64, String) {
        let (_, authority) = self.authorize(for_submit(submission), evidence(&login.token, "", &login.csrf));
        let accepted = self.submit_under(submission, Some(&authority));
        assert_eq!(accepted["type"], "job", "{accepted}");
        assert_eq!(self.release(&authority, "consumed")["how"], "consumed");
        (accepted["job_id"].as_u64().unwrap(), accepted["owner"].as_str().unwrap().to_owned())
    }
}

/// The C1 connected race (RQ1) at the native boundary, then the reverse
/// ordering, then a session that is not correlated.
#[test]
fn a_revoked_jobs_owner_abandons_it_and_accepted_execution_is_never_abandoned() {
    let world = world();
    let baseline = world.units();
    let mut kept = None;
    let (code, _, diagnostics) = session(&world, |peer| {
        let login = peer.login();
        let (job, owner) = peer.admitted(&login, 1);
        let (queued, queued_owner) = peer.admitted(&login, 2);
        let token = waiting(&world, job);
        assert_eq!(state(&world, queued), JobState::Queued, "behind the project's grant");

        // Its authorizing page is resolved under valid authority, then the
        // session is revoked before the page's acceptance: the page is
        // refused, and so is user-directed cancellation.
        let (_, proceeding) = peer.authorize(for_job("job_proceed", job), evidence(&login.token, "", &login.csrf));
        peer.logout(&login);
        assert_eq!(error(&peer.call(under(page(job, &owner, &token), &proceeding))), "authority_stale");
        assert_eq!(error(&peer.call(json!({ "type": "job_cancel", "job_id": job, "owner": owner }))), "authority_required");
        assert_eq!(state(&world, job), JobState::Running, "waiting at its gate, unauthorized");

        // Only its exact live delivery owner abandons it; an ordinary
        // authority substitutes for nothing.
        let refused = |peer: &mut Peer, owner: Value| error(&peer.call(abandon(job, owner))).to_owned();
        assert_eq!(error(&peer.call(json!({ "type": "job_abandon", "job_id": job }))), "owner_required");
        let without = under(json!({ "type": "job_abandon", "job_id": job }), &proceeding);
        assert_eq!(error(&peer.call(without)), "owner_required", "browser authority is no owner");
        assert_eq!(refused(peer, json!("12345")), "owner_unknown", "a fabricated owner");
        assert_eq!(refused(peer, json!(queued_owner)), "owner_mismatch", "another job's owner");
        assert_eq!(refused(peer, json!(7)), "malformed_message");
        assert_eq!(state(&world, job), JobState::Running, "nothing changed");
        assert_eq!(peer.release(&proceeding, "consumed")["how"], "consumed");

        let abandoned = peer.call(abandon(job, json!(owner)));
        assert_eq!(abandoned["type"], "job", "{abandoned}");
        wait_for("the abandoned job settles", || state(&world, job) == JobState::Cancelled);
        assert_eq!(world.engine.status(job).unwrap().gate, Some(GateView::Closed));
        let again = peer.call(abandon(job, json!(owner)));
        assert_eq!((again["type"].as_str(), again["state"].as_str()), (Some("job"), Some("cancelled")), "{again}");

        // A late authorizing page under renewed valid authority cannot
        // revive it.
        let login = peer.login();
        let (_, late) = peer.authorize(for_job("job_proceed", job), evidence(&login.token, "", &login.csrf));
        assert_eq!(error(&peer.call(under(page(job, &owner, &token), &late))), "gate_unavailable");
        assert_eq!(peer.release(&late, "consumed")["how"], "consumed");
        assert_eq!(state(&world, job), JobState::Cancelled);

        // Its delivery ends with its record's release; the ended owner is stale.
        let released = peer.call(json!({ "type": "job_release", "job_id": job, "owner": owner }));
        assert_eq!(released["type"], "job", "{released}");
        assert_eq!(refused(peer, json!(owner)), "owner_unknown", "a released owner is stale");

        // The job queued behind it is abandoned the same way once selected,
        // and the grant then serves the next job at once.
        waiting(&world, queued);
        assert_eq!(peer.call(abandon(queued, json!(queued_owner)))["type"], "job");
        wait_for("the second job settles", || state(&world, queued) == JobState::Cancelled);
        assert_eq!(peer.call(json!({ "type": "job_release", "job_id": queued, "owner": queued_owner }))["type"], "job");

        // Reverse ordering: the same grant's next job is authorized, its
        // session is then revoked, and abandonment cannot interrupt it.
        let (next, next_owner) = peer.admitted(&login, 3);
        let token = waiting(&world, next);
        let (_, proceeding) = peer.authorize(for_job("job_proceed", next), evidence(&login.token, "", &login.csrf));
        let accepted = peer.call(under(page(next, &next_owner, &token), &proceeding));
        assert_eq!(accepted["type"], "job", "{accepted}");
        assert_eq!(peer.release(&proceeding, "consumed")["how"], "consumed");
        peer.logout(&login);
        assert_eq!(error(&peer.call(abandon(next, json!(next_owner)))), "execution_accepted");
        let body = executing(&world, next);
        assert_eq!(error(&peer.call(abandon(next, json!(next_owner)))), "execution_accepted", "while executing");
        let report = json!({ "type": "job_report", "job_id": next, "owner": next_owner, "token": body, "outcome": "succeeded" });
        assert_eq!(peer.call(report)["type"], "job", "its owner settles it without authority");
        wait_for("the accepted job settles", || state(&world, next) == JobState::Succeeded);
        assert_eq!(error(&peer.call(abandon(next, json!(next_owner)))), "execution_accepted", "settled from execution");
        assert_eq!(peer.call(json!({ "type": "job_release", "job_id": next, "owner": next_owner }))["type"], "job");
        kept = Some((queued, queued_owner));
    });
    assert_eq!(code, 0, "{diagnostics}");

    // Another session's owner names nothing here; a session without
    // delivery ownership abandons nothing.
    let (queued, foreign) = kept.unwrap();
    let (code, _, diagnostics) = session(&world, |peer| {
        assert_eq!(error(&peer.call(abandon(queued, json!(foreign)))), "owner_unknown", "a cross-session owner");
    });
    assert_eq!(code, 0, "{diagnostics}");
    let (session_input, requests) = io::pipe().unwrap();
    let (replies, session_output) = io::pipe().unwrap();
    let jobs = world.jobs();
    thread::scope(|scope| {
        let jobs = &jobs;
        let session = scope.spawn(move || {
            let mut input = FdInput(session_input);
            let mut output = FdOutput::over(session_output).unwrap();
            serve_observed(&mut input, &mut output, &mut io::sink(), &IDENTITY, Some(jobs)).0
        });
        let mut peer = Peer { requests, replies, next: 1 };
        peer.requests.write_all(&frame(&json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs"] }))).unwrap();
        assert_eq!(peer.receive()["capabilities"], json!(["jobs"]));
        assert_eq!(error(&peer.call(abandon(queued, json!(foreign)))), "unsupported_message", "uncorrelated");
        drop(peer);
        assert_eq!(session.join().unwrap(), 0);
    });
    wait_for("every authentication unit returned", || world.units() == baseline);
    world.finish();
}
