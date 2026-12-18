//! The operator's exclusive offline conversion of an existing installation
//! (NAA-R11-02-DEP-04 Option A, MS-DEP04-R1 to R4; MS-R11-02-R6 as amended
//! by MS-DEP04-R1).
//!
//! The outgoing Node.js implementation takes no part in installation
//! ownership, and the native process cannot enumerate, confirm terminated or
//! keep from restarting an outgoing process outside its own process tree. So
//! the handoff's exclusion is the operator's: before the command runs, the
//! operator stops the outgoing deployment, prevents its automatic or
//! competing restart and establishes exclusive access to the installation,
//! and confirms each of the three explicitly on the command line
//! ([`Affirmation`]). That confirmation is an approved operational
//! precondition, not evidence the native process verifies, and nothing here
//! claims more for it.
//!
//! [`convert`] is the only production constructor of a [`LegacyHandoff`],
//! and only the operator's `--convert-installation` command calls it, naming
//! the installation root it is meant for; startup never does. Under the
//! installation's ownership, already acquired (a contended installation was
//! refused before anything was examined):
//!
//! 1. The supplementary probe refuses while another process holds the
//!    application database or its WAL shared memory. A successful probe is
//!    not proof that an outgoing process has ended or cannot reopen it.
//! 2. The installation's existing conversion standing is consumed
//!    ([`Installation::convert_exclusively`], MS-DEP04-R4): an outgoing
//!    authority is examined, accounted (NAA-R11-02-DEP-02) and converted; a
//!    conversion interrupted before its exchange is repeated as the same
//!    attempt; one interrupted after it rolls forward only. An established
//!    installation (reconversion, historical reimport), a new or
//!    interrupted initialization, ambiguity and damaged authority are refused
//!    unchanged.
//! 3. The native authority is verified as ordinary startup will admit it:
//!    established, and examined within its own approved allocation
//!    ([`allocation::examine`], [`Allocation::selected`]).
//!
//! The command composes no execution engine, application-database
//! persistence or frontend: the only component of this process that opens
//! the application database while the handoff stands is the conversion's
//! own session source, so the mandatory in-process exclusion holds by
//! construction. Ordinary startup afterwards needs neither this command nor
//! any repeated confirmation.

use std::ffi::OsStr;
use std::fmt;
use std::path::Path;

use super::allocation::{self, Allocation};
use super::conversion::{ConversionError, Exclusive, LegacyHandoff, Sources};
use super::service::ServiceError;
use super::{AuthError, Installation, Origin, Standing};
use crate::jobs::envelope::Envelope;

/// The operator's confirmation that the outgoing deployment has terminated.
pub(crate) const OUTGOING_TERMINATED: &str = "--outgoing-terminated";
/// The operator's confirmation that its automatic or competing restart is
/// prevented.
pub(crate) const RESTART_PREVENTED: &str = "--restart-prevented";
/// The operator's confirmation of exclusive access to the installation for
/// the conversion.
pub(crate) const EXCLUSIVE_ACCESS: &str = "--exclusive-access";
/// Every confirmation the handoff needs.
pub(crate) const CONFIRMATIONS: [&str; 3] = [OUTGOING_TERMINATED, RESTART_PREVENTED, EXCLUSIVE_ACCESS];

/// The operator's explicit confirmation of the handoff's three conditions
/// (MS-DEP04-R1). Neither an environment setting nor a default: it exists
/// only for one invocation that names all three.
pub(crate) struct Affirmation {
    _confirmed: (),
}

impl Affirmation {
    /// The affirmation of `words` when they are exactly the three
    /// confirmations, each once, in any order.
    pub(crate) fn confirmed<'a>(words: impl IntoIterator<Item = &'a OsStr>) -> Option<Affirmation> {
        let mut seen = [false; CONFIRMATIONS.len()];
        for word in words {
            let index = CONFIRMATIONS.iter().position(|confirmation| OsStr::new(confirmation) == word)?;
            if std::mem::replace(&mut seen[index], true) {
                return None;
            }
        }
        seen.iter().all(|seen| *seen).then_some(Affirmation { _confirmed: () })
    }
}

/// A completed offline conversion and the established authority's verified
/// allocation.
pub(crate) struct Completed {
    pub(crate) exclusive: Exclusive,
    /// The established authority's own approved allocation, as ordinary
    /// startup will compute it.
    pub(crate) established: Allocation,
}

/// Why the offline conversion did not complete.
#[derive(Debug)]
pub(crate) enum HandoffError {
    Storage(AuthError),
    /// The supplementary probe found another holder of the application
    /// database, or could not inspect it.
    Holder(ConversionError),
    /// The installation is not one this command converts or recovers.
    Standing(Standing),
    Conversion(ConversionError),
    /// The conversion completed, but the established authority could not be
    /// admitted as ordinary startup admits it.
    Verification(ServiceError),
}

impl From<AuthError> for HandoffError {
    fn from(error: AuthError) -> HandoffError {
        HandoffError::Storage(error)
    }
}

impl fmt::Display for HandoffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HandoffError::Storage(error) => write!(f, "authentication storage: {error}"),
            HandoffError::Holder(error) => write!(f, "the application database is not exclusively available: {error}"),
            HandoffError::Standing(standing) => {
                write!(f, "the installation is not converted: {}", super::standing_name(standing))?;
                f.write_str(match standing {
                    Standing::Established { .. } => {
                        " (native authentication is established; reconversion and historical reimport are refused; ordinary startup proceeds)"
                    }
                    Standing::Absent => " (no outgoing authority exists; a new installation is initialized with --initialize-installation)",
                    Standing::InterruptedPreparation(Origin::Provisioning) => {
                        " (an interrupted initialization; it is completed with --initialize-installation)"
                    }
                    _ => " (conversion never repairs or reconstructs authority)",
                })
            }
            HandoffError::Conversion(error) => write!(f, "{error}"),
            HandoffError::Verification(error) => {
                write!(f, "the converted authority is not admitted as ordinary startup admits it: {error:?}")
            }
        }
    }
}

/// Converts, or recovers the interrupted conversion of, the installation
/// `installation` owns, whose application database is `database`, under the
/// operator's `affirmation` (see the module documentation). `now`
/// (milliseconds since the epoch) decides which sessions have expired.
pub(crate) fn convert(installation: &Installation, affirmation: Affirmation, database: &Path, now: i64) -> Result<Completed, HandoffError> {
    installation.admissible()?;
    installation.refuse_foreign_database_holders(database).map_err(HandoffError::Holder)?;
    let handoff = LegacyHandoff::affirmed(&affirmation);
    let sources = Sources { application_database: database };
    let exclusive = installation.convert_exclusively(&handoff, &sources, Envelope::detect(), now).map_err(|error| match error {
        ConversionError::Refused(standing) => HandoffError::Standing(standing),
        ConversionError::Established { installation, store } => HandoffError::Standing(Standing::Established { installation, store }),
        other => HandoffError::Conversion(other),
    })?;
    drop(handoff);
    match installation.standing()? {
        Standing::Established { .. } => {}
        other => return Err(HandoffError::Verification(ServiceError::Storage(AuthError::NotAdmitted(other)))),
    }
    let facts = allocation::examine(installation).map_err(HandoffError::Verification)?;
    let established = Allocation::selected(facts, Envelope::detect(), None).map_err(HandoffError::Verification)?;
    Ok(Completed { exclusive, established })
}

/// The installation's standing as it now is, for reporting after a failure.
pub(crate) fn standing_now(installation: &Installation) -> String {
    match installation.standing() {
        Ok(standing) => super::standing_name(&standing).to_owned(),
        Err(error) => format!("unknown ({error})"),
    }
}
