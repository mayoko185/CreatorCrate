//! Social Preparation: the sessions in which the posting helper prepares a
//! published release's posts, what each has authorized, and where each of the
//! release's platforms stands.
//!
//! **A session** is `issued` with a launch intent, `redeemed` once by whoever
//! holds that intent, then `finished`, `expired` or `superseded`. A release
//! has at most one that is live (issued or redeemed). It keeps the assets it
//! was made for as they were; what may be fetched is exactly those.
//!
//! **Two ways in.** The operator prepares a release or issues an unredeemed
//! session again, each a keyed creation. The helper has no operator's
//! authority: it holds the launch intent, then the bearer token it redeemed
//! that for, and only their digests are stored. Every decision here for a
//! helper takes the digest its request's own authority derived, finds the
//! session by it or compares it with the one the request names, and does so
//! in the transaction that decides; until then nothing of any session is
//! told ([`Refusal`] codes tell an unknown session and a wrong token alike).
//!
//! **What a token still allows** depends on when and for what ([`Use`]):
//! preparing ends with the attempt's deadline, or when the session does;
//! confirming a post and the release's link outlive the attempt by a day.
//!
//! **One order.** Redeeming a session, issuing another in its place and
//! preparing anew each decide on the session as the one before left it, as
//! every one is a transaction of the one write owner.

use rusqlite::{Connection, OptionalExtension, params};

use super::category::management::js_trim;
use super::creation::{Claims, Decided, Refusal};
use super::records::Write;
use super::settings::{OPEN_LOCALLY_KEY, random_id};
use super::{PersistenceError, Store, releases};
use crate::authentication::admission::CapabilityDigest;
use crate::durable::{Names, Relation, relation};
use crate::reads::snapshot::{Halt, Snapshot};

pub const ENABLED_KEY: &str = "social_prep.enabled";
pub const PLATFORMS_KEY: &str = "social_prep.platforms";
/// Settings that cannot be saved.
pub const SETTINGS_INVALID: &str = "SOCIAL_PREP_SETTINGS_INVALID";

// Refusals of a preparation, as its receipt records them.
pub const DISABLED: &str = "SOCIAL_PREP_DISABLED";
pub const VALIDATION_FAILED: &str = "VALIDATION_FAILED";
pub const ATTEMPT_IN_PROGRESS: &str = "ATTEMPT_IN_PROGRESS";
pub const UNKNOWN_PLATFORM: &str = "UNKNOWN_PLATFORM";
pub const PLATFORM_NOT_PREPARED: &str = "PLATFORM_NOT_PREPARED";
pub const REPREPARE_REQUIRED: &str = "REPREPARE_REQUIRED";
pub const NOTHING_RETRYABLE: &str = "NOTHING_RETRYABLE";
pub const ATTEMPT_NOT_REISSUABLE: &str = "ATTEMPT_NOT_REISSUABLE";

// Refusals of a helper.
pub const INVALID_INTENT: &str = "invalid_intent";
pub const TOKEN_INVALID: &str = "token_invalid";
pub const TOKEN_EXPIRED: &str = "token_expired";
pub const SUPERSEDED: &str = "attempt_superseded";
pub const FINISHED: &str = "attempt_finished";
pub const NOT_ACTIVE: &str = "attempt_not_active";
/// Neither redeemed nor finished: nothing outlives it.
pub const NOT_ELIGIBLE: &str = "attempt_not_eligible";
pub const PLATFORM_NOT_IN_RELEASE: &str = "platform_not_in_release";
pub const INVALID_TRANSITION: &str = "invalid_status_transition";
pub const NOT_OWNED: &str = "confirmation_target_not_owned";
pub const CONFLICT: &str = "confirmation_conflict";
pub const NOT_READY: &str = "platform_not_ready";
pub const LINK_NOT_ELIGIBLE: &str = "release_link_not_eligible";
pub const ASSET_NOT_IN_PREPARATION: &str = "asset_not_in_preparation";
pub const ASSET_UNAVAILABLE: &str = "asset_unavailable";

const BLOCKING: &str = "blocking";
/// How long a redeemed session prepares, how long without a sign of it, and
/// how long its token confirms posts afterwards.
const ATTEMPT: &str = "+30 minutes";
const QUIET: &str = "+15 minutes";
const CONFIRMATION: &str = "+24 hours";

/// The records of the reads of this module, after every other read's.
pub mod tag {
    /// Why a helper is told nothing else: the refusal's code.
    pub const REFUSED: u8 = 130;
    /// A session: id, release, state, when its attempt ends.
    pub const SESSION: u8 = 131;
    /// Where a platform of a release stands: release, platform, whether it is
    /// chosen, status, attempts, prepared, posted, updated.
    pub const PLATFORM: u8 = 132;
    /// Likewise as a helper is told of one: platform, status, detail code,
    /// attempts, prepared, posted.
    pub const PREPARING: u8 = 133;
    /// How many of a release's chosen platforms are posted, and how many
    /// there are.
    pub const COMPLETION: u8 = 134;
    /// The release's link.
    pub const LINK: u8 = 135;
    /// The file of an authorized asset as it is recorded now: project
    /// directory, path in it, filename, media type.
    pub const FILE: u8 = 136;
    /// What was prepared: the release's title and description, its project's
    /// directory, and the folder other machines have the projects in.
    pub const PREPARED: u8 = 137;
    /// An asset it was prepared with: id, role, order, filename, extension,
    /// media type, size, path in the project, whether it was present.
    pub const PREPARED_ASSET: u8 = 138;
    /// What the operator can do about the release's preparation: `reissue`,
    /// `activate` or `reprepare`, and for the first the session.
    pub const ACTION: u8 = 139;
}

/// The launch of a session: the digest of its intent, and until when it can
/// be redeemed.
#[derive(Debug, PartialEq, Eq)]
pub struct Launch {
    pub digest: String,
    pub expires_at: String,
}

impl Launch {
    /// `YYYY-MM-DD HH:MM:SS` and 64 lowercase hexadecimal digits.
    pub fn sound(&self) -> bool {
        let digest = self.digest.len() == 64 && self.digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let form = self.expires_at.len() == 19
            && self.expires_at.bytes().enumerate().all(|(at, b)| match at {
                4 | 7 => b == b'-',
                10 => b == b' ',
                13 | 16 => b == b':',
                _ => b.is_ascii_digit(),
            });
        digest && form
    }
}

/// A session a keyed creation issued, as it stands now. It never tells a
/// digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub session: String,
    pub release: i64,
    pub kind: String,
    pub state: String,
    /// The platforms it was issued for, separated by commas.
    pub platforms: String,
}

/// What a helper uses its token for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// Fetching the assets, and telling how the attempt goes.
    Attempt,
    /// Confirming posts, and the release's link.
    Afterwards,
}

/// A redeemed session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redeemed {
    pub session: String,
    pub release: i64,
}

/// What a helper told of a platform came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reported {
    pub release: i64,
    pub project: i64,
    pub attempts: i64,
    pub prepared_at: Option<String>,
}

/// A confirmed post.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Posted {
    pub posted_at: String,
    pub posted: i64,
    pub total: i64,
}

/// A row of `release_social_platforms`.
struct Standing {
    platform: String,
    chosen: bool,
    session: Option<String>,
    status: String,
    attempts: i64,
}

/// The configured platforms a stored setting lists, in their order; none of
/// a value the application would not have stored.
pub(super) fn platforms_of(stored: Option<&str>) -> Vec<&'static str> {
    let stored = stored.unwrap_or_default();
    let listed: Vec<&'static str> =
        releases::PLATFORMS.into_iter().filter(|platform| stored.split(',').any(|name| name == *platform)).collect();
    if listed.join(",") == stored { listed } else { Vec::new() }
}

/// Whether a platform not of these can be prepared again without being asked
/// to be: it never was, or its attempt ended or was given up.
fn completed(status: &str) -> bool {
    matches!(status, "prepared" | "ready")
}

fn retryable(status: &str) -> bool {
    !completed(status) && status != "posted"
}

/// The statuses a helper can tell of a platform that has `from`.
fn follows(from: &str) -> &'static [&'static str] {
    match from {
        "pending" => &["pending", "starting", "staging", "failed", "cancelled"],
        "starting" => &["starting", "preparing", "uploading", "auth_required", "prepared", "failed", "cancelled"],
        "preparing" => &["preparing", "uploading", "auth_required", "prepared", "failed", "cancelled"],
        "uploading" => &["uploading", "auth_required", "prepared", "failed", "cancelled"],
        "staging" => &["staging", "ready", "failed", "cancelled"],
        "auth_required" => &["auth_required"],
        "prepared" => &["prepared"],
        "ready" => &["ready"],
        "posted" => &["posted"],
        "failed" => &["failed"],
        "cancelled" => &["cancelled"],
        _ => &[],
    }
}

/// Whether a helper can tell `status` of a platform at all.
pub fn reportable(status: &str) -> bool {
    status != "posted" && follows(status).contains(&status)
}

/// The live session of a release: its id, whether it is redeemed, whether
/// that no longer stops another (its launch expired, its attempt's time is
/// over or nothing was heard of it), and its kind.
struct Live {
    id: String,
    redeemed: bool,
    over: bool,
    kind: String,
}

fn live(conn: &Connection, release: i64) -> rusqlite::Result<Option<Live>> {
    conn.query_row(
        &format!(
            "SELECT s.id, s.state = 'redeemed', s.kind, CASE s.state
                 WHEN 'issued' THEN datetime('now') >= s.expires_at
                 ELSE s.attempt_deadline_at IS NULL OR datetime('now') >= s.attempt_deadline_at
                     OR datetime('now') >= datetime(max(s.updated_at, COALESCE((SELECT max(updated_at) FROM release_social_platforms
                         WHERE session_id = s.id), '')), '{QUIET}')
                 END
             FROM social_prep_sessions s WHERE s.release_id = ?1 AND s.state IN ('issued', 'redeemed')
             ORDER BY s.created_at DESC, s.id DESC LIMIT 1"
        ),
        [release],
        |row| Ok(Live { id: row.get(0)?, redeemed: row.get(1)?, kind: row.get(2)?, over: row.get(3)? }),
    )
    .optional()
}

fn standings(conn: &Connection, release: i64) -> rusqlite::Result<Vec<Standing>> {
    conn.prepare("SELECT platform, is_selected = 1, session_id, status, attempts FROM release_social_platforms WHERE release_id = ?1 ORDER BY platform")?
        .query_map([release], |row| {
            Ok(Standing { platform: row.get(0)?, chosen: row.get(1)?, session: row.get(2)?, status: row.get(3)?, attempts: row.get(4)? })
        })?
        .collect()
}

/// The release of the session `id`, if `token` is its own and still allows
/// `purpose`. The token is compared before anything of the session counts.
fn authorized(conn: &Connection, id: &str, token: &CapabilityDigest, purpose: Use) -> rusqlite::Result<Decided<i64>> {
    let until = match purpose {
        Use::Attempt => "attempt_deadline_at",
        Use::Afterwards => "manual_confirmation_expires_at",
    };
    let mut statement = conn.prepare(&format!(
        "SELECT media_token_hash, release_id, state, {until} IS NULL OR datetime('now') >= {until} FROM social_prep_sessions WHERE id = ?1"
    ))?;
    let mut rows = statement.query([id])?;
    let Some(row) = rows.next()? else { return Ok(Err(Refusal::code(TOKEN_INVALID))) };
    if !row.get_ref(0)?.as_str_or_null()?.is_some_and(|stored| token.is(stored)) {
        return Ok(Err(Refusal::code(TOKEN_INVALID)));
    }
    let (release, over): (i64, bool) = (row.get(1)?, row.get(3)?);
    let state = row.get_ref(2)?.as_str()?;
    let refused = match (purpose, state) {
        _ if over => TOKEN_EXPIRED,
        (Use::Attempt, "redeemed") | (Use::Afterwards, "redeemed" | "finished") => return Ok(Ok(release)),
        (_, "superseded") | (Use::Afterwards, "expired") => SUPERSEDED,
        (Use::Attempt, "finished") => FINISHED,
        (Use::Attempt, _) => NOT_ACTIVE,
        (Use::Afterwards, _) => NOT_ELIGIBLE,
    };
    Ok(Err(Refusal::code(refused)))
}

/// How many of the release's chosen platforms are posted, and how many there
/// are.
fn completion(conn: &Connection, release: i64) -> rusqlite::Result<(i64, i64)> {
    conn.query_row(
        "SELECT COALESCE(SUM(status = 'posted'), 0), COUNT(*) FROM release_social_platforms WHERE release_id = ?1 AND is_selected = 1",
        [release],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

/// Whether the session still has a chosen platform it brought to where a post
/// can be made: only then is the release's link its to read or give.
fn links(conn: &Connection, release: i64, session: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM release_social_platforms
             WHERE release_id = ?1 AND session_id = ?2 AND is_selected = 1 AND status IN ('ready', 'posted'))",
        params![release, session],
        |row| row.get(0),
    )
}

/// The attempt the record `id` of `operation_id` names, while its session
/// exists.
pub(super) fn created_attempt(conn: &Connection, id: i64, operation_id: &str) -> rusqlite::Result<Option<Attempt>> {
    conn.query_row(
        "SELECT s.id, s.release_id, s.kind, CASE WHEN s.state = 'issued' AND datetime('now') >= s.expires_at THEN 'expired' ELSE s.state END,
                o.platforms
         FROM social_prep_creation_operations o JOIN social_prep_sessions s ON s.id = o.session_id WHERE o.id = ?1 AND o.operation_id = ?2",
        params![id, operation_id],
        |row| Ok(Attempt { session: row.get(0)?, release: row.get(1)?, kind: row.get(2)?, state: row.get(3)?, platforms: row.get(4)? }),
    )
    .optional()
}

impl Write<'_> {
    pub(super) fn preparation_enabled(&self) -> Result<bool, PersistenceError> {
        Ok(self.meta(ENABLED_KEY)?.as_deref() == Some("1"))
    }

    /// Turns Social Preparation on or off and says for which platforms; what
    /// is `None` stays.
    pub fn set_preparation(&self, enabled: Option<bool>, platforms: Option<&[String]>) -> Result<Decided<bool>, PersistenceError> {
        let mut changed = false;
        if let Some(platforms) = platforms {
            let refuse = |what: &str, platform: &str| {
                Ok(Err(Refusal::field(SETTINGS_INVALID, "platforms", format!("{what} Social Preparation platform: {platform}."))))
            };
            for (at, platform) in platforms.iter().enumerate() {
                if !releases::PLATFORMS.contains(&platform.as_str()) {
                    return refuse("Unsupported", platform);
                }
                if platforms[..at].contains(platform) {
                    return refuse("Duplicate", platform);
                }
            }
            let listed: Vec<&str> = releases::PLATFORMS.into_iter().filter(|known| platforms.iter().any(|platform| platform == known)).collect();
            changed |= self.change_meta(PLATFORMS_KEY, &listed.join(","), Some(""))?;
        }
        if let Some(enabled) = enabled {
            changed |= self.change_meta(ENABLED_KEY, if enabled { "1" } else { "0" }, Some("0"))?;
        }
        Ok(Ok(changed))
    }

    /// Whether the release's live session has a chosen platform that is not
    /// among `platforms`.
    pub(super) fn prepares_unless(&self, release: i64, platforms: &[String]) -> Result<bool, PersistenceError> {
        let Some(live) = live(self.conn, release)? else { return Ok(false) };
        Ok(standings(self.conn, release)?
            .iter()
            .any(|row| row.chosen && row.session.as_ref() == Some(&live.id) && !platforms.contains(&row.platform)))
    }

    /// The configured platforms, if the release can be prepared at all.
    fn preparable(&self, release: i64) -> Result<Decided<Vec<&'static str>>, PersistenceError> {
        if !self.preparation_enabled()? {
            return Ok(Err(Refusal::code(DISABLED)));
        }
        let published: Option<bool> =
            self.conn.query_row("SELECT published_date IS NOT NULL FROM releases WHERE id = ?1", [release], |row| row.get(0)).optional()?;
        if published != Some(true) {
            return Ok(Err(Refusal::field(VALIDATION_FAILED, "release_not_published", BLOCKING)));
        }
        Ok(Ok(platforms_of(self.meta(PLATFORMS_KEY)?.as_deref())))
    }

    fn end_session(&self, id: &str, state: &str) -> Result<(), PersistenceError> {
        self.conn.execute("UPDATE social_prep_sessions SET state = ?2, updated_at = datetime('now') WHERE id = ?1", params![id, state])?;
        Ok(())
    }

    /// Issues a session that prepares the release for `platforms`, or for
    /// every one that can be prepared (again only with `reprepare`). A live
    /// session refuses it unless it is over. `root` is the label under which
    /// native work records the projects' files.
    pub fn activate(
        &self,
        release: i64,
        platforms: Option<&[String]>,
        reprepare: bool,
        launch: &Launch,
        root: &str,
    ) -> Result<Decided<Attempt>, PersistenceError> {
        let configured = match self.preparable(release)? {
            Ok(configured) => configured,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if let Some(live) = live(self.conn, release)? {
            if !live.over {
                return Ok(Err(Refusal::code(ATTEMPT_IN_PROGRESS)));
            }
            self.end_session(&live.id, if live.redeemed { "superseded" } else { "expired" })?;
        }
        let rows = standings(self.conn, release)?;
        let is_configured = |platform: &str| configured.contains(&platform);
        if platforms.is_some_and(|asked| asked.iter().any(|platform| !is_configured(platform))) {
            return Ok(Err(Refusal::code(UNKNOWN_PLATFORM)));
        }
        let asked = |platform: &String| platforms.is_none_or(|asked| asked.contains(platform));
        let allowed = |status: &str| match (reprepare, platforms) {
            (false, _) => retryable(status),
            (true, None) => completed(status),
            // Only one that is named is prepared again after it was posted.
            (true, Some(_)) => completed(status) || status == "posted",
        };
        let targeted: Vec<&Standing> = rows
            .iter()
            .filter(|row| row.chosen && is_configured(&row.platform) && asked(&row.platform) && allowed(&row.status))
            .collect();
        if reprepare {
            let missed = platforms.is_some_and(|asked| asked.iter().any(|platform| !targeted.iter().any(|row| row.platform == *platform)));
            if missed || targeted.is_empty() {
                return Ok(Err(Refusal::code(PLATFORM_NOT_PREPARED)));
            }
        } else {
            if platforms.is_some() && rows.iter().any(|row| asked(&row.platform) && completed(&row.status)) {
                return Ok(Err(Refusal::code(REPREPARE_REQUIRED)));
            }
            if targeted.is_empty() {
                return Ok(Err(Refusal::code(NOTHING_RETRYABLE)));
            }
        }
        let first = targeted.iter().all(|row| row.attempts == 0);
        let kind = if reprepare { "reprepare" } else if first { "initial" } else { "retry" };
        let targeted: Vec<&str> = targeted.iter().map(|row| row.platform.as_str()).collect();
        self.issue(release, &targeted, kind, launch, root)
    }

    /// Issues another session for exactly what the unredeemed one named
    /// prepares, and ends that one.
    pub fn reissue(&self, release: i64, session: &str, launch: &Launch, root: &str) -> Result<Decided<Attempt>, PersistenceError> {
        let configured = match self.preparable(release)? {
            Ok(configured) => configured,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let refused = || Ok(Err(Refusal::code(ATTEMPT_NOT_REISSUABLE)));
        let Some(live) = live(self.conn, release)?.filter(|live| live.id == session && !live.redeemed) else { return refused() };
        let owned: Vec<Standing> =
            standings(self.conn, release)?.into_iter().filter(|row| row.session.as_deref() == Some(session)).collect();
        let pending = |row: &Standing| row.chosen && row.status == "pending" && configured.contains(&row.platform.as_str());
        if owned.is_empty() || !owned.iter().all(pending) {
            return refused();
        }
        self.end_session(session, "expired")?;
        let kind = if live.kind == "reprepare" { "reprepare" } else { "retry" };
        let platforms: Vec<&str> = owned.iter().map(|row| row.platform.as_str()).collect();
        self.issue(release, &platforms, kind, launch, root)
    }

    /// Records a session, the release's assets as they are and that it has
    /// `platforms`; refused while an asset is missing or native work on its
    /// file has not settled.
    fn issue(&self, release: i64, platforms: &[&str], kind: &str, launch: &Launch, root: &str) -> Result<Decided<Attempt>, PersistenceError> {
        const ASSETS: &str = "FROM release_assets ra JOIN releases r ON r.id = ra.release_id
             JOIN assets a ON a.id = ra.asset_id AND a.project_id = r.project_id WHERE ra.release_id = ?1";
        let (missing, unusable): (bool, bool) = self.conn.query_row(
            &format!(
                "SELECT COALESCE(max(a.is_present = 0), 0),
                        COALESCE(max(a.relative_path = '' OR a.filename = '' OR a.extension = '' OR a.mime_type = ''), 0) {ASSETS}"
            ),
            [release],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if missing {
            return Ok(Err(Refusal::field(VALIDATION_FAILED, "asset_missing", BLOCKING)));
        }
        if self.awaits_native_work(release, root)? {
            return Ok(Err(Refusal::field(VALIDATION_FAILED, "asset_native_pending", BLOCKING)));
        }
        if unusable {
            return Err(PersistenceError::Conflict("an asset of the release is recorded without its path, name, extension or type".to_owned()));
        }
        let session = random_id()?;
        self.conn.execute(
            "INSERT INTO social_prep_sessions (id, release_id, kind, state, intent_hash, expires_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'issued', ?4, ?5, datetime('now'), datetime('now'))",
            params![session, release, kind, launch.digest, launch.expires_at],
        )?;
        self.conn.execute(
            &format!(
                "INSERT INTO social_prep_session_assets (session_id, asset_id, project_id, role, sort_order, relative_path, nested_path,
                     filename, extension, mime_type, size_bytes, is_present)
                 SELECT ?2, a.id, a.project_id, ra.role, ra.sort_order, a.relative_path, a.nested_path, a.filename, a.extension, a.mime_type,
                     a.size_bytes, a.is_present {ASSETS}"
            ),
            params![release, session],
        )?;
        let mut take = self.conn.prepare(
            "UPDATE release_social_platforms SET session_id = ?3, status = 'pending', detail_code = NULL, message = NULL,
                 attempts = attempts + 1, posted_at = NULL, updated_at = datetime('now')
             WHERE release_id = ?1 AND platform = ?2",
        )?;
        for platform in platforms {
            take.execute(params![release, platform, session])?;
        }
        Ok(Ok(Attempt { session, release, kind: kind.to_owned(), state: "issued".to_owned(), platforms: platforms.join(",") }))
    }

    /// Whether native work that has not settled still protects the file of
    /// one of the release's assets.
    fn awaits_native_work(&self, release: i64, root: &str) -> Result<bool, PersistenceError> {
        let project: Option<i64> = self.conn.query_row("SELECT project_id FROM releases WHERE id = ?1", [release], |row| row.get(0)).optional()?;
        let mut paths = self.conn.prepare(
            "SELECT a.relative_path FROM release_assets ra JOIN assets a ON a.id = ra.asset_id AND a.project_id = ?2 WHERE ra.release_id = ?1",
        )?;
        let mut holds = |held: &str| -> rusqlite::Result<bool> {
            let mut rows = paths.query(params![release, project])?;
            while let Some(row) = rows.next()? {
                if relation(row.get_ref(0)?.as_str()?, held, Names::Folded) != Relation::Unrelated {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let mut failed = None;
        let held = self.first_pending_effect(project, root, &mut |_, path, source| {
            [Some(path), source].into_iter().flatten().any(|held| {
                holds(held).unwrap_or_else(|error| {
                    failed.get_or_insert(error);
                    true
                })
            })
        })?;
        failed.map_or(Ok(held.is_some()), |error| Err(error.into()))
    }

    /// Records the attempt as what the operation of `claims` created; the
    /// record's own id, as a session has no number.
    pub fn record_created_attempt(&self, attempt: &Attempt, claims: &Claims) -> Result<i64, PersistenceError> {
        Ok(self.conn.query_row(
            "INSERT INTO social_prep_creation_operations (session_id, operation_id, platforms) VALUES (?1, ?2, ?3) RETURNING id",
            params![attempt.session, claims.operation_id(), attempt.platforms],
            |row| row.get(0),
        )?)
    }

    /// Redeems the issued session of the launch intent `intent`, once, for
    /// the bearer token whose digest is `token`. Asked again with the same
    /// token, as only whoever redeemed it can, it is found redeemed.
    pub fn redeem(&self, intent: &CapabilityDigest, token: &str) -> Result<Decided<Redeemed>, PersistenceError> {
        let redeemed = |row: &rusqlite::Row<'_>| Ok(Redeemed { session: row.get(0)?, release: row.get(1)? });
        let intent = intent.hex();
        let now: Option<Redeemed> = self
            .conn
            .query_row(
                &format!(
                    "UPDATE social_prep_sessions SET state = 'redeemed', media_token_hash = ?2, redeemed_at = datetime('now'),
                         attempt_deadline_at = datetime('now', '{ATTEMPT}'), manual_confirmation_expires_at = datetime('now', '{CONFIRMATION}'),
                         updated_at = datetime('now')
                     WHERE state = 'issued' AND intent_hash = ?1 AND expires_at > datetime('now') RETURNING id, release_id"
                ),
                params![intent, token],
                redeemed,
            )
            .optional()?;
        if let Some(now) = now {
            return Ok(Ok(now));
        }
        let before = self
            .conn
            .query_row(
                "SELECT id, release_id FROM social_prep_sessions WHERE state = 'redeemed' AND intent_hash = ?1 AND media_token_hash = ?2",
                params![intent, token],
                redeemed,
            )
            .optional()?;
        Ok(before.ok_or_else(|| Refusal::code(INVALID_INTENT)))
    }

    /// Records what the helper tells of one of its session's platforms, and
    /// ends the session with the last that is still going on.
    pub fn report_platform(
        &self,
        session: &str,
        token: &CapabilityDigest,
        platform: &str,
        told: (&str, Option<&str>, Option<&str>),
    ) -> Result<Decided<Reported>, PersistenceError> {
        let release = match authorized(self.conn, session, token, Use::Attempt)? {
            Ok(release) => release,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let rows = standings(self.conn, release)?;
        let refuse = |code| Ok(Err(Refusal::code(code)));
        let Some(row) = rows.iter().find(|row| row.platform == platform) else { return refuse(PLATFORM_NOT_IN_RELEASE) };
        if row.session.as_deref() != Some(session) {
            return refuse(SUPERSEDED);
        }
        let (status, detail, message) = told;
        if !follows(&row.status).contains(&status) {
            return refuse(INVALID_TRANSITION);
        }
        let (attempts, prepared_at) = self.conn.query_row(
            "UPDATE release_social_platforms SET status = ?4, detail_code = ?5, message = ?6,
                 prepared_at = CASE WHEN ?4 = 'prepared' THEN COALESCE(prepared_at, datetime('now')) ELSE prepared_at END, updated_at = datetime('now')
             WHERE release_id = ?1 AND platform = ?2 AND session_id = ?3 RETURNING attempts, prepared_at",
            params![release, platform, session, status, detail, message],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let going: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM release_social_platforms
                 WHERE session_id = ?1 AND status IN ('pending', 'starting', 'preparing', 'uploading', 'staging'))",
            [session],
            |row| row.get(0),
        )?;
        if !going {
            self.end_session(session, "finished")?;
        }
        let project = self.conn.query_row("SELECT project_id FROM releases WHERE id = ?1", [release], |row| row.get(0))?;
        Ok(Ok(Reported { release, project, attempts, prepared_at }))
    }

    /// Records that the post the helper prepared for one of its session's
    /// platforms was made. Told again, it is found posted.
    pub fn confirm_posted(&self, session: &str, token: &CapabilityDigest, platform: &str) -> Result<Decided<Posted>, PersistenceError> {
        let release = match authorized(self.conn, session, token, Use::Afterwards)? {
            Ok(release) => release,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let rows = standings(self.conn, release)?;
        let refuse = |code| Ok(Err(Refusal::code(code)));
        let Some(row) = rows.iter().find(|row| row.platform == platform && row.session.as_deref() == Some(session)) else {
            return refuse(NOT_OWNED);
        };
        if !row.chosen {
            return refuse(CONFLICT);
        }
        if row.status != "posted" {
            if row.status != "ready" {
                return refuse(NOT_READY);
            }
            self.conn.execute(
                "UPDATE release_social_platforms SET status = 'posted', posted_at = datetime('now'), updated_at = datetime('now')
                 WHERE release_id = ?1 AND platform = ?2",
                params![release, platform],
            )?;
        }
        let posted_at = self.conn.query_row(
            "SELECT posted_at FROM release_social_platforms WHERE release_id = ?1 AND platform = ?2",
            params![release, platform],
            |row| row.get(0),
        )?;
        let (posted, total) = completion(self.conn, release)?;
        Ok(Ok(Posted { posted_at, posted, total }))
    }

    /// Gives the release of the helper's session another link, from the one
    /// the helper saw; whether it had another. Which release that is, the
    /// session alone says.
    pub fn link_release(
        &self,
        session: &str,
        token: &CapabilityDigest,
        link: Option<&str>,
        expected: Option<&str>,
    ) -> Result<Decided<(releases::Facts, bool)>, PersistenceError> {
        let release = match authorized(self.conn, session, token, Use::Afterwards)? {
            Ok(release) => release,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if !links(self.conn, release, session)? {
            return Ok(Err(Refusal::code(LINK_NOT_ELIGIBLE)));
        }
        self.update_link(release, link.map(js_trim), expected)
    }
}

/// What a helper asks to be told.
#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    /// Where its session and the platforms of it stand.
    Status,
    /// Whether the post for a platform was confirmed.
    Posted { platform: String },
    /// The release's link.
    Link,
    /// The file of one of its assets.
    Asset { asset: i64 },
    /// What was prepared, for whoever has just redeemed it.
    Prepared,
}

fn refused(out: &mut Snapshot<'_>, refusal: &Refusal) -> Result<(), Halt> {
    let code = rusqlite::types::ValueRef::Text(refusal.code.as_bytes());
    out.values(tag::REFUSED, 1, |_| Ok(code))
}

fn write_rows(out: &mut Snapshot<'_>, conn: &Connection, kind: u8, sql: &str, params: impl rusqlite::Params) -> Result<i64, Halt> {
    let mut statement = conn.prepare(sql)?;
    let mut rows = statement.query(params)?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        out.row(kind, row)?;
        count += 1;
    }
    Ok(count)
}

impl Store {
    /// Answers a helper about its own session, or tells why not
    /// ([`tag::REFUSED`]) and nothing else.
    pub fn browse_session(&self, out: &mut Snapshot<'_>, session: &str, token: &CapabilityDigest, asked: &Asked) -> Result<(), Halt> {
        let purpose = match asked {
            Asked::Posted { .. } | Asked::Link => Use::Afterwards,
            Asked::Status | Asked::Asset { .. } | Asked::Prepared => Use::Attempt,
        };
        let refuse = |out: &mut Snapshot<'_>, code| refused(out, &Refusal::code(code));
        let release = match authorized(&self.conn, session, token, purpose)? {
            Ok(release) => release,
            Err(refusal) => return refused(out, &refusal),
        };
        const PREPARING: &str = "SELECT platform, status, detail_code, attempts, prepared_at, posted_at, is_selected
             FROM release_social_platforms WHERE release_id = ?1 AND session_id = ?2";
        match asked {
            Asked::Status | Asked::Prepared => {
                let own = "SELECT id, release_id, state, attempt_deadline_at FROM social_prep_sessions WHERE id = ?1";
                write_rows(out, &self.conn, tag::SESSION, own, [session])?;
                write_rows(out, &self.conn, tag::PREPARING, &format!("{PREPARING} ORDER BY platform"), params![release, session])?;
            }
            Asked::Posted { platform } => {
                let chosen: Option<bool> = self
                    .conn
                    .query_row(
                        "SELECT is_selected = 1 FROM release_social_platforms WHERE release_id = ?1 AND session_id = ?2 AND platform = ?3",
                        params![release, session, platform],
                        |row| row.get(0),
                    )
                    .optional()?;
                match chosen {
                    None => return refuse(out, NOT_OWNED),
                    Some(false) => return refuse(out, CONFLICT),
                    Some(true) => {}
                }
                write_rows(out, &self.conn, tag::PREPARING, &format!("{PREPARING} AND platform = ?3"), params![release, session, platform])?;
                let (posted, total) = completion(&self.conn, release)?;
                out.numbers(tag::COMPLETION, &[posted, total])?;
            }
            Asked::Link => {
                if !links(&self.conn, release, session)? {
                    return refuse(out, LINK_NOT_ELIGIBLE);
                }
                let open = "SELECT NULLIF(r.patreon_url, '') FROM releases r JOIN projects p ON p.id = r.project_id
                     WHERE r.id = ?1 AND r.archived_at IS NULL AND p.archived_at IS NULL AND p.status <> 'archived'";
                if write_rows(out, &self.conn, tag::LINK, open, [release])? == 0 {
                    return refuse(out, releases::RELEASE_ARCHIVED);
                }
            }
            Asked::Asset { asset } => {
                let authorized: Option<i64> = self
                    .conn
                    .query_row(
                        "SELECT project_id FROM social_prep_session_assets WHERE session_id = ?1 AND asset_id = ?2",
                        params![session, asset],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(project) = authorized else { return refuse(out, ASSET_NOT_IN_PREPARATION) };
                // The file as it is recorded now: it may have been moved
                // since, but never to another project.
                let file = "SELECT p.project_dir, a.relative_path, a.filename, a.mime_type FROM assets a JOIN projects p ON p.id = a.project_id
                     WHERE a.id = ?1 AND a.project_id = ?2";
                if write_rows(out, &self.conn, tag::FILE, file, [asset, &project])? == 0 {
                    return refuse(out, ASSET_UNAVAILABLE);
                }
            }
        }
        if *asked == Asked::Prepared {
            write_rows(
                out,
                &self.conn,
                tag::PREPARED,
                "SELECT r.title, r.description, p.project_dir, (SELECT value FROM app_meta WHERE key = ?2)
                 FROM releases r JOIN projects p ON p.id = r.project_id WHERE r.id = ?1",
                params![release, OPEN_LOCALLY_KEY],
            )?;
            write_rows(
                out,
                &self.conn,
                tag::PREPARED_ASSET,
                "SELECT asset_id, role, sort_order, filename, extension, mime_type, size_bytes, relative_path, is_present
                 FROM social_prep_session_assets WHERE session_id = ?1 ORDER BY sort_order ASC, asset_id ASC",
                [session],
            )?;
        }
        Ok(())
    }

    /// What the operator can do about the release's preparation, if anything
    /// ([`tag::ACTION`]).
    pub(super) fn browse_action(&self, out: &mut Snapshot<'_>, release: i64) -> Result<(), Halt> {
        let stored = |key: &str| self.conn.query_row("SELECT value FROM app_meta WHERE key = ?1", [key], |row| row.get::<_, String>(0)).optional();
        let published: Option<bool> =
            self.conn.query_row("SELECT published_date IS NOT NULL FROM releases WHERE id = ?1", [release], |row| row.get(0)).optional()?;
        if stored(ENABLED_KEY)?.as_deref() != Some("1") || published != Some(true) {
            return Ok(());
        }
        let platforms = stored(PLATFORMS_KEY)?;
        let configured = platforms_of(platforms.as_deref());
        let rows = standings(&self.conn, release)?;
        let usable = |row: &Standing| row.chosen && configured.contains(&row.platform.as_str());
        let mut tell = |mode: &str, session: Option<&str>| {
            let values = [Some(mode), session];
            out.values(tag::ACTION, 2, |at| {
                Ok(values[at].map_or(rusqlite::types::ValueRef::Null, |text| rusqlite::types::ValueRef::Text(text.as_bytes())))
            })
        };
        match live(&self.conn, release)? {
            Some(live) if !live.redeemed => {
                let mut owned = rows.iter().filter(|row| row.session.as_deref() == Some(&live.id)).peekable();
                if owned.peek().is_some() && owned.all(|row| usable(row) && row.status == "pending") {
                    tell("reissue", Some(&live.id))?;
                }
                return Ok(());
            }
            Some(live) if !live.over => return Ok(()),
            _ => {}
        }
        if rows.iter().any(|row| usable(row) && retryable(&row.status)) {
            tell("activate", None)
        } else if rows.iter().any(|row| usable(row) && completed(&row.status)) {
            tell("reprepare", None)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
