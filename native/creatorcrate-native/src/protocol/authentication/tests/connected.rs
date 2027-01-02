//! Connected sessions over OS pipes, through the worker's own transport,
//! with a real authentication owner over the fixture installation installed
//! in the session's engine, at the production shape of the Authentication
//! dimension (17 units: 10 credential, 4 short, 2 protected, 1 maintenance).

use std::io::{self, Read, Write as _};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::super::owners::parse_decimal;
use super::super::super::transport::{Class, Occupancy};
use super::super::super::wire::{FdInput, FdOutput};
use super::super::super::{HEADER_BYTES, Identity, Jobs, MAX_MESSAGE_BYTES, serve_observed};
use super::super::allocation;
use super::encoded;
use crate::authentication::owner::{AuthenticationOwner, Custody};
use crate::authentication::service::Headroom;
use crate::authentication::service_tests::{Harness, PASSWORD, T0, USERNAME};
use crate::authentication::tests::fault as storage_fault;
use crate::jobs::resources::{Capacities, Capacity, Need, Resource};
use crate::jobs::{Engine, Limits};

const IDENTITY: Identity = Identity {
    name: "creatorcrate-native-worker",
    version: "0.1.0",
    target: "test-target",
    profile: "test",
};
const MIB: u64 = 1024 * 1024;
/// The largest page a client sends: one frame with its envelope.
const PAGE: usize = 49_152;

fn engine() -> Engine {
    let mut all = Capacities::provisional(16, 1, 1024, 1, 0);
    let units = allocation::UNITS;
    let protected = allocation::PROTECTED_UNITS;
    for (resource, capacity) in [
        (Resource::Authentication, Capacity { total: Need::new(units, 16 * 64 * MIB), protected: Need::new(protected, 2 * MIB) }),
        (Resource::CredentialComputations, Capacity { total: Need::new(2, 4 * 96 * MIB), protected: Need::default() }),
        (Resource::AuthenticationSettlement, Capacity { total: Need::new(units, 4 * MIB), protected: Need::new(protected, 64 * 1024) }),
    ] {
        all = all.with(resource, capacity);
    }
    Engine::with_capacities(Limits::QUALIFICATION, Arc::new(Instant::now), all).unwrap()
}

fn headroom() -> Headroom {
    Headroom { operations: Need::new(allocation::SHORT_UNITS, 4 * MIB), settlement: Need::new(allocation::SHORT_UNITS, 64 * 1024) }
}

/// A provisioned, enabled installation, an engine and the owner installed
/// in it.
struct World {
    harness: Harness,
    engine: Engine,
    owner: AuthenticationOwner,
}

fn world() -> World {
    let harness = Harness::new(true);
    let engine = engine();
    let owner = harness.owner(engine.ledger(), headroom());
    engine.install_authentication(&owner).unwrap();
    World { harness, engine, owner }
}

impl World {
    fn jobs(&self) -> Jobs<'_> {
        Jobs { engine: &self.engine, staging: None, codec: None, recovery: None, gated: true, retires: false }
    }

    /// Authentication units in use.
    fn units(&self) -> usize {
        self.engine.ledger().in_use(Resource::Authentication).count
    }

    /// Retires the session's engine and owner; asserts settlement and
    /// release within the deadline.
    fn finish(self) {
        let begun = Instant::now();
        let deadline = begun + Duration::from_secs(10);
        self.engine.retire_by(deadline);
        self.owner.retire(begun + Duration::from_secs(1), deadline);
        assert!(self.owner.join_by(deadline), "released by the deadline: {:?}", self.owner.report());
        assert_eq!(self.owner.report().0, Custody::Released);
        drop(self.owner.take_released());
        self.engine.join();
    }
}

fn frame(value: &Value) -> Vec<u8> {
    let payload = serde_json::to_vec(value).unwrap();
    assert!(payload.len() <= MAX_MESSAGE_BYTES, "every request fits one frame");
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&payload);
    frame
}

struct Peer {
    requests: io::PipeWriter,
    replies: io::PipeReader,
    next: u64,
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// An input declared with its whole encoding inline.
fn inline(units: &[u16]) -> Value {
    json!({ "units": units.len(), "data": encoded(units) })
}

fn declared(units: &[u16]) -> Value {
    json!({ "units": units.len() })
}

impl Peer {
    fn send(&mut self, mut value: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        value["id"] = id.into();
        self.requests.write_all(&frame(&value)).unwrap();
        id
    }

    fn receive(&mut self) -> Value {
        let mut header = [0u8; HEADER_BYTES];
        self.replies.read_exact(&mut header).unwrap();
        let mut payload = vec![0u8; u32::from_be_bytes(header) as usize];
        self.replies.read_exact(&mut payload).unwrap();
        serde_json::from_slice(&payload).unwrap()
    }

    fn call(&mut self, value: Value) -> Value {
        let id = self.send(value);
        let reply = self.receive();
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    /// Negotiates the session's capabilities, all of `asked` granted.
    fn hello(&mut self, asked: &[&str]) {
        let hello = json!({ "type": "hello", "protocol": 3, "capabilities": asked });
        self.requests.write_all(&frame(&hello)).unwrap();
        let reply = self.receive();
        let mut granted: Vec<&str> = reply["capabilities"].as_array().unwrap().iter().map(|name| name.as_str().unwrap()).collect();
        let mut asked = asked.to_vec();
        granted.sort_unstable();
        asked.sort_unstable();
        assert_eq!(granted, asked, "{reply}");
    }

    fn begin(&mut self, operation: &str, inputs: Value) -> Value {
        self.begin_from(operation, inputs, "192.0.2.7")
    }

    /// A login names its client address, its throttle key: concurrent
    /// logins of one key are the throttle's to arbitrate.
    fn begin_from(&mut self, operation: &str, inputs: Value, address: &str) -> Value {
        let mut request = json!({ "type": "auth_begin", "operation": operation, "inputs": inputs });
        if operation == "login" {
            request["address"] = json!(address);
        }
        self.call(request)
    }

    /// Sends `units` as `field`'s pages of `page` characters from `offset`.
    fn pages(&mut self, held: &Held, field: &str, units: &[u16], page: usize) -> Value {
        let encoding = encoded(units);
        let mut last = Value::Null;
        for start in (0..encoding.len()).step_by(page) {
            let data = &encoding[start..encoding.len().min(start + page)];
            last = self.call(json!({
                "type": "auth_input", "auth_id": held.auth_id, "owner": held.owner,
                "field": field, "offset": start, "data": data,
            }));
            assert_eq!(last["type"], "auth", "{last}");
        }
        last
    }

    fn query(&mut self, held: &Held) -> Value {
        self.call(json!({ "type": "auth_query", "auth_id": held.auth_id, "owner": held.owner }))
    }

    /// Queries until the request completed; its result.
    fn result(&mut self, held: &Held) -> Value {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            let reply = self.query(held);
            match reply["state"].as_str() {
                Some("completed") => return reply["result"].clone(),
                Some("pending" | "assembling") => {}
                _ => panic!("unexpected {reply}"),
            }
            assert!(Instant::now() < until, "completed within a minute");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn release(&mut self, held: &Held, how: &str) -> Value {
        self.call(json!({ "type": "auth_release", "auth_id": held.auth_id, "owner": held.owner, "how": how }))
    }

    /// Begins, completes, consumes and releases one request.
    fn complete(&mut self, operation: &str, inputs: Value) -> Value {
        let held = Held::of(&self.begin(operation, inputs));
        let result = self.result(&held);
        assert_eq!(self.release(&held, "consumed")["how"], "consumed");
        result
    }
}

/// A request's identity and owner, as its acceptance named them.
#[derive(Clone)]
struct Held {
    auth_id: u64,
    owner: String,
}

impl Held {
    fn of(reply: &Value) -> Held {
        assert_eq!(reply["type"], "auth", "{reply}");
        let owner = reply["owner"].as_str().unwrap().to_owned();
        assert!(parse_decimal(&owner).is_some());
        Held { auth_id: reply["auth_id"].as_u64().unwrap(), owner }
    }
}

fn error(reply: &Value) -> &str {
    assert_eq!(reply["type"], "error", "{reply}");
    reply["code"].as_str().unwrap()
}

/// Runs one session over pipes; `peer` drives it and ends its input by
/// returning. The session's occupancy and diagnostics.
fn session(world: &World, peer: impl FnOnce(&mut Peer)) -> (u8, Occupancy, String) {
    session_with(&world.jobs(), peer)
}

/// Runs one session of `jobs` over pipes; see [`session`].
fn session_with(jobs: &Jobs<'_>, peer: impl FnOnce(&mut Peer)) -> (u8, Occupancy, String) {
    session_granted(jobs, &["jobs", "correlated", "authentication"], peer)
}

/// Runs one session of `jobs` granted `capabilities`; see [`session`].
fn session_granted(jobs: &Jobs<'_>, capabilities: &[&str], peer: impl FnOnce(&mut Peer)) -> (u8, Occupancy, String) {
    let (session_input, requests) = io::pipe().unwrap();
    let (replies, session_output) = io::pipe().unwrap();
    thread::scope(|scope| {
        let session = scope.spawn(move || {
            let mut input = FdInput(session_input);
            let mut output = FdOutput::over(session_output).unwrap();
            let mut diagnostics = Vec::new();
            let (code, occupancy) = serve_observed(&mut input, &mut output, &mut diagnostics, &IDENTITY, Some(jobs));
            (code, occupancy, String::from_utf8(diagnostics).unwrap())
        });
        let mut driving = Peer { requests, replies, next: 1 };
        driving.hello(capabilities);
        peer(&mut driving);
        drop(driving);
        session.join().unwrap()
    })
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < until, "{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// A valid new password with unpaired surrogates and a pair, which no
/// lossy representation would carry.
fn exotic() -> Vec<u16> {
    let mut password = units("Ünpaired ");
    password.extend([0xD800, 0x0041, 0xDFFF, 0xD83D, 0xDD11]);
    password.extend(units(" tail!"));
    password
}

#[test]
fn typed_operations_carry_exact_utf16_input_across_frames() {
    let world = world();
    let baseline = world.units();
    let (code, occupancy, diagnostics) = session(&world, |peer| {
        let standing = peer.complete("standing", json!({}));
        assert_eq!(standing, json!({ "outcome": "standing", "enabled": true, "operational": true }));

        // A login whose password arrives in many pages.
        let begun = peer.begin("login", json!({ "username": inline(&units(USERNAME)), "password": declared(&units(PASSWORD)) }));
        assert_eq!(begun["state"], "assembling");
        let login = Held::of(&begun);
        // Input of another field, or of a field the operation lacks, is refused below.
        assert_eq!(peer.pages(&login, "password", &units(PASSWORD), 4)["state"], "pending");
        let issued = peer.result(&login);
        assert_eq!(issued["outcome"], "session_issued", "{issued}");
        let token = issued["token"].as_str().unwrap().to_owned();
        // Transmission is not consumption: the result stays until released.
        assert_eq!(peer.result(&login), issued);
        assert_eq!(peer.release(&login, "consumed")["how"], "consumed");
        assert_eq!(error(&peer.query(&login)), "owner_unknown", "its ownership ended");

        // Session resolution, with its narrowly derived CSRF token.
        let lookup = Held::of(&peer.begin("lookup", json!({ "token": inline(&units(&token)) })));
        let resolved = peer.result(&lookup);
        assert_eq!(resolved["outcome"], "session");
        assert_eq!(resolved["operator"], USERNAME);
        let csrf = resolved["csrf_token"].as_str().unwrap();
        assert!(csrf.len() == 64 && csrf.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert!(resolved.get("csrf_secret").is_none() && !resolved.to_string().contains("secret"));

        // A password change initiated by the resolved session. Its new
        // password and confirmation are compared code unit for code unit
        // (`===`), so a confirmation differing only where unpaired
        // surrogates stand is refused: only an exact transport keeps them
        // apart.
        let new = exotic();
        let lossy: Vec<u16> = String::from_utf16_lossy(&new).encode_utf16().collect();
        assert_ne!(lossy, new);
        let change = |peer: &mut Peer, confirmation: &[u16]| {
            let change = Held::of(&peer.call(json!({
                "type": "auth_begin", "operation": "password_change",
                "session": lookup.auth_id, "session_owner": lookup.owner,
                "inputs": { "current": declared(&units(PASSWORD)), "new": declared(&new), "confirmation": inline(confirmation) },
            })));
            peer.pages(&change, "current", &units(PASSWORD), 8);
            assert_eq!(peer.pages(&change, "new", &new, 12)["state"], "pending");
            let result = peer.result(&change);
            peer.release(&change, "consumed");
            result
        };
        let mismatch = change(peer, &lossy);
        assert_eq!(
            mismatch,
            json!({ "outcome": "refused",
                "refusal": { "code": "invalid_new_credentials", "password": ["mismatch"], "username_invalid": false } }),
        );
        assert_eq!(change(peer, &new), json!({ "outcome": "password_changed" }));
        peer.release(&lookup, "consumed");

        // The new credential verifies. Node.js derives from the UTF-8
        // encoding, where an unpaired surrogate is U+FFFD, so its lossy
        // form verifies too, exactly as in the outgoing implementation.
        let exact = peer.complete("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&new) }));
        assert_eq!(exact["outcome"], "session_issued", "{exact}");
        let same = peer.complete("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&lossy) }));
        assert_eq!(same["outcome"], "session_issued", "{same}");
        let refused = peer.complete("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) }));
        assert_eq!(refused, json!({ "outcome": "refused", "refusal": { "code": "login_failed" } }));
        // From another address: the failure above throttles its own key.
        let held = Held::of(&peer.begin_from(
            "login",
            json!({ "username": inline(&units(USERNAME)), "password": { "value": "other" } }),
            "192.0.2.30",
        ));
        let other = peer.result(&held);
        assert_eq!(peer.release(&held, "consumed")["how"], "consumed");
        assert_eq!(other["refusal"]["code"], "login_failed", "a non-string password");

        // Individual logout, then the session no longer resolves.
        let fresh = units(exact["token"].as_str().unwrap());
        assert_eq!(peer.complete("lookup", json!({ "token": inline(&fresh) }))["outcome"], "session");
        let logout = peer.complete("logout", json!({ "token": inline(&fresh) }));
        assert_eq!(logout, json!({ "outcome": "logged_out", "revoked": true }));
        let gone = peer.complete("lookup", json!({ "token": inline(&fresh) }));
        assert_eq!(gone, json!({ "outcome": "no_session" }));
        // Global invalidation.
        assert_eq!(peer.complete("invalidate", json!({})), json!({ "outcome": "invalidated" }));
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert!(occupancy.peak[Class::Control as usize] > 0, "owned queries and releases are protected control");
    wait_for("every reservation returned", || world.units() == baseline);
    world.finish();
}

#[test]
fn the_largest_supported_body_inputs_arrive_in_frames() {
    let world = world();
    let baseline = world.units();
    let (code, occupancy, diagnostics) = session(&world, |peer| {
        // The Express body's largest field, twice: six pages each, every
        // frame within the payload limit; no length limit is introduced.
        let username: Vec<u16> = (0..allocation::BODY_UNITS).map(|at| 0x41 + (at % 26) as u16).collect();
        let password: Vec<u16> = (0..allocation::BODY_UNITS).map(|at| 0xD800 + (at % 0x800) as u16).collect();
        let login = Held::of(&peer.begin("login", json!({ "username": declared(&username), "password": declared(&password) })));
        assert_eq!(peer.pages(&login, "username", &username, PAGE)["state"], "assembling");
        assert_eq!(peer.pages(&login, "password", &password, PAGE)["state"], "pending");
        let refused = peer.result(&login);
        assert_eq!(refused["refusal"]["code"], "login_failed", "{refused}");
        peer.release(&login, "consumed");
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert!(occupancy.largest_request <= MAX_MESSAGE_BYTES && occupancy.largest_request > PAGE);
    wait_for("every reservation returned", || world.units() == baseline);
    world.finish();
}

#[test]
fn independent_requests_are_correlated_and_never_mixed() {
    let world = world();
    let (code, _, diagnostics) = session(&world, |peer| {
        let first = Held::of(&peer.begin_from(
            "login",
            json!({ "username": inline(&units(USERNAME)), "password": declared(&units(PASSWORD)) }),
            "192.0.2.10",
        ));
        let second = Held::of(&peer.begin_from(
            "login",
            json!({ "username": declared(&units(USERNAME)), "password": declared(&units("wrong")) }),
            "192.0.2.20",
        ));
        assert_ne!(first.auth_id, second.auth_id);
        // Another request's owner names nothing of this one.
        let foreign = peer.call(json!({
            "type": "auth_input", "auth_id": first.auth_id, "owner": second.owner,
            "field": "password", "offset": 0, "data": encoded(&units(PASSWORD)),
        }));
        assert_eq!(error(&foreign), "owner_mismatch");
        // Interleaved pages of both, and several requests outstanding at
        // once, each answered by its own exchange.
        let password = encoded(&units(PASSWORD));
        let ids = [
            peer.send(json!({ "type": "auth_input", "auth_id": second.auth_id, "owner": second.owner,
                "field": "username", "offset": 0, "data": encoded(&units(USERNAME)) })),
            peer.send(json!({ "type": "auth_input", "auth_id": first.auth_id, "owner": first.owner,
                "field": "password", "offset": 0, "data": &password[..8] })),
            peer.send(json!({ "type": "auth_begin", "operation": "standing", "inputs": {} })),
            peer.send(json!({ "type": "auth_input", "auth_id": second.auth_id, "owner": second.owner,
                "field": "password", "offset": 0, "data": encoded(&units("wrong")) })),
            peer.send(json!({ "type": "auth_input", "auth_id": first.auth_id, "owner": first.owner,
                "field": "password", "offset": 8, "data": &password[8..] })),
        ];
        let mut replies: Vec<Value> = ids.iter().map(|_| peer.receive()).collect();
        replies.sort_by_key(|reply| reply["id"].as_u64().unwrap());
        let states: Vec<(u64, Value)> = replies.iter().map(|reply| (reply["id"].as_u64().unwrap(), reply["state"].clone())).collect();
        assert_eq!(
            states,
            vec![(ids[0], json!("assembling")), (ids[1], json!("assembling")), (ids[2], json!("pending")), (ids[3], json!("pending")), (ids[4], json!("pending"))],
        );
        assert_eq!(replies[0]["auth_id"], second.auth_id);
        assert_eq!(replies[1]["auth_id"], first.auth_id);
        let standing = Held::of(&replies[2]);
        assert_eq!(peer.result(&first)["outcome"], "session_issued");
        assert_eq!(peer.result(&second)["refusal"]["code"], "login_failed");
        assert_eq!(peer.result(&standing)["outcome"], "standing");
        for held in [first, second, standing] {
            peer.release(&held, "consumed");
        }
    });
    assert_eq!(code, 0, "{diagnostics}");
    world.finish();
}

#[test]
fn malformed_and_incomplete_input_is_refused_and_never_executed() {
    let world = world();
    let baseline = world.units();
    let (code, _, diagnostics) = session(&world, |peer| {
        for (request, expected) in [
            (json!({ "type": "auth_begin", "operation": "sudo", "inputs": {} }), "malformed_message"),
            (json!({ "type": "auth_begin", "operation": "login", "inputs": { "username": { "units": 1 } } }), "malformed_message"),
            (
                json!({ "type": "auth_begin", "operation": "login", "address": "a",
                    "inputs": { "username": { "units": 1 }, "password": { "units": 1 }, "pin": { "units": 1 } } }),
                "malformed_message",
            ),
            (
                json!({ "type": "auth_begin", "operation": "lookup", "inputs": { "token": { "value": "absent" } } }),
                "malformed_message",
            ),
            (
                json!({ "type": "auth_begin", "operation": "login", "address": "a",
                    "inputs": { "username": { "units": 1, "data": "QQ==" }, "password": { "units": 2, "data": "QQ==" } } }),
                "authentication_input",
            ),
            (json!({ "type": "auth_begin", "operation": "password_change", "inputs": {} }), "malformed_message"),
            (json!({ "type": "auth_query", "auth_id": 1, "owner": "17" }), "owner_unknown"),
        ] {
            let mut request = request;
            if request["operation"] == "login" && request.get("address").is_none() {
                request["address"] = json!("192.0.2.7");
            }
            assert_eq!(error(&peer.call(request.clone())), expected, "{request}");
        }
        // Escaped page data is refused, never kept.
        let mut begun = peer.begin("login", json!({ "username": inline(&units(USERNAME)), "password": declared(&units(PASSWORD)) }));
        let held = Held::of(&begun);
        let escaped = format!(
            r#"{{"type":"auth_input","id":{},"auth_id":{},"owner":"{}","field":"password","offset":0,"data":"{}u0041AAA"}}"#,
            peer.next,
            held.auth_id,
            held.owner,
            // A backslash: the escape of "A".
            char::from(0x5C)
        );
        assert!(escaped.contains("\"data\":\"\x5Cu0041AAA\""), "{escaped}");
        peer.next += 1;
        let mut raw = (escaped.len() as u32).to_be_bytes().to_vec();
        raw.extend_from_slice(escaped.as_bytes());
        peer.requests.write_all(&raw).unwrap();
        assert_eq!(error(&peer.receive()), "malformed_message");
        // So is data whose escapes decode to canonical Base64 ("\/" is "/"):
        // the escape, not the content, refuses it, and the typed decoding's
        // owned copy of it is cleared (`fields::Text`).
        let slash = format!(
            r#"{{"type":"auth_input","id":{},"auth_id":{},"owner":"{}","field":"password","offset":0,"data":"QUFB{}/w=="}}"#,
            peer.next,
            held.auth_id,
            held.owner,
            char::from(0x5C)
        );
        peer.next += 1;
        let mut raw = (slash.len() as u32).to_be_bytes().to_vec();
        raw.extend_from_slice(slash.as_bytes());
        peer.requests.write_all(&raw).unwrap();
        assert_eq!(error(&peer.receive()), "malformed_message");
        assert_eq!(peer.query(&held)["state"], "assembling", "a refused escaped page leaves the assembly as it was");
        // An inconsistent page discards the whole assembly.
        let password = encoded(&units(PASSWORD));
        let page = |offset: usize, data: &str| {
            json!({ "type": "auth_input", "auth_id": held.auth_id, "owner": held.owner, "field": "password", "offset": offset, "data": data })
        };
        assert_eq!(peer.call(page(0, &password[..8]))["state"], "assembling");
        assert_eq!(error(&peer.call(page(0, &password[..8]))), "authentication_input", "a duplicate page");
        assert_eq!(error(&peer.query(&held)), "owner_unknown", "discarded with its ownership");
        // Input for a field the operation does not take discards it too.
        begun = peer.begin("login", json!({ "username": inline(&units(USERNAME)), "password": declared(&units(PASSWORD)) }));
        let held = Held::of(&begun);
        let stray = peer.call(json!({ "type": "auth_input", "auth_id": held.auth_id, "owner": held.owner,
            "field": "confirmation", "offset": 0, "data": "QQA=" }));
        assert_eq!(error(&stray), "authentication_input");
        // Incomplete input is released, never executed.
        let incomplete = Held::of(&peer.begin("login", json!({ "username": inline(&units(USERNAME)), "password": declared(&units(PASSWORD)) })));
        peer.pages(&incomplete, "password", &units(PASSWORD)[..12], 8);
        assert_eq!(peer.query(&incomplete)["state"], "assembling");
        assert_eq!(peer.release(&incomplete, "consumed")["how"], "cancelled");
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(world.owner.stats().accepted, 0, "nothing incomplete or inconsistent was executed");
    assert_eq!(world.harness.sessions(), 0);
    wait_for("every reservation returned", || world.units() == baseline);
    world.finish();
}

#[test]
fn stalled_credential_input_never_exhausts_short_or_protected_service() {
    let world = world();
    let baseline = world.units();
    let (code, occupancy, diagnostics) = session(&world, |peer| {
        // Every credential slot held by input that never arrives.
        let stalled: Vec<Held> = (0..allocation::CREDENTIAL_UNITS)
            .map(|_| Held::of(&peer.begin("login", json!({ "username": declared(&units(USERNAME)), "password": declared(&units(PASSWORD)) }))))
            .collect();
        let refused = peer.call(json!({ "type": "auth_begin", "operation": "login", "address": "192.0.2.7",
            "inputs": { "username": declared(&units(USERNAME)), "password": declared(&units(PASSWORD)) } }));
        assert_eq!(error(&refused), "authentication_busy");
        // Session resolution and standing keep being served.
        let token = units("no-such-session-token");
        let held: Vec<Held> = (0..allocation::SHORT_UNITS)
            .map(|_| Held::of(&peer.begin("lookup", json!({ "token": inline(&token) }))))
            .collect();
        for lookup in &held {
            assert_eq!(peer.result(lookup), json!({ "outcome": "no_session" }));
        }
        for lookup in &held {
            peer.release(lookup, "consumed");
        }
        assert_eq!(peer.complete("standing", json!({}))["enabled"], true);
        // Their owners still query and release them, as protected control.
        for held in &stalled {
            assert_eq!(peer.query(held)["state"], "assembling");
            assert_eq!(peer.release(held, "surrendered")["how"], "cancelled");
        }
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert!(occupancy.peak[Class::Control as usize] > 0);
    assert_eq!(world.owner.stats().accepted, 0);
    wait_for("every reservation returned", || world.units() == baseline);
    world.finish();
}

#[test]
fn disconnect_releases_unaccepted_input_and_settles_accepted_work() {
    let world = world();
    let baseline = world.units();
    let (code, _, diagnostics) = session(&world, |peer| {
        // A committed login whose result is never released.
        let retained = Held::of(&peer.begin("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) })));
        assert_eq!(peer.result(&retained)["outcome"], "session_issued");
        // Input still being received.
        let partial = Held::of(&peer.begin("login", json!({ "username": inline(&units(USERNAME)), "password": declared(&units(PASSWORD)) })));
        peer.pages(&partial, "password", &units(PASSWORD)[..9], 4);
        // A login accepted but not yet answered when the session ends: the
        // owner is held up before it takes the command.
        world.owner.on_thread(Box::new(|| thread::sleep(Duration::from_millis(400))));
        let pending = peer.begin("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) }));
        assert_eq!(pending["state"], "pending");
    });
    assert_eq!(code, 0, "{diagnostics}");
    // The pending login completes, its answer is handed back and disposed
    // of by the owner: committed, never delivered, never replayed.
    wait_for("the undeliverable answer disposed of", || world.owner.stats().unreceived == 1);
    wait_for("every reservation returned", || world.units() == baseline);
    assert_eq!(world.harness.sessions(), 2, "both committed logins stay committed; nothing replayed");
    assert_eq!(world.owner.stats().accepted, 2, "the partial input was never executed");
    world.finish();
}

#[test]
fn uncertain_mutations_are_resolved_never_replayed() {
    let world = world();
    let baseline = world.units();
    let (code, _, diagnostics) = session(&world, |peer| {
        let issued = peer.complete("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) }));
        let token = units(issued["token"].as_str().unwrap());
        world.owner.on_thread(Box::new(|| storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1)));
        let logout = Held::of(&peer.begin("logout", json!({ "token": inline(&token) })));
        let uncertain = peer.result(&logout);
        assert_eq!(uncertain, json!({ "outcome": "uncertain", "mutation": "logout" }));
        let resolving = peer.call(json!({ "type": "auth_resolve", "auth_id": logout.auth_id, "owner": logout.owner }));
        assert_eq!(resolving["state"], "pending");
        let resolved = peer.result(&logout);
        assert_eq!(resolved["outcome"], "resolved", "{resolved}");
        let settled = peer.call(json!({ "type": "auth_resolve", "auth_id": logout.auth_id, "owner": logout.owner }));
        assert_eq!(error(&settled), "authentication_state", "nothing left to resolve");
        peer.release(&logout, "consumed");
        // Another uncertain outcome left unreleased at the session's end.
        world.owner.on_thread(Box::new(|| storage_fault::arm_after(storage_fault::Fault::CommitUnconfirmed, 1)));
        let invalidation = Held::of(&peer.begin("invalidate", json!({})));
        assert_eq!(peer.result(&invalidation)["mutation"], "invalidation");
    });
    assert_eq!(code, 0, "{diagnostics}");
    // Its ticket went back to the owner for reconciliation.
    wait_for("the retained ticket handed back", || world.owner.stats().unreceived == 1);
    wait_for("every reservation returned", || world.units() == baseline);
    world.finish();
}

#[test]
fn retirement_is_bounded_with_outstanding_assembly_and_delivery() {
    let world = world();
    let begun = Instant::now();
    let (code, _, diagnostics) = session(&world, |peer| {
        let retained = Held::of(&peer.begin("standing", json!({})));
        assert_eq!(peer.result(&retained)["outcome"], "standing");
        let partial = Held::of(&peer.begin("login", json!({ "username": inline(&units(USERNAME)), "password": declared(&units(PASSWORD)) })));
        world.engine.retire_by(Instant::now() + Duration::from_secs(5));
        // Completing input after the retirement began executes nothing.
        let page = peer.call(json!({ "type": "auth_input", "auth_id": partial.auth_id, "owner": partial.owner,
            "field": "password", "offset": 0, "data": encoded(&units(PASSWORD)) }));
        assert_eq!(error(&page), "authentication_unavailable", "{page}");
        let late = peer.call(json!({ "type": "auth_begin", "operation": "standing", "inputs": {} }));
        assert_eq!(error(&late), "authentication_unavailable");
        // The retained result stays deliverable and releasable.
        assert_eq!(peer.result(&retained)["outcome"], "standing");
        peer.release(&retained, "consumed");
    });
    assert_eq!(code, 0, "{diagnostics}");
    assert_eq!(world.owner.stats().accepted, 0);
    let deadline = begun + Duration::from_secs(10);
    world.owner.retire(Instant::now(), deadline);
    assert!(world.owner.join_by(deadline), "{:?}", world.owner.report());
    drop(world.owner.take_released());
    world.engine.join();
}

/// The worker side of the Node.js connected verification: with
/// `CREATORCRATE_AUTH_SCENARIO` set, serves one correlated session on stdin and
/// descriptor 3 (stdout carries the test harness's own output) over the
/// fixture installation with its owner installed, and reports what remained
/// held on stderr. `tests/native-qualification/authentication-communication.mjs`
/// drives it through the permanent Node.js client.
#[test]
#[ignore = "driven by the Node.js connected verification"]
fn worker() {
    let Ok(scenario) = std::env::var("CREATORCRATE_AUTH_SCENARIO") else { return };
    let world = world();
    let baseline = world.units();
    if scenario == "slow" {
        world.owner.on_thread(Box::new(|| thread::sleep(Duration::from_millis(400))));
    }
    // The reply stream is fd 3, which the driver opens beside the test
    // harness's own output; a socket under Node.js, so it is adopted, never
    // reopened through /proc.
    // SAFETY: fd 3 is open for this process and owned by nothing else in it.
    let output = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(3) };
    let jobs = world.jobs();
    let mut input = FdInput(io::stdin());
    let mut output = FdOutput::over(output).unwrap();
    let (code, occupancy) = serve_observed(&mut input, &mut output, &mut io::stderr(), &IDENTITY, Some(&jobs));
    drop(output);
    // Retained and handed-back answers hold their reservations until
    // disposed of: all returned means everything settled.
    wait_for("every reservation returned", || world.units() == baseline);
    eprintln!(
        "AUTH-WORKER {}",
        json!({
            "scenario": scenario, "code": code, "stats": format!("{:?}", world.owner.stats()),
            "sessions": world.harness.sessions(), "largest_request": occupancy.largest_request,
            "peak": occupancy.peak, "units_returned": world.units() == baseline,
        })
    );
    world.finish();
}

/// `authorize` evidence: the session and visitor cookies and the submitted
/// CSRF token, each declared (absent when empty).
fn evidence(session: &str, visitor: &str, csrf: &str) -> Value {
    let input = |text: &str| if text.is_empty() { json!({ "value": "absent" }) } else { inline(&units(text)) };
    json!({ "session": input(session), "visitor": input(visitor), "csrf": input(csrf) })
}

/// An authorization's action and target (F04): new work of `submission`.
fn for_submit(submission: u64) -> Value {
    json!({ "action": "job_submit", "target_submission": submission, "target_kind": "test_held_body", "target_project": "p" })
}

/// An authorization of `action` for job `job`.
fn for_job(action: &str, job: u64) -> Value {
    json!({ "action": action, "target_job": job })
}

/// An authorization of `action` for job `job`'s result of session `session`.
fn for_result(action: &str, job: u64, session: &str) -> Value {
    json!({ "action": action, "target_job": job, "target_result_session": session })
}

impl Peer {
    /// An `authorize` request with `members` (its action and target),
    /// completed and held (not released): its result and identity.
    fn authorize(&mut self, members: Value, inputs: Value) -> (Value, Held) {
        let mut request = json!({ "type": "auth_begin", "operation": "authorize", "inputs": inputs });
        for (name, value) in members.as_object().unwrap() {
            request[name] = value.clone();
        }
        let held = Held::of(&self.call(request));
        (self.result(&held), held)
    }

    fn submit_under(&mut self, submission: u64, authority: Option<&Held>) -> Value {
        let mut request = json!({ "type": "job_submit", "submission": submission, "job": { "kind": "test_held_body", "project": "p" } });
        if let Some(held) = authority {
            request["authority"] = held.auth_id.into();
            request["authority_owner"] = held.owner.clone().into();
        }
        self.call(request)
    }
}

/// NAA-WP5-C through the actual transport and acceptance boundary: a
/// protected request is accepted only under its own current authority,
/// consumed once; a revoking transition before acceptance refuses earlier
/// authority; accepted work stays accepted and its delivery owner settles it
/// without renewed authority, while user-directed control needs current
/// authority again. No secret appears in any reply.
#[test]
fn protected_acceptance_is_bound_to_the_requests_own_current_authority() {
    let world = world();
    let baseline = world.units();
    let (code, _, diagnostics) = session(&world, |peer| {
        let issued = peer.complete("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) }));
        let token = issued["token"].as_str().unwrap().to_owned();
        let resolved = peer.complete("lookup", json!({ "token": inline(&units(&token)) }));
        let csrf = resolved["csrf_token"].as_str().unwrap().to_owned();

        // No authority, a forged one, or a reading one: refused before the engine.
        assert_eq!(error(&peer.submit_under(1, None)), "authority_required");
        let forged = Held { auth_id: 999, owner: "12345".into() };
        assert_eq!(error(&peer.submit_under(1, Some(&forged))), "owner_unknown");
        let (read, reading) = peer.authorize(for_job("job_query", 1), evidence(&token, "", ""));
        assert_eq!(read, json!({ "outcome": "authorized", "action": "job_query", "principal": "operator", "creation": false, "write": false }));
        assert_eq!(error(&peer.submit_under(1, Some(&reading))), "authority_mismatch", "a reading authority accepts no new work");
        assert_eq!(peer.release(&reading, "consumed")["how"], "consumed");
        // Incorrect CSRF never authorizes; nothing secret is shown.
        let (wrong, held) = peer.authorize(for_submit(1), evidence(&token, "", &"0".repeat(csrf.len())));
        assert_eq!(wrong, json!({ "outcome": "denied", "code": "csrf_invalid" }));
        assert_eq!(peer.release(&held, "consumed")["how"], "consumed");

        // The request's own current authority: accepted, once.
        let (write, authority) = peer.authorize(for_submit(1), evidence(&token, "", &csrf));
        assert_eq!(write["principal"], "operator", "{write}");
        let accepted = peer.submit_under(1, Some(&authority));
        assert_eq!(accepted["type"], "job", "{accepted}");
        let job = accepted["job_id"].as_u64().unwrap();
        let owner = accepted["owner"].as_str().unwrap().to_owned();
        assert_eq!(error(&peer.submit_under(2, Some(&authority))), "authentication_state", "consumed by its acceptance");
        assert_eq!(peer.query(&authority)["result"]["code"], "authorization_consumed");
        assert_eq!(peer.release(&authority, "consumed")["how"], "consumed");

        // Revocation before acceptance: logout between resolution and acceptance.
        let (_, stale) = peer.authorize(for_submit(2), evidence(&token, "", &csrf));
        let (_, status) = peer.authorize(for_job("job_status", job), evidence(&token, "", ""));
        assert_eq!(peer.complete("logout", json!({ "token": inline(&units(&token)) }))["outcome"], "logged_out");
        assert_eq!(error(&peer.submit_under(2, Some(&stale))), "authority_stale");
        let user_status = json!({ "type": "job_status", "job_id": job, "authority": status.auth_id, "authority_owner": status.owner });
        assert_eq!(error(&peer.call(user_status)), "authority_stale", "user-directed status needs current authority");
        let (gone, held) = peer.authorize(for_submit(2), evidence(&token, "", &csrf));
        assert_eq!(gone["code"], "unauthenticated");
        for held in [stale, status, held] {
            assert_eq!(peer.release(&held, "consumed")["how"], "consumed");
        }

        // Accepted work stays accepted: its delivery owner reads its status
        // and settles it without renewed authority; user-directed control
        // without authority is refused.
        let owned = peer.call(json!({ "type": "job_status", "job_id": job, "owner": owner }));
        assert_eq!(owned["type"], "job_status", "{owned}");
        assert_eq!(error(&peer.call(json!({ "type": "job_cancel", "job_id": job, "owner": owner }))), "authority_required");
        let issued = peer.complete("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) }));
        let token = issued["token"].as_str().unwrap().to_owned();
        let csrf = peer.complete("lookup", json!({ "token": inline(&units(&token)) }))["csrf_token"].as_str().unwrap().to_owned();
        let (_, control) = peer.authorize(for_job("job_cancel", job), evidence(&token, "", &csrf));
        let cancel = json!({ "type": "job_cancel", "job_id": job, "owner": owner, "authority": control.auth_id, "authority_owner": control.owner });
        let cancelled = peer.call(cancel);
        assert_ne!(cancelled["type"], "error", "{cancelled}");
        assert_eq!(peer.release(&control, "consumed")["how"], "consumed");
        wait_for("the cancelled job ends", || world.engine.status(job).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running)));
        let release = peer.call(json!({ "type": "job_release", "job_id": job, "owner": owner }));
        assert_ne!(release["type"], "error", "settlement needs no renewed authority: {release}");
        let text = format!("{issued}{resolved}");
        assert!(!text.contains("csrf_secret") && !text.contains(PASSWORD));
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || world.units() == baseline);
    world.finish();
}

/// A keyed creation's declared inputs: its ticket and intent, paged like any
/// other input (F03), each declared with its exact UTF-16 length.
fn creation_inputs(mut inputs: Value, ticket: &str, display_name: &[u16], slug: &str) -> Value {
    inputs["ticket"] = inline(&units(ticket));
    inputs["operation_type"] = inline(&units(crate::authentication::service::DISABLED_CATEGORY_CREATION));
    inputs["target_scope"] = inline(&units(SCOPE));
    inputs["display_name"] = declared(display_name);
    inputs["directory_slug"] = inline(&units(slug));
    inputs
}

const SCOPE: &str = "project:7:asset-categories";

/// The operator's creation owner key and a deliver ticket of operation
/// `operation` for it, as the authority derives them from the fixture pepper.
fn operator_ticket(operation: &str, generation: &str, deadline: i64) -> (String, String) {
    use crate::authentication::security::{Capability, CreationOwner, Security, TicketIdentity};
    let keys = Security::derive_uncovered(crate::authentication::service_tests::PEPPER).unwrap();
    let session = crate::authentication::service::ResolvedSession::fixture(USERNAME, "unused");
    let owner = keys.creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    let identity = TicketIdentity::new(generation, operation, crate::authentication::service::DISABLED_CATEGORY_CREATION, SCOPE, deadline).unwrap();
    (owner.as_str().to_owned(), keys.creation_ticket(&owner, &identity, Capability::Deliver).as_str().to_owned())
}

/// The version-1 fingerprint of a keyed category creation's intent.
fn intent_fingerprint(display_name: &str, slug: &str) -> String {
    use crate::authentication::security::{Intent, IntentValue, Security};
    let keys = Security::derive_uncovered(crate::authentication::service_tests::PEPPER).unwrap();
    let fields = [
        ("displayName", IntentValue::Text(display_name)),
        ("directorySlug", IntentValue::Text(slug)),
        ("enabled", IntentValue::Boolean(false)),
    ];
    keys.payload_fingerprint(crate::authentication::service::DISABLED_CATEGORY_CREATION, &Intent::new(&fields).unwrap()).unwrap().hex()
}

/// F01 and F04 through the actual transport and acceptance boundary: an
/// `owner` member admits nothing unless it is the verified delivery owner of
/// exactly what the request names; report reads and releases need current
/// authority; an authorization admits only its own action and target; a
/// creation binding is never admitted outside keyed-creation acceptance; an
/// omitted capability bypasses nothing.
#[test]
fn protected_boundaries_admit_only_verified_owners_and_their_own_action_and_target() {
    let world = world();
    let baseline = world.units();
    let (code, _, diagnostics) = session(&world, |peer| {
        let issued = peer.complete("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) }));
        let token = issued["token"].as_str().unwrap().to_owned();
        let csrf = peer.complete("lookup", json!({ "token": inline(&units(&token)) }))["csrf_token"].as_str().unwrap().to_owned();
        let write = || evidence(&token, "", &csrf);
        let read = || evidence(&token, "", "");
        let (_, authority) = peer.authorize(for_submit(1), write());
        let accepted = peer.submit_under(1, Some(&authority));
        let job = accepted["job_id"].as_u64().unwrap();
        let owner = accepted["owner"].as_str().unwrap().to_owned();
        assert_eq!(peer.release(&authority, "consumed")["how"], "consumed");
        let result = json!({ "session": "1", "job": job.to_string() });
        let with = |mut request: Value, members: &[(&str, Value)]| {
            for (name, value) in members {
                request[*name] = value.clone();
            }
            request
        };
        let report_read = json!({ "type": "report_read", "job_id": job, "result": result, "section": "sources" });
        let report_release = json!({ "type": "report_release", "job_id": job, "result": result });

        // F01: report access and expiry need authority; an owner member,
        // forged or real, proves nothing about a report.
        for request in [
            report_read.clone(),
            with(report_read.clone(), &[("owner", json!(owner))]),
            with(report_read.clone(), &[("owner", json!("12345"))]),
            report_release.clone(),
            with(report_release.clone(), &[("owner", json!(owner))]),
        ] {
            assert_eq!(error(&peer.call(request.clone())), "authority_required", "{request}");
        }
        // Status and results: only the verified owner of exactly what is named.
        let query = |owner: &str| json!({ "type": "job_query", "job_id": job, "owner": owner });
        assert_eq!(error(&peer.call(query("12345"))), "authority_required", "a fabricated owner");
        assert_eq!(peer.call(query(&owner))["type"], "job", "the verified delivery owner settles without authority");
        let other_job = json!({ "type": "job_status", "job_id": job + 1, "owner": owner });
        assert_eq!(error(&peer.call(other_job)), "authority_required", "another job's owner");
        let result_read = json!({ "type": "result_read", "job_id": job, "result": result, "owner": owner });
        assert_eq!(error(&peer.call(result_read)), "authority_required", "a job's owner is no result's owner");

        // Authorized report access reaches the report store itself.
        let (_, reading) = peer.authorize(for_result("report_read", job, "1"), read());
        let reached = peer.call(with(report_read.clone(), &[("authority", reading.auth_id.into()), ("authority_owner", json!(reading.owner))]));
        assert!(!error(&reached).starts_with("authority_"), "{reached}");
        assert_eq!(peer.release(&reading, "consumed")["how"], "consumed");
        let (_, reading) = peer.authorize(for_result("report_read", job, "2"), read());
        let elsewhere = peer.call(with(report_read.clone(), &[("authority", reading.auth_id.into()), ("authority_owner", json!(reading.owner))]));
        assert_eq!(error(&elsewhere), "authority_mismatch", "another result's report");
        let (_, reading) = peer.authorize(for_result("report_read", job, "1"), read());
        let expiry = peer.call(with(report_release.clone(), &[("authority", reading.auth_id.into()), ("authority_owner", json!(reading.owner))]));
        assert_eq!(error(&expiry), "authority_mismatch", "reading authority expires nothing");

        // F04: another target, another action, reading authority for a write.
        let under = |request: Value, held: &Held| with(request, &[("authority", held.auth_id.into()), ("authority_owner", json!(held.owner))]);
        let cancel = json!({ "type": "job_cancel", "job_id": job, "owner": owner });
        let (_, elsewhere) = peer.authorize(for_job("job_cancel", job + 1), write());
        assert_eq!(error(&peer.call(under(cancel.clone(), &elsewhere))), "authority_mismatch", "another job");
        let (_, querying) = peer.authorize(for_job("job_query", job), read());
        assert_eq!(error(&peer.call(under(cancel.clone(), &querying))), "authority_mismatch", "a read for a write");
        let (_, proceeding) = peer.authorize(for_job("job_proceed", job), write());
        assert_eq!(error(&peer.submit_under(2, Some(&proceeding))), "authority_mismatch", "another action");
        let (_, submitting) = peer.authorize(for_submit(3), write());
        assert_eq!(error(&peer.submit_under(2, Some(&submitting))), "authority_mismatch", "another submission");

        // A creation binding: never for new work, cancellation or another
        // gate; it is refused before anything is held for `job_submit`.
        let (operator, ticket) = operator_ticket("0123456789abcdef0123456789abcdef", "fedcba9876543210fedcba9876543210", T0 + 60_000);
        assert_eq!(operator.len(), 64);
        let creation = creation_inputs(write(), &ticket, &units("Drafts"), "drafts");
        let mut begin = json!({ "type": "auth_begin", "operation": "authorize", "inputs": creation });
        for (name, value) in for_submit(4).as_object().unwrap() {
            begin[name] = value.clone();
        }
        assert_eq!(error(&peer.call(begin)), "malformed_message", "a creation for new work");
        let flat = json!({ "type": "auth_begin", "operation": "authorize", "action": "job_query", "target_job": job, "inputs": read(), "ticket": ticket });
        assert_eq!(error(&peer.call(flat)), "malformed_message", "a creation outside its declared inputs");
        let bound = |peer: &mut Peer| {
            let held = Held::of(&peer.call(with(
                json!({ "type": "auth_begin", "operation": "authorize", "inputs": creation_inputs(write(), &ticket, &units("Drafts"), "drafts") }),
                &[("action", json!("job_proceed")), ("target_job", json!(job))],
            )));
            peer.pages(&held, "display_name", &units("Drafts"), PAGE);
            let result = peer.result(&held);
            assert_eq!((result["outcome"].as_str(), result["creation"].as_bool()), (Some("authorized"), Some(true)), "{result}");
            held
        };
        let creating = bound(peer);
        assert_eq!(error(&peer.call(under(cancel.clone(), &creating))), "authority_mismatch", "a creation for a cancellation");
        let gate = crate::archive::tests::waiting_token(&world.engine, job);
        let legacy = json!({ "type": "job_proceed", "job_id": job, "owner": owner, "token": gate, "offset": 0, "proceed": true });
        let creating = bound(peer);
        assert_eq!(error(&peer.call(under(legacy.clone(), &creating))), "authority_mismatch", "a creation opens no other gate");
        let _ = legacy;
        // Its own current authority controls it; its owner then settles it.
        let (_, control) = peer.authorize(for_job("job_cancel", job), write());
        assert_ne!(peer.call(under(cancel, &control))["type"], "error");
        wait_for("the cancelled job ends", || {
            world.engine.status(job).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
        });
        assert_ne!(peer.call(json!({ "type": "job_release", "job_id": job, "owner": owner }))["type"], "error");
        for held in [elsewhere, querying, proceeding, submitting, creating, control] {
            peer.release(&held, "consumed");
        }
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || world.units() == baseline);
    world.finish();

    // A session that omits the correlated and authentication capabilities
    // is refused protected work, whatever it presents.
    let world = self::world();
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
        for request in [
            json!({ "type": "job_query", "job_id": 1, "owner": "12345" }),
            json!({ "type": "job_submit", "submission": 1, "job": { "kind": "test_held_body", "project": "p" }, "authority": 1, "authority_owner": "1" }),
            json!({ "type": "report_read", "job_id": 1, "result": { "session": "1", "job": "1" }, "section": "sources" }),
        ] {
            assert_eq!(error(&peer.call(request.clone())), "authority_required", "{request}");
        }
        drop(peer);
        assert_eq!(session.join().unwrap(), 0);
    });
    world.finish();
}

/// F03 through the actual boundary, with the production category
/// composition: a keyed creation whose intent alone exceeds one frame is
/// declared and paged like any other input, and its `job_proceed` page with
/// `proceed: true` is accepted exactly as its authority bound it: the native
/// category creation then decides authoritatively. Another intent than the
/// one authorized is refused at acceptance and admits nothing.
#[test]
fn a_keyed_creation_beyond_one_frame_is_accepted_only_as_its_authority_bound_it() {
    use crate::category::tests::{bind_project, connection};
    use crate::persistence::category::ledger::OPERATION_TYPE;
    use crate::persistence::tests::{GENERATION, application_database};
    const EFFECTS_SQL: &str = include_str!("../../../../schema/effects.sql");
    let scratch = crate::filesystem::workspace::tests::Scratch::new();
    let database = application_database(&scratch, "app.db", Some(EFFECTS_SQL));
    bind_project(&database);
    let projects = scratch.subdir("projects");
    let composition = Arc::new(
        crate::recovery::job::Composition::open(&database, GENERATION, &projects, &scratch.subdir("native"), "projects").unwrap(),
    );
    let limits = Limits { specification_bytes: 1 << 20, affected_paths: 100, ..Limits::QUALIFICATION };
    let mut capacities = crate::jobs::capacities(&limits);
    for (resource, capacity) in [
        (Resource::Authentication, Capacity { total: Need::new(allocation::UNITS, 16 * 64 * MIB), protected: Need::new(allocation::PROTECTED_UNITS, 2 * MIB) }),
        (Resource::CredentialComputations, Capacity { total: Need::new(2, 4 * 96 * MIB), protected: Need::default() }),
        (Resource::AuthenticationSettlement, Capacity { total: Need::new(allocation::UNITS, 4 * MIB), protected: Need::new(allocation::PROTECTED_UNITS, 64 * 1024) }),
    ] {
        capacities = capacities.with(resource, capacity);
    }
    let engine = Engine::with_capacities(limits, Arc::new(Instant::now), capacities).unwrap();
    engine.start_writer(&database, GENERATION).unwrap();
    let reads = crate::reads::Reads::start(&database, GENERATION, Arc::clone(engine.resources())).unwrap();
    let harness = Harness::new(true);
    let owner = harness.owner(engine.ledger(), headroom());
    engine.install_authentication(&owner).unwrap();
    let world = World { harness, engine, owner };
    let baseline = world.units();
    let jobs = Jobs {
        engine: &world.engine,
        staging: None,
        codec: None,
        recovery: Some(super::super::super::Recovery { reads: &reads, composition: &composition }),
        gated: true,
        retires: false,
    };
    let now = i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap();
    let deadline = now + 86_400_000;
    let issue = |operation: &str, owner_key: &str| {
        connection(&database)
            .execute(
                "INSERT INTO creation_operations
                     (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'issued', ?6, ?7, ?6)",
                rusqlite::params![operation, GENERATION, owner_key, OPERATION_TYPE, SCOPE, now - 1000, deadline],
            )
            .unwrap();
    };
    let state = |operation: &str| -> String {
        connection(&database).query_row("SELECT state FROM creation_operations WHERE operation_id = ?1", [operation], |row| row.get(0)).unwrap()
    };
    // Beyond one frame by itself: 40,000 two-byte characters.
    let long: String = "é".repeat(40_000);
    assert!(long.len() > MAX_MESSAGE_BYTES);
    let grant = crate::category::management::grant(7);
    let (code, _, diagnostics) = session_with(&jobs, |peer| {
        let issued = peer.complete("login", json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) }));
        let token = issued["token"].as_str().unwrap().to_owned();
        let csrf = peer.complete("lookup", json!({ "token": inline(&units(&token)) }))["csrf_token"].as_str().unwrap().to_owned();
        let write = || evidence(&token, "", &csrf);
        let mut submission = 0;
        // Submits a catalogue job under its own authority and delivers
        // `specification` in pages, the last (`proceed: true`) under an
        // authorization of `name`; the last page's reply.
        let mut create = |peer: &mut Peer, operation: &str, name: &str, intent_name: &str, slug: &str| -> Value {
            submission += 1;
            let mut members = for_submit(submission);
            members["target_kind"] = json!(crate::category::management::KIND);
            members["target_project"] = json!(grant);
            let (_, authority) = peer.authorize(members, write());
            let mut request = json!({ "type": "job_submit", "submission": submission, "job": { "kind": crate::category::management::KIND, "project": grant } });
            request["authority"] = authority.auth_id.into();
            request["authority_owner"] = authority.owner.clone().into();
            let accepted = peer.call(request);
            assert_eq!(accepted["type"], "job", "{accepted}");
            peer.release(&authority, "consumed");
            let job = accepted["job_id"].as_u64().unwrap();
            let job_owner = accepted["owner"].as_str().unwrap().to_owned();
            let (operator, ticket) = operator_ticket(operation, GENERATION, deadline);
            let specification = json!({
                "project": 7,
                "operation": "create_disabled",
                "claims": {
                    "operation_id": operation, "generation": GENERATION, "owner_key": operator,
                    "operation_type": OPERATION_TYPE, "target_scope": SCOPE, "admission_deadline": deadline, "capability": "deliver",
                },
                "fingerprint": { "version": 1, "digest": intent_fingerprint(intent_name, slug) },
                "intent": { "display_name": intent_name, "directory_slug": slug },
            })
            .to_string();
            // The authority for the accepting page: its intent paged.
            let held = Held::of(&peer.call({
                let mut begin = json!({ "type": "auth_begin", "operation": "authorize", "inputs": creation_inputs(write(), &ticket, &units(name), slug) });
                begin["action"] = json!("job_proceed");
                begin["target_job"] = json!(job);
                begin
            }));
            peer.pages(&held, "display_name", &units(name), PAGE);
            let authorized = peer.result(&held);
            assert_eq!((authorized["outcome"].as_str(), authorized["creation"].as_bool()), (Some("authorized"), Some(true)), "{authorized}");
            let gate = crate::archive::tests::waiting_token(&world.engine, job);
            let mut offset = 0;
            let mut last = Value::Null;
            let mut rest = specification.as_str();
            while !rest.is_empty() {
                let mut cut = rest.len().min(30_000);
                while !rest.is_char_boundary(cut) {
                    cut -= 1;
                }
                let (page, after) = rest.split_at(cut);
                let mut proceed = json!({ "type": "job_proceed", "job_id": job, "owner": job_owner, "token": gate, "offset": offset, "data": page });
                if offset == 0 {
                    proceed["specification"] = json!({ "bytes": specification.len(), "paths": 0 });
                }
                if after.is_empty() {
                    proceed["proceed"] = json!(true);
                    proceed["authority"] = held.auth_id.into();
                    proceed["authority_owner"] = held.owner.clone().into();
                }
                last = peer.call(proceed);
                assert_eq!(last["type"], "job", "{last}");
                offset += page.len();
                rest = after;
            }
            peer.release(&held, "consumed");
            wait_for("the catalogue job ends", || {
                world.engine.status(job).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
            });
            last
        };
        let (operator, _) = operator_ticket("00000000000000000000000000000001", GENERATION, deadline);
        // Authoritative acceptance of an exact keyed creation.
        let short = "11111111111111111111111111111111";
        issue(short, &operator);
        create(peer, short, "Extra", "Extra", "extra");
        assert_eq!(state(short), "committed");
        // Beyond one frame: accepted as bound, then decided by the category
        // rules themselves, never by the transport.
        let beyond = "22222222222222222222222222222222";
        issue(beyond, &operator);
        create(peer, beyond, &long, &long, "beyond");
        assert!(["committed", "rejected"].contains(&state(beyond).as_str()), "decided: {}", state(beyond));
        // Another intent than the one authorized: refused at acceptance.
        let other = "33333333333333333333333333333333";
        issue(other, &operator);
        create(peer, other, &long, "Other", "other");
        assert_eq!(state(other), "issued", "nothing admitted");
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || world.units() == baseline);
    drop(reads);
    world.finish();
}

mod abandonment;
mod assets;
mod backup;
mod catalogue;
mod creations;
mod helper;
mod issuance;
mod notes;
mod notifications;
mod observations;
mod publications;
mod ownership;
mod projects;
mod scans;
mod settings;
mod transfer;
