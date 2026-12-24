//! Classification of page loads in the `main` window.
//!
//! The WebView's own navigation result is the only connection check. A separate HTTP probe
//! could disagree with it about proxies or certificates.

use serde::Serialize;

/// Why a page could not be shown.
///
/// Only these fixed texts reach the UI, never platform error text or response content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadFailure {
    Offline,
    HostNotFound,
    Unreachable,
    TimedOut,
    Certificate,
    /// A gateway answered, but CreatorCrate behind it did not.
    ServerUnavailable,
    /// A page on another site failed after CreatorCrate had been reached.
    OtherSite,
    /// Includes refused connections on Windows, which WebView2 reports as unknown errors.
    Unexpected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FailureText {
    pub title: &'static str,
    pub message: &'static str,
}

impl LoadFailure {
    pub fn text(self) -> FailureText {
        let (title, message) = match self {
            Self::Offline => (
                "You’re offline",
                "This computer isn’t connected to a network. Check your connection, then retry.",
            ),
            Self::HostNotFound => (
                "Can’t find CreatorCrate",
                "No server was found at this address. Check your connection and that the address is spelled correctly.",
            ),
            Self::Unreachable => (
                "Can’t reach CreatorCrate",
                "The server didn’t accept the connection. Make sure CreatorCrate is running and that the address and port are correct.",
            ),
            Self::TimedOut => (
                "CreatorCrate isn’t responding",
                "The server took too long to respond. Make sure CreatorCrate is running, then retry.",
            ),
            Self::Certificate => (
                "The connection isn’t secure",
                "The server’s security certificate couldn’t be verified, so Companion didn’t connect. The certificate may be expired, untrusted or for a different address.",
            ),
            Self::ServerUnavailable => (
                "CreatorCrate isn’t available",
                "A server answered at this address, but CreatorCrate behind it isn’t responding. It may be starting up. Retry in a moment.",
            ),
            Self::OtherSite => (
                "Can’t open that page",
                "A page outside CreatorCrate couldn’t be opened. Retry to return to CreatorCrate.",
            ),
            Self::Unexpected => (
                "Can’t open CreatorCrate",
                "Companion couldn’t connect. Make sure CreatorCrate is running and that the address and port are correct, then retry.",
            ),
        };
        FailureText { title, message }
    }
}

/// How one top-level navigation of `main` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    /// The server answered. `None` when the platform reports no HTTP status.
    Responded(Option<u16>),
    /// Replaced by another navigation, stopped, or turned into a download.
    Cancelled,
    Failed(LoadFailure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reaction {
    Ignore,
    Connected,
    Fail(LoadFailure),
}

/// Reaction to a load while waiting for the first page of a connection attempt.
pub fn react_while_connecting(outcome: LoadOutcome) -> Reaction {
    match outcome {
        // 502 and 504 come from a proxy whose CreatorCrate is down. Any other status is a
        // page worth showing, including CreatorCrate's own 503 maintenance page.
        LoadOutcome::Responded(Some(502 | 504)) => Reaction::Fail(LoadFailure::ServerUnavailable),
        LoadOutcome::Responded(_) => Reaction::Connected,
        // The end of a superseded navigation. The attempt's own result still follows, or
        // its time limit applies.
        LoadOutcome::Cancelled => Reaction::Ignore,
        LoadOutcome::Failed(failure) => Reaction::Fail(failure),
    }
}

/// Reaction to a load after CreatorCrate has been shown.
pub fn react_while_connected(outcome: LoadOutcome, on_configured_host: bool) -> Reaction {
    match outcome {
        LoadOutcome::Responded(_) | LoadOutcome::Cancelled => Reaction::Ignore,
        LoadOutcome::Failed(failure) if on_configured_host => Reaction::Fail(failure),
        LoadOutcome::Failed(_) => Reaction::Fail(LoadFailure::OtherSite),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [LoadFailure; 8] = [
        LoadFailure::Offline,
        LoadFailure::HostNotFound,
        LoadFailure::Unreachable,
        LoadFailure::TimedOut,
        LoadFailure::Certificate,
        LoadFailure::ServerUnavailable,
        LoadFailure::OtherSite,
        LoadFailure::Unexpected,
    ];

    #[test]
    fn every_failure_leads_to_recovery_while_connecting() {
        for failure in ALL {
            assert_eq!(
                react_while_connecting(LoadOutcome::Failed(failure)),
                Reaction::Fail(failure)
            );
        }
    }

    #[test]
    fn gateway_errors_fail_but_server_pages_are_shown() {
        for status in [502, 504] {
            assert_eq!(
                react_while_connecting(LoadOutcome::Responded(Some(status))),
                Reaction::Fail(LoadFailure::ServerUnavailable)
            );
        }
        for status in [Some(200), Some(401), Some(404), Some(500), Some(503), None] {
            assert_eq!(
                react_while_connecting(LoadOutcome::Responded(status)),
                Reaction::Connected
            );
        }
    }

    #[test]
    fn cancelled_loads_and_downloads_never_open_recovery() {
        assert_eq!(
            react_while_connecting(LoadOutcome::Cancelled),
            Reaction::Ignore
        );
        assert_eq!(
            react_while_connected(LoadOutcome::Cancelled, true),
            Reaction::Ignore
        );
    }

    #[test]
    fn later_failures_open_recovery_without_blaming_creatorcrate_for_other_sites() {
        let refused = LoadOutcome::Failed(LoadFailure::Unreachable);
        assert_eq!(
            react_while_connected(refused, true),
            Reaction::Fail(LoadFailure::Unreachable)
        );
        assert_eq!(
            react_while_connected(refused, false),
            Reaction::Fail(LoadFailure::OtherSite)
        );
        assert_eq!(
            react_while_connected(LoadOutcome::Responded(Some(502)), true),
            Reaction::Ignore
        );
    }

    #[test]
    fn failure_texts_are_plain_language() {
        for failure in ALL {
            let FailureText { title, message } = failure.text();
            assert!(!title.is_empty() && message.ends_with('.'));
            for technical in ["ERR_", "TLS", "SSL", "HTTP", "0x", "WebView"] {
                assert!(!format!("{title} {message}").contains(technical));
            }
        }
    }
}
