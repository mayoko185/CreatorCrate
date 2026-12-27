//! Through the actual transport, acceptance boundary, engine, write owner,
//! application ledger and authentication owner: original and recovery
//! creation-ticket issuance, its CSRF, its delivery to the job's owner alone,
//! and its signing within the reservation it was accepted with.

use std::path::PathBuf;

use super::*;
use crate::authentication::owner::Sizing;
use crate::authentication::security::{Capability, CreationOwner, Security, TicketIdentity};
use crate::authentication::service::ticket::TicketRequest;
use crate::jobs::resources::{Class as LedgerClass, Ledger as ResourceLedger, Reservation};
use crate::persistence::Store;
use crate::persistence::tests::{GENERATION, application_database};

/// The fixture operator's owner key and its ticket of the given row.
pub(super) fn expected(kind: &str, scope: &str, operation: &str, generation: &str, deadline: i64, capability: Capability) -> (String, String) {
    let keys = Security::derive_uncovered(crate::authentication::service_tests::PEPPER).unwrap();
    let session = crate::authentication::service::ResolvedSession::fixture(USERNAME, "unused");
    let owner = keys.creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    let identity = TicketIdentity::new(generation, operation, kind, scope, deadline).unwrap();
    (owner.as_str().to_owned(), keys.creation_ticket(&owner, &identity, capability).as_str().to_owned())
}

struct Ledger {
    scratch: crate::filesystem::workspace::tests::Scratch,
    database: PathBuf,
}

impl Ledger {
    fn conn(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.database).unwrap()
    }

    fn row(&self, operation: &str) -> Option<(String, String, String, String, i64, Option<String>)> {
        use rusqlite::OptionalExtension as _;
        self.conn()
            .query_row(
                "SELECT state, owner_key, operation_type, target_scope, admission_deadline, payload_fingerprint
                 FROM creation_operations WHERE operation_id = ?1",
                [operation],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()
            .unwrap()
    }

    /// The row's immutable issue time and admission deadline.
    fn dated(&self, operation: &str) -> (i64, i64) {
        self.conn()
            .query_row(
                "SELECT issued_at, admission_deadline FROM creation_operations WHERE operation_id = ?1",
                [operation],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    }

    fn count(&self) -> i64 {
        self.conn().query_row("SELECT COUNT(*) FROM creation_operations", [], |row| row.get(0)).unwrap()
    }
}

/// The application ledger and its composition, an engine at the production
/// shape of the Authentication dimension whose write owner's store loses the
/// commit confirmations `lost` marks (an actual commit reported as an I/O
/// failure), and the authentication owner installed in it.
pub(super) struct Fixture {
    ledger: Ledger,
    composition: Arc<crate::recovery::job::Composition>,
    reads: crate::reads::Reads,
    pub(super) world: World,
}

pub(super) fn fixture(lost: &[bool]) -> Fixture {
    let scratch = crate::filesystem::workspace::tests::Scratch::new();
    let database = application_database(&scratch, "app.db", Some(include_str!("../../../../../schema/effects.sql")));
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute_batch(
            "INSERT INTO projects (id, title, slug, status, project_type) VALUES (7, 'p', 'p', 'tbd', 'images');
             INSERT INTO books (id, title, sort_order) VALUES (3, 'b', 0);",
        )
        .unwrap();
    let ledger = Ledger { scratch, database };
    let composition = Arc::new(
        crate::recovery::job::Composition::open(&ledger.database, GENERATION, &ledger.scratch.subdir("projects"), &ledger.scratch.subdir("native"), "projects")
            .unwrap()
            .with_backups(crate::backup::Managed::new(&ledger.scratch.path, &ledger.database, 0)),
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
    if lost.is_empty() {
        engine.start_writer(&ledger.database, GENERATION).unwrap();
    } else {
        let mut store = Store::open_expecting(&ledger.database, GENERATION).unwrap();
        store.lose_confirmations(lost);
        engine.start_writer_with(store).unwrap();
    }
    let reads = crate::reads::Reads::start(&ledger.database, GENERATION, Arc::clone(engine.resources())).unwrap();
    let harness = Harness::new(true);
    let owner = harness.owner(engine.ledger(), headroom());
    engine.install_authentication(&owner).unwrap();
    Fixture { ledger, composition, reads, world: World { harness, engine, owner } }
}

impl Fixture {
    /// A connection of the application to its database.
    pub(super) fn application(&self) -> rusqlite::Connection {
        self.ledger.conn()
    }

    pub(super) fn backups(&self) -> &Arc<crate::backup::Managed> {
        self.composition.backups().unwrap()
    }

    pub(super) fn jobs(&self) -> Jobs<'_> {
        Jobs {
            engine: &self.world.engine,
            staging: None,
            codec: None,
            recovery: Some(super::super::super::super::Recovery { reads: &self.reads, composition: &self.composition }),
            gated: true,
            retires: false,
        }
    }

    fn structures(&self) -> u64 {
        self.world.engine.ledger().in_use(Resource::Structures).bytes
    }

    pub(super) fn finish(self) {
        let Fixture { ledger, composition, reads, world } = self;
        drop(reads);
        world.finish();
        drop((composition, ledger));
    }
}

/// Holds, as other ordinary work would, every ordinary Authentication unit
/// but one (with `units`) and every byte but `bytes` (with `Some`), each
/// probed against the ledger itself.
fn saturate(ledger: &Arc<ResourceLedger>, units: bool, bytes: Option<u64>) -> Vec<Reservation> {
    let ordinary = LedgerClass::Ordinary;
    let reserve = |need: Need| ledger.reserve(ordinary, &[(Resource::Authentication, need)]);
    let mut held = Vec::new();
    if units {
        while let Ok(unit) = reserve(Need::new(1, 0)) {
            held.push(unit);
        }
        held.pop();
    }
    if let Some(leave) = bytes {
        let fits = |bytes: u64| ledger.check(ordinary, &[(Resource::Authentication, Need::new(0, bytes))]).is_ok();
        let (mut low, mut high) = (0u64, ledger.capacities().get(Resource::Authentication).total.bytes);
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if fits(mid) { low = mid } else { high = mid - 1 }
        }
        assert!(low >= leave, "room for {leave} bytes: {low}");
        if low > leave {
            held.push(reserve(Need::new(0, low - leave)).unwrap());
        }
    }
    held
}

impl Peer {
    /// Logs the fixture operator in: its session token and CSRF token.
    pub(super) fn operator(&mut self) -> (String, String) {
        let login = json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) });
        let token = self.complete("login", login)["token"].as_str().unwrap().to_owned();
        let csrf = self.complete("lookup", json!({ "token": inline(&units(&token)) }))["csrf_token"].as_str().unwrap().to_owned();
        (token, csrf)
    }

    /// Authorizes the issuance request `kind` naming `members`; the result
    /// and the held authority.
    pub(super) fn authorize_issuance(&mut self, kind: &str, submission: u64, members: &Value, inputs: Value) -> (Value, Held) {
        let mut target = json!({ "action": kind, "target_submission": submission });
        for (name, value) in members.as_object().unwrap() {
            let name = match name.as_str() {
                "scope" => "target_scope",
                "issuance" => "target_issuance",
                "operation_id" => "target_operation",
                other => other,
            };
            target[name] = value.clone();
        }
        self.authorize(target, inputs)
    }

    /// Sends the issuance request `kind` naming `members` under `held`.
    fn issue_under(&mut self, kind: &str, submission: u64, members: &Value, held: &Held) -> Value {
        let mut request = json!({ "type": kind, "submission": submission, "authority": held.auth_id, "authority_owner": held.owner });
        for (name, value) in members.as_object().unwrap() {
            request[name] = value.clone();
        }
        self.call(request)
    }

    /// Authorizes and sends one issuance request (`kind`) naming `members`;
    /// the authorization's result, the acceptance reply and the authority.
    pub(super) fn issuance(&mut self, kind: &str, submission: u64, members: &Value, inputs: Value) -> (Value, Value, Held) {
        let (authorized, held) = self.authorize_issuance(kind, submission, members, inputs);
        let accepted = self.issue_under(kind, submission, members, &held);
        (authorized, accepted, held)
    }

    /// Waits for an accepted issuance job to end.
    pub(super) fn ended(engine: &Engine, accepted: &Value) -> u64 {
        assert_eq!(accepted["type"], "job", "{accepted}");
        let job = accepted["job_id"].as_u64().unwrap();
        wait_for("the issuance ends", || {
            engine.status(job).is_ok_and(|job| !matches!(job.state, crate::jobs::JobState::Queued | crate::jobs::JobState::Running))
        });
        job
    }

    /// Waits for an accepted issuance job, reads its retained result as its
    /// delivery owner and releases it.
    pub(super) fn delivered(&mut self, engine: &Engine, accepted: &Value) -> Value {
        let job = Peer::ended(engine, accepted);
        let owner = accepted["owner"].as_str().unwrap().to_owned();
        let status = self.call(json!({ "type": "job_query", "job_id": job, "owner": owner }));
        let result = status["result"]["creation_ticket"].clone();
        assert!(result.is_object(), "{status}");
        let released = self.call(json!({ "type": "job_release", "job_id": job, "owner": owner }));
        assert_ne!(released["type"], "error", "{released}");
        result
    }

    /// Once the accepted issuance ended, nothing but its own exact live
    /// delivery owner reads, transitions or releases it. Without authority,
    /// a missing, fabricated or other job's owner admits no read and no
    /// release; an otherwise valid `job_query` or `job_cancel` authority of
    /// `token`'s session is no delivery owner. None of the refusals carries a
    /// result; its status, read by its owner, carries none either.
    fn withheld(&mut self, engine: &Engine, accepted: &Value, other: &Value, token: &str, csrf: &str) {
        let job = Peer::ended(engine, accepted);
        let own = accepted["owner"].as_str().unwrap();
        let foreign = other["owner"].as_str().unwrap();
        assert_ne!(own, foreign);
        let fabricated = "987654321987";
        let refused = |reply: &Value| {
            assert_eq!(reply["type"], "error", "{reply}");
            assert!(reply.get("result").is_none() && !reply.to_string().contains("\"ticket\""), "{reply}");
            reply["code"].as_str().unwrap().to_owned()
        };
        let addressed = |kind: &str, owner: Option<&str>| {
            let mut request = json!({ "type": kind, "job_id": job });
            if let Some(owner) = owner {
                request["owner"] = owner.into();
            }
            request
        };
        for owner in [None, Some(fabricated), Some(foreign)] {
            assert_eq!(refused(&self.call(addressed("job_query", owner))), "authority_required", "{owner:?}");
        }
        for (owner, code) in [(None, "owner_required"), (Some(fabricated), "owner_unknown"), (Some(foreign), "owner_mismatch")] {
            assert_eq!(refused(&self.call(addressed("job_release", owner))), code, "{owner:?}");
        }
        for (kind, owner, code) in [("job_query", None, "owner_required"), ("job_query", Some(foreign), "owner_mismatch"), ("job_cancel", None, "owner_required")] {
            let (authorized, held) = self.authorize(for_job(kind, job), evidence(token, "", csrf));
            assert_eq!(authorized["outcome"], "authorized", "{authorized}");
            let mut request = addressed(kind, owner);
            request["authority"] = held.auth_id.into();
            request["authority_owner"] = held.owner.clone().into();
            assert_eq!(refused(&self.call(request)), code, "{kind} {owner:?}: an ordinary authority is no delivery owner");
            self.release(&held, "consumed");
        }
        let status = self.call(json!({ "type": "job_status", "job_id": job, "owner": own }));
        assert_eq!(status["type"], "job_status", "{status}");
        assert!(!status.to_string().contains("\"ticket\""), "{status}");
    }
}

#[test]
fn creation_tickets_are_issued_from_the_committed_ledger_row_under_current_authority() {
    let fx = fixture(&[]);
    let ledger = &fx.ledger;
    let world = &fx.world;
    let baseline = world.units();
    let structures = fx.structures();
    let jobs = fx.jobs();
    let (code, _, diagnostics) = session_with(&jobs, |peer| {
        let login = || json!({ "username": inline(&units(USERNAME)), "password": inline(&units(PASSWORD)) });
        let (token, csrf) = peer.operator();
        let mut submission = 0;
        let mut next = || {
            submission += 1;
            submission
        };
        let tags = json!({ "operation_type": "settings.tag.create", "scope": "tags", "issuance": "ordinary" });
        let recover = |id: &str| json!({ "operation_type": "settings.tag.create", "scope": "tags", "operation_id": id });

        // Original issuance, state-changing: its own CSRF, derived owner,
        // current generation, exact committed row, ticket only after commit.
        let (authorized, accepted, held) = peer.issuance("creation_issue", next(), &tags, evidence(&token, "", &csrf));
        assert_eq!(authorized["outcome"], "authorized", "{authorized}");
        peer.release(&held, "consumed");
        let issued = peer.delivered(&world.engine, &accepted);
        assert_eq!((issued["disposition"].as_str(), issued["capability"].as_str()), (Some("issued"), Some("deliver")), "{issued}");
        let operation = issued["operation_id"].as_str().unwrap().to_owned();
        let deadline = issued["admission_deadline"].as_i64().unwrap();
        assert_eq!(issued["generation"], GENERATION);
        assert_eq!(deadline - issued["issued_at"].as_i64().unwrap(), crate::persistence::issuance::ADMISSION_WINDOW_MS);
        let (operator, ticket) = expected("settings.tag.create", "tags", &operation, GENERATION, deadline, Capability::Deliver);
        assert_eq!(issued["ticket"].as_str(), Some(ticket.as_str()), "byte-compatible cco1 of the committed row");
        assert_eq!(ledger.row(&operation), Some(("issued".into(), operator.clone(), "settings.tag.create".into(), "tags".into(), deadline, None)));
        assert!(!issued.to_string().contains(&operator), "no owner key is reported");

        // Every original issuance, a native form's preparation included,
        // needs its own verified CSRF: refused without it and with another
        // token, nothing written; issued with it.
        let count = ledger.count();
        let wrong = "0".repeat(csrf.len());
        for kind in ["creation_issue", "creation_prepare"] {
            for presented in ["", wrong.as_str()] {
                let (denied, accepted, held) = peer.issuance(kind, next(), &tags, evidence(&token, "", presented));
                assert_eq!(denied["code"], "csrf_invalid", "{kind}: {denied}");
                assert_eq!(accepted["type"], "error", "{kind}: {accepted}");
                peer.release(&held, "consumed");
            }
        }
        assert_eq!(ledger.count(), count, "no refused issuance wrote anything");
        let (_, accepted, held) = peer.issuance("creation_prepare", next(), &tags, evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        let prepared = peer.delivered(&world.engine, &accepted);
        assert_eq!((prepared["disposition"].as_str(), prepared["capability"].as_str()), (Some("issued"), Some("deliver")), "{prepared}");
        assert_eq!(ledger.count(), count + 1);

        // A retained ticket, deliver-capable or verification-only, is
        // its job's exact live delivery owner's alone.
        let (_, original, held) = peer.issuance("creation_issue", next(), &tags, evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        let (_, recovering, held) = peer.issuance("creation_recover", next(), &recover(&operation), evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        peer.withheld(&world.engine, &original, &recovering, &token, &csrf);
        peer.withheld(&world.engine, &recovering, &original, &token, &csrf);
        // Another session: neither the job nor its owner is its own.
        let (job, owner) = (original["job_id"].as_u64().unwrap(), original["owner"].as_str().unwrap().to_owned());
        let (stranger, _, stranger_diagnostics) = session_with(&jobs, |stranger| {
            for (request, code) in [
                (json!({ "type": "job_query", "job_id": job, "owner": owner }), "authority_required"),
                (json!({ "type": "job_query", "job_id": job }), "authority_required"),
                (json!({ "type": "job_release", "job_id": job, "owner": owner }), "owner_unknown"),
                (json!({ "type": "job_release", "job_id": job }), "owner_required"),
            ] {
                let reply = stranger.call(request);
                assert_eq!(error(&reply), code, "{reply}");
                assert!(reply.get("result").is_none(), "{reply}");
            }
        });
        assert_eq!(stranger, 0, "{stranger_diagnostics}");
        let delivered = peer.delivered(&world.engine, &original);
        assert_eq!((delivered["disposition"].as_str(), delivered["capability"].as_str()), (Some("issued"), Some("deliver")), "{delivered}");
        let delivered = peer.delivered(&world.engine, &recovering);
        assert_eq!((delivered["disposition"].as_str(), delivered["capability"].as_str()), (Some("issued"), Some("verify")), "{delivered}");
        // A released job and its owner deliver nothing more.
        let reply = peer.call(json!({ "type": "job_query", "job_id": job, "owner": owner }));
        assert!(reply["type"] == "error" && reply.get("result").is_none(), "{reply}");

        // An authorization admits only its own action and target.
        let count = ledger.count();
        let mut target = json!({ "action": "creation_issue", "target_submission": next(), "operation_type": "settings.tag.create", "target_scope": "tags", "target_issuance": "ordinary" });
        let (_, held) = peer.authorize(target.clone(), evidence(&token, "", &csrf));
        let as_prepare = json!({ "type": "creation_prepare", "submission": target["target_submission"], "operation_type": "settings.tag.create", "scope": "tags", "issuance": "ordinary", "authority": held.auth_id, "authority_owner": held.owner });
        assert_eq!(error(&peer.call(as_prepare)), "authority_mismatch");
        peer.release(&held, "consumed");
        target["target_submission"] = json!(next());
        let (_, held) = peer.authorize(target.clone(), evidence(&token, "", &csrf));
        let other_scope = json!({ "type": "creation_issue", "submission": target["target_submission"], "operation_type": "settings.tag.create", "scope": "asset-category-defaults", "issuance": "ordinary", "authority": held.auth_id, "authority_owner": held.owner });
        assert_eq!(error(&peer.call(other_scope)), "authority_mismatch");
        peer.release(&held, "consumed");
        let foreign = next();
        let (_, held) = peer.authorize(for_submit(foreign), evidence(&token, "", &csrf));
        let as_issue = json!({ "type": "creation_issue", "submission": foreign, "operation_type": "settings.tag.create", "scope": "tags", "issuance": "ordinary", "authority": held.auth_id, "authority_owner": held.owner });
        assert_eq!(error(&peer.call(as_issue)), "authority_mismatch", "no other authority issues");
        peer.release(&held, "consumed");
        assert_eq!(ledger.count(), count, "nothing issued by a mismatched authority");

        // What a request names is refused before acceptance.
        for (members, code) in [
            (json!({ "operation_type": "notes.unknown.create", "scope": "books", "issuance": "ordinary" }), "unsupported_type"),
            (json!({ "operation_type": "settings.tag.create", "scope": "tag", "issuance": "ordinary" }), "invalid_scope"),
        ] {
            let (_, accepted, held) = peer.issuance("creation_issue", next(), &members, evidence(&token, "", &csrf));
            peer.release(&held, "consumed");
            assert_eq!(error(&accepted), code);
        }
        let missing = json!({ "operation_type": "notes.page.create", "scope": "book:99", "issuance": "ordinary" });
        let (_, accepted, held) = peer.issuance("creation_prepare", next(), &missing, evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        assert_eq!(peer.delivered(&world.engine, &accepted)["disposition"], "scope-not-found");
        assert_eq!(ledger.count(), count);

        // Exclusive preparation: the type's policy fences a second
        // preparation while the first is unused, nothing written.
        let page = json!({ "operation_type": "notes.page.create", "scope": "book:3", "issuance": "ordinary" });
        let (_, accepted, held) = peer.issuance("creation_prepare", next(), &page, evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        let first = peer.delivered(&world.engine, &accepted);
        assert_eq!(first["disposition"], "issued");
        let (_, accepted, held) = peer.issuance("creation_prepare", next(), &page, evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        let fenced = peer.delivered(&world.engine, &accepted);
        assert_eq!((fenced["disposition"].as_str(), fenced["counts"]["unused"].as_i64(), fenced["ticket"].as_str()), (Some("unresolved"), Some(1), None));
        assert_eq!(ledger.count(), count + 1);
        // Concurrent exclusive preparations of another scope: exactly one issued.
        ledger.conn().execute("INSERT INTO chapters (id, book_id, title, sort_order) VALUES (5, 3, 'c', 0)", []).unwrap();
        let chapter = json!({ "operation_type": "notes.page.create", "scope": "chapter:5", "issuance": "exclusive" });
        let racing: Vec<_> = (0..3)
            .map(|_| {
                let (_, accepted, held) = peer.issuance("creation_prepare", next(), &chapter, evidence(&token, "", &csrf));
                peer.release(&held, "consumed");
                accepted
            })
            .collect();
        let outcomes: Vec<String> = racing.iter().map(|accepted| peer.delivered(&world.engine, accepted)["disposition"].as_str().unwrap().to_owned()).collect();
        assert_eq!(outcomes.iter().filter(|d| *d == "issued").count(), 1, "{outcomes:?}");
        assert_eq!(outcomes.iter().filter(|d| *d == "unresolved").count(), 2, "{outcomes:?}");

        // Recovery of the owner's issued row: a verification-only ticket
        // of the same immutable identity; resume does not take it over.
        let (_, accepted, held) = peer.issuance("creation_recover", next(), &recover(&operation), evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        let recovered = peer.delivered(&world.engine, &accepted);
        let (_, recovery_ticket) = expected("settings.tag.create", "tags", &operation, GENERATION, deadline, Capability::Verify);
        assert_eq!((recovered["disposition"].as_str(), recovered["capability"].as_str()), (Some("issued"), Some("verify")), "{recovered}");
        assert_eq!(recovered["ticket"].as_str(), Some(recovery_ticket.as_str()));
        assert_ne!(recovered["ticket"], issued["ticket"], "never the deliver-capable original");
        // Resume: read-only, without CSRF, never an original ticket and
        // never a row.
        let count = ledger.count();
        let (_, accepted, held) = peer.issuance("creation_resume", next(), &recover(&operation), evidence(&token, "", ""));
        peer.release(&held, "consumed");
        let resumed = peer.delivered(&world.engine, &accepted);
        assert_eq!((resumed["unverifiable"].as_bool(), resumed["ticket"].as_str()), (Some(true), None), "{resumed}");
        // An accepted row after its admission deadline: resumable, its
        // fingerprint and deadline unchanged. Another owner's row and a
        // missing one: concealed alike.
        let late = "cd".repeat(16);
        let foreign_row = "ef".repeat(16);
        let at = crate::persistence::now_ms();
        let other_owner = "2".repeat(64);
        for (id, owner_key) in [(late.as_str(), operator.as_str()), (foreign_row.as_str(), other_owner.as_str())] {
            ledger
                .conn()
                .execute(
                    "INSERT INTO creation_operations
                         (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
                     VALUES (?1, ?2, ?3, 'settings.tag.create', 'tags', 'issued', ?4, ?5, ?4)",
                    rusqlite::params![id, GENERATION, owner_key, at - 2000, at - 1000],
                )
                .unwrap();
        }
        ledger
            .conn()
            .execute(
                "UPDATE creation_operations SET state = 'accepted', fingerprint_version = 1, payload_fingerprint = ?2,
                     accepted_at = issued_at, updated_at = issued_at WHERE operation_id = ?1",
                rusqlite::params![late, "f".repeat(64)],
            )
            .unwrap();
        let (_, accepted, held) = peer.issuance("creation_resume", next(), &recover(&late), evidence(&token, "", ""));
        peer.release(&held, "consumed");
        let resumed = peer.delivered(&world.engine, &accepted);
        assert_eq!((resumed["disposition"].as_str(), resumed["capability"].as_str()), (Some("accepted"), Some("verify")), "{resumed}");
        let (_, late_ticket) = expected("settings.tag.create", "tags", &late, GENERATION, at - 1000, Capability::Verify);
        assert_eq!(resumed["ticket"].as_str(), Some(late_ticket.as_str()), "the row's own deadline");
        let row = ledger.row(&late).unwrap();
        assert_eq!((row.0.as_str(), row.4, row.5), ("accepted", at - 1000, Some("f".repeat(64))), "nothing rebound or extended");
        assert_eq!(ledger.count(), count + 2, "resume inserted nothing (the two rows are the fixture's)");
        let unknown = "ab".repeat(16);
        for id in [foreign_row.as_str(), unknown.as_str()] {
            let (_, accepted, held) = peer.issuance("creation_recover", next(), &recover(id), evidence(&token, "", &csrf));
            peer.release(&held, "consumed");
            let concealed = peer.delivered(&world.engine, &accepted);
            assert_eq!((concealed["disposition"].as_str(), concealed["ticket"].as_str()), (Some("not-found"), None));
        }
        let before = ledger.count();

        // Revocation before acceptance refuses; after acceptance the
        // accepted issuance still delivers.
        let mut target = json!({ "action": "creation_issue", "target_submission": next(), "operation_type": "settings.tag.create", "target_scope": "tags", "target_issuance": "ordinary" });
        let (_, stale) = peer.authorize(target.clone(), evidence(&token, "", &csrf));
        assert_eq!(peer.complete("logout", json!({ "token": inline(&units(&token)) }))["outcome"], "logged_out");
        let refused = json!({ "type": "creation_issue", "submission": target["target_submission"], "operation_type": "settings.tag.create", "scope": "tags", "issuance": "ordinary", "authority": stale.auth_id, "authority_owner": stale.owner });
        assert_eq!(error(&peer.call(refused)), "authority_stale");
        peer.release(&stale, "consumed");
        assert_eq!(ledger.count(), before);
        let token = peer.complete("login", login())["token"].as_str().unwrap().to_owned();
        let csrf = peer.complete("lookup", json!({ "token": inline(&units(&token)) }))["csrf_token"].as_str().unwrap().to_owned();
        target["target_submission"] = json!(next());
        let (_, held) = peer.authorize(target.clone(), evidence(&token, "", &csrf));
        let request = json!({ "type": "creation_issue", "submission": target["target_submission"], "operation_type": "settings.tag.create", "scope": "tags", "issuance": "ordinary", "authority": held.auth_id, "authority_owner": held.owner });
        let accepted = peer.call(request);
        assert_eq!(peer.complete("logout", json!({ "token": inline(&units(&token)) }))["outcome"], "logged_out");
        peer.release(&held, "consumed");
        assert_eq!(peer.delivered(&world.engine, &accepted)["disposition"], "issued", "accepted before the logout");

        // An accepted issuance whose result is never read: settled by the
        // session's end, its committed row kept.
        let token = peer.complete("login", login())["token"].as_str().unwrap().to_owned();
        let csrf = peer.complete("lookup", json!({ "token": inline(&units(&token)) }))["csrf_token"].as_str().unwrap().to_owned();
        let (_, accepted, held) = peer.issuance("creation_issue", next(), &tags, evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        assert_eq!(accepted["type"], "job");
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || world.units() == baseline);
    wait_for("every structure returned", || fx.structures() == structures);
    drop(jobs);
    fx.finish();
}

/// An accepted issuance holds its signing's complete reservation from
/// before its acceptance until it ends. With every other ordinary
/// Authentication unit, every other byte, or both held by other work, it
/// commits and signs, reserving nothing more. A request whose reservation
/// does not fit is refused before acceptance, retryably, nothing written.
#[test]
fn an_accepted_issuance_signs_within_the_reservation_it_was_accepted_with() {
    let fx = fixture(&[]);
    let resources = fx.world.engine.ledger();
    let baseline = fx.world.units();
    let structures = fx.structures();
    let need = Sizing::ticket(TicketRequest::declared_bytes("tags")).held_bytes().unwrap();
    let jobs = fx.jobs();
    let (code, _, diagnostics) = session_with(&jobs, |peer| {
        let (token, csrf) = peer.operator();
        let tags = json!({ "operation_type": "settings.tag.create", "scope": "tags", "issuance": "ordinary" });
        // Short of its signing reservation by one byte: refused, retryably.
        let (_, held) = peer.authorize_issuance("creation_issue", 1, &tags, evidence(&token, "", &csrf));
        let holdings = saturate(&resources, false, Some(need - 1));
        assert_eq!(error(&peer.issue_under("creation_issue", 1, &tags, &held)), "authentication_busy");
        drop(holdings);
        peer.release(&held, "consumed");
        assert_eq!(fx.ledger.count(), 0, "nothing accepted, nothing written");
        for (submission, (units, bytes)) in [(2, (true, false)), (3, (false, true)), (4, (true, true))] {
            let (_, held) = peer.authorize_issuance("creation_issue", submission, &tags, evidence(&token, "", &csrf));
            let holdings = saturate(&resources, units, bytes.then_some(need));
            let accepted = peer.issue_under("creation_issue", submission, &tags, &held);
            assert_eq!(accepted["type"], "job", "{accepted}");
            // Accepted with the last of it: nothing ordinary is left for any
            // fresh reservation while it commits and signs.
            let fresh = |want: Need| resources.check(LedgerClass::Ordinary, &[(Resource::Authentication, want)]).is_err();
            assert!(!units || fresh(Need::new(1, 0)), "every unit held");
            assert!(!bytes || fresh(Need::new(0, 1)), "every byte held");
            let issued = peer.delivered(&fx.world.engine, &accepted);
            assert_eq!((issued["disposition"].as_str(), issued["capability"].as_str()), (Some("issued"), Some("deliver")), "{units} {bytes}: {issued}");
            let operation = issued["operation_id"].as_str().unwrap();
            let deadline = issued["admission_deadline"].as_i64().unwrap();
            let (_, ticket) = expected("settings.tag.create", "tags", operation, GENERATION, deadline, Capability::Deliver);
            assert_eq!(issued["ticket"].as_str(), Some(ticket.as_str()));
            drop(holdings);
            peer.release(&held, "consumed");
        }
        assert_eq!(fx.ledger.count(), 3);
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || fx.world.units() == baseline);
    wait_for("every structure returned", || fx.structures() == structures);
    drop(jobs);
    fx.finish();
}

/// A genuine signing failure after commitment (the pepper's read
/// reports an unknown outcome) is reported committed-unsigned; the
/// committed row keeps its exact identity and recovery still issues its
/// verification ticket.
#[test]
fn a_signing_failure_after_commitment_keeps_the_committed_row_recoverable() {
    let fx = fixture(&[]);
    let baseline = fx.world.units();
    let jobs = fx.jobs();
    let (code, _, diagnostics) = session_with(&jobs, |peer| {
        let (token, csrf) = peer.operator();
        let tags = json!({ "operation_type": "settings.tag.create", "scope": "tags", "issuance": "ordinary" });
        let (_, held) = peer.authorize_issuance("creation_issue", 1, &tags, evidence(&token, "", &csrf));
        fx.world.owner.on_thread(Box::new(|| storage_fault::arm(storage_fault::Fault::CommitUnconfirmed)));
        let accepted = peer.issue_under("creation_issue", 1, &tags, &held);
        let unsigned = peer.delivered(&fx.world.engine, &accepted);
        peer.release(&held, "consumed");
        assert_eq!(
            (unsigned["disposition"].as_str(), unsigned["ticket"].as_str(), unsigned["capability"].as_str()),
            (Some("committed-unsigned"), None, None),
            "{unsigned}"
        );
        assert!(unsigned["failure"].as_str().unwrap().starts_with("signing failed"), "{unsigned}");
        let operation = unsigned["operation_id"].as_str().unwrap().to_owned();
        let deadline = unsigned["admission_deadline"].as_i64().unwrap();
        let row = fx.ledger.row(&operation).unwrap();
        assert_eq!((row.0.as_str(), row.2.as_str(), row.3.as_str(), row.4), ("issued", "settings.tag.create", "tags", deadline));
        assert_eq!(fx.ledger.dated(&operation), (unsigned["issued_at"].as_i64().unwrap(), deadline), "never re-dated");
        assert_eq!(fx.ledger.count(), 1);
        let recover = json!({ "operation_type": "settings.tag.create", "scope": "tags", "operation_id": operation });
        let (_, accepted, held) = peer.issuance("creation_recover", 2, &recover, evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        let recovered = peer.delivered(&fx.world.engine, &accepted);
        let (_, ticket) = expected("settings.tag.create", "tags", &operation, GENERATION, deadline, Capability::Verify);
        assert_eq!((recovered["disposition"].as_str(), recovered["ticket"].as_str()), (Some("issued"), Some(ticket.as_str())), "{recovered}");
        assert_eq!(fx.ledger.count(), 1, "recovery wrote nothing");
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || fx.world.units() == baseline);
    drop(jobs);
    fx.finish();
}

/// An insertion whose commit confirmation is lost is attempted again
/// by the same continuation through the write owner, which recognizes the
/// committed row by its exact identity: one row, never re-dated or
/// replaced, signed and reported reconciled.
#[test]
fn a_lost_issuance_commitment_is_reconciled_by_its_exact_identity() {
    let fx = fixture(&[true]);
    let baseline = fx.world.units();
    let jobs = fx.jobs();
    let (code, _, diagnostics) = session_with(&jobs, |peer| {
        let (token, csrf) = peer.operator();
        let tags = json!({ "operation_type": "settings.tag.create", "scope": "tags", "issuance": "ordinary" });
        let (_, accepted, held) = peer.issuance("creation_issue", 1, &tags, evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        let issued = peer.delivered(&fx.world.engine, &accepted);
        assert_eq!(
            (issued["disposition"].as_str(), issued["reconciled"].as_bool(), issued["capability"].as_str()),
            (Some("issued"), Some(true), Some("deliver")),
            "{issued}"
        );
        let operation = issued["operation_id"].as_str().unwrap();
        let deadline = issued["admission_deadline"].as_i64().unwrap();
        assert_eq!(fx.ledger.count(), 1, "no second insertion");
        assert_eq!(fx.ledger.dated(operation), (issued["issued_at"].as_i64().unwrap(), deadline), "the original identity");
        let (_, ticket) = expected("settings.tag.create", "tags", operation, GENERATION, deadline, Capability::Deliver);
        assert_eq!(issued["ticket"].as_str(), Some(ticket.as_str()));
        let stats = fx.world.engine.writer_stats().unwrap();
        assert!(stats.deferred >= 1 && stats.attempts >= 2, "{stats:?}");
        // Later issuance is unaffected.
        let (_, accepted, held) = peer.issuance("creation_issue", 2, &tags, evidence(&token, "", &csrf));
        peer.release(&held, "consumed");
        let next = peer.delivered(&fx.world.engine, &accepted);
        assert_eq!((next["disposition"].as_str(), next["reconciled"].as_bool()), (Some("issued"), Some(false)), "{next}");
        assert_eq!(fx.ledger.count(), 2);
    });
    assert_eq!(code, 0, "{diagnostics}");
    wait_for("every authentication unit returned", || fx.world.units() == baseline);
    drop(jobs);
    fx.finish();
}

/// An insertion whose commitment stays uncertain until the write
/// owner's drain ends is reported outcome-unknown with its operation id,
/// never a refusal or a failure; the row it may have committed is exactly
/// the original one. The commit's confirmation is lost, and the store the
/// write owner then reopens to reconcile cannot be opened (its file is
/// unreadable to the unprivileged workload), so the request stays held,
/// uncertain, until the drain ends.
#[test]
fn an_unresolved_issuance_commitment_is_reported_outcome_unknown() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = fixture(&[true]);
    let jobs = fx.jobs();
    let mode = |mode: u32| std::fs::set_permissions(&fx.ledger.database, std::fs::Permissions::from_mode(mode)).unwrap();
    let (code, _, diagnostics) = session_with(&jobs, |peer| {
        let (token, csrf) = peer.operator();
        let tags = json!({ "operation_type": "settings.tag.create", "scope": "tags", "issuance": "ordinary" });
        let (_, held) = peer.authorize_issuance("creation_issue", 1, &tags, evidence(&token, "", &csrf));
        // The open store keeps writing; only a reopening is refused.
        mode(0o000);
        let accepted = peer.issue_under("creation_issue", 1, &tags, &held);
        peer.release(&held, "consumed");
        wait_for("the reconciling reopen was refused", || fx.world.engine.writer_stats().is_some_and(|stats| stats.deferred >= 1 && stats.open_deferred >= 1));
        let _retiring = fx.world.engine.retire_by(Instant::now() + Duration::from_millis(200));
        let unknown = peer.delivered(&fx.world.engine, &accepted);
        mode(0o644);
        assert_eq!((unknown["disposition"].as_str(), unknown["ticket"].as_str()), (Some("outcome-unknown"), None), "{unknown}");
        let operation = unknown["operation_id"].as_str().unwrap();
        assert_eq!(fx.ledger.count(), 1, "the lost commit applied exactly once");
        let row = fx.ledger.row(operation).unwrap();
        assert_eq!((row.0.as_str(), row.2.as_str(), row.3.as_str()), ("issued", "settings.tag.create", "tags"));
        let (issued_at, deadline) = fx.ledger.dated(operation);
        assert_eq!(deadline - issued_at, crate::persistence::issuance::ADMISSION_WINDOW_MS);
    });
    assert_eq!(code, 0, "{diagnostics}");
    drop(jobs);
    fx.finish();
}
