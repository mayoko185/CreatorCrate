//! Why Social Poster couldn't prepare a post, and what the user can do about it.
//!
//! Nothing here contains a token, path or server text. The codes are those of CreatorCrate and
//! of the older helper, because the server stores them with a failed preparation.

use super::request::LinkError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Link(LinkError),
    /// The user doesn't trust the server, or has withdrawn the trust since.
    ServerNotTrusted,
    /// Plain `http` to a computer outside the local network.
    InsecureServer,
    TrustNotSaved,
    Unreachable,
    Certificate,
    RedirectRefused,
    /// The link was used before, has expired or was replaced.
    InvalidIntent,
    /// The server answered something else than its contract says.
    InvalidAnswer,
    AnswerTooLarge,
    Capability(Lifetime, Lapse),
    /// `invalid_status_transition`
    InvalidTransition,
    /// `validation_failed` or `platform_not_in_release`
    RefusedByServer,
    Media(MediaFailure),
    /// The user or a reset ended it.
    Cancelled,
    /// The window for publishing couldn't be shown.
    NotPresented,
}

/// The server issues one token for two purposes, and each ends at another time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifetime {
    /// Status changes and downloads, for about half an hour (`attemptDeadlineAt`).
    Preparation,
    /// The release link and "Mark as posted", for 24 hours.
    Publishing,
}

/// Why a token no longer works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lapse {
    Expired,
    /// A newer link was created for the same release.
    Superseded,
    /// Every platform is ready, failed or cancelled.
    Finished,
    NotActive,
    /// The server doesn't know the token.
    Unauthorized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaFailure {
    Missing,
    SizeMismatch,
    /// A link, a folder, or outside of where it has to be.
    Unsafe,
    FileTooLarge,
    TotalTooLarge,
    /// The server no longer has the file.
    Unavailable,
    DownloadFailed,
    StagingUnavailable,
    /// The user has withdrawn the trust in its folder.
    FolderNotTrusted,
}

/// What helps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remedy {
    /// Prepare the post again in CreatorCrate. The old link can't be used any more.
    NewLink,
    /// Fix the connection or the file first, then prepare the post again.
    FixAndPrepareAgain,
    UpdateCompanion,
    UpdateServer,
    Nothing,
}

impl Remedy {
    /// `None` if there is nothing to do.
    pub fn text(self) -> Option<&'static str> {
        match self {
            Self::NewLink => Some("Prepare the post again in CreatorCrate."),
            Self::FixAndPrepareAgain => {
                Some("Solve the problem described above, then prepare the post again in CreatorCrate.")
            }
            Self::UpdateCompanion => Some("Update CreatorCrate Companion."),
            Self::UpdateServer => Some("Update CreatorCrate."),
            Self::Nothing => None,
        }
    }
}

impl Failure {
    /// Reads an error code of the server. Unknown ones say no more than that it refused.
    pub fn from_server(code: &str) -> Self {
        use Lapse::*;
        use Lifetime::*;
        match code {
            "invalid_intent" => Self::InvalidIntent,
            "invalid_status_transition" => Self::InvalidTransition,
            "media_token_expired" => Self::Capability(Preparation, Expired),
            "media_token_missing" | "media_token_malformed" | "media_token_invalid" => {
                Self::Capability(Preparation, Unauthorized)
            }
            "attempt_superseded" => Self::Capability(Preparation, Superseded),
            "attempt_finished" => Self::Capability(Preparation, Finished),
            "attempt_not_active" => Self::Capability(Preparation, NotActive),
            "confirmation_token_expired" | "release_link_token_expired" => {
                Self::Capability(Publishing, Expired)
            }
            "confirmation_token_missing"
            | "confirmation_token_malformed"
            | "confirmation_token_invalid"
            | "release_link_token_missing"
            | "release_link_token_malformed"
            | "release_link_token_invalid" => Self::Capability(Publishing, Unauthorized),
            "attempt_not_confirmable" | "attempt_not_link_editable" => {
                Self::Capability(Publishing, NotActive)
            }
            "asset_not_in_preparation" | "asset_unavailable" => {
                Self::Media(MediaFailure::Unavailable)
            }
            "validation_failed" | "platform_not_in_release" => Self::RefusedByServer,
            _ => Self::InvalidAnswer,
        }
    }

    /// At most 64 lowercase letters, digits and underscores, as the server requires.
    pub fn code(self) -> &'static str {
        match self {
            Self::Link(error) => error.code(),
            Self::ServerNotTrusted => "server_origin_denied",
            Self::InsecureServer => "insecure_origin_disallowed",
            Self::TrustNotSaved => "trust_not_saved",
            Self::Unreachable | Self::RedirectRefused => "server_unreachable",
            Self::Certificate => "tls_validation_failed",
            Self::InvalidIntent => "invalid_intent",
            Self::InvalidAnswer => "redeem_payload_invalid",
            Self::AnswerTooLarge => "redeem_payload_too_large",
            Self::Capability(_, Lapse::Superseded) => "attempt_superseded",
            Self::Capability(_, Lapse::Finished) => "attempt_finished",
            Self::Capability(_, Lapse::NotActive) => "attempt_not_active",
            Self::Capability(Lifetime::Preparation, Lapse::Expired) => "media_token_expired",
            Self::Capability(Lifetime::Preparation, Lapse::Unauthorized) => "media_token_invalid",
            Self::Capability(Lifetime::Publishing, Lapse::Expired) => "manual_session_expired",
            Self::Capability(Lifetime::Publishing, Lapse::Unauthorized) => "manual_session_invalid",
            Self::InvalidTransition => "invalid_status_transition",
            Self::RefusedByServer => "validation_failed",
            Self::Media(failure) => match failure {
                MediaFailure::Missing => "media_file_missing",
                MediaFailure::SizeMismatch => "media_size_mismatch",
                MediaFailure::Unsafe => "media_file_unsafe",
                MediaFailure::FileTooLarge => "media_file_limit_exceeded",
                MediaFailure::TotalTooLarge => "media_aggregate_limit_exceeded",
                MediaFailure::Unavailable => "media_unavailable",
                MediaFailure::DownloadFailed => "media_download_failed",
                MediaFailure::StagingUnavailable => "media_temp_unavailable",
                MediaFailure::FolderNotTrusted => "media_source_untrusted",
            },
            Self::Cancelled => "caller_cancelled",
            Self::NotPresented => "manual_companion_unavailable",
        }
    }

    pub fn remedy(self) -> Remedy {
        match self {
            Self::Link(LinkError::UnknownVersion) => Remedy::UpdateCompanion,
            Self::Link(LinkError::RetiredWorkflow) => Remedy::UpdateServer,
            Self::Link(_) | Self::InvalidIntent | Self::Capability(..) => Remedy::NewLink,
            Self::InvalidTransition | Self::NotPresented => Remedy::NewLink,
            Self::Cancelled => Remedy::Nothing,
            Self::ServerNotTrusted
            | Self::InsecureServer
            | Self::TrustNotSaved
            | Self::Unreachable
            | Self::Certificate
            | Self::RedirectRefused
            | Self::InvalidAnswer
            | Self::AnswerTooLarge
            | Self::RefusedByServer
            | Self::Media(_) => Remedy::FixAndPrepareAgain,
        }
    }

    /// What kind of problem this is, for the report.
    pub fn classification(self) -> &'static str {
        match self {
            Self::Link(_) => "link",
            Self::ServerNotTrusted | Self::InsecureServer | Self::TrustNotSaved => "trust",
            Self::Unreachable | Self::Certificate | Self::RedirectRefused => "connection",
            Self::InvalidIntent | Self::Capability(..) => "authorization",
            Self::InvalidAnswer
            | Self::AnswerTooLarge
            | Self::InvalidTransition
            | Self::RefusedByServer => "server",
            Self::Media(_) => "media",
            Self::Cancelled => "cancelled",
            Self::NotPresented => "window",
        }
    }

    /// Plain language for the user.
    pub fn message(self) -> &'static str {
        match self {
            Self::Link(LinkError::RetiredWorkflow) => {
                "This link uses the older Social Preparation workflow, which Companion doesn’t support. Update CreatorCrate, then prepare the post again."
            }
            Self::Link(LinkError::UnknownVersion) => {
                "This link needs a newer version of Companion. Update Companion, then prepare the post again."
            }
            Self::Link(_) => {
                "This Social Poster link is incomplete or damaged. Prepare the post again in CreatorCrate."
            }
            Self::ServerNotTrusted => {
                "You haven’t allowed this CreatorCrate server to use Social Poster, so nothing was sent to it."
            }
            Self::InsecureServer => {
                "This server uses an unencrypted connection outside your local network. Use an https address for CreatorCrate."
            }
            Self::TrustNotSaved => {
                "Companion couldn’t save your choice. Check that this computer has free disk space, then prepare the post again."
            }
            Self::Unreachable | Self::RedirectRefused => {
                "Companion couldn’t reach CreatorCrate. Check the connection and the server’s address, then prepare the post again."
            }
            Self::Certificate => {
                "The server’s security certificate couldn’t be verified, so nothing was sent to it."
            }
            Self::InvalidIntent => {
                "This link was already used or has expired. Prepare the post again in CreatorCrate."
            }
            Self::InvalidAnswer | Self::AnswerTooLarge | Self::RefusedByServer => {
                "CreatorCrate sent an unexpected answer. Make sure that CreatorCrate and Companion are up to date, then prepare the post again."
            }
            Self::Capability(_, Lapse::Expired) => {
                "The time for this post has run out. Prepare it again in CreatorCrate."
            }
            Self::Capability(_, Lapse::Superseded) => {
                "This post was prepared again since. Use the newer window or link."
            }
            Self::Capability(..) | Self::InvalidTransition => {
                "CreatorCrate has ended this preparation. Prepare the post again there."
            }
            Self::Media(failure) => match failure {
                MediaFailure::Missing => {
                    "A file of this post no longer exists on this computer. Prepare the post again."
                }
                MediaFailure::SizeMismatch => {
                    "A file of this post has changed. Scan the project in CreatorCrate, then prepare the post again."
                }
                MediaFailure::Unsafe => {
                    "A file of this post is a link or isn’t where it should be, so Companion didn’t use it."
                }
                MediaFailure::FileTooLarge | MediaFailure::TotalTooLarge => {
                    "The files of this post are too large to download."
                }
                MediaFailure::Unavailable => {
                    "CreatorCrate can’t find a file of this post. Scan the project there, then prepare the post again."
                }
                MediaFailure::DownloadFailed => {
                    "A file of this post couldn’t be downloaded. Check the connection, then prepare the post again."
                }
                MediaFailure::StagingUnavailable => {
                    "Companion couldn’t save the files of this post. Check that this computer has free disk space, then prepare the post again."
                }
                MediaFailure::FolderNotTrusted => {
                    "You no longer allow this server to use the folder that the files are in. Prepare the post again."
                }
            },
            Self::Cancelled => "The preparation was cancelled.",
            Self::NotPresented => {
                "The Social Poster window couldn’t be opened. Prepare the post again in CreatorCrate."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_is_told_apart_by_lifetime_and_reason() {
        use Lapse::*;
        use Lifetime::*;
        for (code, lifetime, lapse) in [
            ("media_token_expired", Preparation, Expired),
            ("media_token_invalid", Preparation, Unauthorized),
            ("media_token_missing", Preparation, Unauthorized),
            ("media_token_malformed", Preparation, Unauthorized),
            ("attempt_superseded", Preparation, Superseded),
            ("attempt_finished", Preparation, Finished),
            ("attempt_not_active", Preparation, NotActive),
            ("confirmation_token_expired", Publishing, Expired),
            ("release_link_token_expired", Publishing, Expired),
            ("confirmation_token_invalid", Publishing, Unauthorized),
            ("attempt_not_link_editable", Publishing, NotActive),
        ] {
            let failure = Failure::from_server(code);
            assert_eq!(failure, Failure::Capability(lifetime, lapse), "{code}");
            assert_eq!(failure.remedy(), Remedy::NewLink);
        }
        assert_eq!(
            Failure::from_server("invalid_status_transition"),
            Failure::InvalidTransition
        );
        assert_eq!(Failure::from_server("invalid_intent"), Failure::InvalidIntent);
        assert_eq!(Failure::from_server("anything"), Failure::InvalidAnswer);
    }

    #[test]
    fn retired_links_ask_for_a_server_update_and_newer_ones_for_a_companion_update() {
        let retired = Failure::Link(LinkError::RetiredWorkflow);
        assert_eq!(retired.code(), "unsupported_social_workflow");
        assert_eq!(retired.remedy(), Remedy::UpdateServer);
        assert!(retired.message().contains("Update CreatorCrate"));
        let newer = Failure::Link(LinkError::UnknownVersion);
        assert_eq!(newer.remedy(), Remedy::UpdateCompanion);
    }

    #[test]
    fn every_code_can_be_stored_by_the_server() {
        for failure in [
            Failure::Link(LinkError::InvalidIntent),
            Failure::ServerNotTrusted,
            Failure::TrustNotSaved,
            Failure::RedirectRefused,
            Failure::Certificate,
            Failure::AnswerTooLarge,
            Failure::Capability(Lifetime::Publishing, Lapse::Expired),
            Failure::Capability(Lifetime::Preparation, Lapse::Finished),
            Failure::InvalidTransition,
            Failure::Media(MediaFailure::TotalTooLarge),
            Failure::Cancelled,
            Failure::NotPresented,
        ] {
            let code = failure.code();
            assert!((1..=64).contains(&code.len()));
            assert!(code.bytes().all(|it| it.is_ascii_lowercase() || it.is_ascii_digit() || it == b'_'));
            assert!(failure.message().ends_with('.'));
        }
    }
}
