//! Focused verification of the correlated transport (D3-2 A): driven by a
//! protocol peer over OS pipes, through the same poll/eventfd ends the
//! worker uses on its stdin and stdout, or over in-memory streams where
//! readiness does not matter.

use std::io::{self, Read, Write as _};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::owners::{Owners, decimal};
use super::super::wire::{FdInput, FdOutput};
use super::super::{Granted, Identity, Jobs, serve_observed};
use super::*;
use crate::jobs::{Admission, Engine, JobState, Limits};

const IDENTITY: Identity = Identity {
    name: "creatorcrate-native-worker",
    version: "0.1.0",
    target: "test-target",
    profile: "debug",
};

fn frame(value: &Value) -> Vec<u8> {
    let payload = serde_json::to_vec(value).unwrap();
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&payload);
    frame
}

fn decode(mut out: &[u8]) -> Vec<Value> {
    let mut messages = Vec::new();
    while !out.is_empty() {
        let len = u32::from_be_bytes(out[..HEADER_BYTES].try_into().unwrap()) as usize;
        messages.push(serde_json::from_slice(&out[HEADER_BYTES..HEADER_BYTES + len]).unwrap());
        out = &out[HEADER_BYTES + len..];
    }
    messages
}

/// An engine that executes nothing: admitted jobs stay queued.
fn engine() -> Engine {
    Engine::new(Limits {
        execution_threads: 0,
        waiting_jobs: 32,
        ..Limits::QUALIFICATION
    })
    .unwrap()
}

/// The job side of a production-shaped session: every job gated, so the
/// held kind of the tests is admitted without staging roots.
fn gated(engine: &Engine) -> Jobs<'_> {
    Jobs {
        engine,
        staging: None,
        codec: None,
        recovery: None,
        gated: true,
        retires: false,
    }
}

fn correlated_hello() -> Value {
    json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "correlated"] })
}

fn submit(id: u64, submission: u64) -> Value {
    json!({
        "type": "job_submit", "id": id, "submission": submission,
        "job": { "kind": "test_held_body", "project": "p" },
    })
}

/// A reply whose payload fills most of the pipe: two of them leave the
/// session's writer stalled inside the second.
fn filling_ping(id: u64) -> Value {
    json!({ "type": "ping", "id": id, "payload": "x".repeat(60_000) })
}

/// The peer's ends of a session over two OS pipes.
struct Peer {
    requests: io::PipeWriter,
    replies: io::PipeReader,
}

impl Peer {
    fn send(&mut self, value: &Value) {
        self.requests.write_all(&frame(value)).unwrap();
    }

    fn receive(&mut self) -> Value {
        let mut header = [0u8; HEADER_BYTES];
        self.replies.read_exact(&mut header).unwrap();
        let mut payload = vec![0u8; u32::from_be_bytes(header) as usize];
        self.replies.read_exact(&mut payload).unwrap();
        serde_json::from_slice(&payload).unwrap()
    }
}

type Ended = (u8, Occupancy, String);

/// Runs a session over pipes on its own thread; `peer` drives it and ends
/// its input by dropping the peer.
fn over_pipes<'e>(jobs: Option<&'e Jobs<'e>>, peer: impl FnOnce(Peer) + Send) -> Ended {
    let (session_input, requests) = io::pipe().unwrap();
    let (replies, session_output) = io::pipe().unwrap();
    thread::scope(|scope| {
        let session = scope.spawn(move || {
            let mut input = FdInput(session_input);
            let mut output = FdOutput::over(session_output).unwrap();
            let mut diagnostics = Vec::new();
            let (code, occupancy) = serve_observed(&mut input, &mut output, &mut diagnostics, &IDENTITY, jobs);
            (code, occupancy, String::from_utf8(diagnostics).unwrap())
        });
        peer(Peer { requests, replies });
        session.join().unwrap()
    })
}

fn kinds(replies: &[Value]) -> Vec<(String, Value)> {
    replies
        .iter()
        .map(|reply| {
            let kind = reply["type"].as_str().unwrap().to_owned();
            let label = if kind == "error" { reply["code"].clone() } else { reply["id"].clone() };
            (kind, label)
        })
        .collect()
}

#[test]
fn a_correlated_session_negotiates_its_exchanges_and_its_session_identity() {
    let engine = engine();
    let jobs = gated(&engine);
    let (code, ..) = over_pipes(Some(&jobs), |mut peer| {
        peer.send(&correlated_hello());
        let hello = peer.receive();
        assert_eq!(hello["capabilities"], json!(["jobs", "correlated"]));
        assert_eq!(hello["exchanges"], json!({ "ordinary": 8, "bulk": 8, "control": 8, "retirement": 1 }));
        assert_eq!(hello["session"], decimal(engine.session()), "the engine's own identity");
        // A submission's reply carries its delivery owner, never its job id.
        peer.send(&submit(2, 1));
        let admitted = peer.receive();
        let owner = admitted["owner"].as_str().unwrap();
        assert_eq!(owners_parse(owner).map(|_| ()), Some(()));
        assert_ne!(owner, admitted["job_id"].to_string());
    });
    assert_eq!(code, 0);
    engine.join();
}

fn owners_parse(text: &str) -> Option<u64> {
    super::super::owners::parse_decimal(text)
}

/// Fragmented and combined input frames are reassembled, and each exchange
/// is answered once, by its id.
#[test]
fn fragmented_and_combined_frames_are_each_answered_by_their_exchange() {
    struct Trickle<'a>(&'a [u8], usize);
    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.1.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }
    let mut input = frame(&json!({ "type": "hello", "protocol": 3, "capabilities": ["correlated"] }));
    // Within the 8 ordinary exchanges a conforming peer keeps outstanding.
    for id in 1..=8 {
        input.extend(frame(&json!({ "type": "ping", "id": id, "payload": "p".repeat(id as usize * 100) })));
    }
    for step in [1, 7, input.len()] {
        let mut out = Vec::new();
        let (code, occupancy) = serve_observed(&mut Trickle(&input, step), &mut out, &mut io::sink(), &IDENTITY, None);
        assert_eq!(code, 0);
        let replies = decode(&out);
        assert_eq!(replies[0]["capabilities"], json!(["correlated"]));
        let mut ids: Vec<u64> = replies[1..].iter().map(|reply| reply["id"].as_u64().unwrap()).collect();
        ids.sort_unstable();
        assert_eq!(ids, (1..=8).collect::<Vec<_>>(), "step {step}");
        for reply in &replies[1..] {
            assert_eq!(reply["payload"].as_str().unwrap().len(), reply["id"].as_u64().unwrap() as usize * 100);
        }
        assert!(occupancy.peak[Class::Ordinary.index()] <= ORDINARY);
        assert!(occupancy.largest_reply <= FRAME_BYTES);
    }
}

/// An oversized declaration ends the session before its payload is read
/// or allocated; a stale exchange id and a malformed one answer no other
/// exchange.
#[test]
fn oversized_declarations_and_invalid_exchange_identities_are_refused_alone() {
    let hello = frame(&json!({ "type": "hello", "protocol": 3, "capabilities": ["correlated"] }));
    let mut input = hello.clone();
    input.extend(frame(&json!({ "type": "ping", "id": 5 })));
    input.extend(((MAX_MESSAGE_BYTES + 1) as u32).to_be_bytes());
    let mut out = Vec::new();
    let (code, occupancy) = serve_observed(&mut &input[..], &mut out, &mut io::sink(), &IDENTITY, None);
    assert_eq!(code, 1);
    let replies = decode(&out);
    assert_eq!(replies[1], json!({ "type": "pong", "id": 5 }));
    assert_eq!(replies[2]["code"], "message_too_large");
    assert_eq!(occupancy.largest_request, r#"{"id":5,"type":"ping"}"#.len());

    let mut input = hello;
    for request in [
        json!({ "type": "ping", "id": 5 }),
        json!({ "type": "ping", "id": 3 }),
        json!({ "type": "ping", "id": 6 }),
        json!({ "type": "ping", "id": 7.0 }),
        json!({ "type": "ping", "id": 8 }),
    ] {
        input.extend(frame(&request));
    }
    let mut out = Vec::new();
    let (code, _) = serve_observed(&mut &input[..], &mut out, &mut io::sink(), &IDENTITY, None);
    assert_eq!(code, 0);
    let replies = decode(&out);
    let stale = replies.iter().find(|reply| reply["code"] == "stale_exchange").unwrap();
    assert_eq!((&stale["id"], &stale["exchange"]), (&Value::Null, &json!(3)));
    let malformed = replies.iter().find(|reply| reply["code"] == "malformed_message").unwrap();
    assert_eq!(malformed["id"], Value::Null);
    let mut pongs: Vec<u64> = replies.iter().filter(|r| r["type"] == "pong").map(|r| r["id"].as_u64().unwrap()).collect();
    pongs.sort_unstable();
    assert_eq!(pongs, [5, 6, 8]);
}

/// The largest supported request shapes are answered, with no decoded-tree
/// refusal: a whole frame of the costliest tree shape and the deepest
/// nesting the decoder accepts, each on an ordinary builder's 1 MiB stack.
#[test]
fn the_largest_supported_request_shapes_are_answered() {
    let mut input = frame(&json!({ "type": "hello", "protocol": 3, "capabilities": ["correlated"] }));
    let prefix = r#"{"type":"ping","id":1,"junk":["#;
    let mut costly = prefix.to_owned();
    while costly.len() + 7 + 8 <= MAX_MESSAGE_BYTES {
        costly.push_str(r#"{"":0},"#);
    }
    costly.push_str(r#"{"":0}]}"#);
    assert!(costly.len() <= MAX_MESSAGE_BYTES && costly.len() > MAX_MESSAGE_BYTES - 16);
    input.extend((costly.len() as u32).to_be_bytes());
    input.extend(costly.as_bytes());
    // The object and 126 arrays: within the decoder's 128 levels.
    let deep = format!(r#"{{"type":"ping","id":2,"junk":{}0{}}}"#, "[".repeat(126), "]".repeat(126));
    input.extend((deep.len() as u32).to_be_bytes());
    input.extend(deep.as_bytes());
    let mut out = Vec::new();
    let (code, occupancy) = serve_observed(&mut &input[..], &mut out, &mut io::sink(), &IDENTITY, None);
    assert_eq!(code, 0);
    let mut ids: Vec<Value> = decode(&out)[1..].iter().map(|reply| reply["id"].clone()).collect();
    ids.sort_by_key(|id| id.as_u64());
    assert_eq!(ids, [json!(1), json!(2)]);
    assert_eq!(occupancy.largest_request, costly.len());
}

/// Ownership, not a job number, confers protected service; the transitions
/// of an owned job are its owner's; submissions are admitted in order; and
/// one job's transitions keep their order across the control and bulk
/// builders.
#[test]
fn ownership_confers_protection_and_one_jobs_transitions_keep_their_order() {
    let engine = engine();
    let jobs = gated(&engine);
    let (code, ..) = over_pipes(Some(&jobs), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        for (id, submission) in [(2, 1), (3, 2), (4, 3)] {
            peer.send(&submit(id, submission));
        }
        let mut admitted: Vec<Value> = (0..3).map(|_| peer.receive()).collect();
        admitted.sort_by_key(|reply| reply["id"].as_u64());
        let job_ids: Vec<u64> = admitted.iter().map(|reply| reply["job_id"].as_u64().unwrap()).collect();
        assert_eq!(job_ids, [1, 2, 3], "submissions admitted in arrival order");
        let owner = |index: usize| admitted[index]["owner"].as_str().unwrap().to_owned();

        // Classification: only a token bound to the job named is protected.
        let owners_of = Owners::new(engine.session());
        let session = Session {
            jobs: Some(&jobs),
            identity: &IDENTITY,
            owners: Some(&owners_of),
            authentication: None,
            granted: Granted {
                jobs: true,
                recovery: false,
                correlated: true,
                authentication: false,
            },
        };
        let token = owners_of.reserve(super::super::owners::Pool::Active).unwrap();
        owners_of.bind(token, super::super::owners::Bound::Job(9));
        let classed = |request: Value| super::super::classify(&serde_json::to_vec(&request).unwrap(), &session).class;
        let cancel = |job: u64, owner: Value| json!({ "type": "job_cancel", "id": 1, "job_id": job, "owner": owner });
        assert_eq!(classed(cancel(9, json!(decimal(token)))), Class::Control);
        assert_eq!(classed(json!({ "type": "job_query", "id": 1, "job_id": 9, "owner": decimal(token) })), Class::Bulk);
        assert_eq!(classed(cancel(9, json!("9"))), Class::Ordinary, "a job number is no owner");
        assert_eq!(classed(cancel(8, json!(decimal(token)))), Class::Ordinary, "another job's owner");
        assert_eq!(classed(cancel(9, json!(9))), Class::Ordinary);
        assert_eq!(classed(json!({ "type": "job_cancel", "id": 1, "job_id": 9 })), Class::Ordinary);
        // Abandonment is protected control for the job's owner alone.
        let abandon = |job: u64, owner: Value| json!({ "type": "job_abandon", "id": 1, "job_id": job, "owner": owner });
        assert_eq!(classed(abandon(9, json!(decimal(token)))), Class::Control);
        assert_eq!(classed(abandon(8, json!(decimal(token)))), Class::Ordinary, "another job's owner");
        assert_eq!(classed(abandon(9, json!("9"))), Class::Ordinary, "a job number is no owner");
        assert_eq!(classed(json!({ "type": "job_abandon", "id": 1, "job_id": 9 })), Class::Ordinary);
        let key = super::super::classify(&serde_json::to_vec(&abandon(9, json!(decimal(token)))).unwrap(), &session).key;
        assert_eq!(key, Key::Job(9), "ordered with the job's other transitions");

        // On the wire: a bare job number, another job's token, and no token.
        peer.send(&json!({ "type": "job_cancel", "id": 10, "job_id": 1, "owner": "1" }));
        peer.send(&json!({ "type": "job_cancel", "id": 11, "job_id": 1, "owner": owner(1) }));
        peer.send(&json!({ "type": "job_cancel", "id": 12, "job_id": 1 }));
        let mut refused: Vec<Value> = (0..3).map(|_| peer.receive()).collect();
        refused.sort_by_key(|reply| reply["id"].as_u64());
        assert_eq!(
            refused.iter().map(|reply| reply["code"].clone()).collect::<Vec<_>>(),
            [json!("owner_unknown"), json!("owner_mismatch"), json!("owner_required")]
        );
        assert_eq!(engine.status(1).unwrap().state, JobState::Queued, "nothing was cancelled");

        // Proceed, cancel and release of job 1, pipelined: control, control
        // and bulk, kept in arrival order.
        let first = owner(0);
        peer.send(&json!({ "type": "job_proceed", "id": 20, "job_id": 1, "owner": first, "token": "t", "offset": 0, "proceed": true }));
        peer.send(&json!({ "type": "job_cancel", "id": 21, "job_id": 1, "owner": first }));
        peer.send(&json!({ "type": "job_release", "id": 22, "job_id": 1, "owner": first }));
        peer.send(&json!({ "type": "job_query", "id": 23, "job_id": 1, "owner": first }));
        let mut replies: Vec<Value> = (0..4).map(|_| peer.receive()).collect();
        replies.sort_by_key(|reply| reply["id"].as_u64());
        assert_eq!(replies[0]["code"], "gate_unavailable");
        assert_eq!(replies[1]["state"], "cancelled");
        assert_eq!(replies[2]["state"], "cancelled", "the release saw the cancellation");
        assert_eq!(replies[2].get("owner"), None, "its delivery ended with its release");
        // A query is no transition and keeps no order: built before the
        // cancellation, after it, or after the release ended its ownership,
        // it answers its own exchange only.
        assert_eq!(replies[3]["id"], 23);
        assert!(
            ["queued", "cancelled"].map(Value::from).contains(&replies[3]["state"])
                || replies[3]["code"] == "owner_unknown",
            "{}",
            replies[3]
        );
    });
    assert_eq!(code, 0);
    engine.join();
}

/// With the writer stalled inside a frame: the partial frame completes
/// first; then the refusal of a duplicate exchange, protected control and
/// protected bulk replies, then ordinary replies in order; independent
/// replies complete out of request order.
#[test]
fn a_stalled_output_completes_its_partial_frame_then_serves_protected_replies_first() {
    let engine = engine();
    let jobs = gated(&engine);
    let (code, occupancy, _) = over_pipes(Some(&jobs), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&submit(2, 1));
        peer.send(&submit(3, 2));
        let mut admitted: Vec<Value> = (0..2).map(|_| peer.receive()).collect();
        admitted.sort_by_key(|reply| reply["id"].as_u64());
        let owner = |index: usize| admitted[index]["owner"].as_str().unwrap().to_owned();
        peer.send(&filling_ping(10));
        peer.send(&filling_ping(11));
        // Built and written until the writer stalls inside the second.
        thread::sleep(Duration::from_millis(500));
        for id in 12..=15 {
            peer.send(&json!({ "type": "ping", "id": id }));
        }
        peer.send(&json!({ "type": "job_cancel", "id": 16, "job_id": 1, "owner": owner(0) }));
        peer.send(&json!({ "type": "job_query", "id": 17, "job_id": 2, "owner": owner(1) }));
        peer.send(&json!({ "type": "ping", "id": 12 }));
        // Every reply is built while nothing is read.
        let deadline = Instant::now() + Duration::from_secs(10);
        while engine.status(1).unwrap().state != JobState::Cancelled {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(300));
        let replies: Vec<Value> = (0..9).map(|_| peer.receive()).collect();
        // The two filling replies were built side by side: either first.
        let mut filling = kinds(&replies[..2]);
        filling.sort_by_key(|(_, id)| id.as_u64());
        assert_eq!(filling, [("pong".into(), json!(10)), ("pong".into(), json!(11))]);
        let mut ordinary = kinds(&replies[5..]);
        ordinary.sort_by_key(|(_, id)| id.as_u64());
        assert_eq!(
            [kinds(&replies[2..5]), ordinary].concat(),
            [
                ("error".into(), json!("duplicate_exchange")),
                ("job".into(), json!(16)),
                ("job".into(), json!(17)),
                ("pong".into(), json!(12)),
                ("pong".into(), json!(13)),
                ("pong".into(), json!(14)),
                ("pong".into(), json!(15)),
            ]
        );
        assert_eq!(replies[2]["exchange"], 12);
        assert_eq!(replies[2]["id"], Value::Null);
    });
    assert_eq!(code, 0);
    assert_eq!(occupancy.peak[Class::Ordinary.index()], 5);
    assert_eq!(occupancy.peak[Class::Control.index()], 1);
    assert_eq!(occupancy.peak[Class::Bulk.index()], 1);
    assert!(occupancy.largest_reply <= FRAME_BYTES);
    engine.join();
}

/// The exchange ceilings are exact: the ninth ordinary exchange is refused
/// as overload from the shared frame; a ninth control exchange, which a
/// conforming peer never sends, ends the session with a terminal error that
/// follows every other reply.
#[test]
fn the_exchange_ceilings_are_exact() {
    let engine = engine();
    let jobs = gated(&engine);
    let (code, occupancy, diagnostics) = over_pipes(Some(&jobs), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&submit(2, 1));
        let owner = peer.receive()["owner"].as_str().unwrap().to_owned();
        peer.send(&filling_ping(10));
        peer.send(&filling_ping(11));
        thread::sleep(Duration::from_millis(500));
        for id in 12..=18 {
            peer.send(&json!({ "type": "ping", "id": id }));
        }
        peer.send(&json!({ "type": "ping", "id": 19 }));
        for id in 20..=28 {
            peer.send(&json!({ "type": "job_cancel", "id": id, "job_id": 1, "owner": owner }));
        }
        thread::sleep(Duration::from_millis(300));
        let mut replies = Vec::new();
        loop {
            let reply = peer.receive();
            let last = reply["code"] == "exchange_limit";
            replies.push(reply);
            if last {
                break;
            }
        }
        let kinds = kinds(&replies);
        let mut filling = kinds[..2].to_vec();
        filling.sort_by_key(|(_, id)| id.as_u64());
        assert_eq!(filling, [("pong".into(), json!(10)), ("pong".into(), json!(11))]);
        assert_eq!(kinds[2], ("error".into(), json!("exchange_capacity")));
        assert_eq!(replies[2]["exchange"], 19);
        assert_eq!(replies.len(), 19);
        assert_eq!(kinds[3..18].iter().filter(|(kind, _)| kind == "job").count(), 8);
        let mut pongs: Vec<u64> = kinds[3..18].iter().filter(|(kind, _)| kind == "pong").map(|(_, id)| id.as_u64().unwrap()).collect();
        pongs.sort_unstable();
        assert_eq!(pongs, (12..=18).collect::<Vec<_>>());
        // Protected first, a waiting ordinary reply after every FAIRNESS.
        assert_eq!(kinds[3..8].iter().map(|(kind, _)| kind.as_str()).collect::<Vec<_>>(), ["job", "job", "job", "job", "pong"]);
        assert_eq!(replies[18]["id"], Value::Null);
    });
    assert_eq!(code, 1);
    assert!(diagnostics.contains("exchange_limit"), "{diagnostics}");
    assert_eq!(occupancy.peak[Class::Ordinary.index()], ORDINARY);
    assert_eq!(occupancy.peak[Class::Control.index()], CONTROL);
    assert_eq!(occupancy.refused, 1);
    assert!(occupancy.largest_reply <= FRAME_BYTES);
    engine.join();
}

/// Retirement entry is the reader's own: with both ordinary builders and
/// the control builder occupied and the output stalled, `engine_shutdown`
/// fences admission and starts the deadline at once; the session's waits
/// then end at that deadline and what could not be written is reported.
#[test]
fn retirement_is_entered_at_once_while_builders_and_output_are_occupied() {
    let engine = engine();
    let jobs = gated(&engine);
    let started = Instant::now();
    let (code, _, diagnostics) = over_pipes(Some(&jobs), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&submit(2, 1));
        let owner = peer.receive()["owner"].as_str().unwrap().to_owned();
        peer.send(&filling_ping(10));
        peer.send(&filling_ping(11));
        peer.send(&json!({ "type": "ping", "id": 12, "test_hold_ms": 1500 }));
        peer.send(&json!({ "type": "ping", "id": 13, "test_hold_ms": 1500 }));
        peer.send(&json!({ "type": "job_registration", "id": 14, "job_id": 1, "owner": owner, "token": "t", "operation_id": "o", "round": 1, "attempt": "failed", "test_hold_ms": 1500 }));
        thread::sleep(Duration::from_millis(200));
        let sent = Instant::now();
        peer.send(&json!({ "type": "engine_shutdown", "id": 15, "budget_ms": 400 }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.summary().admission != Admission::Stopping {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let entered = sent.elapsed();
        assert!(entered < Duration::from_millis(1000), "entered after {entered:?}, behind occupied builders");
        let retirement = engine.retirement_deadline().expect("the deadline began");
        assert!(retirement <= sent + Duration::from_millis(400) + Duration::from_millis(50));
        peer.send(&submit(16, 2));
        // Nothing is read, and input stays open, until the session has
        // ended at its deadline; then what it wrote is drained.
        thread::sleep(Duration::from_millis(2500));
        let mut rest = Vec::new();
        let _ = peer.replies.read_to_end(&mut rest);
        drop(peer.requests);
    });
    let elapsed = started.elapsed();
    assert_eq!(code, 1, "{diagnostics}");
    assert!(diagnostics.contains("output abandoned at the retirement deadline"), "{diagnostics}");
    assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
    assert_eq!(engine.summary().queued, 0, "the queued job was cancelled by the retirement");
    engine.join();
}

/// A production-shaped session that owns its engine's retirement, as every
/// worker composition's does.
fn retiring(engine: &Engine) -> Jobs<'_> {
    Jobs {
        retires: true,
        ..gated(engine)
    }
}

/// Waits until admission is fenced; returns how long that took.
fn fenced_within(engine: &Engine, since: Instant) -> Duration {
    let limit = Instant::now() + Duration::from_secs(5);
    while engine.summary().admission != Admission::Stopping {
        assert!(Instant::now() < limit, "admission was never fenced");
        thread::sleep(Duration::from_millis(1));
    }
    since.elapsed()
}

/// The end of input, with the output stalled and no `engine_shutdown`
/// ever sent, fences admission and begins the engine's retirement at once;
/// the stalled output is then written no later than that one deadline,
/// which the composition's own retirement afterwards reuses unchanged.
#[test]
fn the_end_of_input_retires_at_once_within_one_deadline_while_output_is_stalled() {
    let engine = engine();
    let jobs = retiring(&engine);
    let mut observed = None;
    let (code, _, diagnostics) = over_pipes(Some(&jobs), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&submit(2, 1));
        peer.receive();
        peer.send(&submit(3, 2));
        peer.receive();
        peer.send(&filling_ping(10));
        peer.send(&filling_ping(11));
        thread::sleep(Duration::from_millis(300));
        assert_eq!(engine.summary().admission, Admission::Open);
        assert_eq!(engine.retirement_deadline(), None);
        let Peer { requests, mut replies } = peer;
        drop(requests);
        let eof = Instant::now();
        let fenced = fenced_within(&engine, eof);
        assert!(fenced < Duration::from_millis(500), "fenced {fenced:?} after the end of input");
        let deadline = engine.retirement_deadline().expect("retirement began");
        // One budget from the end of input: no drain came first.
        assert!(deadline >= eof + crate::jobs::RETIREMENT_BUDGET - Duration::from_millis(50));
        assert!(deadline <= eof + crate::jobs::RETIREMENT_BUDGET + Duration::from_millis(500));
        assert_eq!(engine.summary().queued, 0, "queued jobs were cancelled by the retirement");
        // The output stays stalled until the deadline has passed.
        while Instant::now() < deadline + Duration::from_millis(500) {
            thread::sleep(Duration::from_millis(50));
        }
        let mut rest = Vec::new();
        let _ = replies.read_to_end(&mut rest);
        observed = Some(deadline);
    });
    let deadline = observed.unwrap();
    assert_eq!(code, 1, "{diagnostics}");
    assert!(diagnostics.contains("output abandoned at the retirement deadline"), "{diagnostics}");
    assert_eq!(engine.retirement_deadline(), Some(deadline), "no second budget");
    // As the composition then retires: within the same deadline.
    let retired = engine.join_by(engine.retirement_deadline().unwrap());
    assert!(retired.complete());
    assert_eq!(engine.retirement_deadline(), Some(deadline));
}

/// A fatal framing failure in a compatibility session, and a definitive
/// output failure in a correlated one, each fence admission and begin
/// retirement at once, though no `engine_shutdown` was ever received.
#[test]
fn fatal_framing_and_output_failure_retire_at_once() {
    let engine = self::engine();
    let jobs = retiring(&engine);
    let (code, _, diagnostics) = over_pipes(Some(&jobs), |mut peer| {
        peer.send(&json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs"] }));
        assert_eq!(peer.receive()["capabilities"], json!(["jobs"]));
        peer.send(&submit(2, 1));
        assert_eq!(peer.receive()["state"], "queued");
        let sent = Instant::now();
        peer.requests.write_all(&((MAX_MESSAGE_BYTES + 1) as u32).to_be_bytes()).unwrap();
        assert_eq!(peer.receive()["code"], "message_too_large");
        assert!(fenced_within(&engine, sent) < Duration::from_millis(500));
        assert!(engine.retirement_deadline().is_some());
    });
    assert_eq!(code, 1, "{diagnostics}");
    assert_eq!(engine.summary().queued, 0);
    engine.join();

    let engine = self::engine();
    let jobs = retiring(&engine);
    let (code, _, diagnostics) = over_pipes(Some(&jobs), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&submit(2, 1));
        peer.receive();
        let Peer { mut requests, replies } = peer;
        drop(replies);
        let sent = Instant::now();
        requests.write_all(&frame(&json!({ "type": "ping", "id": 3 }))).unwrap();
        assert!(fenced_within(&engine, sent) < Duration::from_millis(500));
        let deadline = engine.retirement_deadline().expect("retirement began");
        assert!(deadline <= sent + crate::jobs::RETIREMENT_BUDGET + Duration::from_millis(500));
        drop(requests);
    });
    assert_eq!(code, 1, "{diagnostics}");
    assert!(diagnostics.contains("output failed"), "{diagnostics}");
    engine.join();
}

/// A diagnostic stream that accepts writes until it is told to block, then
/// blocks each write until released, recording what the session had
/// established when the first blocked write began.
struct Blocking<'e> {
    engine: &'e Engine,
    block: std::sync::Arc<std::sync::atomic::AtomicBool>,
    entered: std::sync::mpsc::Sender<(usize, bool)>,
    release: std::sync::mpsc::Receiver<()>,
    written: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

impl io::Write for Blocking<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.block.swap(false, std::sync::atomic::Ordering::AcqRel) {
            let at = self.written.lock().unwrap().len();
            let _ = self.entered.send((at, self.engine.retirement_deadline().is_some()));
            let _ = self.release.recv_timeout(Duration::from_secs(20));
        }
        self.written.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A-C1-R1-NBF-1: a definitive output failure is published, the reader
/// woken and the session's retirement fenced before any diagnostic is
/// written; the first diagnostic written once output failed is the
/// session's own report, written after every communication thread has
/// ended, so a diagnostic that cannot progress holds up neither the
/// failure's publication nor the end of the communication threads.
#[test]
fn a_blocked_diagnostic_holds_up_neither_an_output_failure_nor_the_communication_threads() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    let engine = self::engine();
    let jobs = retiring(&engine);
    let block = Arc::new(AtomicBool::new(false));
    let written = Arc::new(Mutex::new(Vec::new()));
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let (session_input, mut requests) = io::pipe().unwrap();
    let (replies, session_output) = io::pipe().unwrap();
    let code = thread::scope(|scope| {
        let blocking = Blocking {
            engine: &engine,
            block: Arc::clone(&block),
            entered: entered_tx,
            release: release_rx,
            written: Arc::clone(&written),
        };
        let jobs = &jobs;
        let session = scope.spawn(move || {
            let mut input = FdInput(session_input);
            let mut output = FdOutput::over(session_output).unwrap();
            let mut diagnostics = blocking;
            serve_observed(&mut input, &mut output, &mut diagnostics, &IDENTITY, Some(jobs)).0
        });
        let mut peer = Peer { requests, replies };
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&submit(2, 1));
        peer.receive();
        let Peer { requests: open, replies } = peer;
        requests = open;
        // Every diagnostic from now on blocks until released.
        block.store(true, Ordering::Release);
        drop(replies);
        let sent = Instant::now();
        requests.write_all(&frame(&json!({ "type": "ping", "id": 3 }))).unwrap();
        let (at, fenced) = entered.recv_timeout(Duration::from_secs(5)).expect("a diagnostic was written");
        assert!(fenced, "retirement was fenced before the first diagnostic after the failure");
        assert!(sent.elapsed() < Duration::from_millis(2_000));
        assert!(engine.retirement_deadline().is_some());
        assert_eq!(engine.summary().admission, Admission::Stopping);
        // The input is still open: only the published failure woke the
        // reader, and the session is held up by its own report alone.
        release.send(()).unwrap();
        let code = session.join().unwrap();
        drop(requests);
        let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
        assert!(text[at..].starts_with("creatorcrate-native-worker: output failed:"), "{text}");
        code
    });
    assert_eq!(code, 1);
    assert_eq!(engine.summary().queued, 0, "queued jobs were cancelled by the retirement");
    engine.join();
}

/// Once the deadline has passed, a received request no builder started is
/// never started: the builders finish what they hold, and what was queued
/// behind them is released and reported, not built.
#[test]
fn no_queued_request_starts_after_the_deadline() {
    let engine = engine();
    let jobs = retiring(&engine);
    let mut shutdown = None;
    let (code, occupancy, diagnostics) = over_pipes(Some(&jobs), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&filling_ping(10));
        peer.send(&filling_ping(11));
        thread::sleep(Duration::from_millis(300));
        peer.send(&json!({ "type": "ping", "id": 12, "test_hold_ms": 1500 }));
        peer.send(&json!({ "type": "ping", "id": 13, "test_hold_ms": 1500 }));
        thread::sleep(Duration::from_millis(100));
        // Each would hold a builder for a second, were it ever started.
        for id in 14..=17 {
            peer.send(&json!({ "type": "ping", "id": id, "test_hold_ms": 1000 }));
        }
        let sent = Instant::now();
        peer.send(&json!({ "type": "engine_shutdown", "id": 18, "budget_ms": 300 }));
        fenced_within(&engine, sent);
        shutdown = Some(sent);
        thread::sleep(Duration::from_millis(3500));
        let mut rest = Vec::new();
        let Peer { requests, mut replies } = peer;
        drop(requests);
        let _ = replies.read_to_end(&mut rest);
    });
    let sent = shutdown.unwrap();
    assert_eq!(code, 1, "{diagnostics}");
    assert!(
        diagnostics.contains("4 received request(s) never started"),
        "{diagnostics}"
    );
    assert!(diagnostics.contains("output abandoned at the retirement deadline"), "{diagnostics}");
    assert!(occupancy.peak[Class::Ordinary.index()] <= ORDINARY);
    let deadline = engine.retirement_deadline().unwrap();
    assert!(deadline <= sent + Duration::from_millis(350), "the client's deadline, kept");
    engine.join();
}

/// What a halted session releases: every queued request of a class, its
/// frame and exchange, and the frame it would have answered with; nothing
/// building, ready or being written.
#[test]
fn a_halted_session_releases_only_what_no_builder_started() {
    let mut state = State::new();
    for (index, stage) in [(0, Stage::Queued), (1, Stage::Building), (2, Stage::Ready), (3, Stage::Writing), (4, Stage::Queued)] {
        state.exchanges[index].stage = stage;
        state.exchanges[index].request = vec![0; 100];
        state.held[Class::Ordinary.index()] += 1;
        state.queued += 1;
    }
    assert!(!state.halted());
    state.output_failed = true;
    assert!(state.halted());
    state.abandon(Class::Ordinary);
    assert_eq!(state.abandoned, 2);
    assert_eq!(state.held[Class::Ordinary.index()], 3);
    assert_eq!(state.queued, 3);
    for (index, stage) in [(0, Stage::Free), (1, Stage::Building), (2, Stage::Ready), (3, Stage::Writing), (4, Stage::Free)] {
        assert_eq!(state.exchanges[index].stage, stage, "exchange {index}");
    }
    assert!(state.exchanges[0].request.is_empty() && state.exchanges[4].request.is_empty());
    let mut passed = State::new();
    passed.deadline = Some(Instant::now());
    assert!(passed.halted());
    let mut ended = State::new();
    ended.writer_done = true;
    assert!(ended.halted());
}

/// The shared refusal frame stays the session's one shared frame while the
/// writer holds it unwritten: a second refusal cannot take its backing, and
/// ends the session with the terminal error after the first is written.
#[test]
fn a_refusal_held_by_the_writer_still_owns_the_shared_frame() {
    // The pipe holds 65 536 bytes: a pong of exactly 65 526 leaves no room
    // for the refusal, which the writer then holds unwritten.
    let payload = "x".repeat(65_526 - 4 - r#"{"id":1,"payload":"","type":"pong"}"#.len());
    let (code, occupancy, diagnostics) = over_pipes(None, |mut peer| {
        peer.send(&json!({ "type": "hello", "protocol": 3, "capabilities": ["correlated"] }));
        peer.receive();
        peer.send(&json!({ "type": "ping", "id": 1, "payload": payload }));
        thread::sleep(Duration::from_millis(300));
        peer.send(&json!({ "type": "ping", "id": 1 }));
        thread::sleep(Duration::from_millis(300));
        peer.send(&json!({ "type": "ping", "id": 1 }));
        thread::sleep(Duration::from_millis(300));
        assert_eq!(peer.receive()["payload"].as_str().unwrap().len(), payload.len());
        let refused = peer.receive();
        assert_eq!((&refused["code"], &refused["exchange"]), (&json!("stale_exchange"), &json!(1)));
        let terminal = peer.receive();
        assert_eq!(terminal["code"], "exchange_limit", "{terminal}");
        let mut rest = Vec::new();
        let Peer { requests, mut replies } = peer;
        drop(requests);
        let _ = replies.read_to_end(&mut rest);
        assert!(rest.is_empty(), "no second refusal was ever built");
    });
    assert_eq!(code, 1, "{diagnostics}");
    assert_eq!(occupancy.refused, 1);
}

/// Unit view of the same ownership: taken by the writer, the shared frame
/// is still held, so a refusal finds it held; once written, it is free.
#[test]
fn the_shared_frame_is_held_from_construction_until_written() {
    let mut sink = Vec::new();
    let shared = Shared {
        state: std::sync::Mutex::new(State::new()),
        work: std::sync::Condvar::new(),
        writable: std::sync::Condvar::new(),
        progress: std::sync::Condvar::new(),
        reader_wake: Wake::new(false).unwrap(),
        writer_wake: Wake::new(false).unwrap(),
        diagnostics: std::sync::Mutex::new(&mut sink),
    };
    assert!(refuse(&shared, shared.lock(), "exchange_capacity", "first".into(), Some(1)).is_ok());
    let selected = select(&mut shared.lock());
    assert!(matches!(selected, Some(Selected::Shared(_))));
    let state = shared.lock();
    assert!(state.shared.is_none() && state.shared_writing, "taken, not written");
    let refused = refuse(&shared, state, "exchange_capacity", "second".into(), Some(2));
    assert!(matches!(refused, Err(super::Ended::Fatal(Failure { code: "exchange_limit", .. }))));
    assert_eq!(shared.lock().occupancy.refused, 1);
}

/// Owned recovery paging is protected bulk only for the live owner of
/// exactly that job, in a session granted recovery; a bare job number,
/// another job's owner, a malformed owner or no owner confers nothing.
#[test]
fn only_an_owned_recovery_result_is_protected_bulk() {
    let engine = engine();
    let jobs = gated(&engine);
    let owners = Owners::new(engine.session());
    let token = owners.reserve(super::super::owners::Pool::Active).unwrap();
    owners.bind(token, super::super::owners::Bound::Job(9));
    let classed = |recovery: bool, request: Value| {
        let session = Session {
            jobs: Some(&jobs),
            identity: &IDENTITY,
            owners: Some(&owners),
            authentication: None,
            granted: Granted {
                jobs: true,
                recovery,
                correlated: true,
                authentication: false,
            },
        };
        super::super::classify(&serde_json::to_vec(&request).unwrap(), &session).class
    };
    let paging = |job: u64, owner: Value| json!({ "type": "recovery_result", "id": 1, "job_id": job, "offset": 0, "owner": owner });
    assert_eq!(classed(true, paging(9, json!(decimal(token)))), Class::Bulk);
    assert_eq!(classed(false, paging(9, json!(decimal(token)))), Class::Ordinary, "not granted recovery");
    assert_eq!(classed(true, paging(9, json!("9"))), Class::Ordinary, "a job number is no owner");
    assert_eq!(classed(true, paging(8, json!(decimal(token)))), Class::Ordinary, "another job's owner");
    assert_eq!(classed(true, paging(9, json!(9))), Class::Ordinary, "malformed");
    assert_eq!(classed(true, paging(9, json!(format!("0{}", decimal(token))))), Class::Ordinary, "not canonical");
    assert_eq!(classed(true, json!({ "type": "recovery_result", "id": 1, "job_id": 9 })), Class::Ordinary);
    owners.free(token);
    assert_eq!(classed(true, paging(9, json!(decimal(token)))), Class::Ordinary, "a released owner");
    engine.join();
}

/// Every creation-ticket issuance request carries a
/// submission identifier the engine admits only strictly increasing, so it
/// is ordered with job submission, whatever its class; nothing else changes
/// key.
#[cfg(target_os = "linux")]
#[test]
fn issuance_requests_are_ordered_with_job_submission() {
    let engine = engine();
    let jobs = gated(&engine);
    let owners = Owners::new(engine.session());
    let session = Session {
        jobs: Some(&jobs),
        identity: &IDENTITY,
        owners: Some(&owners),
        authentication: None,
        granted: Granted { jobs: true, recovery: false, correlated: true, authentication: true },
    };
    let head = |request: Value| super::super::classify(&serde_json::to_vec(&request).unwrap(), &session);
    let submit = head(json!({ "type": "job_submit", "id": 1, "submission": 1, "job": { "kind": "noop", "project": "p" } }));
    assert_eq!((submit.key, submit.class), (Key::Submission, Class::Ordinary));
    for kind in crate::issuance::REQUESTS {
        let issuing = head(json!({ "type": kind, "id": 2, "submission": 2, "operation_type": "settings.tag.create", "scope": "tags" }));
        assert_eq!((issuing.key, issuing.class), (Key::Submission, Class::Ordinary), "{kind}");
    }
    assert_eq!(head(json!({ "type": "job_query", "id": 3, "job_id": 1 })).key, Key::None, "a query keeps its key");
    assert_eq!(head(json!({ "type": "job_cancel", "id": 4, "job_id": 1 })).key, Key::Job(1));
    engine.join();
}

/// Writing serves the highest waiting class, and a waiting lower class
/// after [`FAIRNESS`] consecutive higher replies.
#[test]
fn the_writer_serves_waiting_lower_classes_fairly() {
    let mut state = State::new();
    for index in Class::Control.range() {
        state.exchanges[index].stage = Stage::Ready;
        state.ready[Class::Control.index()].push_back(index);
    }
    for index in Class::Ordinary.range().take(3) {
        state.exchanges[index].stage = Stage::Ready;
        state.ready[Class::Ordinary.index()].push_back(index);
    }
    let mut served = String::new();
    while let Some(selected) = select(&mut state) {
        let Selected::Exchange(class, ..) = selected else { unreachable!() };
        served.push(if class == Class::Control { 'C' } else { 'O' });
    }
    assert_eq!(served, "CCCCOCCCCOO");
}

/// What [`Scripted`] does at the final byte of a reply frame.
#[derive(Clone)]
enum Act {
    /// Writes it, then keeps the writer inside that write for a while: the
    /// window in which a peer that has the complete reply sends its next
    /// request (D3-2-C-F1).
    Linger(Duration),
    /// Takes nothing until released: the frame stays one byte short.
    Hold(std::sync::Arc<std::sync::atomic::AtomicBool>),
    /// The output fails.
    Fail,
}

/// The session's output over a pipe, acting at the final byte of reply
/// frame `at` (the handshake reply is frame 0), or of every frame. It
/// counts where frames were completed, so a test can verify that every
/// frame's final byte went through the transport's synchronized write.
struct Scripted {
    inner: FdOutput<io::PipeWriter>,
    act: Act,
    at: Option<usize>,
    frame: usize,
    header: Vec<u8>,
    left: usize,
    completed: std::sync::Arc<std::sync::Mutex<(usize, usize)>>,
}

impl Scripted {
    fn targeted(&self) -> bool {
        self.at.is_none_or(|at| at == self.frame)
    }

    /// Follows the frames written; returns how many it completed.
    fn advance(&mut self, mut bytes: &[u8]) -> usize {
        let mut completed = 0;
        while !bytes.is_empty() {
            if self.header.len() < HEADER_BYTES {
                let n = (HEADER_BYTES - self.header.len()).min(bytes.len());
                self.header.extend_from_slice(&bytes[..n]);
                bytes = &bytes[n..];
                if self.header.len() == HEADER_BYTES {
                    self.left = u32::from_be_bytes(self.header[..].try_into().unwrap()) as usize;
                }
            } else {
                let n = self.left.min(bytes.len());
                self.left -= n;
                bytes = &bytes[n..];
            }
            if self.header.len() == HEADER_BYTES && self.left == 0 {
                self.frame += 1;
                self.header.clear();
                completed += 1;
            }
        }
        completed
    }

    fn held(&self) -> bool {
        matches!(&self.act, Act::Hold(released) if !released.load(std::sync::atomic::Ordering::SeqCst)) && self.targeted()
    }
}

impl Output for Scripted {
    fn write_some(&mut self, buf: &[u8], until: Option<Instant>, wake: &Wake) -> io::Result<Step> {
        let step = self.inner.write_some(buf, until, wake)?;
        if let Step::Done(n) = step {
            let completed = self.advance(&buf[..n]);
            self.completed.lock().unwrap().1 += completed;
            if completed > 0
                && let Act::Linger(linger) = self.act
            {
                thread::sleep(linger);
            }
        }
        Ok(step)
    }

    fn write_now(&mut self, buf: &[u8]) -> io::Result<Option<usize>> {
        if self.held() {
            return Ok(None);
        }
        if matches!(self.act, Act::Fail) && self.targeted() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let Some(n) = self.inner.write_now(buf)? else {
            return Ok(None);
        };
        let lingering = self.targeted();
        let completed = self.advance(&buf[..n]);
        self.completed.lock().unwrap().0 += completed;
        if completed > 0
            && lingering
            && let Act::Linger(linger) = self.act
        {
            thread::sleep(linger);
        }
        Ok(Some(n))
    }

    fn writable(&mut self, until: Option<Instant>, wake: &Wake) -> io::Result<Step> {
        if !self.held() {
            return self.inner.writable(until, wake);
        }
        // Woken periodically, as an eventfd nudge would, so the writer
        // re-reads a deadline set meanwhile.
        if wake.stopped() {
            return Ok(Step::Woken);
        }
        if until.is_some_and(|until| Instant::now() >= until) {
            return Ok(Step::TimedOut);
        }
        thread::sleep(Duration::from_millis(5));
        Ok(Step::Woken)
    }

    fn frame_written(&mut self) -> io::Result<()> {
        self.inner.frame_written()
    }

    fn waits(&self) -> bool {
        true
    }
}

/// Frames completed by the synchronized final write, and by any other.
type Completed = std::sync::Arc<std::sync::Mutex<(usize, usize)>>;

/// [`over_pipes`] with a [`Scripted`] output.
fn over_scripted<'e>(jobs: Option<&'e Jobs<'e>>, act: Act, at: Option<usize>, peer: impl FnOnce(Peer) + Send) -> (Ended, Completed) {
    let (session_input, requests) = io::pipe().unwrap();
    let (replies, session_output) = io::pipe().unwrap();
    let completed = Completed::default();
    let ended = thread::scope(|scope| {
        let completed = std::sync::Arc::clone(&completed);
        let session = scope.spawn(move || {
            let mut input = FdInput(session_input);
            let mut output = Scripted {
                inner: FdOutput::over(session_output).unwrap(),
                act,
                at,
                frame: 0,
                header: Vec::new(),
                left: 0,
                completed,
            };
            let mut diagnostics = Vec::new();
            let (code, occupancy) = serve_observed(&mut input, &mut output, &mut diagnostics, &IDENTITY, jobs);
            (code, occupancy, String::from_utf8(diagnostics).unwrap())
        });
        peer(Peer { requests, replies });
        session.join().unwrap()
    });
    (ended, completed)
}

/// D3-2-C-F1: a peer that reuses each exchange the moment it has received
/// its complete reply, at the full ordinary, protected bulk and protected
/// control exchanges, is never refused and never ends the session, even
/// when the writer lingers after every frame's final byte. Every frame's
/// final byte is written in the transport's synchronized write.
#[test]
fn a_peer_reusing_each_exchange_on_receipt_is_never_refused() {
    const ROUNDS: u64 = 30;
    let engine = engine();
    let jobs = gated(&engine);
    let ((code, occupancy, diagnostics), completed) =
        over_scripted(Some(&jobs), Act::Linger(Duration::from_millis(15)), None, |mut peer| {
            peer.send(&correlated_hello());
            peer.receive();
            peer.send(&submit(2, 1));
            let owner = peer.receive()["owner"].as_str().unwrap().to_owned();
            let request = |class: Class, id: u64| match class {
                Class::Ordinary => json!({ "type": "ping", "id": id }),
                Class::Bulk => json!({ "type": "job_query", "id": id, "job_id": 1, "owner": owner }),
                _ => json!({ "type": "job_cancel", "id": id, "job_id": 1, "owner": owner }),
            };
            let classes = [Class::Ordinary, Class::Bulk, Class::Control];
            let mut next = 3;
            let mut sent = std::collections::HashMap::new();
            let mut issued = [0u64; 3];
            for (at, class) in classes.iter().enumerate() {
                for _ in 0..8 {
                    peer.send(&request(*class, next));
                    sent.insert(next, at);
                    issued[at] += 1;
                    next += 1;
                }
            }
            while !sent.is_empty() {
                let reply = peer.receive();
                // Each answer names its exchange; a refusal or terminal
                // error names none.
                assert!(reply["id"].is_u64(), "{reply}");
                let at = sent.remove(&reply["id"].as_u64().unwrap()).expect("answers an outstanding exchange");
                if issued[at] < ROUNDS {
                    peer.send(&request(classes[at], next));
                    sent.insert(next, at);
                    issued[at] += 1;
                    next += 1;
                }
            }
        });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(occupancy.refused, 0);
    assert_eq!(occupancy.peak[Class::Ordinary.index()], ORDINARY);
    assert_eq!(occupancy.peak[Class::Bulk.index()], BULK);
    assert_eq!(occupancy.peak[Class::Control.index()], CONTROL);
    let (synchronized, unsynchronized) = *completed.lock().unwrap();
    assert_eq!(unsynchronized, 0, "no frame was completed outside the synchronized write");
    assert_eq!(synchronized as u64, 2 + 3 * ROUNDS);
    engine.join();
}

/// The shared refusal frame is released with its final byte too: a peer
/// refused for want of an ordinary exchange that is refused again once it
/// has received the first refusal still gets a refusal, not a terminal
/// error; the ordinary ceiling itself stays exact.
#[test]
fn a_refusal_received_frees_the_shared_frame_with_its_final_byte() {
    let ((code, occupancy, diagnostics), _) =
        over_scripted(None, Act::Linger(Duration::from_millis(40)), None, |mut peer| {
            peer.send(&json!({ "type": "hello", "protocol": 3, "capabilities": ["correlated"] }));
            peer.receive();
            for id in 1..=8 {
                peer.send(&json!({ "type": "ping", "id": id, "test_hold_ms": 300 }));
            }
            thread::sleep(Duration::from_millis(50));
            peer.send(&json!({ "type": "ping", "id": 9 }));
            let first = peer.receive();
            assert_eq!((&first["code"], &first["exchange"]), (&json!("exchange_capacity"), &json!(9)), "{first}");
            peer.send(&json!({ "type": "ping", "id": 10 }));
            let second = peer.receive();
            assert_eq!((&second["code"], &second["exchange"]), (&json!("exchange_capacity"), &json!(10)), "{second}");
            let mut pongs: Vec<u64> = (0..8).map(|_| peer.receive()["id"].as_u64().unwrap()).collect();
            pongs.sort_unstable();
            assert_eq!(pongs, (1..=8).collect::<Vec<_>>());
        });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(occupancy.refused, 2);
    assert_eq!(occupancy.peak[Class::Ordinary.index()], ORDINARY);
}

/// A reply whose final byte cannot be written keeps its exchange: while it
/// stays one byte short the reader still routes every class, a ninth
/// ordinary request is refused, protected control is built and executed,
/// and once output resumes every frame is reconstructed exactly.
#[test]
fn an_exchange_stays_held_until_its_final_byte_is_written() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let engine = engine();
    let jobs = gated(&engine);
    let released = std::sync::Arc::new(AtomicBool::new(false));
    let release = std::sync::Arc::clone(&released);
    // Frame 2 is the first ping's reply: the handshake and the admission
    // come first.
    let ((code, occupancy, diagnostics), completed) =
        over_scripted(Some(&jobs), Act::Hold(released), Some(2), |mut peer| {
            peer.send(&correlated_hello());
            peer.receive();
            peer.send(&submit(2, 1));
            let owner = peer.receive()["owner"].as_str().unwrap().to_owned();
            for id in 3..=10 {
                peer.send(&json!({ "type": "ping", "id": id, "payload": "y".repeat(5_000) }));
            }
            thread::sleep(Duration::from_millis(200));
            peer.send(&json!({ "type": "ping", "id": 11 }));
            peer.send(&json!({ "type": "job_cancel", "id": 12, "job_id": 1, "owner": owner }));
            let deadline = Instant::now() + Duration::from_secs(5);
            while engine.status(1).unwrap().state != JobState::Cancelled {
                assert!(Instant::now() < deadline, "protected control progressed while output was held");
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(Duration::from_millis(200));
            release.store(true, Ordering::SeqCst);
            let replies: Vec<Value> = (0..10).map(|_| peer.receive()).collect();
            let refused: Vec<&Value> = replies.iter().filter(|reply| reply["type"] == "error").collect();
            assert_eq!(refused.len(), 1, "{replies:?}");
            assert_eq!((&refused[0]["code"], &refused[0]["exchange"]), (&json!("exchange_capacity"), &json!(11)));
            assert_eq!(replies.iter().filter(|reply| reply["type"] == "job" && reply["id"] == 12).count(), 1);
            let mut pongs: Vec<u64> = replies.iter().filter(|reply| reply["type"] == "pong").map(|reply| {
                assert_eq!(reply["payload"].as_str().unwrap().len(), 5_000);
                reply["id"].as_u64().unwrap()
            }).collect();
            pongs.sort_unstable();
            assert_eq!(pongs, (3..=10).collect::<Vec<_>>());
        });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(occupancy.refused, 1);
    assert_eq!(occupancy.peak[Class::Ordinary.index()], ORDINARY);
    assert_eq!(completed.lock().unwrap().1, 0);
    engine.join();
}

/// The ceiling is not advisory: a protected bulk exchange whose reply is
/// one byte short is still held, so a ninth bulk request ends the session
/// with its terminal error once the held reply and the rest are written.
#[test]
fn a_ninth_protected_exchange_beside_a_reply_one_byte_short_ends_the_session() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let engine = engine();
    let jobs = gated(&engine);
    let released = std::sync::Arc::new(AtomicBool::new(false));
    let release = std::sync::Arc::clone(&released);
    let ((code, occupancy, diagnostics), _) = over_scripted(Some(&jobs), Act::Hold(released), Some(2), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&submit(2, 1));
        let owner = peer.receive()["owner"].as_str().unwrap().to_owned();
        for id in 3..=11 {
            peer.send(&json!({ "type": "job_query", "id": id, "job_id": 1, "owner": owner }));
        }
        thread::sleep(Duration::from_millis(300));
        release.store(true, Ordering::SeqCst);
        let mut replies = Vec::new();
        loop {
            let reply = peer.receive();
            let last = reply["code"] == "exchange_limit";
            replies.push(reply);
            if last {
                break;
            }
        }
        assert_eq!(replies.iter().filter(|reply| reply["type"] == "job").count(), 8, "{replies:?}");
        assert_eq!(replies.last().unwrap()["id"], Value::Null);
    });
    assert_eq!(code, 1, "{diagnostics}");
    assert!(diagnostics.contains("exchange_limit"), "{diagnostics}");
    assert_eq!(occupancy.peak[Class::Bulk.index()], BULK);
    engine.join();
}

/// With a reply's final byte held, retirement is entered at once, the
/// deadline ends the writer's wait for room, and the frame one byte short
/// is reported unwritten, never delivered.
#[test]
fn retirement_is_entered_and_ends_while_a_final_byte_is_held() {
    let engine = engine();
    let jobs = retiring(&engine);
    let started = Instant::now();
    let never = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ((code, _, diagnostics), _) = over_scripted(Some(&jobs), Act::Hold(never), Some(2), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&submit(2, 1));
        peer.receive();
        peer.send(&json!({ "type": "ping", "id": 3 }));
        thread::sleep(Duration::from_millis(100));
        let sent = Instant::now();
        peer.send(&json!({ "type": "engine_shutdown", "id": 4, "budget_ms": 400 }));
        assert!(fenced_within(&engine, sent) < Duration::from_millis(500));
        thread::sleep(Duration::from_millis(1500));
        drop(peer.requests);
    });
    assert_eq!(code, 1, "{diagnostics}");
    assert!(diagnostics.contains("output abandoned at the retirement deadline"), "{diagnostics}");
    assert!(started.elapsed() < Duration::from_secs(5));
    engine.join();
}

/// An output failure at a reply's final byte is published at once: the
/// reader is woken with input still open, admission is fenced and the
/// partially written frame is reported, never taken as delivered.
#[test]
fn an_output_failure_at_the_final_byte_is_published_and_retires() {
    let engine = engine();
    let jobs = retiring(&engine);
    let ((code, _, diagnostics), completed) = over_scripted(Some(&jobs), Act::Fail, Some(2), |mut peer| {
        peer.send(&correlated_hello());
        peer.receive();
        peer.send(&submit(2, 1));
        peer.receive();
        let sent = Instant::now();
        peer.send(&json!({ "type": "ping", "id": 3 }));
        assert!(fenced_within(&engine, sent) < Duration::from_millis(500));
        // Input stays open: the failure alone ends the session.
        thread::sleep(Duration::from_millis(200));
        drop(peer);
    });
    assert_eq!(code, 1, "{diagnostics}");
    assert!(diagnostics.contains("output failed"), "{diagnostics}");
    assert!(diagnostics.contains("partially written frame"), "{diagnostics}");
    assert_eq!(completed.lock().unwrap().0, 2, "the handshake and admission replies only");
    engine.join();
}
