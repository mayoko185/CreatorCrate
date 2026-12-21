//! Creation ticket signing (NAA-TKT-D02, D03, D05): the deliver-capable
//! `cco1` ticket of an issued row the ledger committed, or the
//! verification-only `ccr1` ticket of a row the ledger found eligible for
//! recovery, for the owner this authority derived when it authorized the
//! issuance.
//!
//! **No general signing.** A [`TicketRequest`] is made only from a ledger
//! decision (`persistence::issuance::Committed` for an original ticket,
//! `persistence::issuance::Recoverable` for a recovery ticket), whose
//! identity the ledger transaction itself established, and an
//! [`IssuanceOwner`], which only an authorization derives. The capability,
//! and with it the MAC label and prefix, follows from which decision it is:
//! there is no caller-chosen label, domain or key, no protocol request that
//! reaches it, and no reconstruction of an original ticket for any other row.
//!
//! **Ownership.** One request is one command, and its one reservation
//! ([`super::super::owner::Sizing::ticket`]) is made before the issuance is
//! accepted, so before anything is written: one Authentication unit, the
//! request, the answer and the whole signing working allocation
//! ([`SIGNING_BYTES`]). The signing runs within it and never reserves more,
//! so no committed issuance depends on ordinary Authentication capacity that
//! later work may hold. Its keys derive from the pepper alone, read into
//! fixed storage ([`super::super::store::read_pepper`]): the signing's need
//! does not depend on the authority's size, which an authority-changing
//! operation accepted after the issuance may grow. The working bytes return
//! once the keys and the working texts are gone; the answer keeps the unit
//! and the ticket's bytes until the issuance job takes the ticket over.

use super::{AuthenticationService, OPERATION_BYTES, ServiceError};
use super::super::security::{self, Capability, CreationTicket, IssuanceOwner, Security, TicketIdentity};
use super::super::store;
use crate::jobs::resources::{Need, Reservation, Resource};
use crate::persistence::issuance::{Committed, Recoverable};
use crate::specification::ALLOCATION_OVERHEAD;

/// What one signing holds beside its keys: the ticket's payload text and
/// the ticket text, each within the ticket format's bound.
const WORKING_BYTES: u64 = 2 * (security::TICKET_TEXT_BYTES as u64 + ALLOCATION_OVERHEAD) + 64 + ALLOCATION_OVERHEAD;

/// The pepper's examination: its fixed copy, counted as a separate
/// allocation although it is held in place.
const PEPPER_BYTES: u64 = store::PEPPER_LEN as u64 + ALLOCATION_OVERHEAD;

/// The complete working allocation of one signing beside its request and
/// answer: the operation's bookkeeping, the derived keys (their covering
/// reservation), the pepper's examination and the ticket's working texts.
/// Reserved with the command before the issuance is accepted.
pub(crate) const SIGNING_BYTES: u64 = OPERATION_BYTES + security::SECURITY_BYTES + PEPPER_BYTES + WORKING_BYTES;

/// The most a signing's answer holds beside itself: the boxed ticket text.
pub(crate) const ANSWER_BYTES: u64 =
    size_of::<CreationTicket>() as u64 + ALLOCATION_OVERHEAD + security::TICKET_TEXT_BYTES as u64 + ALLOCATION_OVERHEAD;

/// The immutable row identity and owner of one ticket to sign.
pub(crate) struct TicketRequest {
    owner: IssuanceOwner,
    capability: Capability,
    generation: String,
    operation_id: String,
    operation_type: &'static str,
    target_scope: String,
    admission_deadline: i64,
}

impl TicketRequest {
    /// The original ticket of the row an issuance committed.
    pub(crate) fn original(owner: IssuanceOwner, committed: &Committed) -> TicketRequest {
        TicketRequest {
            owner,
            capability: Capability::Deliver,
            generation: committed.generation().to_owned(),
            operation_id: committed.operation_id().to_owned(),
            operation_type: committed.operation_type(),
            target_scope: committed.target_scope().to_owned(),
            admission_deadline: committed.admission_deadline(),
        }
    }

    /// The verification-only ticket of a row recovery found eligible.
    pub(crate) fn recovery(owner: IssuanceOwner, recoverable: &Recoverable) -> TicketRequest {
        TicketRequest {
            owner,
            capability: Capability::Verify,
            generation: recoverable.generation().to_owned(),
            operation_id: recoverable.operation_id().to_owned(),
            operation_type: recoverable.operation_type(),
            target_scope: recoverable.target_scope().to_owned(),
            admission_deadline: recoverable.admission_deadline(),
        }
    }

    /// The bytes its texts hold.
    pub(crate) fn held_bytes(&self) -> u64 {
        (self.generation.capacity() + self.operation_id.capacity() + self.target_scope.capacity()) as u64
    }

    /// The bytes its texts will hold, before they are made: the row's
    /// generation and operation id (32 each) and its scope.
    pub(crate) fn declared_bytes(target_scope: &str) -> u64 {
        64 + target_scope.len() as u64
    }
}

impl<'h> AuthenticationService<'h> {
    /// Signs one ticket (see the module documentation) within the
    /// reservation its command was admitted with; `None` only if the
    /// identity is not one a ticket can carry, which a ledger decision never
    /// makes. A command admitted without its signing allocation is refused
    /// as a resource limit, never served by reserving more.
    pub(crate) fn creation_ticket(&mut self, request: &TicketRequest) -> Result<Option<CreationTicket>, ServiceError> {
        self.admit()?;
        self.ensure_ready()?;
        self.operational.clone()?;
        let limit = ServiceError::Capacity { resource: Resource::Authentication, never: true };
        let mut parent = self.input.take().ok_or(limit.clone())?;
        // What the answer keeps once the working allocation returns.
        let Some(retained) = parent.holds(Resource::Authentication).bytes.checked_sub(SIGNING_BYTES) else {
            self.input = Some(parent);
            return Err(limit);
        };
        let signed = (|| {
            let covering = parent.split(Resource::Authentication, Need::new(0, security::SECURITY_BYTES)).map_err(|_| limit.clone())?;
            let keys = self.ticket_security(covering)?;
            let identity = TicketIdentity::new(
                &request.generation,
                &request.operation_id,
                request.operation_type,
                &request.target_scope,
                request.admission_deadline,
            );
            Ok(identity.map(|identity| keys.creation_ticket(&request.owner.key(), &identity, request.capability)))
        })();
        // The keys returned their covering reservation as they were
        // dropped; the rest of the working allocation returns here.
        let excess = parent.holds(Resource::Authentication).bytes.saturating_sub(retained);
        drop(parent.split(Resource::Authentication, Need::new(0, excess)));
        self.input = Some(parent);
        signed
    }

    /// The keys, owning `covering` (at least [`security::SECURITY_BYTES`]),
    /// derived from the pepper alone in one short read.
    fn ticket_security(&mut self, covering: Reservation) -> Result<Security<'h>, ServiceError> {
        let derived = self.read(move |tx| {
            let pepper = store::read_pepper(tx)?;
            // A refused form returns its reservation here, with no keys.
            Ok(Security::derive(pepper.as_str(), covering).ok())
        });
        // The schema admits only the stored form.
        derived?.ok_or(ServiceError::Storage(super::super::AuthError::Inconsistent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authentication::owner::Sizing;

    /// The one sizing contract: what a ticket command reserves before its
    /// issuance is accepted is its request, its boxed holder, its answer and
    /// the signing's complete working allocation, none of which depends on
    /// the authority's size.
    #[test]
    fn a_ticket_command_reserves_its_complete_signing_allocation() {
        let declared = TicketRequest::declared_bytes("tags");
        let reserved = Sizing::ticket(declared).held_bytes().unwrap();
        let boxed = size_of::<TicketRequest>() as u64 + ALLOCATION_OVERHEAD;
        assert_eq!(SIGNING_BYTES, OPERATION_BYTES + security::SECURITY_BYTES + PEPPER_BYTES + WORKING_BYTES);
        assert_eq!(reserved, declared + boxed + ANSWER_BYTES + SIGNING_BYTES);
        // The approved figures (NAA-WP5-C-C3 as amended by L4-WP3-D06): the
        // operation and security records each widened by the ledger's twelfth
        // dimension; the request and answer unchanged.
        assert_eq!(
            (OPERATION_BYTES, security::SECURITY_BYTES, PEPPER_BYTES, WORKING_BYTES, SIGNING_BYTES),
            (1_456, 384, 96, 1_312, 3_248)
        );
        assert_eq!((reserved - SIGNING_BYTES, reserved), (900, 4_148));
        println!(
            "WP5C-C3-SIGNING declared {declared} boxed {boxed} answer {ANSWER_BYTES} operation {OPERATION_BYTES} security {} pepper {PEPPER_BYTES} working {WORKING_BYTES} signing {SIGNING_BYTES} reserved {reserved}",
            security::SECURITY_BYTES
        );
    }
}
