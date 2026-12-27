//! Correlated authentication communication (WP5-D03 with WP5-R3;
//! NAA-WP5-B-ALLOC-01 with ALLOC-R1 to R3): typed authentication requests
//! and their results on the accepted protocol 3 transport, with sensitive
//! input carried across frames of at most `MAX_MESSAGE_BYTES`.
//!
//! **Requests.** Granted with the `authentication` capability in a
//! correlated job session. While the session's engine has no installed
//! authentication owner (`crate::jobs::Engine::authentication`), every
//! request is answered `authentication_unavailable`; no production
//! composition installs one yet.
//!
//! - `auth_begin` `{ "operation", "inputs"?, "address"?, "session"?,
//!   "session_owner"? }` declares one request of `operation` (`login`,
//!   `password_change`, `enable`, `disable`, `invalidate`, `lookup`,
//!   `logout`, `standing` or `authorize`) and the exact form of each of its inputs
//!   (`inputs.<field>`): `{ "units": n, "data"? }` for a string of `n`
//!   UTF-16 code units, `{ "value": "absent" }` for `undefined` and `{
//!   "value": "other" }` for any other non-string. A login names the
//!   client `address`; a password change and a disablement name, by `session`
//!   and its `session_owner`, a completed `lookup` request of this session
//!   whose resolved session initiates them. Answered `{ "type": "auth",
//!   "id", "auth_id", "owner", "state" }`, `state` being `assembling` or,
//!   once every input is complete, `pending`.
//! - `auth_input` `{ "auth_id", "owner", "field", "offset", "data" }` carries
//!   the next page of one input: `data` is a run of the standard Base64 (with
//!   padding) of the input's UTF-16LE code units, starting `offset`
//!   characters into that encoding. Pages arrive in order, are whole
//!   four-character groups, and only the input's last page may carry
//!   padding. The representation is exact for every JavaScript string,
//!   unpaired surrogates included, and has nothing to escape.
//! - `auth_begin` with `"operation": "authorize"` (NAA-WP5-C) resolves one
//!   web request's own authority from its own evidence: inputs `session`
//!   and `visitor` (its cookies) and `csrf` (its submitted token), each a
//!   string or absent, or for a helper's action its capability as `session`; members `"action"` (the one protected request type
//!   it may admit) and that request's target (`"target_job"`,
//!   `"target_submission"`, `"target_kind"`, `"target_project"`,
//!   `"target_result_session"`, as the action requires); and, for a keyed
//!   disabled category creation (`job_proceed` only), the further inputs
//!   `ticket`, `operation_type`, `target_scope`, `display_name` and
//!   `directory_slug`, paged like any other input. Its answer says only
//!   `authorized` (principal, action, whether it may change state, whether
//!   it binds a creation) or `denied` (a code); the authorization itself
//!   stays in the slot until the one protected request it was bound to
//!   presents it (`"authority"`, `"authority_owner"`) and its acceptance
//!   consumes it ([`take_authorization`], `crate::authentication::admission`).
//! - Fixed-purpose `auth_begin` operations (`csrf_prelogin`, `csrf_visitor`,
//!   `page_undo`, `creation_owner`, `creation_ticket_verify`,
//!   `creation_fingerprint`) derive one outgoing security value for the
//!   requester their own evidence establishes
//!   (`crate::authentication::service::fixed`).
//! - `auth_query`, `auth_release` (`"how"`: `consumed` or `surrendered`) and
//!   `auth_resolve` `{ "auth_id", "owner" }` report, end and settle one
//!   request; presenting its owner makes them protected control.
//!
//! **Receiving before materialization (WP5-R3).** A request's receiving
//! slot, then its delivery descriptor (`owners::Pool::Authentication`), then
//! the authentication owner's [`Admitted`] reservation of its declared sizes
//! are taken before anything of its inputs exists; each input buffer is then
//! allocated once at exactly its declared size and written in place as pages
//! arrive. Nothing limits a password's length here: a request the owner
//! cannot hold beside its standing is refused as the owner classifies it,
//! busy or never. A request is handed to the owner only once every input is
//! complete and consistent; an inconsistent page discards the whole assembly.
//!
//! **Ownership (ALLOC-R1).** One slot holds a request from its declaration
//! through assembly, admission, execution and the retention of its answer
//! until the descriptor's holder releases it, or, after a release while the
//! owner still drives it, until the answer arrives and is handed back for the
//! owner's explicit disposition ([`Recipient`]). The slot's ownership ends
//! before the request's reservations are returned, so an Authentication unit
//! never becomes reusable while its earlier delivery is unaccounted. Writing
//! a result proves nothing about its consumption: only `auth_release` ends
//! it. A committed security change is never reversed, and an uncertain one
//! is never replayed: its ticket stays in the slot for `auth_resolve`, and a
//! ticket whose holder is gone is handed to the owner for reconciliation.
//!
//! **Protected capacity (ALLOC-R2).** Credential operations, the only ones
//! whose inputs may arrive over many pages, take only the credential slots;
//! session resolution, logout, invalidation and standing take the remaining
//! slots first, so stalled credential input never exhausts them. Settlement
//! of accepted work (query, release, resolution) needs no further slot, and
//! resolution reserves in the owner's protected class. A slot or descriptor
//! authorizes nothing.
//!
//! **Sensitive representations (ALLOC-R3).** Assembled inputs are
//! `Zeroizing` buffers that never reallocate, page decoding uses a cleared
//! stack buffer, request frames and reply frames are cleared before their
//! storage is released (`super::transport`, `super::encode`), and a session
//! token travels from its answer into its reply frame without another copy.
//! Not cleared: kernel pipe buffers, and the scratch copy `serde_json` makes
//! of a string written with escapes (which no conforming client writes for
//! Base64 data, and which is refused).

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use base64::Engine as _;
use serde::de::{self, DeserializeSeed, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::encode::{self, Backing};
use super::owners::{self, Bound, Owners, Pool, Refusal};
use crate::authentication::allocation;
use crate::authentication::owner::{
    Admitted, Answer, Command, Finished, Recipient, Rejection, Reply, Resolved, Sizing, Submitter, Ticket,
};
use crate::authentication::security::session_csrf_token;
use crate::authentication::admission::{Action, Authorization, Binding, Target};
use crate::authentication::service::fixed::{FixedAnswer, FixedRequest, ReceiptText, TicketPurpose, UndoStep};
use crate::authentication::service::{
    CreationEvidence, Denied, Evidence, MutationKind, Refusal as Refused, ResolvedSession, ServiceError, SessionRef,
};
use crate::authentication::{CredentialText, PasswordProblem};
use crate::jobs::Engine;

/// Receiving slots per session: one per Authentication unit commands can
/// take (`UNITS − MAINTENANCE_UNITS`).
pub const ENTRIES: usize = allocation::UNITS - allocation::MAINTENANCE_UNITS;
const _: () = assert!(ENTRIES == 16 && ENTRIES == owners::AUTHENTICATION);
/// The slots credential operations may take; the others serve short
/// operations first.
const CREDENTIAL_SLOTS: usize = allocation::CREDENTIAL_UNITS;
const _: () = assert!(CREDENTIAL_SLOTS < ENTRIES);

/// The approved allowance of one receiving and retention slot.
pub const SLOT_BYTES: usize = 640;
/// The approved allowance of one owner-bound recipient allocation, charged.
pub const RECIPIENT_BYTES: u64 = 64;
/// The slot table's allocation charge.
pub const TABLE_CHARGE: u64 = crate::specification::ALLOCATION_OVERHEAD;
/// NAA-WP5-B-ALLOC-01: the authentication communication allowance of one
/// connected session.
pub const ALLOWANCE: u64 =
    ENTRIES as u64 * (owners::DESCRIPTOR_BYTES as u64 + SLOT_BYTES as u64 + RECIPIENT_BYTES) + TABLE_CHARGE;
const _: () = assert!(ALLOWANCE == 15_392);
const _: () = assert!(super::transport::PROTECTED_MEMORY == 3_068_288 + ALLOWANCE);

const _: () = assert!(size_of::<Slot>() <= SLOT_BYTES);
const _: () = assert!(size_of::<Delivery>() as u64 + crate::specification::ALLOCATION_OVERHEAD <= RECIPIENT_BYTES);
// The table, its lock and its two reference counts within the slots'
// allowance; its allocation is charged separately.
const _: () = assert!(size_of::<Table>() + 2 * size_of::<usize>() <= ENTRIES * SLOT_BYTES);

/// Every authentication request, and those that name a request.
pub const REQUESTS: [&str; 5] = ["auth_begin", "auth_input", "auth_query", "auth_release", "auth_resolve"];
pub const NAMED: [&str; 4] = ["auth_input", "auth_query", "auth_release", "auth_resolve"];
/// Protected control when they present their request's owner.
pub const CONTROL: [&str; 3] = ["auth_query", "auth_release", "auth_resolve"];

/// The largest request identity, as every protocol identity.
const MAX_IDENTITY: u64 = (1 << 53) - 1;
/// Base64 characters decoded at once into the cleared stack buffer.
const CHUNK_CHARS: usize = 1024;

/// One operation an `auth_begin` declares: an authority command, or one of the
/// fixed-purpose derivations (NAA-WP5-C-C1), each its own closed operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Login,
    ChangePassword,
    Enable,
    Disable,
    Invalidate,
    Lookup,
    Logout,
    Standing,
    Authorize,
    PreLoginCsrf,
    VisitorCsrf,
    PageUndo,
    CreationOwner,
    VerifyTicket,
    Fingerprint,
}

/// The most inputs one operation declares.
const MAX_FIELDS: usize = 8;
/// Inputs held inline in an assembly; the rest of an `authorize`'s (its keyed
/// creation) in one boxed, reserved block.
const INLINE_FIELDS: usize = 3;
/// A keyed creation's inputs of an `authorize` request, declared all or none.
const CREATION_FIELDS: [&str; 5] = ["ticket", "operation_type", "target_scope", "display_name", "directory_slug"];
const _: () = assert!(INLINE_FIELDS + CREATION_FIELDS.len() == MAX_FIELDS);

/// The fields one operation declares, in its command's order.
fn fields(op: Op) -> &'static [&'static str] {
    match op {
        Op::Login => &["username", "password"],
        Op::ChangePassword => &["current", "new", "confirmation"],
        Op::Enable => &["username", "password", "confirmation"],
        Op::Disable => &["username", "current"],
        Op::Lookup | Op::Logout => &["token"],
        Op::Authorize => &["session", "visitor", "csrf", "ticket", "operation_type", "target_scope", "display_name", "directory_slug"],
        Op::PreLoginCsrf => &["cookie", "submitted"],
        Op::VisitorCsrf => &["visitor", "submitted"],
        Op::PageUndo => &["session", "visitor", "submitted"],
        Op::CreationOwner => &["session", "visitor"],
        Op::VerifyTicket => &["session", "visitor", "ticket"],
        Op::Fingerprint => &["canonical"],
        Op::Invalidate | Op::Standing => &[],
    }
}

/// A field `op` may leave undeclared: an authorization's keyed creation.
fn optional(op: Op, name: &str) -> bool {
    op == Op::Authorize && CREATION_FIELDS.contains(&name)
}

fn operation(name: &str) -> Option<Op> {
    Some(match name {
        "login" => Op::Login,
        "password_change" => Op::ChangePassword,
        "enable" => Op::Enable,
        "disable" => Op::Disable,
        "invalidate" => Op::Invalidate,
        "lookup" => Op::Lookup,
        "logout" => Op::Logout,
        "standing" => Op::Standing,
        "authorize" => Op::Authorize,
        "csrf_prelogin" => Op::PreLoginCsrf,
        "csrf_visitor" => Op::VisitorCsrf,
        "page_undo" => Op::PageUndo,
        "creation_owner" => Op::CreationOwner,
        "creation_ticket_verify" => Op::VerifyTicket,
        "creation_fingerprint" => Op::Fingerprint,
        _ => return None,
    })
}

fn credential(op: Op) -> bool {
    matches!(op, Op::Login | Op::ChangePassword | Op::Enable | Op::Disable)
}

/// The slots `kind` may take, in preference order.
fn candidates(kind: Op) -> impl Iterator<Item = usize> {
    let short = if credential(kind) { 0..0 } else { CREDENTIAL_SLOTS..ENTRIES };
    short.chain(0..CREDENTIAL_SLOTS)
}

/// The Base64 characters of `units` UTF-16 code units, padded.
fn encoded_chars(units: u64) -> Option<u64> {
    units.checked_mul(2)?.checked_add(2).map(|bytes| bytes / 3)?.checked_mul(4)
}

/// One input as it is received.
enum Received {
    Absent,
    Other,
    Text {
        /// Allocated once at the declared length; never reallocated.
        units: Zeroizing<Vec<u16>>,
        declared: usize,
        /// Base64 characters received.
        chars: u64,
        /// A decoded byte whose pair is in the next page.
        carry: Option<u8>,
    },
}

impl Received {
    fn complete(&self) -> bool {
        match self {
            Received::Text { units, declared, carry, .. } => units.len() == *declared && carry.is_none(),
            _ => true,
        }
    }

    fn credential(self) -> CredentialText {
        match self {
            Received::Absent => CredentialText::Absent,
            Received::Other => CredentialText::Other,
            Received::Text { units, .. } => CredentialText::Text(units),
        }
    }

    /// The text as Node.js's UTF-8 encoding of it (an unpaired surrogate
    /// becomes U+FFFD), in a buffer of exactly its length.
    fn token(self) -> Zeroizing<String> {
        let Received::Text { units, .. } = self else { return Zeroizing::new(String::new()) };
        let chars = || char::decode_utf16(units.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER));
        let mut token = Zeroizing::new(String::with_capacity(chars().map(char::len_utf8).sum()));
        token.extend(chars());
        token
    }

    /// An optional input: `None` when declared absent; any other
    /// non-string is an empty text, which nothing accepts.
    fn optional_token(self) -> Option<Zeroizing<String>> {
        match self {
            Received::Absent => None,
            other => Some(other.token()),
        }
    }
}

/// Why a page was refused; the assembly it was for is discarded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageRefused {
    NotText,
    Offset,
    Length,
    Overflow,
    Encoding,
    Inconsistent,
}

impl PageRefused {
    fn message(self) -> &'static str {
        match self {
            PageRefused::NotText => "the field is not a declared string",
            PageRefused::Offset => "the page does not start where the field's received input ends",
            PageRefused::Length => "a page is a non-empty run of whole four-character Base64 groups",
            PageRefused::Overflow => "the page extends beyond the field's declared length",
            PageRefused::Encoding => "the page is not canonical standard Base64 at its position",
            PageRefused::Inconsistent => "the field's complete encoding does not hold exactly its declared code units",
        }
    }
}

/// Decodes one page into `received`, in place; whether the field is then
/// complete.
fn apply(received: &mut Received, offset: u64, data: &str) -> Result<bool, PageRefused> {
    let Received::Text { units, declared, chars, carry } = received else { return Err(PageRefused::NotText) };
    let expected = encoded_chars(*declared as u64).ok_or(PageRefused::Overflow)?;
    if offset != *chars {
        return Err(PageRefused::Offset);
    }
    if data.is_empty() || !data.len().is_multiple_of(4) {
        return Err(PageRefused::Length);
    }
    let end = chars.checked_add(data.len() as u64).ok_or(PageRefused::Overflow)?;
    if end > expected {
        return Err(PageRefused::Overflow);
    }
    let last = end == expected;
    let bytes = data.as_bytes();
    let mut out = Zeroizing::new([0u8; CHUNK_CHARS / 4 * 3]);
    let mut at = 0;
    while at < bytes.len() {
        let chunk = &bytes[at..bytes.len().min(at + CHUNK_CHARS)];
        at += chunk.len();
        // Padding ends the encoding: only in the input's final group.
        if !(last && at == bytes.len()) && chunk.contains(&b'=') {
            return Err(PageRefused::Encoding);
        }
        let n = base64::engine::general_purpose::STANDARD.decode_slice(chunk, &mut *out).map_err(|_| PageRefused::Encoding)?;
        for &byte in &out[..n] {
            match carry.take() {
                None => *carry = Some(byte),
                Some(low) => {
                    // Never beyond the buffer's capacity: it never reallocates.
                    if units.len() == *declared {
                        return Err(PageRefused::Inconsistent);
                    }
                    units.push(u16::from_le_bytes([low, byte]));
                }
            }
        }
    }
    *chars = end;
    if last && (units.len() != *declared || carry.is_some()) {
        return Err(PageRefused::Inconsistent);
    }
    Ok(last)
}

/// One request's inputs while they are received.
struct Assembly {
    kind: Op,
    admitted: Admitted,
    inputs: [Received; INLINE_FIELDS],
    /// An authorization's keyed creation inputs (F03): allocated, boxed,
    /// only for a declared creation, under the request's reservation.
    creation: Option<Box<[Received; CREATION_FIELDS.len()]>>,
    /// A login's client address.
    address: String,
    /// The initiating session of a password change or disablement.
    session: Option<SessionRef>,
    /// The one action and target an authorization is asked for.
    binding: Option<Binding>,
    /// A fixed-purpose derivation's non-sensitive inputs.
    parts: Option<Box<FixedParts>>,
}

impl Assembly {
    fn complete(&self) -> bool {
        self.inputs.iter().all(Received::complete) && self.creation.as_deref().is_none_or(|creation| creation.iter().all(Received::complete))
    }

    /// The received input at field position `at`; `None` for an undeclared one.
    fn input(&mut self, at: usize) -> Option<&mut Received> {
        match at.checked_sub(INLINE_FIELDS) {
            None => self.inputs.get_mut(at),
            Some(at) => self.creation.as_deref_mut().and_then(|creation| creation.get_mut(at)),
        }
    }

    fn command(self) -> (Command, Admitted) {
        let Assembly { kind, admitted, inputs, creation, address, session, binding, parts } = self;
        let [first, second, third] = inputs;
        let session = || session.expect("declared with its initiating session");
        let parts = || *parts.expect("declared with its parts");
        let command = match kind {
            Op::Login => Command::Login { username: first.credential(), password: second.credential(), address },
            Op::ChangePassword => Command::ChangePassword {
                session: session(),
                current: first.credential(),
                new: second.credential(),
                confirmation: third.credential(),
            },
            Op::Enable => {
                Command::Enable { username: first.credential(), password: second.credential(), confirmation: third.credential() }
            }
            Op::Disable => Command::Disable { session: session(), username: first.credential(), current: second.credential() },
            Op::Invalidate => Command::Invalidate,
            Op::Lookup => Command::Lookup { token: first.token() },
            Op::Logout => Command::Logout { token: first.token() },
            Op::Standing => Command::Standing,
            Op::Authorize => {
                // Each text is converted, then its received code units are
                // cleared and returned, one at a time.
                let creation = creation.map(|creation| {
                    let [ticket, operation_type, target_scope, display_name, directory_slug] = *creation;
                    Box::new(CreationEvidence {
                        ticket: ticket.token(),
                        operation_type: operation_type.token(),
                        target_scope: target_scope.token(),
                        display_name: display_name.token(),
                        directory_slug: directory_slug.token(),
                    })
                });
                Command::Authorize(Box::new(Evidence {
                    session: first.token(),
                    visitor: second.token(),
                    csrf: third.token(),
                    binding: binding.expect("declared with its action"),
                    creation,
                }))
            }
            Op::PreLoginCsrf => Command::Fixed(Box::new(FixedRequest::PreLogin { cookie: first.token(), submitted: second.optional_token() })),
            Op::VisitorCsrf => Command::Fixed(Box::new(FixedRequest::Visitor { visitor: first.token(), submitted: second.optional_token() })),
            Op::PageUndo => {
                let FixedParts { step, receipt, .. } = parts();
                Command::Fixed(Box::new(FixedRequest::PageUndo {
                    session: first.token(),
                    visitor: second.token(),
                    step: step.expect("declared with its step"),
                    receipt,
                    submitted: third.optional_token(),
                }))
            }
            Op::CreationOwner => Command::Fixed(Box::new(FixedRequest::CreationOwner { session: first.token(), visitor: second.token() })),
            Op::VerifyTicket => {
                let FixedParts { operation_type, target_scope, purpose, .. } = parts();
                Command::Fixed(Box::new(FixedRequest::VerifyTicket {
                    session: first.token(),
                    visitor: second.token(),
                    ticket: third.token(),
                    operation_type,
                    target_scope,
                    purpose: purpose.expect("declared with its purpose"),
                }))
            }
            Op::Fingerprint => {
                let FixedParts { operation_type, stored, .. } = parts();
                Command::Fixed(Box::new(FixedRequest::Fingerprint { operation_type, canonical: first.token(), stored }))
            }
        };
        (command, admitted)
    }
}

/// A fixed-purpose derivation's non-sensitive inputs, owned once its
/// request's reservation counts them.
struct FixedParts {
    step: Option<UndoStep>,
    receipt: Option<Box<ReceiptText>>,
    operation_type: String,
    target_scope: String,
    purpose: Option<TicketPurpose>,
    stored: Option<(i64, String)>,
}

/// [`FixedParts`] as the frame holds them, before anything is allocated.
#[derive(Clone, Copy, Default)]
struct PartsText<'m> {
    step: Option<UndoStep>,
    /// Deletion id, owner key, Page id and expiry.
    receipt: Option<(&'m str, &'m str, i64, i64)>,
    operation_type: &'m str,
    target_scope: &'m str,
    /// A ticket verification's purpose: `Some(None)` to recover, `Some(Some(generation))`
    /// to admit.
    purpose: Option<Option<&'m str>>,
    stored: Option<(i64, &'m str)>,
}

impl PartsText<'_> {
    /// What [`PartsText::materialize`] allocates, its holders included.
    fn held_bytes(&self) -> u64 {
        let overhead = crate::specification::ALLOCATION_OVERHEAD;
        let receipt = self.receipt.map_or(0, |(deletion_id, owner_key, _, _)| {
            (size_of::<ReceiptText>() as u64 + overhead).saturating_add((deletion_id.len() + owner_key.len()) as u64)
        });
        let texts = self.operation_type.len()
            + self.target_scope.len()
            + self.purpose.flatten().map_or(0, str::len)
            + self.stored.map_or(0, |(_, digest)| digest.len());
        (size_of::<FixedParts>() as u64 + overhead).saturating_add(receipt).saturating_add(texts as u64)
    }

    fn materialize(self) -> Box<FixedParts> {
        Box::new(FixedParts {
            step: self.step,
            receipt: self.receipt.map(|(deletion_id, owner_key, note_id, expires_at)| {
                Box::new(ReceiptText { deletion_id: deletion_id.to_owned(), owner_key: owner_key.to_owned(), note_id, expires_at })
            }),
            operation_type: self.operation_type.to_owned(),
            target_scope: self.target_scope.to_owned(),
            purpose: self.purpose.map(|purpose| match purpose {
                Some(generation) => TicketPurpose::Admit { generation: generation.to_owned() },
                None => TicketPurpose::Recover,
            }),
            stored: self.stored.map(|(version, digest)| (version, digest.to_owned())),
        })
    }
}

/// Where one slot's request stands.
enum Stage {
    Free,
    Assembling(Assembly),
    /// Being handed to the owner, or being released.
    Moving,
    /// Accepted by the owner; its answer has not arrived.
    Pending,
    /// Its uncertain outcome is being resolved; what the earlier answer
    /// still holds stays here until the new one arrives.
    Resolving(Answer),
    /// Released while the owner still drives it: its answer is handed back
    /// on arrival, for the owner's disposition.
    Surrendered,
    Answered(Answer),
}

struct Slot {
    /// 0 while free.
    auth_id: u64,
    stage: Stage,
}

struct Table {
    slots: Mutex<[Slot; ENTRIES]>,
}

impl Table {
    fn lock(&self) -> MutexGuard<'_, [Slot; ENTRIES]> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(slots: &[Slot; ENTRIES], auth_id: u64) -> Option<usize> {
        (auth_id != 0).then(|| slots.iter().position(|slot| slot.auth_id == auth_id)).flatten()
    }
}

/// The owner-bound recipient of one request's answer.
struct Delivery {
    table: Arc<Table>,
    index: usize,
    auth_id: u64,
}

impl Recipient for Delivery {
    fn receive(self: Box<Self>, answer: Answer) -> Result<(), Answer> {
        let mut slots = self.table.lock();
        let slot = &mut slots[self.index];
        if slot.auth_id != self.auth_id {
            return Err(answer);
        }
        match std::mem::replace(&mut slot.stage, Stage::Answered(answer)) {
            Stage::Moving | Stage::Pending => Ok(()),
            Stage::Resolving(earlier) => {
                drop(slots);
                drop(earlier);
                Ok(())
            }
            other => {
                let Stage::Answered(answer) = std::mem::replace(&mut slot.stage, other) else { unreachable!() };
                if matches!(slot.stage, Stage::Surrendered) {
                    // Its delivery ownership ends here, before the owner
                    // returns what the answer reserved.
                    slot.stage = Stage::Free;
                    slot.auth_id = 0;
                }
                Err(answer)
            }
        }
    }
}

/// The recipient of a disposal: it no longer exists.
struct Gone;

impl Recipient for Gone {
    fn receive(self: Box<Self>, answer: Answer) -> Result<(), Answer> {
        Err(answer)
    }
}

/// A session's authentication communication. Its table is allocated on
/// first use and shared with the recipients of its requests, which may
/// outlive the session.
#[derive(Default)]
pub struct Channel {
    table: OnceLock<Arc<Table>>,
    next: AtomicU64,
}

impl Channel {
    fn table(&self) -> &Arc<Table> {
        self.table.get_or_init(|| {
            Arc::new(Table {
                slots: Mutex::new(std::array::from_fn(|_| Slot { auth_id: 0, stage: Stage::Free })),
            })
        })
    }

    fn issue(&self) -> Option<u64> {
        let auth_id = self.next.fetch_add(1, Ordering::Relaxed).checked_add(1)?;
        (auth_id <= MAX_IDENTITY).then_some(auth_id)
    }

    /// The session has ended and none of its builders runs: every
    /// unaccepted assembly is cleared and its reservation returned, every
    /// request the owner still drives is surrendered to it, and every
    /// retained answer is disposed of: a committed change stays committed,
    /// a token is cleared, an uncertain mutation is handed to the owner.
    pub fn close(&self, submitter: Option<&Submitter>) {
        let Some(table) = self.table.get() else { return };
        let mut taken: [Option<Stage>; ENTRIES] = std::array::from_fn(|_| None);
        {
            let mut slots = table.lock();
            for (slot, taken) in slots.iter_mut().zip(taken.iter_mut()) {
                let stage = std::mem::replace(&mut slot.stage, Stage::Free);
                slot.stage = match stage {
                    Stage::Moving | Stage::Pending | Stage::Resolving(_) | Stage::Surrendered => Stage::Surrendered,
                    _ => Stage::Free,
                };
                if matches!(slot.stage, Stage::Free) {
                    slot.auth_id = 0;
                }
                *taken = Some(stage);
            }
        }
        for stage in taken.into_iter().flatten() {
            match stage {
                Stage::Answered(answer) => dispose(submitter, answer),
                other => drop(other),
            }
        }
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.close(None);
    }
}

/// The terminal disposition of an answer no one will receive: what it
/// established stays, its secrets are cleared, its reservations returned,
/// and an uncertain mutation's ticket goes back to the owner, which
/// reconciles it without keeping an outcome for delivery (or, if no
/// protected reservation can be made now, at its settlement).
fn dispose(submitter: Option<&Submitter>, answer: Answer) {
    let Answer { reply, reservation, result, .. } = answer;
    let ticket = match reply {
        Reply::Finished(Finished::Uncertain(ticket)) | Reply::Resolved(Resolved::Unresolved(ticket) | Resolved::Failed(_, ticket)) => {
            Some(ticket)
        }
        other => {
            drop(other);
            None
        }
    };
    drop((reservation, result));
    if let (Some(ticket), Some(submitter)) = (ticket, submitter)
        && let Ok(admitted) = submitter.reserve(&Sizing::resolve())
    {
        let _ = submitter.submit_with(Command::Resolve(ticket), admitted, Gone, |_, _| {});
    }
}

/// What a request needs of its session.
pub struct Context<'a> {
    pub channel: &'a Channel,
    pub owners: &'a Owners,
    pub engine: &'a Engine,
}

/// A request's answer, before it is encoded.
pub enum Answered {
    Tree(Value),
    /// `auth_query`: encoded from the slot under its lock.
    Query { id: u64, auth_id: u64 },
}

/// Why a request changed nothing (or discarded its assembly).
pub enum Failed {
    Owner(Refusal),
    Code(&'static str, String),
}

fn failed(code: &'static str, message: impl Into<String>) -> Failed {
    Failed::Code(code, message.into())
}

fn malformed(message: impl Into<String>) -> Failed {
    failed("malformed_message", message)
}

fn unknown(auth_id: u64) -> Failed {
    failed("unknown_authentication", format!("authentication request {auth_id} is not held by this worker session"))
}

fn busy() -> Failed {
    failed("authentication_busy", "the session holds as many authentication requests as it can; try again once one is released")
}

fn unavailable(message: &str) -> Failed {
    failed("authentication_unavailable", message)
}

/// A refused reservation, as the owner classified it.
fn reservation_refused(error: ServiceError) -> Failed {
    match error {
        ServiceError::Capacity { never: false, .. } => busy(),
        ServiceError::Capacity { never: true, resource } => failed(
            "authentication_limit",
            format!("the request can never fit the authentication {} capacity beside its standing", resource.name()),
        ),
        other => unavailable(&other.to_string()),
    }
}

fn rejected(rejection: Rejection) -> Failed {
    match rejection {
        Rejection::Retired | Rejection::Ended => unavailable("the authentication owner no longer accepts this request"),
        Rejection::Unreserved => busy(),
    }
}

fn reply(id: u64, auth_id: u64, state: &str) -> Value {
    json!({ "type": "auth", "id": id, "auth_id": auth_id, "state": state })
}

/// Answers one authentication request (`kind`, one of [`REQUESTS`]).
pub fn respond(kind: &str, payload: &[u8], id: u64, context: &Context<'_>) -> Result<Answered, Failed> {
    let message = Message::decode(payload).map_err(|e| malformed(format!("message is not valid JSON: {e}")))?;
    if message.invalid {
        return Err(malformed(format!("\"{kind}\" has a member of the wrong form")));
    }
    if kind == "auth_begin" {
        return begin(&message, id, context);
    }
    let auth_id = message.unsigned(&message.auth_id).filter(|value| *value <= MAX_IDENTITY).ok_or_else(|| {
        malformed(format!("\"{kind}\" requires an integer \"auth_id\" from 0 to 2^53-1"))
    })?;
    let owner = message.text(&message.owner).ok_or_else(|| malformed(format!("\"{kind}\" requires its request's \"owner\"")))?;
    let token = context
        .owners
        .check(owner, |bound| bound == Bound::Authentication(auth_id))
        .map(|_| owners::parse_decimal(owner).expect("checked"))
        .map_err(Failed::Owner)?;
    match kind {
        "auth_input" => input(&message, id, auth_id, token, context),
        "auth_query" => {
            let table = context.channel.table();
            Table::find(&table.lock(), auth_id).ok_or_else(|| unknown(auth_id))?;
            Ok(Answered::Query { id, auth_id })
        }
        "auth_release" => release(&message, id, auth_id, token, context),
        "auth_resolve" => resolve(id, auth_id, context),
        _ => Err(failed("unsupported_message", format!("unsupported message type {kind:?}"))),
    }
}

/// Frees `token`'s descriptor and then `index`'s slot, if it still holds
/// `auth_id`: in that order, so a held slot always finds a descriptor.
fn end_ownership(table: &Table, index: usize, auth_id: u64, owners: &Owners, token: Option<u64>) {
    if let Some(token) = token {
        owners.free(token);
    }
    let mut slots = table.lock();
    let slot = &mut slots[index];
    if slot.auth_id == auth_id {
        slot.stage = Stage::Free;
        slot.auth_id = 0;
    }
}

fn begin(message: &Message<'_>, id: u64, context: &Context<'_>) -> Result<Answered, Failed> {
    let kind = message
        .text(&message.operation)
        .and_then(operation)
        .ok_or_else(|| malformed("\"auth_begin\" requires a known \"operation\""))?;
    let names = fields(kind);
    let declared = message.inputs.declared(names);
    if message.inputs.extra(names) {
        return Err(malformed("\"inputs\" declares a field the operation does not take"));
    }
    if let Some(member) = message.foreign(kind) {
        return Err(malformed(format!("the operation takes no \"{member}\"")));
    }
    let mut forms = [Form::Absent; MAX_FIELDS];
    for (at, (name, declaration)) in names.iter().zip(declared).enumerate() {
        let Some(declaration) = declaration else {
            if optional(kind, name) {
                continue;
            }
            return Err(malformed(format!("\"inputs\" must declare \"{name}\"")));
        };
        let form = declaration.form(message).ok_or_else(|| {
            malformed(format!("\"inputs.{name}\" is {{ \"units\" }} or {{ \"value\": \"absent\" | \"other\" }}"))
        })?;
        if matches!(kind, Op::Lookup | Op::Logout | Op::Fingerprint) && !matches!(form, Form::Text(_)) {
            return Err(malformed("the operation's input is declared as a string"));
        }
        forms[at] = form;
    }
    // A keyed creation's ticket and intent are declared inputs (F03), paged
    // like any other: all five strings, or none of them.
    let creating = kind == Op::Authorize && {
        let creation = &declared[INLINE_FIELDS..MAX_FIELDS];
        let strings = forms[INLINE_FIELDS..].iter().all(|form| matches!(form, Form::Text(_)));
        match creation.iter().filter(|declaration| declaration.is_some()).count() {
            0 => false,
            count if count == CREATION_FIELDS.len() && strings => true,
            _ => {
                return Err(malformed(
                    "a keyed creation declares its \"ticket\", \"operation_type\", \"target_scope\", \"display_name\" and \"directory_slug\" inputs, all as strings",
                ));
            }
        }
    };
    let binding = if kind == Op::Authorize {
        let action = message.text(&message.action).and_then(Action::parse).ok_or_else(|| {
            malformed("\"authorize\" requires its \"action\": the one protected request type it is for")
        })?;
        if creating && action != Action::JobProceed {
            return Err(malformed("only a \"job_proceed\" authorization carries a keyed creation"));
        }
        Some(Binding::of(action, &message.target(action)?))
    } else {
        None
    };
    let parts = message.parts(kind)?;
    let address = match (kind, message.text(&message.address)) {
        (Op::Login, Some(address)) => address,
        (Op::Login, None) => return Err(malformed("\"login\" requires its client \"address\"")),
        (_, None) if matches!(message.address, Member::Absent) => "",
        _ => return Err(malformed("only \"login\" names an \"address\"")),
    };
    let initiated = matches!(kind, Op::ChangePassword | Op::Disable);
    let initiator = if initiated {
        let session = message.unsigned(&message.session).filter(|value| *value <= MAX_IDENTITY);
        let (Some(session), Some(owner)) = (session, message.text(&message.session_owner)) else {
            return Err(malformed("the operation names its initiating \"session\" request and its \"session_owner\""));
        };
        context.owners.check(owner, |bound| bound == Bound::Authentication(session)).map_err(Failed::Owner)?;
        Some(session)
    } else if matches!(message.session, Member::Absent) && matches!(message.session_owner, Member::Absent) {
        None
    } else {
        return Err(malformed("only a password change or a disablement names an initiating session"));
    };

    let submitter = context.engine.authentication().ok_or_else(|| unavailable("the worker session has no authentication owner"))?;
    if context.engine.retirement_deadline().is_some() {
        return Err(unavailable("the worker session is retiring; no authentication request is accepted"));
    }
    let table = context.channel.table();

    // The initiating session's identifier length, read without copying it.
    let session_id_bytes = match initiator {
        None => 0,
        Some(session) => {
            let slots = table.lock();
            resolved(&slots, session).map(|resolved| resolved.session().id_bytes()).ok_or_else(|| {
                failed("authentication_state", format!("authentication request {session} holds no resolved session"))
            })?
        }
    };
    let units = forms.map(|form| match form {
        Form::Text(units) => units,
        _ => 0,
    });
    // A received text's code units and its UTF-8 conversion are held at
    // once (at most two and three bytes a unit), each in its own allocation.
    let converted = forms.iter().zip(units).fold(0u64, |sum, (form, units)| match form {
        Form::Text(_) => sum.saturating_add(units.saturating_mul(5)).saturating_add(2 * crate::specification::ALLOCATION_OVERHEAD),
        _ => sum,
    });
    let sizing = match kind {
        Op::Login => Sizing::login(units[0], units[1], address.len() as u64),
        Op::ChangePassword => Sizing::change_password(session_id_bytes, units[0], units[1], units[2]),
        Op::Enable => Sizing::enable(units[0], units[1], units[2]),
        Op::Disable => Sizing::disable(session_id_bytes, units[0], units[1]),
        Op::Invalidate => Sizing::invalidate(),
        // The received code units and their UTF-8 conversion are held at once.
        Op::Lookup => Sizing::lookup(units[0].saturating_mul(5)),
        Op::Logout => Sizing::logout(units[0].saturating_mul(5)),
        Op::Standing => Sizing::standing(),
        // A keyed creation's received texts are held in one boxed block,
        // and its converted texts in their boxed holder.
        Op::Authorize => Sizing::authorize(converted.saturating_add(if creating { CREATION_HOLDERS } else { 0 })),
        _ => Sizing::fixed(converted.saturating_add(parts.as_ref().map_or(0, PartsText::held_bytes))),
    };

    // Receiving ownership first: the slot, then its descriptor, then the
    // owner's reservation; only then is anything materialized.
    let auth_id = context.channel.issue().ok_or_else(busy)?;
    let index = {
        let mut slots = table.lock();
        let index = candidates(kind).find(|index| slots[*index].auth_id == 0).ok_or_else(busy)?;
        slots[index] = Slot { auth_id, stage: Stage::Moving };
        index
    };
    let Some(token) = context.owners.reserve(Pool::Authentication) else {
        end_ownership(table, index, auth_id, context.owners, None);
        return Err(busy());
    };
    let abandon = |failure: Failed| {
        end_ownership(table, index, auth_id, context.owners, Some(token));
        failure
    };
    let admitted = submitter.reserve(&sizing).map_err(|error| abandon(reservation_refused(error)))?;
    // Materialized only now, under the reservation that counts them.
    let request = Materialized { kind, binding, creating, parts: parts.map(PartsText::materialize) };
    let built = materialize(request, &forms, address, admitted, initiator.map(|session| (table, session)));
    let mut assembly = match built {
        Ok(assembly) => assembly,
        Err((failure, held)) => {
            let failure = abandon(failure);
            drop(held);
            return Err(failure);
        }
    };
    for (at, (name, declaration)) in names.iter().zip(declared).enumerate() {
        let Some(data) = declaration.and_then(|declaration| message.data(&declaration.data)) else { continue };
        let applied = match assembly.input(at) {
            Some(input) => apply(input, 0, data),
            None => Err(PageRefused::NotText),
        };
        if let Err(refused) = applied {
            let failure = abandon(failed("authentication_input", format!("\"inputs.{name}.data\": {}", refused.message())));
            drop(assembly);
            return Err(failure);
        }
    }
    if declared.iter().zip(names).any(|(declaration, _)| declaration.is_some_and(|d| d.data_invalid(message))) {
        let failure = abandon(malformed("input data is an unescaped Base64 string"));
        drop(assembly);
        return Err(failure);
    }
    context.owners.bind(token, Bound::Authentication(auth_id));
    let owner = owners::decimal(token);
    if !assembly.complete() {
        table.lock()[index].stage = Stage::Assembling(assembly);
        let mut answer = reply(id, auth_id, "assembling");
        answer["owner"] = owner.into();
        return Ok(Answered::Tree(answer));
    }
    submit(table, index, auth_id, token, assembly, &submitter, context)?;
    let mut answer = reply(id, auth_id, "pending");
    answer["owner"] = owner.into();
    Ok(Answered::Tree(answer))
}

/// What a keyed creation's received inputs are held in beyond their texts:
/// the boxed block of their assembly and the boxed holder of their
/// conversion, each with its allocation overhead.
const CREATION_HOLDERS: u64 = (size_of::<[Received; CREATION_FIELDS.len()]>() + size_of::<CreationEvidence>()) as u64
    + 2 * crate::specification::ALLOCATION_OVERHEAD;

/// The form an input was declared with.
#[derive(Clone, Copy)]
enum Form {
    Absent,
    Other,
    Text(u64),
}

/// What a request declared besides its inputs, owned.
struct Materialized {
    kind: Op,
    binding: Option<Binding>,
    creating: bool,
    parts: Option<Box<FixedParts>>,
}

/// Allocates each declared input once, at its declared size, under the
/// reservation already made; clones the initiating session.
fn materialize(
    request: Materialized,
    forms: &[Form; MAX_FIELDS],
    address: &str,
    admitted: Admitted,
    initiator: Option<(&Arc<Table>, u64)>,
) -> Result<Assembly, (Failed, Option<Admitted>)> {
    let receive = |form: Form| -> Option<Received> {
        Some(match form {
            Form::Absent => Received::Absent,
            Form::Other => Received::Other,
            Form::Text(declared) => {
                let declared = usize::try_from(declared).ok()?;
                let mut units = Zeroizing::new(Vec::new());
                units.try_reserve_exact(declared).ok()?;
                Received::Text { units, declared, chars: 0, carry: None }
            }
        })
    };
    let mut inputs = [Received::Absent, Received::Absent, Received::Absent];
    for (input, form) in inputs.iter_mut().zip(forms) {
        let Some(received) = receive(*form) else { return Err((busy(), Some(admitted))) };
        *input = received;
    }
    let creation = if request.creating {
        let mut creation = Box::new([Received::Absent, Received::Absent, Received::Absent, Received::Absent, Received::Absent]);
        for (input, form) in creation.iter_mut().zip(&forms[INLINE_FIELDS..]) {
            let Some(received) = receive(*form) else { return Err((busy(), Some(admitted))) };
            *input = received;
        }
        Some(creation)
    } else {
        None
    };
    let session = match initiator {
        None => None,
        Some((table, session)) => {
            let slots = table.lock();
            match resolved(&slots, session) {
                Some(resolved) => Some(resolved.session().clone()),
                None => {
                    drop(slots);
                    return Err((
                        failed("authentication_state", format!("authentication request {session} holds no resolved session")),
                        Some(admitted),
                    ));
                }
            }
        }
    };
    let Materialized { kind, binding, parts, .. } = request;
    Ok(Assembly { kind, admitted, inputs, creation, address: String::from(address), session, binding, parts })
}

/// The resolved session request `auth_id`'s answer holds.
fn resolved(slots: &[Slot; ENTRIES], auth_id: u64) -> Option<&ResolvedSession> {
    let index = Table::find(slots, auth_id)?;
    match &slots[index].stage {
        Stage::Answered(Answer { reply: Reply::Session(Some(session)), .. }) => Some(session),
        _ => None,
    }
}

/// Takes the authorization that request `auth_id` holds, presented with its
/// `owner`, for one acceptance (NAA-WP5-C). The authorization is consumed
/// whatever that acceptance decides; the request's answer then reports it
/// consumed and stays until its holder releases it, like every answer.
pub fn take_authorization(context: &Context<'_>, auth_id: u64, owner: &str) -> Result<Box<Authorization>, Failed> {
    context.owners.check(owner, |bound| bound == Bound::Authentication(auth_id)).map_err(Failed::Owner)?;
    let table = context.channel.table();
    let mut slots = table.lock();
    let index = Table::find(&slots, auth_id).ok_or_else(|| unknown(auth_id))?;
    let Stage::Answered(Answer { reply: Reply::Authorized(held), .. }) = &mut slots[index].stage else {
        return Err(failed("authentication_state", format!("authentication request {auth_id} holds no authorization")));
    };
    match std::mem::replace(held, Err(Denied::Consumed)) {
        Ok(authorization) => Ok(authorization),
        Err(denied) => {
            *held = Err(denied);
            Err(failed("authentication_state", format!("authentication request {auth_id} holds no authorization ({})", denied.code())))
        }
    }
}

/// Hands a complete assembly to the owner. A rejection ends the request's
/// ownership before its reservation and inputs are returned and cleared.
fn submit(
    table: &Arc<Table>,
    index: usize,
    auth_id: u64,
    token: u64,
    assembly: Assembly,
    submitter: &Submitter,
    context: &Context<'_>,
) -> Result<(), Failed> {
    table.lock()[index].stage = Stage::Moving;
    let (command, admitted) = assembly.command();
    let delivery = Delivery { table: Arc::clone(table), index, auth_id };
    match submitter.submit_with(command, admitted, delivery, |_, _| {}) {
        Ok(_) => {
            let mut slots = table.lock();
            let slot = &mut slots[index];
            if slot.auth_id == auth_id && matches!(slot.stage, Stage::Moving) {
                slot.stage = Stage::Pending;
            }
            Ok(())
        }
        Err((rejection, command, admitted, delivery)) => {
            drop(delivery);
            end_ownership(table, index, auth_id, context.owners, Some(token));
            drop(command);
            drop(admitted);
            Err(rejected(rejection))
        }
    }
}

fn input(message: &Message<'_>, id: u64, auth_id: u64, token: u64, context: &Context<'_>) -> Result<Answered, Failed> {
    let field = message.text(&message.field).ok_or_else(|| malformed("\"auth_input\" requires its \"field\""))?;
    let offset = message.unsigned(&message.offset).ok_or_else(|| malformed("\"auth_input\" requires an integer \"offset\""))?;
    let data = match &message.data {
        Member::Text(Cow::Borrowed(data)) => *data,
        _ => return Err(malformed("\"auth_input\" requires its \"data\" as an unescaped Base64 string")),
    };
    let table = context.channel.table();
    let mut slots = table.lock();
    let index = Table::find(&slots, auth_id).ok_or_else(|| unknown(auth_id))?;
    let Stage::Assembling(assembly) = &mut slots[index].stage else {
        return Err(failed("authentication_state", format!("authentication request {auth_id} is not receiving input")));
    };
    let at = fields(assembly.kind).iter().position(|name| *name == field);
    let applied = match at.and_then(|at| assembly.input(at)) {
        Some(input) => apply(input, offset, data),
        None => Err(PageRefused::NotText),
    };
    if let Err(refused) = applied {
        let discarded = std::mem::replace(&mut slots[index].stage, Stage::Moving);
        drop(slots);
        end_ownership(table, index, auth_id, context.owners, Some(token));
        drop(discarded);
        return Err(failed("authentication_input", format!("\"{field}\": {}; the request is discarded", refused.message())));
    }
    if !assembly.complete() {
        return Ok(Answered::Tree(reply(id, auth_id, "assembling")));
    }
    let Stage::Assembling(assembly) = std::mem::replace(&mut slots[index].stage, Stage::Moving) else { unreachable!() };
    drop(slots);
    let submitter = match context.engine.authentication() {
        Some(submitter) => submitter,
        None => {
            end_ownership(table, index, auth_id, context.owners, Some(token));
            drop(assembly);
            return Err(unavailable("the worker session has no authentication owner"));
        }
    };
    submit(table, index, auth_id, token, assembly, &submitter, context)?;
    Ok(Answered::Tree(reply(id, auth_id, "pending")))
}

fn release(message: &Message<'_>, id: u64, auth_id: u64, token: u64, context: &Context<'_>) -> Result<Answered, Failed> {
    let how = match message.text(&message.how) {
        Some(how @ ("consumed" | "surrendered")) => how,
        _ => return Err(malformed("\"auth_release\" requires \"how\": \"consumed\" or \"surrendered\"")),
    };
    let table = context.channel.table();
    let mut slots = table.lock();
    let index = Table::find(&slots, auth_id).ok_or_else(|| unknown(auth_id))?;
    let taken = match &slots[index].stage {
        Stage::Moving | Stage::Pending | Stage::Resolving(_) => {
            let earlier = std::mem::replace(&mut slots[index].stage, Stage::Surrendered);
            drop(slots);
            context.owners.free(token);
            drop(earlier);
            let mut answer = reply(id, auth_id, "released");
            answer["how"] = "surrendered".into();
            return Ok(Answered::Tree(answer));
        }
        Stage::Assembling(_) | Stage::Answered(_) => std::mem::replace(&mut slots[index].stage, Stage::Moving),
        Stage::Free | Stage::Surrendered => return Err(unknown(auth_id)),
    };
    drop(slots);
    end_ownership(table, index, auth_id, context.owners, Some(token));
    let how = match taken {
        Stage::Assembling(assembly) => {
            drop(assembly);
            "cancelled"
        }
        Stage::Answered(answer) => {
            dispose(context.engine.authentication().as_ref(), answer);
            how
        }
        _ => unreachable!("taken above"),
    };
    let mut answer = reply(id, auth_id, "released");
    answer["how"] = how.into();
    Ok(Answered::Tree(answer))
}

/// The ticket an answer carries, if its outcome is still uncertain.
fn ticket_of(answer: &Answer) -> Option<&Ticket> {
    match &answer.reply {
        Reply::Finished(Finished::Uncertain(ticket)) | Reply::Resolved(Resolved::Unresolved(ticket) | Resolved::Failed(_, ticket)) => {
            Some(ticket)
        }
        _ => None,
    }
}

fn resolve(id: u64, auth_id: u64, context: &Context<'_>) -> Result<Answered, Failed> {
    let table = context.channel.table();
    let settled = || failed("authentication_state", format!("authentication request {auth_id} holds no uncertain outcome"));
    {
        let slots = table.lock();
        let index = Table::find(&slots, auth_id).ok_or_else(|| unknown(auth_id))?;
        match &slots[index].stage {
            Stage::Answered(answer) if ticket_of(answer).is_some() => {}
            _ => return Err(settled()),
        }
    }
    let submitter = context.engine.authentication().ok_or_else(|| unavailable("the worker session has no authentication owner"))?;
    // Settlement of accepted work: reserved in the owner's protected class.
    let admitted = submitter.reserve(&Sizing::resolve()).map_err(reservation_refused)?;
    let (index, ticket) = {
        let mut slots = table.lock();
        let index = Table::find(&slots, auth_id).ok_or_else(|| unknown(auth_id))?;
        let Stage::Answered(answer) = &mut slots[index].stage else { return Err(settled()) };
        let reply = std::mem::replace(&mut answer.reply, Reply::Interrupted);
        let ticket = match reply {
            Reply::Finished(Finished::Uncertain(ticket)) | Reply::Resolved(Resolved::Unresolved(ticket) | Resolved::Failed(_, ticket)) => {
                ticket
            }
            other => {
                answer.reply = other;
                return Err(settled());
            }
        };
        let Stage::Answered(earlier) = std::mem::replace(&mut slots[index].stage, Stage::Moving) else { unreachable!() };
        slots[index].stage = Stage::Resolving(earlier);
        (index, ticket)
    };
    let delivery = Delivery { table: Arc::clone(table), index, auth_id };
    match submitter.submit_with(Command::Resolve(ticket), admitted, delivery, |_, _| {}) {
        Ok(_) => Ok(Answered::Tree(reply(id, auth_id, "pending"))),
        Err((rejection, command, admitted, delivery)) => {
            drop(delivery);
            drop(admitted);
            let Command::Resolve(ticket) = command else { unreachable!("handed back unchanged") };
            let mut slots = table.lock();
            let slot = &mut slots[index];
            if slot.auth_id == auth_id
                && let Stage::Resolving(earlier) = &mut slot.stage
            {
                earlier.reply = Reply::Finished(Finished::Uncertain(ticket));
                let Stage::Resolving(earlier) = std::mem::replace(&mut slot.stage, Stage::Moving) else { unreachable!() };
                slot.stage = Stage::Answered(earlier);
            }
            Err(rejected(rejection))
        }
    }
}

impl Channel {
    /// Encodes the `auth_query` reply of request `auth_id` into `backing`,
    /// from its slot, under the table's lock: a retained result is written
    /// straight from its answer, never copied.
    pub fn encode_query(&self, backing: &mut Backing, id: u64, auth_id: u64) {
        let table = self.table();
        let slots = table.lock();
        let stage = Table::find(&slots, auth_id).map(|index| &slots[index].stage);
        let state = match stage {
            Some(Stage::Assembling(_)) => "assembling",
            Some(Stage::Moving | Stage::Pending | Stage::Resolving(_)) => "pending",
            Some(Stage::Answered(answer)) => {
                encode::frame(backing, &Completed { id, auth_id, answer }, Some(id));
                return;
            }
            Some(Stage::Free | Stage::Surrendered) | None => {
                let Failed::Code(code, message) = unknown(auth_id) else { unreachable!() };
                encode::frame(backing, &json!({ "type": "error", "id": id, "code": code, "message": message }), Some(id));
                return;
            }
        };
        encode::frame(backing, &reply(id, auth_id, state), Some(id));
    }
}

/// A completed request's `auth_query` reply.
struct Completed<'a> {
    id: u64,
    auth_id: u64,
    answer: &'a Answer,
}

impl Serialize for Completed<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(5))?;
        map.serialize_entry("auth_id", &self.auth_id)?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("result", &Outcome(&self.answer.reply))?;
        map.serialize_entry("state", "completed")?;
        map.serialize_entry("type", "auth")?;
        map.end()
    }
}

/// One answer's typed outcome, members in byte order.
struct Outcome<'a>(&'a Reply);

impl Serialize for Outcome<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Reply::Finished(finished) => Done(finished).serialize(serializer),
            Reply::Session(None) => one(serializer, "no_session"),
            Reply::Session(Some(session)) => {
                let csrf = session_csrf_token(session);
                let mut map = serializer.serialize_map(Some(4))?;
                map.serialize_entry("csrf_token", &csrf.as_ref().map(|token| token.as_str()))?;
                map.serialize_entry("expires_at", session.expires_at())?;
                map.serialize_entry("operator", session.operator_username())?;
                map.serialize_entry("outcome", "session")?;
                map.end()
            }
            Reply::Standing(enablement) => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("enabled", &enablement.enabled)?;
                map.serialize_entry("operational", &enablement.operational)?;
                map.serialize_entry("outcome", "standing")?;
                map.end()
            }
            Reply::Resolved(Resolved::Applied(finished)) => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("finished", &Done(finished))?;
                map.serialize_entry("outcome", "resolved")?;
                map.serialize_entry("resolution", "applied")?;
                map.end()
            }
            Reply::Resolved(Resolved::NotApplied) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("outcome", "resolved")?;
                map.serialize_entry("resolution", "not_applied")?;
                map.end()
            }
            Reply::Resolved(Resolved::Unresolved(ticket)) => uncertain(serializer, ticket, None),
            Reply::Resolved(Resolved::Failed(error, ticket)) => uncertain(serializer, ticket, Some(error)),
            Reply::Authorized(Ok(authorization)) => {
                let mut map = serializer.serialize_map(Some(5))?;
                map.serialize_entry("action", authorization.action().name())?;
                map.serialize_entry("creation", &authorization.binds_creation())?;
                map.serialize_entry("outcome", "authorized")?;
                map.serialize_entry("principal", authorization.principal().name())?;
                map.serialize_entry("write", &authorization.csrf())?;
                map.end()
            }
            Reply::Authorized(Err(denied)) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("code", denied.code())?;
                map.serialize_entry("outcome", "denied")?;
                map.end()
            }
            Reply::Fixed(Ok(answer)) => Derived(answer).serialize(serializer),
            Reply::Fixed(Err(denied)) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("code", denied.code())?;
                map.serialize_entry("outcome", "denied")?;
                map.end()
            }
            // No authentication request signs a ticket: only an issuance job
            // does, and its answer never reaches this channel.
            Reply::Ticket(_) => one(serializer, "unsupported"),
            Reply::Interrupted => one(serializer, "interrupted"),
            Reply::Failed(error) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("error", &ErrorView(error))?;
                map.serialize_entry("outcome", "failed")?;
                map.end()
            }
        }
    }
}

/// A fixed-purpose derivation's outcome, members in byte order. A minted
/// cookie secret is written from the answer into the frame storage, which is
/// cleared when it is released.
struct Derived<'a>(&'a FixedAnswer);

impl Serialize for Derived<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self.0 {
            FixedAnswer::Csrf { minted, token, verified } => {
                map.serialize_entry("outcome", "csrf")?;
                if let Some(minted) = minted {
                    map.serialize_entry("secret", minted.expose())?;
                }
                map.serialize_entry("token", token.as_str())?;
                if let Some(verified) = verified {
                    map.serialize_entry("verified", verified)?;
                }
            }
            FixedAnswer::UndoOwner { owner_key } => {
                map.serialize_entry("outcome", "page_undo_owner")?;
                map.serialize_entry("owner_key", owner_key)?;
            }
            FixedAnswer::UndoToken { token } => {
                map.serialize_entry("outcome", "page_undo_token")?;
                map.serialize_entry("token", token)?;
            }
            FixedAnswer::UndoVerified => map.serialize_entry("outcome", "page_undo_verified")?,
            FixedAnswer::CreationOwner { owner_key, installation_id } => {
                map.serialize_entry("installation_id", installation_id)?;
                map.serialize_entry("outcome", "creation_owner")?;
                map.serialize_entry("owner_key", owner_key)?;
            }
            FixedAnswer::TicketVerified { claims, owner_key, installation_id } => {
                map.serialize_entry("admission_deadline", &claims.admission_deadline())?;
                map.serialize_entry("capability", FixedAnswer::capability_name(claims.capability()))?;
                map.serialize_entry("generation", claims.generation())?;
                map.serialize_entry("installation_id", installation_id)?;
                map.serialize_entry("operation_id", claims.operation_id())?;
                map.serialize_entry("operation_type", claims.operation_type())?;
                map.serialize_entry("outcome", "ticket_verified")?;
                map.serialize_entry("owner_key", owner_key)?;
                map.serialize_entry("target_scope", claims.target_scope())?;
            }
            FixedAnswer::Fingerprint { digest } => {
                map.serialize_entry("digest", digest)?;
                map.serialize_entry("outcome", "fingerprint")?;
                map.serialize_entry("version", &crate::authentication::security::FINGERPRINT_VERSION)?;
            }
            FixedAnswer::FingerprintMatch { matches } => {
                map.serialize_entry("matches", matches)?;
                map.serialize_entry("outcome", "fingerprint_match")?;
            }
        }
        map.end()
    }
}

/// An optional text member of a target: absent, or a string.
fn optional_text<'m>(member: &'m Member<'_>) -> Result<Option<&'m str>, Failed> {
    match member {
        Member::Absent => Ok(None),
        Member::Text(text) => Ok(Some(text.as_ref())),
        _ => Err(malformed("a target's job kind and project are strings")),
    }
}

fn one<S: Serializer>(serializer: S, outcome: &str) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(1))?;
    map.serialize_entry("outcome", outcome)?;
    map.end()
}

fn uncertain<S: Serializer>(serializer: S, ticket: &Ticket, error: Option<&ServiceError>) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(None)?;
    if let Some(error) = error {
        map.serialize_entry("error", &ErrorView(error))?;
    }
    map.serialize_entry("mutation", mutation(ticket.kind()))?;
    map.serialize_entry("outcome", "uncertain")?;
    map.end()
}

fn mutation(kind: MutationKind) -> &'static str {
    match kind {
        MutationKind::Issuance => "issuance",
        MutationKind::Logout => "logout",
        MutationKind::Invalidation => "invalidation",
        MutationKind::PasswordChange => "password_change",
        MutationKind::Enablement => "enablement",
        MutationKind::Disablement => "disablement",
        MutationKind::Cleanup => "cleanup",
    }
}

struct Done<'a>(&'a Finished);

impl Serialize for Done<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Finished::SessionIssued(issued) => {
                // The token is written from the answer into the frame
                // storage, which is cleared when it is released.
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("expires_at", &issued.expires_at)?;
                map.serialize_entry("outcome", "session_issued")?;
                map.serialize_entry("token", issued.token.expose())?;
                map.end()
            }
            Finished::LoggedOut(revoked) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("outcome", "logged_out")?;
                map.serialize_entry("revoked", revoked)?;
                map.end()
            }
            Finished::Invalidated => one(serializer, "invalidated"),
            Finished::PasswordChanged => one(serializer, "password_changed"),
            Finished::Enabled => one(serializer, "enabled"),
            Finished::Disabled => one(serializer, "disabled"),
            Finished::Applied => one(serializer, "applied"),
            Finished::Refused(refusal) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("outcome", "refused")?;
                map.serialize_entry("refusal", &RefusalView(refusal))?;
                map.end()
            }
            Finished::Uncertain(ticket) => uncertain(serializer, ticket, None),
        }
    }
}

struct RefusalView<'a>(&'a Refused);

impl Serialize for RefusalView<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let code = match self.0 {
            Refused::Throttled { retry_after_ms } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("code", "throttled")?;
                map.serialize_entry("retry_after_ms", retry_after_ms)?;
                return map.end();
            }
            Refused::InvalidNewCredentials { username_invalid, password } => {
                let problems: Vec<&str> = password.iter().map(|problem| problem_name(*problem)).collect();
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("code", "invalid_new_credentials")?;
                map.serialize_entry("password", &problems)?;
                map.serialize_entry("username_invalid", username_invalid)?;
                return map.end();
            }
            Refused::LoginFailed => "login_failed",
            Refused::AuthenticationDisabled => "authentication_disabled",
            Refused::AlreadyEnabled => "already_enabled",
            Refused::AlreadyDisabled => "already_disabled",
            Refused::CurrentPasswordIncorrect => "current_password_incorrect",
            Refused::Superseded => "superseded",
            Refused::InitiatingSessionInvalid => "initiating_session_invalid",
            Refused::GenerationExhausted => "generation_exhausted",
        };
        let mut map = serializer.serialize_map(Some(1))?;
        map.serialize_entry("code", code)?;
        map.end()
    }
}

fn problem_name(problem: PasswordProblem) -> &'static str {
    match problem {
        PasswordProblem::TooShort => "too_short",
        PasswordProblem::EdgeWhitespace => "edge_whitespace",
        PasswordProblem::Mismatch => "mismatch",
    }
}

/// A service failure, with nothing of any secret, input or record.
struct ErrorView<'a>(&'a ServiceError);

impl Serialize for ErrorView<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (code, resource) = match self.0 {
            ServiceError::Storage(_) => ("storage", None),
            ServiceError::Unresolved => ("unresolved", None),
            ServiceError::AdmissionClosed => ("admission_closed", None),
            ServiceError::Random(_) => ("randomness", None),
            ServiceError::Capacity { resource, never: false } => ("busy", Some(resource.name())),
            ServiceError::Capacity { resource, never: true } => ("capacity_limit", Some(resource.name())),
            ServiceError::Computation(_) => ("computation", None),
            ServiceError::Foreign => ("foreign", None),
            ServiceError::Settled => ("settled", None),
            ServiceError::Clock => ("clock", None),
            ServiceError::Replaced => ("replaced", None),
            ServiceError::Owner(_) => ("owner", None),
            ServiceError::Unsupported { resource } => ("unsupported", Some(resource.name())),
        };
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("code", code)?;
        if let Some(resource) = resource {
            map.serialize_entry("resource", resource)?;
        }
        map.end()
    }
}

// ---------------------------------------------------------------------
// Decoding: typed and borrowed, every member validated, unknown members
// skipped; nothing of an input's data is copied.

/// One member of an authentication request as it was written.
#[derive(Default)]
enum Member<'a> {
    #[default]
    Absent,
    Text(Cow<'a, str>),
    Unsigned(u64),
    Other,
}

/// One declared input, `inputs.<field>`.
#[derive(Default)]
struct Declaration<'a> {
    units: Member<'a>,
    value: Member<'a>,
    data: Member<'a>,
    /// Not an object, or with a member other than these.
    invalid: bool,
}

impl Declaration<'_> {
    fn form(&self, message: &Message<'_>) -> Option<Form> {
        if self.invalid {
            return None;
        }
        match (&self.units, message.text(&self.value)) {
            (Member::Unsigned(units), None) if matches!(self.value, Member::Absent) && *units <= MAX_IDENTITY => {
                Some(Form::Text(*units))
            }
            (Member::Absent, Some("absent")) if matches!(self.data, Member::Absent) => Some(Form::Absent),
            (Member::Absent, Some("other")) if matches!(self.data, Member::Absent) => Some(Form::Other),
            _ => None,
        }
    }

    /// Data written other than as an unescaped string.
    fn data_invalid(&self, message: &Message<'_>) -> bool {
        !matches!(self.data, Member::Absent) && message.data(&self.data).is_none()
    }
}

const INPUT_NAMES: [&str; 17] = [
    "username",
    "password",
    "current",
    "new",
    "confirmation",
    "token",
    "session",
    "visitor",
    "csrf",
    "ticket",
    "operation_type",
    "target_scope",
    "display_name",
    "directory_slug",
    "cookie",
    "submitted",
    "canonical",
];

#[derive(Default)]
struct Inputs<'a> {
    fields: [Option<Declaration<'a>>; INPUT_NAMES.len()],
    /// Not an object, or naming a field no operation takes.
    unknown: bool,
}

impl<'a> Inputs<'a> {
    fn declared(&self, names: &[&str]) -> [Option<&Declaration<'a>>; MAX_FIELDS] {
        let mut declared = [None; MAX_FIELDS];
        for (slot, name) in declared.iter_mut().zip(names) {
            let at = INPUT_NAMES.iter().position(|known| known == name).expect("a known field");
            *slot = self.fields[at].as_ref();
        }
        declared
    }

    /// A declared field `names` does not hold.
    fn extra(&self, names: &[&str]) -> bool {
        self.unknown || INPUT_NAMES.iter().zip(&self.fields).any(|(name, field)| field.is_some() && !names.contains(name))
    }
}

#[derive(Default)]
struct Message<'a> {
    operation: Member<'a>,
    auth_id: Member<'a>,
    owner: Member<'a>,
    field: Member<'a>,
    offset: Member<'a>,
    data: Member<'a>,
    how: Member<'a>,
    address: Member<'a>,
    session: Member<'a>,
    session_owner: Member<'a>,
    /// Members WP5-C wrote outside `inputs`; refused (F03, F04).
    purpose: Member<'a>,
    ticket: Member<'a>,
    display_name: Member<'a>,
    directory_slug: Member<'a>,
    /// An authorization's action and target.
    action: Member<'a>,
    target_job: Member<'a>,
    target_submission: Member<'a>,
    target_kind: Member<'a>,
    target_project: Member<'a>,
    target_result_session: Member<'a>,
    /// An issuance authorization's `"ordinary"` or `"exclusive"` and the
    /// operation a recovery names.
    target_issuance: Member<'a>,
    target_operation: Member<'a>,
    /// A fixed-purpose derivation's non-sensitive inputs.
    operation_type: Member<'a>,
    target_scope: Member<'a>,
    step: Member<'a>,
    deletion_id: Member<'a>,
    owner_key: Member<'a>,
    note_id: Member<'a>,
    expires_at: Member<'a>,
    ticket_purpose: Member<'a>,
    generation: Member<'a>,
    stored_version: Member<'a>,
    stored_digest: Member<'a>,
    inputs: Inputs<'a>,
    /// `inputs` written as something other than an object.
    invalid: bool,
}

impl<'a> Message<'a> {
    fn decode(payload: &'a [u8]) -> Result<Message<'a>, serde_json::Error> {
        let mut deserializer = serde_json::Deserializer::from_slice(payload);
        let message = (&mut deserializer).deserialize_map(MessageVisitor)?;
        deserializer.end()?;
        Ok(message)
    }

    fn text<'m>(&'m self, member: &'m Member<'a>) -> Option<&'m str> {
        match member {
            Member::Text(text) => Some(text.as_ref()),
            _ => None,
        }
    }

    fn unsigned(&self, member: &Member<'a>) -> Option<u64> {
        match member {
            Member::Unsigned(value) => Some(*value),
            _ => None,
        }
    }

    /// The first member present that `op` does not take, if any. A keyed
    /// creation's texts are declared inputs and the purpose is its action's,
    /// so their earlier top-level members are refused, never ignored.
    fn foreign(&self, op: Op) -> Option<&'static str> {
        let authorize = op == Op::Authorize;
        let members: [(&'static str, &Member<'a>, bool); 23] = [
            ("purpose", &self.purpose, false),
            ("ticket", &self.ticket, false),
            ("display_name", &self.display_name, false),
            ("directory_slug", &self.directory_slug, false),
            ("action", &self.action, authorize),
            ("target_job", &self.target_job, authorize),
            ("target_submission", &self.target_submission, authorize),
            ("target_kind", &self.target_kind, authorize),
            ("target_project", &self.target_project, authorize),
            ("target_result_session", &self.target_result_session, authorize),
            ("target_issuance", &self.target_issuance, authorize),
            ("target_operation", &self.target_operation, authorize),
            ("operation_type", &self.operation_type, matches!(op, Op::VerifyTicket | Op::Fingerprint | Op::Authorize)),
            ("target_scope", &self.target_scope, matches!(op, Op::VerifyTicket | Op::Authorize)),
            ("step", &self.step, op == Op::PageUndo),
            ("deletion_id", &self.deletion_id, op == Op::PageUndo),
            ("owner_key", &self.owner_key, op == Op::PageUndo),
            ("note_id", &self.note_id, op == Op::PageUndo),
            ("expires_at", &self.expires_at, op == Op::PageUndo),
            ("ticket_purpose", &self.ticket_purpose, op == Op::VerifyTicket),
            ("generation", &self.generation, op == Op::VerifyTicket),
            ("stored_version", &self.stored_version, op == Op::Fingerprint),
            ("stored_digest", &self.stored_digest, op == Op::Fingerprint),
        ];
        members.iter().find(|(_, member, taken)| !taken && !matches!(member, Member::Absent)).map(|(name, _, _)| *name)
    }

    fn identity(&self, member: &Member<'a>) -> Option<u64> {
        self.unsigned(member).filter(|value| *value <= MAX_IDENTITY)
    }

    /// What an authorization's `action` addresses, as its request names it
    /// (F04): compared at acceptance with what the protected request itself
    /// names.
    fn target(&self, action: Action) -> Result<Target<'_>, Failed> {
        let job = || {
            self.identity(&self.target_job)
                .ok_or_else(|| malformed(format!("a \"{}\" authorization names its \"target_job\"", action.name())))
        };
        // An issuance's target members are refused for every other action,
        // never ignored.
        let issuance_members = [&self.operation_type, &self.target_scope, &self.target_issuance, &self.target_operation];
        let owned = action.owned_creation();
        if owned.is_none() && issuance_members.iter().any(|member| !matches!(member, Member::Absent)) {
            return Err(malformed(format!("a \"{}\" authorization names no creation issuance", action.name())));
        }
        if let Some(owned) = owned {
            let exclusive = match (owned.issuance, self.text(&self.target_issuance)) {
                (true, Some("ordinary")) => false,
                (true, Some("exclusive")) => true,
                (false, None) if matches!(self.target_issuance, Member::Absent) => false,
                _ => {
                    return Err(malformed(format!(
                        "a \"{}\" authorization names {}",
                        action.name(),
                        if owned.issuance { "its \"target_issuance\": \"ordinary\" or \"exclusive\"" } else { "no \"target_issuance\"" }
                    )));
                }
            };
            let operation = match (owned.operation, &self.target_operation) {
                (true, member) => Some(self.required(member, "target_operation")?),
                (false, Member::Absent) => None,
                (false, _) => return Err(malformed(format!("a \"{}\" authorization names no \"target_operation\"", action.name()))),
            };
            return Ok(Target::Creation {
                submission: match (owned.submitted, &self.target_submission) {
                    (true, member) => Some(self.identity(member).ok_or_else(|| {
                        malformed(format!("a \"{}\" authorization names its \"target_submission\"", action.name()))
                    })?),
                    (false, Member::Absent) => None,
                    (false, _) => return Err(malformed(format!("a \"{}\" authorization names no \"target_submission\"", action.name()))),
                },
                operation_type: self.required(&self.operation_type, "operation_type")?,
                scope: self.required(&self.target_scope, "target_scope")?,
                exclusive,
                operation,
            });
        }
        Ok(match action {
            Action::JobSubmit | Action::HelperChange => Target::Submission {
                submission: self
                    .identity(&self.target_submission)
                    .ok_or_else(|| malformed(format!("a \"{}\" authorization names its \"target_submission\"", action.name())))?,
                kind: optional_text(&self.target_kind)?,
                project: optional_text(&self.target_project)?,
            },
            Action::JobCancel | Action::JobProceed | Action::JobQuery | Action::JobStatus => Target::Job(job()?),
            Action::ResultRead | Action::ReportRead | Action::ReportRelease => Target::Result {
                job: job()?,
                session: self
                    .text(&self.target_result_session)
                    .and_then(owners::parse_decimal)
                    .ok_or_else(|| malformed("a result's authorization names its \"target_result_session\" as a canonical decimal string"))?,
            },
            Action::RecoveryView | Action::RecoveryObligations | Action::BackupList | Action::BackupInspect => Target::None,
            Action::RecoveryResult if matches!(self.target_job, Member::Absent) => Target::None,
            Action::RecoveryResult => Target::Job(job()?),
            Action::CatalogueProjects
            | Action::CatalogueAssets
            | Action::CatalogueLibrary
            | Action::CatalogueRelease
            | Action::CataloguePicker
            | Action::CatalogueTags
            | Action::CatalogueOptions
            | Action::CatalogueSettings
            | Action::CatalogueProcessing
            | Action::CatalogueBooks
            | Action::CatalogueNotes
            | Action::CatalogueBookExport
            | Action::CatalogueReleases
            | Action::HelperRead => Target::Catalogue {
                read: self.required(&self.target_kind, "target_kind")?,
                subject: optional_text(&self.target_project)?,
            },
            Action::CreationIssue
            | Action::CreationPrepare
            | Action::CreationRecover
            | Action::CreationResume
            | Action::CreationStatus
            | Action::CreationList
            | Action::CreationClose => {
                unreachable!("an owned creation's target is named above")
            }
        })
    }

    fn required<'m>(&'m self, member: &'m Member<'a>, name: &str) -> Result<&'m str, Failed> {
        self.text(member).ok_or_else(|| malformed(format!("the operation names its \"{name}\" as a string")))
    }

    /// A fixed-purpose derivation's non-sensitive inputs, borrowed.
    fn parts(&self, op: Op) -> Result<Option<PartsText<'_>>, Failed> {
        let parts = match op {
            Op::PreLoginCsrf | Op::VisitorCsrf | Op::CreationOwner => PartsText::default(),
            Op::PageUndo => {
                let step = match self.text(&self.step) {
                    Some("owner") => UndoStep::Owner,
                    Some("token") => UndoStep::Token,
                    Some("verify") => UndoStep::Verify,
                    _ => return Err(malformed("\"page_undo\" requires its \"step\": \"owner\", \"token\" or \"verify\"")),
                };
                let receipt = if step == UndoStep::Owner {
                    None
                } else {
                    let number = |member: &Member<'a>| self.identity(member).and_then(|value| i64::try_from(value).ok());
                    match (self.text(&self.deletion_id), self.text(&self.owner_key), number(&self.note_id), number(&self.expires_at)) {
                        (Some(deletion_id), Some(owner_key), Some(note_id), Some(expires_at)) => {
                            Some((deletion_id, owner_key, note_id, expires_at))
                        }
                        _ => {
                            return Err(malformed(
                                "a receipt names its \"deletion_id\" and \"owner_key\" as strings and its \"note_id\" and \"expires_at\" as integers",
                            ));
                        }
                    }
                };
                PartsText { step: Some(step), receipt, ..PartsText::default() }
            }
            Op::VerifyTicket => {
                let purpose = match self.text(&self.ticket_purpose) {
                    Some("admit") => Some(self.required(&self.generation, "generation")?),
                    Some("recover") if matches!(self.generation, Member::Absent) => None,
                    _ => return Err(malformed("a ticket's \"ticket_purpose\" is \"admit\", with its \"generation\", or \"recover\"")),
                };
                PartsText {
                    operation_type: self.required(&self.operation_type, "operation_type")?,
                    target_scope: self.required(&self.target_scope, "target_scope")?,
                    purpose: Some(purpose),
                    ..PartsText::default()
                }
            }
            Op::Fingerprint => {
                let stored = match (&self.stored_version, &self.stored_digest) {
                    (Member::Absent, Member::Absent) => None,
                    (version, digest) => match (self.identity(version).and_then(|v| i64::try_from(v).ok()), self.text(digest)) {
                        (Some(version), Some(digest)) => Some((version, digest)),
                        _ => return Err(malformed("a stored fingerprint names its \"stored_version\" and \"stored_digest\"")),
                    },
                };
                PartsText { operation_type: self.required(&self.operation_type, "operation_type")?, stored, ..PartsText::default() }
            }
            _ => return Ok(None),
        };
        Ok(Some(parts))
    }

    /// Input data: only an unescaped string, borrowed from the frame.
    fn data(&self, member: &Member<'a>) -> Option<&'a str> {
        match member {
            Member::Text(Cow::Borrowed(data)) => Some(*data),
            _ => None,
        }
    }
}

impl fmt::Debug for Message<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Message(..)")
    }
}

/// A scalar member: text (borrowed when unescaped), a non-negative integer,
/// or anything else, validated and not kept.
struct MemberSeed;

impl<'de> DeserializeSeed<'de> for MemberSeed {
    type Value = Member<'de>;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Member<'de>, D::Error> {
        deserializer.deserialize_any(MemberVisitor)
    }
}

struct MemberVisitor;

impl<'de> Visitor<'de> for MemberVisitor {
    type Value = Member<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Member<'de>, E> {
        Ok(Member::Text(Cow::Borrowed(value)))
    }

    fn visit_str<E>(self, value: &str) -> Result<Member<'de>, E> {
        // Escaped text: kept only for the non-sensitive members, which read
        // it; input data refuses it ([`Message::data`]).
        Ok(Member::Text(Cow::Owned(value.to_owned())))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Member<'de>, E> {
        Ok(Member::Unsigned(value))
    }

    fn visit_i64<E>(self, _: i64) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_unit<E>(self) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Member<'de>, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Member::Other)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Member<'de>, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Member::Other)
    }
}

/// Input data: kept only as an unescaped string borrowed from the frame. An
/// escaped string is validated and not kept, so its content is never copied
/// here ([`Message::data`] refuses it).
struct DataSeed;

impl<'de> DeserializeSeed<'de> for DataSeed {
    type Value = Member<'de>;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Member<'de>, D::Error> {
        deserializer.deserialize_any(DataVisitor)
    }
}

struct DataVisitor;

impl<'de> Visitor<'de> for DataVisitor {
    type Value = Member<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Member<'de>, E> {
        Ok(Member::Text(Cow::Borrowed(value)))
    }

    fn visit_str<E>(self, _: &str) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_unit<E>(self) -> Result<Member<'de>, E> {
        Ok(Member::Other)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Member<'de>, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Member::Other)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Member<'de>, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Member::Other)
    }
}

/// A key compared where the parser holds it: borrowed unless escaped.
struct KeySeed;

impl<'de> DeserializeSeed<'de> for KeySeed {
    type Value = Cow<'de, str>;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Cow<'de, str>, D::Error> {
        deserializer.deserialize_str(KeyVisitor)
    }
}

struct KeyVisitor;

impl<'de> Visitor<'de> for KeyVisitor {
    type Value = Cow<'de, str>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }

    fn visit_borrowed_str<E>(self, value: &'de str) -> Result<Cow<'de, str>, E> {
        Ok(Cow::Borrowed(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Cow<'de, str>, E> {
        Ok(Cow::Owned(value.to_owned()))
    }
}

struct MessageVisitor;

impl<'de> Visitor<'de> for MessageVisitor {
    type Value = Message<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Message<'de>, A::Error> {
        let mut message = Message::default();
        while let Some(key) = map.next_key_seed(KeySeed)? {
            let member = match &*key {
                "operation" => &mut message.operation,
                "auth_id" => &mut message.auth_id,
                "owner" => &mut message.owner,
                "field" => &mut message.field,
                "offset" => &mut message.offset,
                "data" => {
                    message.data = map.next_value_seed(DataSeed)?;
                    continue;
                }
                "how" => &mut message.how,
                "address" => &mut message.address,
                "session" => &mut message.session,
                "session_owner" => &mut message.session_owner,
                "purpose" => &mut message.purpose,
                "ticket" => &mut message.ticket,
                "display_name" => &mut message.display_name,
                "directory_slug" => &mut message.directory_slug,
                "action" => &mut message.action,
                "target_job" => &mut message.target_job,
                "target_submission" => &mut message.target_submission,
                "target_kind" => &mut message.target_kind,
                "target_project" => &mut message.target_project,
                "target_result_session" => &mut message.target_result_session,
                "target_issuance" => &mut message.target_issuance,
                "target_operation" => &mut message.target_operation,
                "operation_type" => &mut message.operation_type,
                "target_scope" => &mut message.target_scope,
                "step" => &mut message.step,
                "deletion_id" => &mut message.deletion_id,
                "owner_key" => &mut message.owner_key,
                "note_id" => &mut message.note_id,
                "expires_at" => &mut message.expires_at,
                "ticket_purpose" => &mut message.ticket_purpose,
                "generation" => &mut message.generation,
                "stored_version" => &mut message.stored_version,
                "stored_digest" => &mut message.stored_digest,
                "inputs" => {
                    match map.next_value_seed(InputsSeed)? {
                        Some(inputs) => message.inputs = inputs,
                        None => message.invalid = true,
                    }
                    continue;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
            };
            *member = map.next_value_seed(MemberSeed)?;
        }
        Ok(message)
    }
}

/// `inputs`: `None` when it is not an object.
struct InputsSeed;

impl<'de> DeserializeSeed<'de> for InputsSeed {
    type Value = Option<Inputs<'de>>;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Option<Inputs<'de>>, D::Error> {
        deserializer.deserialize_any(InputsVisitor)
    }
}

struct InputsVisitor;

impl<'de> Visitor<'de> for InputsVisitor {
    type Value = Option<Inputs<'de>>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<Inputs<'de>>, A::Error> {
        let mut inputs = Inputs::default();
        while let Some(key) = map.next_key_seed(KeySeed)? {
            match INPUT_NAMES.iter().position(|name| *name == key) {
                Some(at) if inputs.fields[at].is_none() => inputs.fields[at] = Some(map.next_value_seed(DeclarationSeed)?),
                _ => {
                    map.next_value::<IgnoredAny>()?;
                    inputs.unknown = true;
                }
            }
        }
        Ok(Some(inputs))
    }

    fn visit_borrowed_str<E>(self, _: &'de str) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }
}

struct DeclarationSeed;

impl<'de> DeserializeSeed<'de> for DeclarationSeed {
    type Value = Declaration<'de>;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Declaration<'de>, D::Error> {
        deserializer.deserialize_any(DeclarationVisitor)
    }
}

struct DeclarationVisitor;

impl DeclarationVisitor {
    fn invalid<'de>() -> Declaration<'de> {
        Declaration { invalid: true, ..Declaration::default() }
    }
}

impl<'de> Visitor<'de> for DeclarationVisitor {
    type Value = Declaration<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Declaration<'de>, A::Error> {
        let mut declaration = Declaration::default();
        while let Some(key) = map.next_key_seed(KeySeed)? {
            let member = match &*key {
                "units" => &mut declaration.units,
                "value" => &mut declaration.value,
                "data" => {
                    declaration.data = map.next_value_seed(DataSeed)?;
                    continue;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                    declaration.invalid = true;
                    continue;
                }
            };
            *member = map.next_value_seed(MemberSeed)?;
        }
        Ok(declaration)
    }

    fn visit_borrowed_str<E>(self, _: &'de str) -> Result<Self::Value, E> {
        Ok(Self::invalid())
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(Self::invalid())
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(Self::invalid())
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(Self::invalid())
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(Self::invalid())
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(Self::invalid())
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Self::invalid())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Self::invalid())
    }
}
