//! Irrecoverable-pepper safe loss over real disposable
//! installations, each with a real application database of every
//! `migrations/*.sql` and the native schema: eligibility of version 1 and
//! version 2 with every refusal class unchanged, the separate confirmations
//! and their reference, complete enabled and disabled replacement, the
//! historical ownership, ticket and fingerprint consequences, preservation by
//! default, separately confirmed closure of exactly the bound population in
//! pages with interrupted reconciliation, interruption at every durable
//! boundary with forward-only resumption, uncertain publication, ambiguity,
//! former and new recovery exports across successive replacements, the
//! measured working sets, and the actual worker executable.

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use rusqlite::{Connection, params};

use super::*;
use crate::authentication::credentials::{Verified, Verifier};
use crate::authentication::evidence::Record;
use crate::authentication::layout::EVIDENCE;
use crate::authentication::reconstruction::tests::{
    NEW_PASSWORD, OLD_PASSWORD, OLD_USER, PEPPER, SECRET, Site, hot_journal, own, program, read_until, run_worker, site, text,
    worker, write_master,
};
use crate::authentication::reconstruction::{self as wp7b, Examination as Recovery};
use crate::authentication::recovery::Refusal as MaterialRefusal;
use crate::authentication::recovery::export::Disposition;
use crate::authentication::security::{Capability, CreationOwner, Intent, IntentValue, Security, TicketIdentity, Visitor};
use crate::authentication::service::ResolvedSession;
use crate::authentication::tests::fault::{self as faults, Fault};
use crate::authentication::{Fence, InitialAuthority, ProvisioningAuthority};
use crate::filesystem::workspace::tests::Scratch;
use crate::persistence::pepper_loss::{CLOSED_AFTER_PEPPER_LOSS, CLOSURE_PAGE, WORKING_BYTES};

const EFFECTS_SQL: &str = include_str!("../../../schema/effects.sql");
const GENERATION: &str = crate::persistence::tests::GENERATION;
const EARLIER: &str = "00000000000000000000000000000001";
const OWNER: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const FINGERPRINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CLOSABLE: &str = "notes.book.create";
const PRESERVED: &str = "legacy.unregistered.create";
/// A fixed clock: every unexpired row's deadline lies after it.
const NOW: i64 = 1_900_000_000_000;

fn now() -> i64 {
    NOW
}

/// The application database of `site`, at the configured path.
fn app(site: &Site) -> PathBuf {
    site.root.join("creatorcrate.db")
}

/// A provisioned installation with a real application database: version 2
/// with a verified export `a`, or version 1 without any export.
fn provisioned(version: u8, enabled: bool) -> (Site, Identity) {
    let site = site();
    let identity = if version == 2 {
        site.exported(enabled)
    } else {
        let installation = own(&site.root);
        let hash = crate::authentication::credentials::Hasher::new(text(OLD_PASSWORD)).hash().unwrap();
        let initial = InitialAuthority {
            enabled,
            operator_username: enabled.then(|| OLD_USER.to_owned()),
            password_hash: enabled.then(|| String::from(hash.as_str())),
            session_secret: enabled.then(|| SECRET.to_owned()),
            csrf_pepper: PEPPER.to_owned(),
        };
        let provisioned = installation.provision(ProvisioningAuthority::affirmed(), initial).unwrap();
        assert!(installation.release().is_ok());
        fs::write(site.projects.join("artwork.png"), b"artwork bytes").unwrap();
        provisioned.installation
    };
    let scratch = Scratch::new();
    let built = crate::persistence::tests::application_database(&scratch, "app.db", Some(EFFECTS_SQL));
    let _ = fs::remove_file(app(&site));
    fs::copy(&built, app(&site)).unwrap();
    fs::set_permissions(app(&site), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(site.record().version(), version);
    (site, identity)
}

fn id(n: u64) -> String {
    format!("{n:032x}")
}

/// Inserts one creation operation in `state` through the ledger's own legal
/// transitions.
fn operation(conn: &Connection, id: &str, generation: &str, kind: &str, state: &str, expired: bool) {
    let deadline: i64 = if expired { 1_000_100 } else { 9_000_000_000_000 };
    conn.execute(
        "INSERT INTO creation_operations (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
         VALUES (?1, ?2, ?3, ?4, 'books', 'issued', 1000000, ?5, 1000000)",
        params![id, generation, OWNER, kind, deadline],
    )
    .unwrap();
    if state == "issued" {
        return;
    }
    conn.execute(
        "UPDATE creation_operations SET state = 'accepted', fingerprint_version = 1, payload_fingerprint = ?2, accepted_at = 1000001, updated_at = 1000001 WHERE operation_id = ?1",
        params![id, FINGERPRINT],
    )
    .unwrap();
    let terminal = match state {
        "accepted" => return,
        "committed" => "state = 'committed', resolved_at = 1000002, updated_at = 1000002, result_version = 1, result_refs = '[]'",
        "rejected" => "state = 'rejected', resolved_at = 1000002, updated_at = 1000002, outcome_code = 'BOOK_REFUSED'",
        "closed" => "state = 'closed', resolved_at = 1000002, updated_at = 1000002, outcome_code = 'CLOSED_BY_OWNER'",
        other => panic!("{other}"),
    };
    conn.execute(&format!("UPDATE creation_operations SET {terminal} WHERE operation_id = ?1"), params![id]).unwrap();
}

/// The standard ledger: current-generation issued (2 unexpired, 1 expired),
/// accepted (`closable` closable, 1 of another type), 3 committed, 1 rejected,
/// 1 closed by its owner; an earlier generation's 2 accepted and 1 committed;
/// one outstanding Page Undo receipt and one unsettled native operation.
fn ledger(site: &Site, closable: u64) {
    let mut conn = Connection::open(app(site)).unwrap();
    let tx = conn.transaction().unwrap();
    let mut n = 0;
    let mut next = || {
        n += 1;
        id(n)
    };
    for (generation, kind, state, expired, count) in [
        (GENERATION, CLOSABLE, "issued", false, 2),
        (GENERATION, CLOSABLE, "issued", true, 1),
        (GENERATION, CLOSABLE, "accepted", false, closable),
        (GENERATION, PRESERVED, "accepted", false, 1),
        (GENERATION, CLOSABLE, "committed", false, 3),
        (GENERATION, CLOSABLE, "rejected", false, 1),
        (GENERATION, CLOSABLE, "closed", false, 1),
        (EARLIER, CLOSABLE, "accepted", false, 2),
        (EARLIER, CLOSABLE, "committed", false, 1),
    ] {
        for _ in 0..count {
            operation(&tx, &next(), generation, kind, state, expired);
        }
    }
    tx.execute(
        "INSERT INTO note_deletion_snapshots (id, owner_key, note_id, book_id, created_at, expires_at, snapshot_version, snapshot_json)
         VALUES (?1, ?2, 1, 1, 1000000, 9000000000000, 1, '{}')",
        params!["e".repeat(64), OWNER],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir, phase, created_at, updated_at)
         VALUES (?1, ?2, 'Archive', 7, 'project', 'op-x', 'executing', 1, 1)",
        params!["f".repeat(32), GENERATION],
    )
    .unwrap();
    tx.commit().unwrap();
    conn.close().unwrap();
}

/// Every creation row as `(id, state, outcome, resolved_at, accepted_at,
/// fingerprint, owner)`, and the native operations.
fn rows(site: &Site) -> (Vec<(String, String, Option<String>, Option<i64>, Option<i64>, Option<String>, String)>, Vec<(String, String)>) {
    let conn = Connection::open(app(site)).unwrap();
    let operations = conn
        .prepare("SELECT operation_id, state, outcome_code, resolved_at, accepted_at, payload_fingerprint, owner_key FROM creation_operations ORDER BY operation_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let native = conn
        .prepare("SELECT operation_id, phase FROM native_operations ORDER BY operation_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    conn.close().unwrap();
    (operations, native)
}

/// The installation's objects and the application database's bytes.
fn state(site: &Site) -> (Vec<(String, u32, u64, Vec<u8>)>, Vec<u8>) {
    (site.snapshot(), fs::read(app(site)).unwrap())
}

/// A strictly read-only, immutable connection to the settled application
/// database: no lock, log or shared memory, so it cannot change anything a
/// confirmation reference binds (the ordinary read-write connection of the
/// earlier helpers made a reference taken before it stale).
fn settled_reader(site: &Site) -> Connection {
    let uri = format!("file:{}?mode=ro&immutable=1", app(site).display());
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(uri, flags).unwrap()
}

/// The application database's logical identity, read directly.
fn logical(site: &Site) -> Result<IdentityStanding, crate::persistence::identity::Invalid> {
    let conn = settled_reader(site);
    let standing = crate::persistence::identity::read(&conn).unwrap();
    conn.close().unwrap();
    standing
}

/// Every application table's rows with the logical identity's one entry
/// taken out, and that entry: everything an enrollment must preserve.
fn preserved(site: &Site) -> (Vec<(String, Vec<String>)>, Vec<String>) {
    let conn = settled_reader(site);
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let key = format!("{}|", crate::persistence::identity::IDENTITY_KEY);
    let mut entries = Vec::new();
    let dump = tables
        .into_iter()
        .map(|table| {
            let mut statement = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let width = statement.column_count();
            let mut rows: Vec<String> = statement
                .query_map([], |row| Ok((0..width).map(|index| format!("{:?}", row.get_ref(index).unwrap())).collect::<Vec<_>>().join("|")))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            rows.sort();
            if table == "app_meta" {
                let rendered = format!("Text({:?})|", key.trim_end_matches('|').as_bytes());
                entries = rows.iter().filter(|row| row.starts_with(&rendered)).cloned().collect();
                rows.retain(|row| !row.starts_with(&rendered));
            }
            (table, rows)
        })
        .collect();
    drop(key);
    conn.close().unwrap();
    (dump, entries)
}

fn examine(site: &Site) -> Examination {
    let installation = own(&site.root);
    let examination = super::examine(&installation, &app(site), NOW);
    assert!(installation.release().is_ok(), "settled after {examination:?}");
    examination
}

fn enabled() -> Mode {
    Mode::Enabled { username: OLD_USER.to_owned() }
}

/// The confirmations of one request: declaration, acknowledgement,
/// confirmation, disabled-mode confirmation, closure.
struct Confirmations<'a> {
    references: [&'a str; 3],
    disabled: Option<&'a str>,
    closure: Option<&'a str>,
}

impl<'a> Confirmations<'a> {
    fn all(reference: &'a str, mode: &Mode, closure: bool) -> Confirmations<'a> {
        Confirmations {
            references: [reference; 3],
            disabled: (*mode == Mode::Disabled).then_some(reference),
            closure: closure.then_some(reference),
        }
    }
}

fn replace_with(site: &Site, mode: Mode, confirmations: Confirmations<'_>, password: Option<(&str, &str)>) -> Report {
    let installation = own(&site.root);
    let program = program();
    let (first, second) = password.unwrap_or((NEW_PASSWORD, NEW_PASSWORD));
    let mut entry = || Ok((text(first), text(second)));
    let database = app(site);
    let request = Request {
        database: &database,
        mode,
        declaration: confirmations.references[0],
        acknowledgement: confirmations.references[1],
        confirmation: confirmations.references[2],
        disabled: confirmations.disabled,
        closure: confirmations.closure,
        entry: &mut entry,
        program: &program,
        now: &now,
    };
    let report = super::replace(&installation, request);
    if installation.release().is_err() {
        panic!("not settled after {report:?}");
    }
    report
}

fn replace(site: &Site, mode: Mode, reference: &str, closure: bool) -> Report {
    let confirmations = Confirmations::all(reference, &mode, closure);
    replace_with(site, mode, confirmations, None)
}

/// Damages the installation into one eligible condition.
fn damage(site: &Site, condition: Condition) {
    match condition {
        Condition::AuthorityLost => fs::remove_dir_all(site.root.join(DIRECTORY)).unwrap(),
        Condition::Corrupt => fs::OpenOptions::new().write(true).open(site.database()).unwrap().set_len(50).unwrap(),
        Condition::Inconsistent => site.sql("DELETE FROM authority"),
        Condition::MismatchedPepper => site.sql(&format!("UPDATE authority SET csrf_pepper = '{}'", "aa".repeat(32))),
        Condition::MismatchedStore => site.sql(&format!("UPDATE authority SET store = '{}'", "ab".repeat(16))),
        Condition::RetiredStore => site.sql("UPDATE authority SET activation = 'retired'"),
    }
}

/// The replaced installation's authority as opened.
fn authority(site: &Site) -> (Authority, i64) {
    let installation = own(&site.root);
    let opened = installation.open().unwrap();
    let authority = opened.opened_authority().clone();
    let sessions: i64 = opened.raw().query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)).unwrap();
    opened.close().unwrap();
    assert!(installation.release().is_ok());
    (authority, sessions)
}

/// What a completed replacement must establish.
fn assert_replaced(site: &Site, identity: Identity, former: Identity, report: &Report, mode: &Mode, former_database: Option<&[u8]>, version: u8) -> LossRecord {
    assert_eq!((report.failure.as_ref(), report.progress), (None, Progress::Confirmed), "{report:?}");
    let store = report.store.unwrap();
    assert_ne!(store, former);
    let record = site.record();
    assert_eq!(record.evidence, Evidence::Active { installation: identity, store }, "installation identity kept, fresh store");
    let (authority, sessions) = authority(site);
    let binding = Binding::compute(&authority.csrf_pepper, identity).unwrap();
    assert_eq!(record.binding, Some(binding), "version 2 bound to the replacement pepper");
    assert_eq!(report.binding, Some(binding));
    assert_ne!(authority.csrf_pepper, PEPPER, "a fresh pepper");
    assert_ne!(Some(binding), Binding::compute(PEPPER, identity), "a new binding");
    assert_eq!((authority.installation, authority.store, authority.retired, authority.generation, sessions), (identity, store, false, 1, 0));
    match mode {
        Mode::Enabled { username } => {
            assert!(authority.enabled);
            assert_eq!(authority.operator_username.as_deref(), Some(username.as_str()));
            assert_ne!(authority.session_secret.as_deref(), Some(SECRET), "fresh session signing secret");
            let hash = authority.password_hash.clone().unwrap();
            assert_eq!(Verifier::new(text(NEW_PASSWORD), &hash).verify(), Verified::Match);
            assert_eq!(Verifier::new(text(OLD_PASSWORD), &hash).verify(), Verified::Mismatch, "old credential refused");
        }
        Mode::Disabled => {
            assert!(!authority.enabled);
            assert_eq!((authority.operator_username, authority.password_hash, authority.session_secret), (None, None, None));
        }
    }
    let attempt = site.root.join(RETIRED).join(store.hex());
    let loss = LossRecord::decode(&fs::read(attempt.join(record::NAME)).unwrap()).unwrap();
    assert_eq!((loss.installation, loss.former, loss.store, &loss.mode), (identity, former, store, mode));
    assert_eq!(logical(site), Ok(IdentityStanding::Established(loss.database)), "the intent binds the application database's logical identity");
    assert_eq!(report.database, Some(loss.database));
    let retirement = completion::Completion::decode(&fs::read(attempt.join(completion::NAME)).unwrap()).unwrap();
    assert_eq!((retirement.installation, retirement.former, retirement.store), (identity, former, store), "the D09 retirement completion");
    assert_eq!(loss.former_binding, if version == 2 { Binding::compute(PEPPER, identity) } else { None }, "no invented historical binding");
    assert_eq!(loss.generation, GENERATION, "the creation generation is bound, never rotated");
    if let Some(bytes) = former_database {
        assert_eq!(retirement.disposition, completion::Disposition::Retired);
        assert_eq!(fs::read(attempt.join(DIRECTORY).join(DATABASE)).unwrap(), bytes, "the damaged authority preserved byte for byte");
        assert_eq!(report.retired.as_deref(), Some(attempt.join(DIRECTORY).as_path()));
    }
    let generation: String = Connection::open(app(site))
        .unwrap()
        .query_row("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'", [], |row| row.get(0))
        .unwrap();
    assert_eq!(generation, GENERATION);
    assert_eq!(fs::read(site.projects.join("artwork.png")).unwrap(), b"artwork bytes");
    loss
}

const ELIGIBLE: [Condition; 6] = Condition::ALL;

/// A, B (D02). Every eligible condition of version 2, and of version 1 (which
/// binds no pepper, so a mismatched pepper is not observable), is examined
/// without any change to authority, evidence or the application database,
/// with a stable reference and accurate accounting.
#[test]
fn eligible_conditions_of_both_versions_are_examined_without_change() {
    for version in [2u8, 1] {
        for condition in ELIGIBLE {
            if version == 1 && condition == Condition::MismatchedPepper {
                continue;
            }
            let (site, _) = provisioned(version, true);
            ledger(&site, 5);
            damage(&site, condition);
            let before = state(&site);
            let examination = examine(&site);
            assert_eq!(examination.failure, None, "v{version} {condition:?}");
            assert_eq!((examination.condition, examination.version), (Some(condition), Some(version)));
            assert_eq!(examination.binding.is_some(), version == 2);
            assert_eq!(examination.prepared, 0);
            let reference = examination.reference.clone().unwrap();
            assert_eq!(reference.len(), 64);
            let accounting = *examination.accounting().unwrap();
            assert_eq!(
                (accounting.issued, accounting.issued_expired, accounting.accepted_closable, accounting.accepted_preserved),
                (2, 1, 5, 1)
            );
            assert_eq!((accounting.committed, accounting.rejected, accounting.closed, accounting.closed_after_loss), (3, 1, 1, 0));
            assert_eq!((accounting.historical, accounting.undo_outstanding, accounting.native_unsettled), (3, 1, 1));
            assert_eq!((accounting.total, accounting.fingerprinted), (17, 14));
            assert_eq!(state(&site), before, "v{version} {condition:?}: examination changed nothing");
            assert!(!ledger_siblings_exist(&site), "no write-ahead log or shared memory was created");
            assert_eq!(examine(&site).reference.as_deref(), Some(reference.as_str()), "stable reference");
            println!("eligible v{version} {}: reference {}…", condition.name(), &reference[..12]);
        }
    }
}

fn ledger_siblings_exist(site: &Site) -> bool {
    ["-journal", "-wal", "-shm"].iter().any(|suffix| PathBuf::from(format!("{}{suffix}", app(site).display())).exists())
}

/// A (D02). Healthy authority (enabled and disabled), a foreign store, an
/// unsupported schema, missing and damaged trusted evidence, a temporary
/// access failure, a hot journal, an interrupted preparation and an
/// interrupted reconstruction, and every ineligible application database,
/// are refused under their own class; neither examination nor a replacement
/// with any reference changes anything.
#[test]
fn ineligible_installations_and_databases_are_refused_unchanged() {
    type Prepare = fn(&Site);
    let cases: [(&str, &str, Prepare); 19] = [
        // D11.3: malformed is never ordinary absence, never enrolled over.
        ("application identity malformed", "application-database-identity-invalid", |site| {
            damage(site, Condition::AuthorityLost);
            let conn = Connection::open(app(site)).unwrap();
            conn.execute("INSERT INTO app_meta (key, value) VALUES (?1, 'not-an-identity')", [crate::persistence::identity::IDENTITY_KEY]).unwrap();
            conn.close().unwrap();
        }),
        ("healthy enabled", "healthy-authority", |_| {}),
        ("healthy disabled", "healthy-authority", |_| {}),
        ("foreign store", "foreign-store", |site| site.sql(&format!("UPDATE authority SET installation = '{}'", "cd".repeat(16)))),
        ("unsupported schema", "unsupported-schema", |site| site.sql("PRAGMA user_version = 2")),
        ("missing evidence", "missing-trusted-evidence", |site| fs::remove_file(site.root.join(EVIDENCE)).unwrap()),
        ("damaged evidence", "damaged-evidence", |site| fs::write(site.root.join(EVIDENCE), b"{}\n").unwrap()),
        ("temporary access failure", "unavailable", |site| fs::set_permissions(site.root.join(DIRECTORY), fs::Permissions::from_mode(0o000)).unwrap()),
        ("hot journal", "unresolved-journal", |site| hot_journal(&site.database())),
        ("interrupted preparation", "interrupted-preparation", |site| {
            let record = site.record();
            let Evidence::Active { installation, store } = record.evidence else { unreachable!() };
            let preparing = Evidence::Preparing { installation, store, origin: evidence::Origin::Provisioning };
            fs::write(site.root.join(EVIDENCE), Record { evidence: preparing, binding: record.binding }.encode()).unwrap();
        }),
        ("interrupted reconstruction", "interrupted-reconstruction", |site| {
            let record = site.record();
            let Evidence::Active { installation, store } = record.evidence else { unreachable!() };
            let pending = Evidence::Reconstructing { installation, former: store, store: Identity::parse(&"ab".repeat(16)).unwrap() };
            fs::write(site.root.join(EVIDENCE), Record { evidence: pending, binding: record.binding }.encode()).unwrap();
        }),
        ("application database missing", "application-database-ineligible", |site| {
            damage(site, Condition::AuthorityLost);
            fs::remove_file(app(site)).unwrap();
        }),
        ("application database not WAL", "application-database-ineligible", |site| {
            damage(site, Condition::AuthorityLost);
            let conn = Connection::open(app(site)).unwrap();
            let _: String = conn.pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0)).unwrap();
            conn.close().unwrap();
        }),
        ("application schema", "application-database-ineligible", |site| {
            damage(site, Condition::AuthorityLost);
            let conn = Connection::open(app(site)).unwrap();
            conn.execute_batch("DROP TABLE native_registration_identities").unwrap();
            conn.close().unwrap();
        }),
        ("application generation", "application-database-ineligible", |site| {
            damage(site, Condition::AuthorityLost);
            let conn = Connection::open(app(site)).unwrap();
            conn.execute_batch("PRAGMA writable_schema = 0; DROP TRIGGER IF EXISTS app_meta_creation_generation_update; UPDATE app_meta SET value = 'NOT-HEX' WHERE key = 'creation_operation_generation'").unwrap();
            conn.close().unwrap();
        }),
        ("application database unreadable", "application-database-unavailable", |site| {
            damage(site, Condition::AuthorityLost);
            fs::set_permissions(app(site), fs::Permissions::from_mode(0o000)).unwrap();
        }),
        // B2: never settled to make the installation eligible.
        ("application write-ahead log pending", "application-journal-pending", |site| {
            damage(site, Condition::AuthorityLost);
            pending_log(site, |conn| operation(conn, &id(70_000), GENERATION, CLOSABLE, "issued", false));
        }),
        ("application rollback journal", "application-journal-unresolved", |site| {
            damage(site, Condition::AuthorityLost);
            fs::write(format!("{}-journal", app(site).display()), vec![0xd9u8; 512]).unwrap();
        }),
        ("application write-ahead log not a regular file", "application-database-ineligible", |site| {
            damage(site, Condition::AuthorityLost);
            fs::create_dir(format!("{}-wal", app(site).display())).unwrap();
        }),
    ];
    for (name, class, prepare) in cases {
        let (site, _) = provisioned(2, name != "healthy disabled");
        ledger(&site, 2);
        prepare(&site);
        let before = site.snapshot();
        let database = fs::read(app(&site)).ok();
        let examination = examine(&site);
        let failure = examination.failure.clone().unwrap_or_else(|| panic!("{name}: eligible {examination:?}"));
        assert_eq!(failure.class(), class, "{name}: {failure:?}");
        assert!(examination.reference.is_none(), "{name}");
        for mode in [enabled(), Mode::Disabled] {
            let report = replace(&site, mode, &"0".repeat(64), true);
            assert_eq!(report.progress, Progress::Unchanged, "{name}: {report:?}");
            assert!(report.failure.is_some());
        }
        assert_eq!(site.snapshot(), before, "{name}: unchanged");
        assert_eq!(fs::read(app(&site)).ok(), database, "{name}: application database unchanged");
        for path in [site.root.join(DIRECTORY), app(&site)] {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        }
        println!("refused {name} ({class}): {failure}");
    }
}

/// A (D02). A conflicting owner holds the installation: nothing is examined
/// or replaced.
#[test]
fn conflicting_installation_ownership_refuses() {
    let (site, _) = provisioned(2, true);
    damage(&site, Condition::AuthorityLost);
    let held = own(&site.root);
    assert!(matches!(Installation::establish(&site.root, &[]), Err(AuthError::Ownership(_))));
    assert!(held.release().is_ok());
}

/// B (D03). Each of the three acts, the disabled-mode confirmation and the
/// closure confirmation must carry the reference recomputed now; a refused
/// password or a cancelled entry, and a condition changed after the
/// examination, change nothing; closure is never selected by default.
#[test]
fn confirmations_are_separate_bound_and_refused_without_change() {
    let (site, _) = provisioned(2, true);
    ledger(&site, 3);
    damage(&site, Condition::Inconsistent);
    let reference = examine(&site).reference.unwrap();
    let before = state(&site);
    let wrong = "f".repeat(64);
    let r = reference.as_str();
    let w = wrong.as_str();
    for (mode, confirmations) in [
        (enabled(), Confirmations { references: [w, r, r], disabled: None, closure: None }),
        (enabled(), Confirmations { references: [r, w, r], disabled: None, closure: None }),
        (enabled(), Confirmations { references: [r, r, w], disabled: None, closure: None }),
        (Mode::Disabled, Confirmations { references: [r, r, r], disabled: Some(w), closure: None }),
        (Mode::Disabled, Confirmations { references: [r, r, r], disabled: None, closure: None }),
        (enabled(), Confirmations { references: [r, r, r], disabled: Some(r), closure: None }),
        (enabled(), Confirmations { references: [r, r, r], disabled: None, closure: Some(w) }),
    ] {
        let report = replace_with(&site, mode, confirmations, None);
        assert_eq!((report.failure, report.progress), (Some(Failure::Reference), Progress::Unchanged));
    }
    for (password, problem) in [
        ((NEW_PASSWORD, "replacement passphrase 3"), credentials::PasswordProblem::Mismatch),
        (("short", "short"), credentials::PasswordProblem::TooShort),
    ] {
        let report = replace_with(&site, enabled(), Confirmations::all(r, &enabled(), false), Some(password));
        assert_eq!(report.progress, Progress::Unchanged);
        assert!(matches!(&report.failure, Some(Failure::Step(reconstruction::Failure::Password(problems))) if problems.contains(&problem)), "{:?}", report.failure);
    }
    let installation = own(&site.root);
    let program = program();
    let mut entry = || Err(terminal::EntryError::Cancelled);
    let database = app(&site);
    let report = super::replace(
        &installation,
        Request { database: &database, mode: enabled(), declaration: r, acknowledgement: r, confirmation: r, disabled: None, closure: None, entry: &mut entry, program: &program, now: &now },
    );
    assert!(installation.release().is_ok());
    assert_eq!(report.progress, Progress::Unchanged);
    assert_eq!(report.failure.as_ref().map(Failure::class), Some("entry-cancelled"));
    assert_eq!(state(&site), before, "nothing changed by any refusal");
    // A changed application database, with equal or different counts, makes
    // the reference stale.
    let conn = Connection::open(app(&site)).unwrap();
    operation(&conn, &id(9_000), GENERATION, CLOSABLE, "accepted", false);
    conn.close().unwrap();
    let changed = state(&site);
    let report = replace(&site, Mode::Disabled, r, false);
    assert_eq!((report.failure, report.progress), (Some(Failure::Reference), Progress::Unchanged));
    assert_eq!(state(&site), changed);
    // Without the closure confirmation nothing in the ledger changes.
    let ledger_before = rows(&site);
    let renewed = examine(&site).reference.unwrap();
    let report = replace(&site, Mode::Disabled, &renewed, false);
    assert_eq!(report.progress, Progress::Confirmed, "{report:?}");
    assert_eq!(report.closure, Some(Closure::Preserve));
    assert_eq!(rows(&site), ledger_before, "every accepted unresolved record preserved by default");
}

/// C, D (D04, D05). Complete replacement of every eligible condition in
/// both modes and both evidence versions: fresh pepper, store, binding and
/// security state; identities and the creation generation kept; the
/// damaged authority retired byte for byte; the application database
/// unchanged without closure; startup admits only afterwards.
#[test]
fn replacement_establishes_fresh_authority_in_both_modes_and_versions() {
    let mut index = 0;
    for version in [2u8, 1] {
        for condition in ELIGIBLE {
            if version == 1 && condition == Condition::MismatchedPepper {
                continue;
            }
            index += 1;
            let mode = if index % 2 == 0 { enabled() } else { Mode::Disabled };
            let (site, identity) = provisioned(version, index % 3 == 0);
            ledger(&site, 2);
            let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
            damage(&site, condition);
            let former_database = fs::read(site.database()).ok();
            let (contents, entries) = preserved(&site);
            assert!(entries.is_empty() && logical(&site) == Ok(IdentityStanding::Absent), "an existing database without a logical identity");
            let reference = examine(&site).reference.unwrap();
            assert_eq!(logical(&site), Ok(IdentityStanding::Absent), "examination enrolls nothing");
            let report = replace(&site, mode.clone(), &reference, false);
            let loss = assert_replaced(&site, identity, former, &report, &mode, former_database.as_deref(), version);
            assert_eq!(loss.condition, condition);
            assert_eq!(loss.closure, Closure::Preserve);
            assert_eq!(report.enrolled, Some(loss.database), "enrolled by the confirmed replacement");
            let (after, enrolled) = preserved(&site);
            assert_eq!(after, contents, "without closure, every application row preserved except the one authorized identity entry");
            assert_eq!(enrolled.len(), 1);
            let database = fs::read(app(&site)).unwrap();
            // Healthy now: examination refuses and reports the completed loss.
            let after = examine(&site);
            assert_eq!(after.failure, Some(Failure::Healthy));
            assert_eq!(after.completed.as_ref(), Some(&loss));
            assert!(replace(&site, mode.clone(), &reference, false).failure == Some(Failure::Healthy), "never replaced again while healthy");
            assert_eq!(fs::read(app(&site)).unwrap(), database, "a healthy-authority refusal enrolls or changes nothing");
            println!("replaced v{version} {} {}: store {:?}, database {:?}", condition.name(), mode.name(), report.store.unwrap(), loss.database);
        }
    }
}

/// D, E (D05, D07, historical consequences). The same operator username
/// inherits no historical ownership; original and recovery tickets fail;
/// stored fingerprints cannot be verified; disabled-mode visitor CSRF and
/// Page Undo ownership are not carried; nothing is manufactured.
#[test]
fn historical_ownership_tickets_and_fingerprints_are_not_inherited() {
    let (site, _) = provisioned(2, true);
    ledger(&site, 1);
    damage(&site, Condition::AuthorityLost);
    let old = Security::derive_uncovered(PEPPER).unwrap();
    let session = ResolvedSession::fixture(OLD_USER, "visitor-csrf-secret-value");
    let old_owner = old.creation_owner_key(CreationOwner::Operator(&session)).unwrap();
    let operation_id = id(4);
    let identity = TicketIdentity::new(GENERATION, &operation_id, CLOSABLE, "books", 9_000_000_000_000).unwrap();
    let ticket = old.creation_ticket(&old_owner, &identity, Capability::Deliver);
    let recovery = old.creation_ticket(&old_owner, &identity, Capability::Verify);
    let fields = [("title", IntentValue::Text("A book"))];
    let intent = Intent::new(&fields).unwrap();
    let stored = old.payload_fingerprint(CLOSABLE, &intent).unwrap();
    let visitor_secret = Visitor::mint().unwrap();
    let visitor = Visitor::new(visitor_secret.expose()).unwrap();
    let visitor_token = old.visitor_csrf_token(visitor);
    let before = rows(&site);

    let reference = examine(&site).reference.unwrap();
    let report = replace(&site, enabled(), &reference, false);
    assert_eq!(report.progress, Progress::Confirmed);
    let (authority, _) = authority(&site);
    let new = Security::derive_uncovered(&authority.csrf_pepper).unwrap();
    let operator = ResolvedSession::fixture(OLD_USER, "new-session-csrf-secret");
    let new_owner = new.creation_owner_key(CreationOwner::Operator(&operator)).unwrap();
    assert_ne!(new_owner.as_str(), old_owner.as_str(), "the same username inherits no historical owner key");
    assert_ne!(new.installation_id().hex(), old.installation_id().hex(), "the creation installation identifier changes");
    for presented in [ticket.as_str(), recovery.as_str()] {
        assert!(new.verify_creation_ticket(presented, &new_owner, CLOSABLE, "books").is_err(), "an original or recovery ticket never authorizes");
        assert!(new.verify_creation_ticket(presented, &old_owner, CLOSABLE, "books").is_err());
    }
    assert_eq!(new.fingerprint_matches(1, &stored.hex(), CLOSABLE, &intent).unwrap(), false, "a historical fingerprint cannot be verified");
    assert!(!new.verify_visitor_csrf(Visitor::new(visitor_secret.expose()).unwrap(), visitor_token.as_str()), "disabled-mode visitor CSRF is not carried");
    assert_eq!(rows(&site), before, "nothing manufactured: no owner key, fingerprint or row recomputed");
}

/// F (D08, C-R03 to C-R05). Separately confirmed closure closes exactly the
/// bound population, every row `accepted` of a database-model type in the
/// current generation, across more than one page, with the reserved code,
/// preserving the original record; everything else is preserved.
#[test]
fn closure_closes_exactly_the_confirmed_population_in_pages() {
    let pending = 2 * CLOSURE_PAGE as u64 + 3;
    let (site, identity) = provisioned(2, true);
    ledger(&site, pending);
    let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
    damage(&site, Condition::MismatchedStore);
    let before = rows(&site);
    let examination = examine(&site);
    assert_eq!(examination.accounting().unwrap().accepted_closable, pending);
    let reference = examination.reference.unwrap();
    let report = replace(&site, Mode::Disabled, &reference, true);
    let loss = assert_replaced(&site, identity, former, &report, &Mode::Disabled, None, 2);
    let closed = report.closed.unwrap();
    assert_eq!((closed.invocation, closed.pages, closed.baseline, closed.attempt, closed.remaining), (pending, 3, 0, pending, 0), "three bounded transactions");
    assert!(matches!(loss.closure, Closure::Close { pending: p, closed: 0, .. } if p == pending));
    let (after, native) = rows(&site);
    assert_eq!(native, before.1, "native operations untouched");
    let mut changed = 0;
    for (old, new) in before.0.iter().zip(&after) {
        assert_eq!((&old.0, &old.4, &old.5, &old.6), (&new.0, &new.4, &new.5, &new.6), "identity, acceptance, fingerprint and owner preserved");
        if old != new {
            changed += 1;
            assert_eq!((old.1.as_str(), new.1.as_str()), ("accepted", "closed"));
            assert_eq!(new.2.as_deref(), Some(CLOSED_AFTER_PEPPER_LOSS));
            assert!(new.3.unwrap() >= new.4.unwrap());
        }
    }
    assert_eq!(changed, pending, "exactly the population");
    let accounting = *examine(&site).accounting().unwrap();
    assert_eq!((accounting.accepted_closable, accounting.accepted_preserved, accounting.closed_after_loss, accounting.historical), (0, 1, pending, 3));
    // Closed rows are terminal: the ledger refuses any later transition.
    let conn = Connection::open(app(&site)).unwrap();
    let refused = conn.execute("UPDATE creation_operations SET state = 'committed' WHERE outcome_code = ?1", params![CLOSED_AFTER_PEPPER_LOSS]);
    assert!(refused.is_err());
    conn.close().unwrap();
}

/// F (C-R05). An interrupted closure reconciles its committed progress from
/// the authoritative rows: committed transitions are not repeated and the
/// remainder completes; a changed population, a removed closure confirmation
/// and another mode refuse.
#[test]
fn interrupted_closure_reconciles_committed_progress() {
    let pending = CLOSURE_PAGE as u64 + 7;
    let (site, identity) = provisioned(2, true);
    ledger(&site, pending);
    let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
    damage(&site, Condition::AuthorityLost);
    let reference = examine(&site).reference.unwrap();
    crate::persistence::pepper_loss::stop::arm(1);
    let report = replace(&site, Mode::Disabled, &reference, true);
    assert_eq!(report.progress, Progress::Retired, "{report:?}");
    assert!(matches!(report.failure, Some(Failure::Closure(_))));
    let first = rows(&site).0;
    let closed_first: Vec<_> = first.iter().filter(|row| row.2.as_deref() == Some(CLOSED_AFTER_PEPPER_LOSS)).cloned().collect();
    assert_eq!(closed_first.len() as i64, CLOSURE_PAGE);
    // Startup refuses while the replacement is incomplete.
    let installation = own(&site.root);
    assert_eq!(installation.open().map(drop), Err(AuthError::NotAdmitted(Standing::InterruptedPepperReplacement)));
    assert!(installation.release().is_ok());
    let examination = examine(&site);
    assert!(examination.resumable);
    let resumed = examination.reference.unwrap();
    assert_ne!(resumed, reference);
    for (mode, closure) in [(Mode::Disabled, false), (enabled(), true)] {
        let refused = replace(&site, mode, &resumed, closure);
        assert_eq!((refused.failure, refused.progress), (Some(Failure::IntentChanged), Progress::Unchanged));
    }
    let report = replace(&site, Mode::Disabled, &resumed, true);
    assert_replaced(&site, identity, former, &report, &Mode::Disabled, None, 2);
    let tally = report.closed.unwrap();
    assert_eq!((tally.invocation, tally.attempt, tally.baseline), (7, pending, 0), "only the remainder, the attempt's progress told apart");
    let after = rows(&site).0;
    for row in &closed_first {
        assert!(after.contains(row), "a committed transition is never repeated");
    }
    assert_eq!(after.iter().filter(|row| row.2.as_deref() == Some(CLOSED_AFTER_PEPPER_LOSS)).count() as u64, pending);

    // A population changed after the commitment refuses, closing nothing.
    let (site, _) = provisioned(2, true);
    ledger(&site, 3);
    damage(&site, Condition::AuthorityLost);
    let reference = examine(&site).reference.unwrap();
    stop::arm(stop::Stop::AfterRetirement);
    assert_eq!(replace(&site, Mode::Disabled, &reference, true).failure, Some(Failure::Stopped(stop::Stop::AfterRetirement)));
    let conn = Connection::open(app(&site)).unwrap();
    operation(&conn, &id(77_777), GENERATION, CLOSABLE, "accepted", false);
    conn.close().unwrap();
    let before = state(&site);
    let examination = examine(&site);
    assert_eq!(examination.failure, Some(Failure::Population), "the committed population is bound");
    assert!(examination.reference.is_none());
    let report = replace(&site, Mode::Disabled, &"0".repeat(64), true);
    assert_eq!((report.failure, report.progress), (Some(Failure::Population), Progress::Unchanged));
    assert_eq!(state(&site), before, "nothing outside the confirmed population is closed");
}

/// G (C-R02 as corrected by C1 B1). Interruption at every durable
/// boundary. Before the commitment the original authority stays
/// authoritative, prepared material is inert, kept, reported and never
/// reused, and any earlier reference is stale. From the commitment on, the
/// complete intent is already durable (which RESUME-01, publishing it only
/// after retirement, did not establish), startup refuses, renewed
/// confirmations cannot change the committed mode, operator or closure
/// selection, and explicit resumption completes forward only without ever
/// rewriting the intent or regenerating an established pepper.
#[test]
fn every_interruption_point_resumes_forward_only() {
    use stop::Stop;
    let points = [
        (Stop::BeforeEnrollment, Progress::Unchanged),
        (Stop::AfterEnrollment, Progress::Enrolled),
        (Stop::BeforePreparation, Progress::Enrolled),
        (Stop::AfterAttempt, Progress::Prepared),
        (Stop::IntentTemporary, Progress::Prepared),
        (Stop::IntentUncertain, Progress::Prepared),
        (Stop::AfterIntent, Progress::Prepared),
        (Stop::AfterCommitment, Progress::Committed),
        (Stop::BeforeRename, Progress::Committed),
        (Stop::AfterRename, Progress::Committed),
        (Stop::BeforeCompletion, Progress::Committed),
        (Stop::AfterRetirement, Progress::Retired),
        (Stop::AfterClosure, Progress::Closed),
        (Stop::AfterPepper, Progress::Closed),
        (Stop::AfterEstablishment, Progress::Established),
        (Stop::BeforeActive, Progress::Established),
        (Stop::AfterActive, Progress::Active),
    ];
    for (point, expected) in points {
        let (site, identity) = provisioned(2, true);
        ledger(&site, 4);
        let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
        damage(&site, Condition::MismatchedPepper);
        let former_database = fs::read(site.database()).unwrap();
        let reference = examine(&site).reference.unwrap();
        stop::arm(point);
        let report = replace(&site, enabled(), &reference, true);
        let stopped = match &report.failure {
            Some(Failure::Stopped(found)) => *found == point,
            Some(Failure::RecordUnpublished(_)) => point == Stop::IntentTemporary,
            Some(Failure::RecordUncertain(_)) => point == Stop::IntentUncertain,
            _ => false,
        };
        assert!(stopped && report.progress == expected, "{point:?}: {report:?}");
        let attempt = site.root.join(RETIRED).join(report.store.unwrap().hex());
        let installation = own(&site.root);
        let opened = installation.open().map(drop);
        assert!(installation.release().is_ok());
        if expected < Progress::Committed {
            assert_eq!(opened, Err(AuthError::NotAdmitted(Standing::MismatchedPepper)), "{point:?}: the original authority stays authoritative");
            let prepared = fs::read(attempt.join(record::NAME)).ok();
            assert_eq!(prepared.is_some(), matches!(point, Stop::IntentUncertain | Stop::AfterIntent), "{point:?}");
            let examination = examine(&site);
            assert!(!examination.resumable && examination.failure.is_none(), "{point:?}: {examination:?}");
            assert_eq!(examination.prepared, u64::from(prepared.is_some()), "{point:?}: prepared intents reported");
            // D11.3: an enrollment before the interruption is durable and
            // reported; nothing else of the application database changed.
            let enrolled = logical(&site).unwrap();
            if point == Stop::BeforeEnrollment {
                assert_eq!((enrolled, report.enrolled), (IdentityStanding::Absent, None), "{point:?}");
            } else {
                assert_eq!(Some(enrolled), report.enrolled.map(IdentityStanding::Established), "{point:?}: the enrolled identity");
            }
            let renewed = examination.reference.unwrap();
            if point != Stop::BeforeEnrollment {
                assert_ne!(renewed, reference, "{point:?}: enrollment or prepared material makes the reference stale");
                let stale = replace(&site, enabled(), &reference, true);
                assert_eq!((stale.failure, stale.progress), (Some(Failure::Reference), Progress::Unchanged), "{point:?}");
                assert_eq!(logical(&site), Ok(enrolled), "{point:?}: a refused confirmation enrolls nothing");
            }
            let again = replace(&site, enabled(), &renewed, true);
            let loss = assert_replaced(&site, identity, former, &again, &enabled(), Some(&former_database), 2);
            if let IdentityStanding::Established(earlier) = enrolled {
                assert_eq!((again.enrolled, loss.database), (None, earlier), "{point:?}: the earlier enrollment is reused, never regenerated");
            } else {
                assert_eq!(again.enrolled, Some(loss.database), "{point:?}");
            }
            assert_ne!(again.store, report.store, "{point:?}: a new attempt, never the prepared one");
            assert_eq!(fs::read(attempt.join(record::NAME)).ok(), prepared, "{point:?}: the prepared attempt is kept untouched");
            println!("interrupted {point:?}: {:?}; nothing committed; replaced by a new attempt", report.progress);
            continue;
        }
        assert_eq!(logical(&site), Ok(IdentityStanding::Established(report.enrolled.unwrap())), "{point:?}");
        let intent = fs::read(attempt.join(record::NAME)).unwrap();
        let committed = LossRecord::decode(&intent).unwrap();
        assert_eq!((&committed.mode, committed.condition, committed.generation.as_str()), (&enabled(), Condition::MismatchedPepper, GENERATION), "{point:?}");
        assert!(matches!(committed.closure, Closure::Close { pending: 4, closed: 0, .. }), "{point:?}");
        if point == Stop::AfterActive {
            assert!(opened.is_ok(), "operational once active");
            assert_eq!(examine(&site).failure, Some(Failure::Healthy));
            assert_eq!(replace(&site, enabled(), &reference, true).failure, Some(Failure::Healthy), "never rebuilt");
            continue;
        }
        assert_eq!(opened, Err(AuthError::NotAdmitted(Standing::InterruptedPepperReplacement)), "{point:?}");
        let examination = examine(&site);
        assert!(examination.resumable, "{point:?}: {examination:?}");
        let phase = examination.phase.clone().unwrap();
        assert_eq!(phase.record, committed);
        let resumed_reference = examination.reference.clone().unwrap();
        let stale = replace(&site, enabled(), &reference, true);
        assert_eq!((stale.failure, stale.progress), (Some(Failure::Reference), Progress::Unchanged), "{point:?}");
        let before = state(&site);
        let another = Mode::Enabled { username: "another.operator".to_owned() };
        for (mode, closure) in [(Mode::Disabled, true), (another, true), (enabled(), false)] {
            let refused = replace(&site, mode.clone(), &resumed_reference, closure);
            assert_eq!((refused.failure, refused.progress), (Some(Failure::IntentChanged), Progress::Unchanged), "{point:?} {mode:?} {closure}");
        }
        assert_eq!(state(&site), before, "{point:?}: refused before any mutation");
        let kept_binding = match &phase.found {
            Found::Replacement { binding, .. } => Some(*binding),
            _ => None,
        };
        assert_eq!(kept_binding.is_some(), matches!(point, Stop::AfterEstablishment | Stop::BeforeActive), "{point:?}: {phase:?}");
        let resumed = replace(&site, enabled(), &resumed_reference, true);
        assert_eq!(resumed.kept, kept_binding.is_some());
        let loss = assert_replaced(&site, identity, former, &resumed, &enabled(), Some(&former_database), 2);
        assert_eq!(fs::read(attempt.join(record::NAME)).unwrap(), intent, "{point:?}: the committed intent is never rewritten");
        assert_eq!(loss, committed);
        if let Some(binding) = kept_binding {
            assert_eq!(site.record().binding, Some(binding), "the durably established replacement pepper is never regenerated");
        }
        assert_eq!(examine(&site).accounting().unwrap().closed_after_loss, 4, "{point:?}");
        println!("interrupted {point:?}: retirement {:?}, found {:?}; resumed", phase.completion, phase.found);
    }
}

/// G. Interruption inside the shared steps: during the replacement's
/// establishment (storage created, no database: never operational, so
/// disposed of and established again with a fresh pepper) and during the
/// D09 retirement-completion publication (its temporary left, or its rename
/// unconfirmed): each resumes forward only.
#[test]
fn interruptions_inside_establishment_and_retirement_completion_resume() {
    use wp7b::stop::Stop as Shared;
    for (point, expected) in [(Shared::AfterStorage, Progress::Closed), (Shared::RecordTemporary, Progress::Committed), (Shared::RecordUncertain, Progress::Committed)] {
        let (site, identity) = provisioned(2, true);
        ledger(&site, 2);
        let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
        damage(&site, Condition::RetiredStore);
        let former_database = fs::read(site.database()).unwrap();
        let reference = examine(&site).reference.unwrap();
        wp7b::stop::arm(point);
        let report = replace(&site, Mode::Disabled, &reference, true);
        assert_eq!(report.progress, expected, "{point:?}: {report:?}");
        assert!(report.failure.is_some(), "{point:?}");
        let installation = own(&site.root);
        assert_eq!(installation.open().map(drop), Err(AuthError::NotAdmitted(Standing::InterruptedPepperReplacement)), "{point:?}");
        assert!(installation.release().is_ok());
        let examination = examine(&site);
        assert!(examination.resumable && examination.failure.is_none(), "{point:?}: {examination:?}");
        let phase = examination.phase.clone().unwrap();
        if point == Shared::AfterStorage {
            assert_eq!((phase.completion, &phase.found), (Some(completion::Disposition::Retired), &Found::Incomplete), "{point:?}");
        }
        let resumed = replace(&site, Mode::Disabled, &examination.reference.unwrap(), true);
        assert!(!resumed.kept);
        assert_replaced(&site, identity, former, &resumed, &Mode::Disabled, Some(&former_database), 2);
        println!("interrupted shared {point:?}: {:?} with {:?}; resumed", report.progress, report.failure.map(|failure| failure.class()));
    }
}

/// Another logical identity: an independently established database.
const OTHER_DATABASE: &str = "0e0e0e0e0123456789abcdef0e0e0e0e";

/// A committed `UPDATE app_meta` rotating the creation generation; a
/// database substituted at the path that differs from the bound one only in
/// its logical identity (the same generation, rows, counts and population);
/// the identity removed or malformed; an equal-count population
/// substitution; or the bound database moved to another file (a copy renamed
/// over it: another inode, the same logical database).
fn change_database(site: &Site, change: &str) {
    let key = crate::persistence::identity::IDENTITY_KEY;
    let sql = |statement: &str| {
        let conn = Connection::open(app(site)).unwrap();
        conn.execute(statement, [key]).unwrap();
        conn.close().unwrap();
    };
    match change {
        "generation" => {
            let conn = Connection::open(app(site)).unwrap();
            conn.execute("UPDATE app_meta SET value = ?1 WHERE key = 'creation_operation_generation'", params!["2".repeat(32)]).unwrap();
            conn.close().unwrap();
        }
        "substituted" => {
            let copy = site.out.join("substitute.db");
            fs::copy(app(site), &copy).unwrap();
            let conn = Connection::open(&copy).unwrap();
            conn.execute("UPDATE app_meta SET value = ?1 WHERE key = ?2", [OTHER_DATABASE, key]).unwrap();
            conn.close().unwrap();
            fs::rename(&copy, app(site)).unwrap();
        }
        "identity missing" => sql("DELETE FROM app_meta WHERE key = ?1"),
        "identity malformed" => sql("UPDATE app_meta SET value = 'NOT-AN-IDENTITY' WHERE key = ?1"),
        "moved" => {
            let copy = site.out.join("moved.db");
            fs::copy(app(site), &copy).unwrap();
            fs::rename(&copy, app(site)).unwrap();
        }
        "population" => {
            let conn = Connection::open(app(site)).unwrap();
            let open: Option<String> = conn
                .query_row("SELECT operation_id FROM creation_operations WHERE state = 'accepted' AND operation_type = ?1 AND generation = ?2 ORDER BY operation_id LIMIT 1", params![CLOSABLE, GENERATION], |row| row.get(0))
                .ok();
            if let Some(open) = open {
                conn.execute("UPDATE creation_operations SET state = 'committed', resolved_at = 1000002, updated_at = 1000002, result_version = 1, result_refs = '[]' WHERE operation_id = ?1", params![open]).unwrap();
            }
            operation(&conn, &id(88_888), GENERATION, CLOSABLE, "accepted", false);
            conn.close().unwrap();
        }
        other => panic!("{other}"),
    }
}

/// B1 (resumption constraints), as corrected by C2 (D11.4, S07). At
/// post-commitment boundaries a changed creation generation, a substituted
/// database (equal generation, rows, counts and population, another logical
/// identity), a missing or malformed logical identity, or an (equal-count)
/// closure population refuses, examined and resumed, before any further
/// mutation, under its own class; no identity is enrolled after the
/// commitment.
#[test]
fn committed_intent_refuses_changed_databases_before_any_mutation() {
    use crate::persistence::pepper_loss::Refusal;
    use stop::Stop;
    for point in [Stop::AfterCommitment, Stop::AfterRetirement, Stop::AfterEstablishment] {
        for (change, expected) in [
            ("generation", Failure::Generation),
            ("substituted", Failure::Application(Refusal::Identity)),
            ("identity missing", Failure::Application(Refusal::Identity)),
            ("identity malformed", Failure::Application(Refusal::InvalidIdentity)),
            ("population", Failure::Population),
        ] {
            if point == Stop::AfterEstablishment && change == "population" {
                // Closed rows are terminal; an added row changes the population.
                let (site, _) = provisioned(2, true);
                ledger(&site, 2);
                damage(&site, Condition::AuthorityLost);
                let reference = examine(&site).reference.unwrap();
                stop::arm(point);
                assert_eq!(replace(&site, Mode::Disabled, &reference, true).failure, Some(Failure::Stopped(point)));
                let conn = Connection::open(app(&site)).unwrap();
                operation(&conn, &id(88_889), GENERATION, CLOSABLE, "accepted", false);
                conn.close().unwrap();
                let before = state(&site);
                assert_eq!(examine(&site).failure, Some(Failure::Population));
                assert_eq!(replace(&site, Mode::Disabled, &"0".repeat(64), true).failure, Some(Failure::Population));
                assert_eq!(state(&site), before);
                continue;
            }
            let (site, _) = provisioned(2, true);
            ledger(&site, 2);
            damage(&site, Condition::AuthorityLost);
            let reference = examine(&site).reference.unwrap();
            stop::arm(point);
            assert_eq!(replace(&site, Mode::Disabled, &reference, true).failure, Some(Failure::Stopped(point)));
            change_database(&site, change);
            let before = state(&site);
            let examination = examine(&site);
            assert_eq!(examination.failure.as_ref(), Some(&expected), "{point:?} {change}");
            assert!(examination.reference.is_none());
            let report = replace(&site, Mode::Disabled, &"0".repeat(64), true);
            assert_eq!((report.failure.as_ref(), report.progress), (Some(&expected), Progress::Unchanged), "{point:?} {change}");
            assert_eq!(report.enrolled, None, "{point:?} {change}: never enrolled after the commitment");
            assert_eq!(state(&site), before, "{point:?} {change}: nothing further changed");
            println!("refused {point:?} {change}: {}", expected.class());
        }
    }
}

/// C2 (S07, D11.2, D11.4). Between invocations the database's file moved
/// to another inode (a copy renamed over it): the runtime file identity
/// differs from the committing invocation's, the logical identity does not,
/// so every post-commitment boundary resumes forward only with the intent
/// byte-identical, no closure repeated and an established pepper kept. The
/// C1 binding (device and inode) refused exactly this.
#[test]
fn a_changed_file_identity_between_invocations_resumes() {
    use stop::Stop;
    for point in [Stop::AfterCommitment, Stop::AfterRetirement, Stop::AfterClosure, Stop::AfterEstablishment] {
        let (site, identity) = provisioned(2, true);
        ledger(&site, 3);
        let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
        damage(&site, Condition::AuthorityLost);
        let reference = examine(&site).reference.unwrap();
        stop::arm(point);
        let report = replace(&site, Mode::Disabled, &reference, true);
        assert_eq!(report.failure, Some(Failure::Stopped(point)));
        let attempt = site.root.join(RETIRED).join(report.store.unwrap().hex());
        let intent = fs::read(attempt.join(record::NAME)).unwrap();
        let committed = LossRecord::decode(&intent).unwrap();
        let before = fs::metadata(app(&site)).unwrap();
        change_database(&site, "moved");
        let after = fs::metadata(app(&site)).unwrap();
        assert_ne!(after.ino(), before.ino(), "another runtime file identity");
        let closed_before = rows(&site).0.into_iter().filter(|row| row.2.as_deref() == Some(CLOSED_AFTER_PEPPER_LOSS)).collect::<Vec<_>>();
        let examination = examine(&site);
        assert!(examination.resumable && examination.failure.is_none(), "{point:?}: {examination:?}");
        let kept = match &examination.phase.as_ref().unwrap().found {
            Found::Replacement { binding, .. } => Some(*binding),
            _ => None,
        };
        let resumed = replace(&site, Mode::Disabled, &examination.reference.unwrap(), true);
        let loss = assert_replaced(&site, identity, former, &resumed, &Mode::Disabled, None, 2);
        assert_eq!((&loss, fs::read(attempt.join(record::NAME)).unwrap()), (&committed, intent), "{point:?}: the intent never rewritten");
        assert_eq!(resumed.enrolled, None, "{point:?}: nothing enrolled on resumption");
        let after_rows = rows(&site).0;
        for row in &closed_before {
            assert!(after_rows.contains(row), "{point:?}: committed closure never repeated");
        }
        if let Some(binding) = kept {
            assert_eq!(site.record().binding, Some(binding), "{point:?}: the established pepper is never regenerated");
        }
        println!("WP7C-C2-MOVED {point:?}: inode {} -> {}; logical {:?}; resumed, {} rows closed before", before.ino(), after.ino(), committed.database, closed_before.len());
    }
}

/// B1. A missing, damaged or foreign committed intent, and a retirement
/// record that contradicts the retired entry, refuse unchanged: nothing is
/// manufactured, the original (or retired) authority is preserved.
#[test]
fn missing_damaged_and_contradictory_committed_records_refuse_unchanged() {
    use stop::Stop;
    for (case, class) in [
        ("missing", "missing-intent"),
        ("damaged", "ambiguous-replacement"),
        ("foreign", "ambiguous-replacement"),
        ("contradicted retirement", "ambiguous-replacement"),
    ] {
        let (site, _) = provisioned(2, true);
        ledger(&site, 2);
        damage(&site, Condition::Inconsistent);
        let original = fs::read(site.database()).unwrap();
        let reference = examine(&site).reference.unwrap();
        let point = if case == "contradicted retirement" { Stop::AfterRetirement } else { Stop::AfterCommitment };
        stop::arm(point);
        let report = replace(&site, Mode::Disabled, &reference, false);
        assert_eq!(report.failure, Some(Failure::Stopped(point)));
        let attempt = site.root.join(RETIRED).join(report.store.unwrap().hex());
        let intent = attempt.join(record::NAME);
        match case {
            "missing" => fs::remove_file(&intent).unwrap(),
            "damaged" => fs::write(&intent, b"{\"format\":\"creatorcrate-authentication-pepper-loss\"}\n").unwrap(),
            "foreign" => {
                let mut loss = LossRecord::decode(&fs::read(&intent).unwrap()).unwrap();
                loss.installation = Identity::parse(&"cd".repeat(16)).unwrap();
                fs::write(&intent, loss.encode()).unwrap();
            }
            _ => {
                let path = attempt.join(completion::NAME);
                let mut found = completion::Completion::decode(&fs::read(&path).unwrap()).unwrap();
                found.disposition = completion::Disposition::Absent;
                fs::write(&path, found.encode()).unwrap();
            }
        }
        let before = state(&site);
        let examination = examine(&site);
        let failure = examination.failure.clone().unwrap_or_else(|| panic!("{case}: {examination:?}"));
        assert_eq!(failure.class(), class, "{case}: {failure:?}");
        assert!(examination.reference.is_none());
        for mode in [Mode::Disabled, enabled()] {
            let refused = replace(&site, mode, &"0".repeat(64), false);
            assert_eq!((refused.failure.as_ref().map(Failure::class), refused.progress), (Some(class), Progress::Unchanged), "{case}");
        }
        assert_eq!(state(&site), before, "{case}: nothing changed");
        let preserved = if point == Stop::AfterCommitment { site.database() } else { attempt.join(DIRECTORY).join(DATABASE) };
        assert_eq!(fs::read(preserved).unwrap(), original, "{case}: the original authority preserved");
        let installation = own(&site.root);
        assert_eq!(installation.open().map(drop), Err(AuthError::NotAdmitted(Standing::InterruptedPepperReplacement)), "{case}: startup refuses");
        assert!(installation.release().is_ok());
        println!("refused {case} ({class}): {failure}");
    }
}

const HOLDER_ENV: &str = "CREATORCRATE_WP7C_HOLDER";

/// Not a test of its own: the foreign holder process of
/// [`a_foreign_database_holder_refuses_unchanged`], run as a child of the
/// test executable. It holds a read transaction on the database until its
/// standard input closes.
#[test]
#[ignore]
fn pepper_loss_holder_child() {
    use std::io::{Read as _, Write as _};
    let Some(path) = std::env::var_os(HOLDER_ENV) else { return };
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("BEGIN").unwrap();
    let _: i64 = conn.query_row("SELECT count(*) FROM creation_operations", [], |row| row.get(0)).unwrap();
    let mut out = std::io::stdout();
    writeln!(out, "holder-ready").unwrap();
    out.flush().unwrap();
    let mut rest = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut rest);
    conn.execute_batch("COMMIT").unwrap();
}

/// A foreign holder of the database, released when its stdin closes.
fn holder(path: &std::path::Path) -> std::process::Child {
    use std::io::BufRead as _;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "authentication::pepper_loss::tests::pepper_loss_holder_child", "--nocapture", "--test-threads", "1"])
        .env(HOLDER_ENV, path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.as_mut().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "the holder ended early");
        if line.contains("holder-ready") {
            break;
        }
    }
    child
}

fn release_holder(mut child: std::process::Child) {
    drop(child.stdin.take());
    child.wait().unwrap();
}

/// B2. A real process holding the application database refuses the
/// examination, a fresh replacement and a resumption before anything
/// changes; once it is gone the resumption completes.
#[test]
fn a_foreign_database_holder_refuses_unchanged() {
    let (site, identity) = provisioned(2, true);
    ledger(&site, 2);
    let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
    damage(&site, Condition::AuthorityLost);
    let reference = examine(&site).reference.unwrap();
    let child = holder(&app(&site));
    let before = state(&site);
    let examination = examine(&site);
    assert_eq!(examination.failure.as_ref().map(Failure::class), Some("application-database-held"), "{examination:?}");
    let report = replace(&site, Mode::Disabled, &reference, true);
    assert_eq!((report.failure.as_ref().map(Failure::class), report.progress), (Some("application-database-held"), Progress::Unchanged));
    assert_eq!(state(&site), before);
    release_holder(child);
    stop::arm(stop::Stop::AfterRetirement);
    let reference = examine(&site).reference.unwrap();
    assert_eq!(replace(&site, Mode::Disabled, &reference, true).failure, Some(Failure::Stopped(stop::Stop::AfterRetirement)));
    let resumed = examine(&site).reference.unwrap();
    let child = holder(&app(&site));
    let before = state(&site);
    let report = replace(&site, Mode::Disabled, &resumed, true);
    assert_eq!((report.failure.as_ref().map(Failure::class), report.progress), (Some("application-database-held"), Progress::Unchanged));
    assert_eq!(state(&site), before, "refused before any closure page");
    release_holder(child);
    let report = replace(&site, Mode::Disabled, &examine(&site).reference.unwrap(), true);
    assert_replaced(&site, identity, former, &report, &Mode::Disabled, None, 2);
}

/// Leaves the change `change` committed only in the application database's
/// write-ahead log, its main file stale, as a crash after that commit
/// leaves it; the database keeps its file identity.
fn pending_log(site: &Site, change: impl FnOnce(&Connection)) {
    let path = app(site);
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    let conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    change(&conn);
    let (main, frames) = (fs::read(&path).unwrap(), fs::read(&wal).unwrap());
    conn.close().unwrap();
    assert!(!frames.is_empty());
    fs::write(&path, main).unwrap();
    fs::write(&wal, frames).unwrap();
}

/// B2 (authorized settlement). The attempt's own interrupted closure left
/// a committed page in the log: its resumption settles it through the
/// closure session and completes, reconciling the page. Under preserved
/// selection a pending log is never the attempt's own and refuses
/// unchanged.
#[test]
fn only_the_attempts_own_interrupted_closure_log_is_settled() {
    let (site, identity) = provisioned(2, true);
    ledger(&site, 4);
    let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
    damage(&site, Condition::AuthorityLost);
    let reference = examine(&site).reference.unwrap();
    stop::arm(stop::Stop::AfterRetirement);
    assert_eq!(replace(&site, Mode::Disabled, &reference, true).failure, Some(Failure::Stopped(stop::Stop::AfterRetirement)));
    pending_log(&site, |conn| {
        conn.execute(
            "UPDATE creation_operations SET state = 'closed', resolved_at = 2000000, updated_at = 2000000, outcome_code = ?1 WHERE operation_id = ?2",
            params![CLOSED_AFTER_PEPPER_LOSS, id(4)],
        )
        .unwrap();
    });
    // C2 (D11.5): the main file also moved to another inode since the
    // committing invocation; its log stays beside it.
    let committed = fs::metadata(app(&site)).unwrap().ino();
    change_database(&site, "moved");
    assert_ne!(fs::metadata(app(&site)).unwrap().ino(), committed);
    let examination = examine(&site);
    assert!(examination.resumable && examination.failure.is_none(), "{examination:?}");
    assert!(matches!(examination.application, Some(crate::persistence::pepper_loss::Examined::Pending { main: IdentityStanding::Established(_), .. })));
    let report = replace(&site, Mode::Disabled, &examination.reference.unwrap(), true);
    assert_replaced(&site, identity, former, &report, &Mode::Disabled, None, 2);
    let tally = report.closed.unwrap();
    assert_eq!((tally.baseline, tally.attempt, tally.invocation, tally.remaining), (0, 4, 3, 0), "the log's page reconciled, never repeated");
    assert!(!PathBuf::from(format!("{}-wal", app(&site).display())).exists(), "settled");

    let (site, _) = provisioned(2, true);
    ledger(&site, 2);
    damage(&site, Condition::AuthorityLost);
    let reference = examine(&site).reference.unwrap();
    stop::arm(stop::Stop::AfterRetirement);
    assert_eq!(replace(&site, Mode::Disabled, &reference, false).failure, Some(Failure::Stopped(stop::Stop::AfterRetirement)));
    pending_log(&site, |conn| operation(conn, &id(77_000), GENERATION, CLOSABLE, "issued", false));
    let before = state(&site);
    let examination = examine(&site);
    assert_eq!(examination.failure.as_ref().map(Failure::class), Some("application-journal-pending"));
    let report = replace(&site, Mode::Disabled, &"0".repeat(64), false);
    assert_eq!((report.failure.as_ref().map(Failure::class), report.progress), (Some("application-journal-pending"), Progress::Unchanged));
    assert_eq!(state(&site), before, "never settled without the attempt's authority");
}

/// N1. Successive replacements in one creation generation: the second
/// binds the first's closures as its previously closed baseline, never
/// closes them again, and accounts its own closures apart.
#[test]
fn successive_replacements_account_prior_and_current_closures_apart() {
    let (site, _) = provisioned(2, true);
    ledger(&site, 3);
    damage(&site, Condition::AuthorityLost);
    let reference = examine(&site).reference.unwrap();
    let first = replace(&site, Mode::Disabled, &reference, true);
    assert_eq!(first.progress, Progress::Confirmed, "{first:?}");
    let tally = first.closed.unwrap();
    assert_eq!((tally.baseline, tally.attempt, tally.invocation), (0, 3, 3));
    let first_closed: Vec<_> = rows(&site).0.into_iter().filter(|row| row.2.as_deref() == Some(CLOSED_AFTER_PEPPER_LOSS)).collect();
    let conn = Connection::open(app(&site)).unwrap();
    for n in [6_000, 6_001] {
        operation(&conn, &id(n), GENERATION, CLOSABLE, "accepted", false);
    }
    conn.close().unwrap();
    damage(&site, Condition::AuthorityLost);
    let examination = examine(&site);
    let accounting = *examination.accounting().unwrap();
    assert_eq!((accounting.accepted_closable, accounting.closed_after_loss), (2, 3));
    let second = replace(&site, enabled(), &examination.reference.unwrap(), true);
    assert_eq!(second.progress, Progress::Confirmed, "{second:?}");
    assert!(first.enrolled.is_some(), "the first replacement enrolled the identity");
    assert_eq!((second.enrolled, second.database), (None, first.enrolled), "the second reuses it, unchanged");
    let tally = second.closed.unwrap();
    assert_eq!((tally.baseline, tally.attempt, tally.invocation, tally.remaining), (3, 2, 2, 0), "prior closures are the baseline, not this attempt's");
    let intent = LossRecord::decode(&fs::read(site.root.join(RETIRED).join(second.store.unwrap().hex()).join(record::NAME)).unwrap()).unwrap();
    assert!(matches!(intent.closure, Closure::Close { pending: 2, closed: 3, .. }));
    let after = rows(&site).0;
    for row in &first_closed {
        assert!(after.contains(row), "a historical closure is never closed again");
    }
    assert_eq!(after.iter().filter(|row| row.2.as_deref() == Some(CLOSED_AFTER_PEPPER_LOSS)).count(), 5, "cumulative");
}

/// C2 (D11.3). Only an eligible, confirmed replacement enrolls, after its
/// credential preflight: examination, a refused confirmation and a refused
/// password enroll nothing. An enrollment established as not committed is
/// reported as a failure with nothing changed; one whose outcome cannot be
/// established is reported uncertain and nothing proceeds (no attempt
/// prepared, nothing committed); the next examination reports the identity
/// as committed, and the later attempt reuses it rather than writing
/// another.
#[test]
fn identity_enrollment_happens_only_inside_the_confirmed_preflight() {
    use crate::persistence::pepper_loss::enrollment_fault::{self, Fault};
    let (site, identity) = provisioned(2, true);
    ledger(&site, 2);
    let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
    damage(&site, Condition::AuthorityLost);
    let before = state(&site);
    let record_before = site.record();
    let reference = examine(&site).reference.unwrap();
    let refused = replace(&site, Mode::Disabled, &"f".repeat(64), false);
    assert_eq!((refused.failure, refused.progress, refused.enrolled), (Some(Failure::Reference), Progress::Unchanged, None));
    let refused = replace_with(&site, enabled(), Confirmations::all(&reference, &enabled(), false), Some((NEW_PASSWORD, "a different passphrase 9")));
    assert!(matches!(refused.failure, Some(Failure::Step(reconstruction::Failure::Password(_)))) && refused.progress == Progress::Unchanged, "{refused:?}");
    assert_eq!((state(&site), logical(&site)), (before.clone(), Ok(IdentityStanding::Absent)), "nothing enrolled or changed");

    enrollment_fault::arm(Fault::RolledBack);
    let report = replace(&site, Mode::Disabled, &reference, false);
    assert_eq!((report.failure.as_ref().map(Failure::class), report.progress, report.enrolled), (Some("identity-enrollment-failed"), Progress::Unchanged, None), "{report:?}");
    assert_eq!((site.snapshot(), logical(&site)), (before.0.clone(), Ok(IdentityStanding::Absent)), "established as not committed: nothing changed");
    // The writer session's transient log and shared memory changed the
    // directory metadata the reference binds: examined again, as the report
    // directs, the database still requires enrollment.
    let examination = examine(&site);
    assert_eq!(examination.application.as_ref().map(Application::identity), Some(IdentityStanding::Absent));
    let reference = examination.reference.unwrap();

    enrollment_fault::arm(Fault::Unresolved);
    let report = replace(&site, Mode::Disabled, &reference, false);
    assert_eq!(report.progress, Progress::EnrollmentUncertain, "{report:?}");
    assert!(report.failure.as_ref().is_some_and(Failure::uncertain));
    let proposed = report.enrolled.unwrap();
    assert_eq!((site.record().evidence, site.record().binding), (record_before.evidence.clone(), record_before.binding), "nothing committed: the lifecycle evidence is unchanged");
    assert!(!site.root.join(RETIRED).join(report.store.unwrap().hex()).exists(), "no attempt prepared");
    let installation = own(&site.root);
    let opened = installation.open().map(drop);
    assert!(matches!(opened, Err(AuthError::NotAdmitted(Standing::AuthorityLost { .. }))), "the original authority stays authoritative: {opened:?}");
    assert!(installation.release().is_ok());
    let examination = examine(&site);
    assert_eq!(examination.application.as_ref().map(Application::identity), Some(IdentityStanding::Established(proposed)), "the examination reports what was committed");
    assert_eq!(examination.prepared, 0);
    let renewed = examination.reference.unwrap();
    assert_ne!(renewed, reference);
    let report = replace(&site, Mode::Disabled, &renewed, false);
    let loss = assert_replaced(&site, identity, former, &report, &Mode::Disabled, None, 2);
    assert_eq!((report.enrolled, loss.database), (None, proposed), "reused, never a second identity");
}

/// G. Uncertain commitment and completion publications fence the owner and
/// are reconciled by the next examination before anything relies on them.
#[test]
fn uncertain_publications_are_fenced_and_reconciled() {
    for pass in [0, 1] {
        let (site, identity) = provisioned(2, true);
        let Evidence::Active { store: former, .. } = site.record().evidence else { unreachable!() };
        damage(&site, Condition::AuthorityLost);
        let reference = examine(&site).reference.unwrap();
        let installation = own(&site.root);
        let program = program();
        let mut entry = || Ok((text(NEW_PASSWORD), text(NEW_PASSWORD)));
        let database = app(&site);
        faults::arm_after(Fault::TransitionUnconfirmed, pass);
        let report = super::replace(
            &installation,
            Request { database: &database, mode: enabled(), declaration: &reference, acknowledgement: &reference, confirmation: &reference, disabled: None, closure: None, entry: &mut entry, program: &program, now: &now },
        );
        let expected = if pass == 0 { Progress::CommitmentUncertain } else { Progress::CompletionUncertain };
        assert_eq!(report.progress, expected);
        assert!(report.failure.as_ref().is_some_and(Failure::uncertain));
        assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
        assert!(installation.release().is_ok());
        let examination = examine(&site);
        if pass == 0 {
            assert!(examination.resumable);
            let resumed = replace(&site, enabled(), &examination.reference.unwrap(), false);
            assert_replaced(&site, identity, former, &resumed, &enabled(), None, 2);
        } else {
            assert_eq!(examination.failure, Some(Failure::Healthy));
            assert!(examination.completed.is_some());
        }
    }
}

/// G. Ambiguous material is never deleted or attributed: beside a valid loss
/// record, an unidentified `authentication/`; and a loss record naming
/// another attempt.
#[test]
fn ambiguous_material_is_never_touched() {
    let (site, _) = provisioned(2, true);
    damage(&site, Condition::RetiredStore);
    let reference = examine(&site).reference.unwrap();
    stop::arm(stop::Stop::AfterRetirement);
    assert_eq!(replace(&site, Mode::Disabled, &reference, false).failure, Some(Failure::Stopped(stop::Stop::AfterRetirement)));
    fs::create_dir(site.root.join(DIRECTORY)).unwrap();
    fs::set_permissions(site.root.join(DIRECTORY), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(site.database(), b"not the attempt's own database, larger than a header .............................................................").unwrap();
    fs::set_permissions(site.database(), fs::Permissions::from_mode(0o600)).unwrap();
    let before = state(&site);
    let examination = examine(&site);
    assert_eq!(examination.failure, Some(Failure::Ambiguous));
    assert!(examination.reference.is_none());
    let report = replace(&site, Mode::Disabled, &"0".repeat(64), false);
    assert_eq!((report.failure, report.progress), (Some(Failure::Ambiguous), Progress::Unchanged));
    assert_eq!(state(&site), before);
    // A loss record that names another installation is refused unchanged.
    fs::remove_dir_all(site.root.join(DIRECTORY)).unwrap();
    let Evidence::Replacing { store, .. } = site.record().evidence else { unreachable!() };
    let path = site.root.join(RETIRED).join(store.hex()).join(record::NAME);
    let mut loss = LossRecord::decode(&fs::read(&path).unwrap()).unwrap();
    loss.installation = Identity::parse(&"cd".repeat(16)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&path, loss.encode()).unwrap();
    let before = state(&site);
    assert_eq!(examine(&site).failure, Some(Failure::LossRecord(record::Defect::Foreign)));
    assert_eq!(state(&site), before);
}

fn recovery_examination(site: &Site, export: &str, key: &str) -> Recovery {
    let installation = own(&site.root);
    let examination = wp7b::examine(&installation, &site.out.join(export), &site.out.join(key));
    assert!(installation.release().is_ok());
    examination
}

/// H (D09). A former export is preserved and refused as pepper-declared-lost
/// only on authentic identification against trusted loss records; a wrong
/// key or another installation's material keeps its existing refusal; a new
/// export of the replacement pepper verifies; successive replacements keep
/// every superseded binding identifiable.
#[test]
fn former_exports_are_refused_as_declared_lost_across_successive_replacements() {
    let (site, _) = provisioned(2, true);
    let other = self::site();
    other.exported(true);
    fs::copy(other.out.join("a.export"), site.out.join("foreign.export")).unwrap();
    fs::copy(other.out.join("a.key"), site.out.join("foreign.key")).unwrap();
    let original = fs::read(site.out.join("a.export")).unwrap();
    damage(&site, Condition::AuthorityLost);
    let reference = examine(&site).reference.unwrap();
    assert_eq!(replace(&site, Mode::Disabled, &reference, false).progress, Progress::Confirmed);
    assert_eq!(fs::read(site.out.join("a.export")).unwrap(), original, "the former export is preserved");
    for (export, key, expected) in [
        ("a.export", "a.key", MaterialRefusal::DeclaredLost),
        ("a.export", "foreign.key", MaterialRefusal::IncorrectBinding),
        ("foreign.export", "foreign.key", MaterialRefusal::Foreign),
    ] {
        let examination = recovery_examination(&site, export, key);
        assert_eq!(examination.failure, Some(wp7b::Failure::Recovery(expected)), "{export} {key}");
        assert!(!examination.verified);
    }
    // The new export of the replacement pepper verifies, cryptographically.
    assert_eq!(site.export("b.export", "b.key").publication, Disposition::Verified);
    let verified = recovery_examination(&site, "b.export", "b.key");
    assert!(verified.verified && verified.failure == Some(wp7b::Failure::Healthy));
    // A second declared loss: both former peppers stay identified.
    damage(&site, Condition::AuthorityLost);
    let reference = examine(&site).reference.unwrap();
    assert_eq!(replace(&site, enabled(), &reference, false).progress, Progress::Confirmed);
    for export in ["a", "b"] {
        let examination = recovery_examination(&site, &format!("{export}.export"), &format!("{export}.key"));
        assert_eq!(examination.failure, Some(wp7b::Failure::Recovery(MaterialRefusal::DeclaredLost)), "{export}");
    }
    let records = fs::read_dir(site.root.join(RETIRED)).unwrap().filter(|entry| entry.as_ref().unwrap().path().join(record::NAME).exists()).count();
    assert_eq!(records, 2, "every loss record kept");
    assert_eq!(site.export("c.export", "c.key").publication, Disposition::Verified);

    // Version 1 bound no pepper: its loss record says so, and nothing about
    // former material is claimed.
    let (site, identity) = provisioned(1, false);
    damage(&site, Condition::AuthorityLost);
    let reference = examine(&site).reference.unwrap();
    let report = replace(&site, Mode::Disabled, &reference, false);
    let Evidence::Active { .. } = site.record().evidence else { unreachable!() };
    let loss = LossRecord::decode(&fs::read(site.root.join(RETIRED).join(report.store.unwrap().hex()).join(record::NAME)).unwrap()).unwrap();
    assert_eq!(loss.former_binding, None);
    assert!(!super::superseded(&own_released(&site), identity, report.store.unwrap(), &Binding::compute(PEPPER, identity).unwrap()));
}

/// An owner for a read-only check; released when dropped.
fn own_released(site: &Site) -> Installation {
    own(&site.root)
}

/// N (D10). The measured Rust heap of the examination and of a whole
/// replacement with closure stays within the reservations made in approved
/// terms; SQLite's own allocations of the application connection stay within
/// the one connection allowance used sequentially.
#[test]
fn the_working_sets_stay_within_their_reservations() {
    for mode in [Mode::Disabled, enabled()] {
        let (site, _) = provisioned(2, true);
        ledger(&site, CLOSURE_PAGE as u64 + 1);
        damage(&site, Condition::Inconsistent);
        let installation = own(&site.root);
        let (examination, examined) = crate::allocations::measure_charged(|| super::examine(&installation, &app(&site), NOW));
        assert!(installation.release().is_ok());
        let reference = examination.reference.unwrap();
        let reserved_examination = EXAMINATION_BYTES;
        assert!(examined <= reserved_examination, "examination: measured {examined} > reserved {reserved_examination}");
        let installation = own(&site.root);
        let program = program();
        let mut entry = || Ok((text(NEW_PASSWORD), text(NEW_PASSWORD)));
        let database = app(&site);
        let disabled = (mode == Mode::Disabled).then_some(reference.as_str());
        let request = Request { database: &database, mode: mode.clone(), declaration: &reference, acknowledgement: &reference, confirmation: &reference, disabled, closure: Some(&reference), entry: &mut entry, program: &program, now: &now };
        // SAFETY: SQLite's process-wide memory statistics.
        let base = unsafe {
            rusqlite::ffi::sqlite3_memory_highwater(1);
            rusqlite::ffi::sqlite3_memory_used()
        };
        let (report, peak) = crate::allocations::measure_charged(|| super::replace(&installation, request));
        // SAFETY: as above.
        let sqlite = unsafe { rusqlite::ffi::sqlite3_memory_highwater(0) } - base;
        assert!(installation.release().is_ok());
        assert_eq!(report.progress, Progress::Confirmed, "{report:?}");
        let enabled = matches!(mode, Mode::Enabled { .. });
        let octets = reconstruction::replacement_octets(&mode);
        let reserved = CONNECTION_BYTES + standing_bytes(octets) + reconstruction::working_bytes(enabled) + WORKING_BYTES;
        assert!(peak <= reserved, "{}: measured {peak} > reserved {reserved}", mode.name());
        assert!(sqlite <= CONNECTION_BYTES as i64, "SQLite {sqlite} > connection allowance {CONNECTION_BYTES}");
        println!(
            "WP7C-PEPPER-LOSS-BYTES {}: examination measured {examined} of {reserved_examination}; replacement with {} closed rows measured {peak} of {reserved} (recovery {RECOVERY_BYTES}, reference {REFERENCE_BYTES}, access {WORKING_BYTES}); SQLite high water beyond base {sqlite} of {CONNECTION_BYTES}",
            mode.name(),
            report.closed.unwrap().invocation,
        );
    }
}

/// The actual worker's environment for `site`.
fn worker_command(site: &Site, args: &[&str]) -> Command {
    let tmp = site.out.parent().unwrap().join("tmp");
    let _ = fs::create_dir(&tmp);
    let mut command = Command::new(worker());
    command
        .args(args)
        .env_clear()
        .env("APP_DATA_ROOT", &site.root)
        .env("DATABASE_PATH", app(site))
        .env("PROJECTS_ROOT", &site.projects)
        .env("TMPDIR", &tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn json(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|error| panic!("{error}: {stdout}"))
}

/// The actual worker executable: examination and disabled replacement
/// without a terminal (exit statuses 0, 1 and 2), and enabled replacement
/// reading the password through a real pseudo-terminal without echo; no
/// secret, owner key, fingerprint or operation identity in any output.
#[test]
fn the_actual_worker_examines_and_replaces() {
    let (site, _) = provisioned(2, true);
    ledger(&site, 3);
    damage(&site, Condition::Inconsistent);
    let root = site.root.to_string_lossy().into_owned();
    let output = worker_command(&site, &["--examine-pepper-loss", &root]).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let report = json(&stdout);
    assert_eq!((report["outcome"].as_str(), report["observed_condition"].as_str()), (Some("eligible"), Some("authority-inconsistent")));
    assert_eq!(report["application"]["accounting"]["accepted_closable_no_effect"], 3);
    assert_eq!(report["application"]["logical_identity"]["standing"], "enrollment-required");
    assert_eq!(report["changed"], "nothing");
    let reference = report["reference"].as_str().unwrap().to_owned();
    for secret in [PEPPER, OWNER, FINGERPRINT, &id(1)] {
        assert!(!stdout.contains(secret), "no secret or per-record identity");
    }
    // Invalid invocations: exit 2, nothing owned or changed.
    let before = state(&site);
    for args in [
        vec!["--replace-lost-pepper", root.as_str()],
        vec!["--replace-lost-pepper", root.as_str(), "--mode", "disabled", "--declare-pepper-irrecoverable", &reference, "--acknowledge-ownership-loss", &reference, "--confirm-pepper-replacement", &reference],
        vec!["--replace-lost-pepper", root.as_str(), "--declare-pepper-irrecoverable", &reference, "--acknowledge-ownership-loss", &reference, "--confirm-pepper-replacement", &reference],
        vec!["--replace-lost-pepper", root.as_str(), "--mode", "enabled", "--declare-pepper-irrecoverable", &reference, "--acknowledge-ownership-loss", &reference, "--confirm-pepper-replacement", &reference],
        vec!["--replace-lost-pepper", root.as_str(), "--mode", "disabled", "--acknowledge-ownership-loss", &reference, "--confirm-pepper-replacement", &reference, "--confirm-disabled-authentication", &reference],
        vec!["--replace-lost-pepper", root.as_str(), "--mode", "disabled", "--declare-pepper-irrecoverable", "short", "--acknowledge-ownership-loss", &reference, "--confirm-pepper-replacement", &reference, "--confirm-disabled-authentication", &reference],
    ] {
        let output = worker_command(&site, &args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
    assert_eq!(state(&site), before);
    // A stale reference: exit 1, nothing changed.
    let wrong = "e".repeat(64);
    let output = worker_command(&site, &["--replace-lost-pepper", &root, "--mode", "disabled", "--declare-pepper-irrecoverable", &wrong, "--acknowledge-ownership-loss", &wrong, "--confirm-pepper-replacement", &wrong, "--confirm-disabled-authentication", &wrong]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(json(&String::from_utf8_lossy(&output.stdout))["refusal"], "stale-reference");
    assert_eq!(state(&site), before);

    // Enabled replacement through a pseudo-terminal, with closure.
    let args = [
        "--replace-lost-pepper", root.as_str(), "--operator-username", "  Operator.One ", "--mode", "enabled",
        "--close-unexecuted-creation-operations", reference.as_str(), "--confirm-pepper-replacement", reference.as_str(),
        "--acknowledge-ownership-loss", reference.as_str(), "--declare-pepper-irrecoverable", reference.as_str(),
    ];
    let (status, stdout, stderr, seen, _) = run_worker_on(&site, &args, |master, seen, _| {
        assert!(read_until(master, seen, "New operator password: "));
        write_master(master, format!("{NEW_PASSWORD}\r").as_bytes());
        assert!(read_until(master, seen, "Confirm the new operator password: "));
        write_master(master, format!("{NEW_PASSWORD}\r").as_bytes());
    });
    assert_eq!(status.code(), Some(0), "{stdout} {stderr}");
    let report = json(&stdout);
    assert_eq!(report["outcome"], "replaced");
    assert_eq!(report["operator_username"], "operator.one");
    assert_eq!(report["closure"], "close-unexecuted");
    assert_eq!(report["closed_after_pepper_loss"]["rows"], 3);
    assert_eq!(report["closure_accounting"]["previously_closed"], 0);
    assert_eq!(report["closure_accounting"]["closed_by_this_attempt"], 3);
    assert_eq!(report["closure_accounting"]["cumulative_after_pepper_loss"], 3);
    assert_eq!(report["recovery_export"], "required-before-restart");
    assert_eq!(report["identity_enrollment"], "enrolled");
    let enrolled = report["application_database_identity"].as_str().unwrap().to_owned();
    assert_eq!(logical(&site), Ok(IdentityStanding::Established(crate::persistence::identity::DatabaseIdentity::parse(&enrolled).unwrap())));
    assert!(report["next"].as_str().unwrap().contains("--export-pepper-recovery"));
    assert!(!seen.contains(NEW_PASSWORD) && !stdout.contains(NEW_PASSWORD) && !stderr.contains(NEW_PASSWORD));
    let (authority, _) = authority(&site);
    assert!(!stdout.contains(&authority.csrf_pepper) && !stdout.contains(PEPPER));
    // Healthy now: examination refuses (exit 1) and reports the completed loss.
    let output = worker_command(&site, &["--examine-pepper-loss", &root]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let report = json(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(report["refusal"], "healthy-authority");
    assert_eq!(report["completed_replacement"]["mode"], "enabled");
    assert_eq!(report["application"]["accounting"]["closed_after_pepper_loss"], 3);
    assert_eq!(report["application"]["logical_identity"]["identity"].as_str(), Some(enrolled.as_str()));
}

/// [`run_worker`] with the real application database configured.
fn run_worker_on(site: &Site, args: &[&str], drive: impl FnOnce(&std::os::fd::OwnedFd, &mut Vec<u8>, u32)) -> (std::process::ExitStatus, String, String, String, libc::tcflag_t) {
    // `run_worker` configures `DATABASE_PATH` as `<root>/creatorcrate.db`,
    // which is where this database is.
    assert_eq!(app(site), site.root.join("creatorcrate.db"));
    run_worker(site, args, drive)
}

/// The loss record's own path is reached only relative to the attempt.
#[test]
fn the_loss_record_is_exact_and_private() {
    let (site, _) = provisioned(1, true);
    damage(&site, Condition::Corrupt);
    let reference = examine(&site).reference.unwrap();
    let report = replace(&site, enabled(), &reference, false);
    assert_eq!(report.progress, Progress::Confirmed);
    let path = site.root.join(RETIRED).join(report.store.unwrap().hex()).join(record::NAME);
    let meta = fs::symlink_metadata(&path).unwrap();
    assert_eq!((meta.mode() & 0o7777, meta.nlink()), (0o600, 1));
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("\"declaration\":\"operator\"") && text.contains("\"former_binding\":\"none\"") && text.contains("\"former_evidence_version\":1"));
    assert!(text.contains("\"application_database\":\"") && !text.contains("\"application_inode\"") && !text.contains("\"retirement\""), "the intent binds the logical identity and records no retirement claim");
    for secret in [PEPPER, NEW_PASSWORD, SECRET] {
        assert!(!text.contains(secret));
    }
}

const S07_ENV: &str = "CREATORCRATE_WP7C_S07";
const S07_DIR_ENV: &str = "CREATORCRATE_WP7C_S07_DIR";
const S07_CRASH_ENV: &str = "CREATORCRATE_WP7C_S07_CRASH";

/// The S07 scenarios the remount verification resumes after the remount,
/// and the two it expects refused.
const S07_RESUMED: [&str; 4] = ["pending-log", "retired", "established", "moved"];

/// Not a test of its own: the child process of the `pending-log` S07
/// scenario. It runs the confirmed disabled replacement with closure of the
/// installation named in its environment and is killed (SIGKILL) inside the
/// closure session after its first committed page, its writer connection
/// open, as a crash leaves it.
#[test]
#[ignore]
fn s07_crash_child() {
    let Some(given) = std::env::var_os(S07_CRASH_ENV) else { return };
    let given = given.into_string().unwrap();
    let (root, reference) = given.split_once('\n').unwrap();
    let root = PathBuf::from(root);
    let installation = own(&root);
    let program = program();
    let mut entry = || Ok((text(NEW_PASSWORD), text(NEW_PASSWORD)));
    let database = root.join("creatorcrate.db");
    crate::persistence::pepper_loss::stop::abort_after(1);
    let request = Request {
        database: &database,
        mode: Mode::Disabled,
        declaration: reference,
        acknowledgement: reference,
        confirmation: reference,
        disabled: Some(reference),
        closure: Some(reference),
        entry: &mut entry,
        program: &program,
        now: &now,
    };
    let report = super::replace(&installation, request);
    panic!("the closure session was not killed: {report:?}");
}

/// The rows closed with the reserved code, read through a read-only
/// connection that includes the log and never checkpoints it.
fn closed_rows(database: &std::path::Path) -> Vec<(String, String, Option<i64>)> {
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(database, flags).unwrap();
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true).unwrap();
    let rows = conn
        .prepare("SELECT operation_id, state, resolved_at FROM creation_operations WHERE outcome_code = ?1 ORDER BY operation_id")
        .unwrap()
        .query_map([CLOSED_AFTER_PEPPER_LOSS], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    conn.close().unwrap();
    rows
}

/// A digest of every object under `root` (names, kinds, modes and bytes).
fn tree_digest(root: &std::path::Path) -> String {
    use sha2::Digest as _;
    fn walk(path: &std::path::Path, hasher: &mut sha2::Sha256) {
        let mut entries: Vec<_> = fs::read_dir(path).unwrap().map(|entry| entry.unwrap().path()).collect();
        entries.sort();
        for entry in entries {
            let meta = fs::symlink_metadata(&entry).unwrap();
            hasher.update(entry.to_string_lossy().as_bytes());
            hasher.update(meta.mode().to_le_bytes());
            if meta.is_dir() {
                walk(&entry, hasher);
            } else if meta.is_file() {
                hasher.update(fs::read(&entry).unwrap());
            }
        }
    }
    let mut hasher = sha2::Sha256::new();
    walk(root, &mut hasher);
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn s07_write(dir: &std::path::Path, scenario: &str, name: &str, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(dir.join(scenario)).unwrap();
    fs::write(dir.join(scenario).join(name), bytes).unwrap();
}

fn s07_read(dir: &std::path::Path, scenario: &str, name: &str) -> Vec<u8> {
    fs::read(dir.join(scenario).join(name)).unwrap_or_else(|error| panic!("{scenario}/{name}: {error}"))
}

fn s07_root(dir: &std::path::Path, scenario: &str) -> PathBuf {
    PathBuf::from(String::from_utf8(s07_read(dir, scenario, "root")).unwrap())
}

fn s07_stat(label: &str, scenario: &str, database: &std::path::Path) {
    let meta = fs::metadata(database).unwrap();
    println!("WP7C-C2-S07 {label} {scenario}: device {} ({}:{}) inode {}", meta.dev(), libc::major(meta.dev()), libc::minor(meta.dev()), meta.ino());
}

/// Not a test of its own: the phases of the actual remount verification
/// (`test-results/naa/wp7-c-c2/tools/fixture.sh`, set `remount`), on the
/// package-owned ext4 image; the state between phases is kept under the
/// directory named by [`S07_DIR_ENV`] on the same image.
///
/// - `prepare`: committed interrupted attempts — `pending-log` (killed
///   inside closure after one committed page of 600 rows, the log
///   pending), `retired`, `moved` and `substituted` (after retirement),
///   `established` (the replacement pepper durably established) — and `c1`,
///   damaged and unidentified, for the retained C1 executable;
/// - `after-remount`: `moved` copied to another inode, `substituted`
///   replaced by a database differing only in its logical identity;
/// - `verify`: every resumed scenario completed forward only (intent
///   byte-identical, earlier closures never repeated, an established pepper
///   kept, the logical identity unchanged, settled), and the refused one
///   left exactly as it was.
#[test]
#[ignore]
fn s07_remount_phase() {
    let (Ok(phase), Some(dir)) = (std::env::var(S07_ENV), std::env::var_os(S07_DIR_ENV)) else { return };
    let dir = PathBuf::from(dir);
    match phase.as_str() {
        "prepare" => s07_prepare(&dir),
        "after-remount" => s07_after_remount(&dir),
        "verify" => s07_verify(&dir),
        other => panic!("unknown phase {other}"),
    }
}

fn s07_prepare(dir: &std::path::Path) {
    use stop::Stop;
    for scenario in ["pending-log", "retired", "established", "moved", "substituted", "c1"] {
        let (site, _) = provisioned(2, true);
        ledger(&site, if scenario == "pending-log" { CLOSURE_PAGE as u64 + 100 } else { 3 });
        damage(&site, Condition::AuthorityLost);
        s07_write(dir, scenario, "root", site.root.to_string_lossy().as_bytes());
        s07_write(
            dir,
            scenario,
            "env",
            format!("APP_DATA_ROOT={}\nDATABASE_PATH={}\nPROJECTS_ROOT={}\n", site.root.display(), app(&site).display(), site.projects.display()),
        );
        if scenario == "c1" {
            std::mem::forget(site);
            continue;
        }
        let reference = examine(&site).reference.unwrap();
        if scenario == "pending-log" {
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "authentication::pepper_loss::tests::s07_crash_child", "--nocapture", "--test-threads", "1"])
                .env(S07_CRASH_ENV, format!("{}\n{reference}", site.root.display()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGKILL), "killed inside the closure session: {status:?}");
            let log = fs::metadata(format!("{}-wal", app(&site).display())).unwrap();
            assert!(log.len() > 0, "the log holds the committed page");
            assert_eq!(closed_rows(&app(&site)).len() as i64, CLOSURE_PAGE, "one committed page, only in the log");
        } else {
            let point = if scenario == "established" { Stop::AfterEstablishment } else { Stop::AfterRetirement };
            stop::arm(point);
            assert_eq!(replace(&site, Mode::Disabled, &reference, true).failure, Some(Failure::Stopped(point)), "{scenario}");
        }
        let Evidence::Replacing { store, .. } = site.record().evidence else { panic!("{scenario}: not committed") };
        let attempt = site.root.join(RETIRED).join(store.hex());
        s07_write(dir, scenario, "intent", fs::read(attempt.join(record::NAME)).unwrap());
        let closed: Vec<String> = closed_rows(&app(&site)).iter().map(|row| format!("{row:?}")).collect();
        s07_write(dir, scenario, "closed", closed.join("\n"));
        if scenario == "established" {
            let examination = examine(&site);
            let Some(Found::Replacement { binding, .. }) = examination.phase.as_ref().map(|phase| phase.found.clone()) else { panic!("not established") };
            s07_write(dir, scenario, "binding", binding.hex());
        }
        s07_stat("before-remount", scenario, &app(&site));
        std::mem::forget(site);
    }
}

fn s07_after_remount(dir: &std::path::Path) {
    let moved = s07_root(dir, "moved").join("creatorcrate.db");
    let copy = moved.with_file_name("moved-copy.db");
    fs::copy(&moved, &copy).unwrap();
    fs::rename(&copy, &moved).unwrap();
    let substituted = s07_root(dir, "substituted").join("creatorcrate.db");
    let copy = substituted.with_file_name("substitute.db");
    fs::copy(&substituted, &copy).unwrap();
    let conn = Connection::open(&copy).unwrap();
    conn.execute("UPDATE app_meta SET value = ?1 WHERE key = ?2", [OTHER_DATABASE, crate::persistence::identity::IDENTITY_KEY]).unwrap();
    conn.close().unwrap();
    fs::rename(&copy, &substituted).unwrap();
    for scenario in ["pending-log", "retired", "established", "moved", "substituted", "c1"] {
        s07_stat("after-remount", scenario, &s07_root(dir, scenario).join("creatorcrate.db"));
    }
    let root = s07_root(dir, "substituted");
    s07_write(dir, "substituted", "tree", tree_digest(root.parent().unwrap()));
}

fn s07_verify(dir: &std::path::Path) {
    for scenario in S07_RESUMED {
        let root = s07_root(dir, scenario);
        let database = root.join("creatorcrate.db");
        // Before anything here opens the database (a read-only connection
        // leaves an empty log behind).
        assert!(!PathBuf::from(format!("{}-wal", database.display())).exists(), "{scenario}: settled by the resumption's checked closure");
        let intent = s07_read(dir, scenario, "intent");
        let loss = LossRecord::decode(&intent).unwrap();
        assert_eq!(fs::read(root.join(RETIRED).join(loss.store.hex()).join(record::NAME)).unwrap(), intent, "{scenario}: the intent never rewritten");
        let record = Record::decode(&fs::read(root.join(EVIDENCE)).unwrap()).unwrap();
        assert_eq!(record.evidence, Evidence::Active { installation: loss.installation, store: loss.store }, "{scenario}: active, the committed store");
        if scenario == "established" {
            assert_eq!(record.binding.map(|binding| binding.hex()), Some(String::from_utf8(s07_read(dir, scenario, "binding")).unwrap()), "the established pepper is never regenerated");
        }
        let installation = own(&root);
        let opened = installation.open().unwrap();
        assert_eq!((opened.opened_authority().store, opened.opened_authority().enabled), (loss.store, false), "{scenario}: the final authority");
        opened.close().unwrap();
        assert!(installation.release().is_ok());
        let earlier = String::from_utf8(s07_read(dir, scenario, "closed")).unwrap();
        let now_closed: Vec<String> = closed_rows(&database).iter().map(|row| format!("{row:?}")).collect();
        for row in earlier.lines().filter(|line| !line.is_empty()) {
            assert!(now_closed.iter().any(|found| found == row), "{scenario}: a committed closure never repeated ({row})");
        }
        let Closure::Close { pending, closed, .. } = loss.closure else { panic!("closure selected") };
        assert_eq!(now_closed.len() as u64, pending + closed, "{scenario}: exactly the population closed");
        let conn = Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let standing = crate::persistence::identity::read(&conn).unwrap();
        let generation: String = conn.query_row("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'", [], |row| row.get(0)).unwrap();
        conn.close().unwrap();
        assert_eq!((standing, generation.as_str()), (Ok(IdentityStanding::Established(loss.database)), GENERATION), "{scenario}: logical identity and generation unchanged");
        println!("WP7C-C2-S07 verified {scenario}: logical {:?}, store {:?}, {} rows closed ({} before the remount)", loss.database, loss.store, now_closed.len(), earlier.lines().filter(|line| !line.is_empty()).count());
    }
    let root = s07_root(dir, "substituted");
    assert_eq!(tree_digest(root.parent().unwrap()), String::from_utf8(s07_read(dir, "substituted", "tree")).unwrap(), "the refused substitution changed nothing");
    println!("WP7C-C2-S07 verified substituted: refused, unchanged");
}
