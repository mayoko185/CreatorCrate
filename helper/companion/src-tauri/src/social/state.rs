//! How far the preparation for each platform is. The server enforces the same rules, see
//! `ALLOWED_STATUS_TRANSITIONS` in `social-prep-service.js`.

use serde::{Deserialize, Serialize};

use super::failure::Failure;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Patreon,
    X,
    Bluesky,
}

impl Platform {
    /// As it appears in addresses.
    pub fn name(self) -> &'static str {
        match self {
            Self::Patreon => "patreon",
            Self::X => "x",
            Self::Bluesky => "bluesky",
        }
    }
}

/// The states that the current workflow uses. Those of the retired one can't occur in a
/// session that began with `v=2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pending,
    /// Companion looks for the files or downloads them.
    Staging,
    /// Everything is there for publishing by hand.
    Ready,
    /// The user confirmed that the post is published. Only the server can set this.
    Posted,
    Failed,
    Cancelled,
}

impl Status {
    /// Repeating the current status is allowed, because the answer to the first request may
    /// have been lost.
    pub fn may_become(self, next: Self) -> bool {
        self == next
            || matches!(
                (self, next),
                (Self::Pending, Self::Staging | Self::Failed | Self::Cancelled)
                    | (Self::Staging, Self::Ready | Self::Failed | Self::Cancelled)
            )
    }
}

/// One platform of a session. It can't take a step that the server would refuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub platform: Platform,
    status: Status,
}

impl Progress {
    /// The server creates every platform like this.
    pub fn new(platform: Platform) -> Self {
        Self {
            platform,
            status: Status::Pending,
        }
    }

    #[cfg(test)]
    pub fn status(self) -> Status {
        self.status
    }

    /// Ask this before telling the server.
    pub fn check(self, next: Status) -> Result<(), Failure> {
        if self.status.may_become(next) {
            Ok(())
        } else {
            Err(Failure::InvalidTransition)
        }
    }

    /// The server has confirmed `next`.
    pub fn advance(&mut self, next: Status) -> Result<(), Failure> {
        self.check(next)?;
        self.status = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Status::*;

    #[test]
    fn exactly_the_steps_of_the_server_are_possible() {
        let all = [Pending, Staging, Ready, Posted, Failed, Cancelled];
        let steps = [
            (Pending, Staging),
            (Pending, Failed),
            (Pending, Cancelled),
            (Staging, Ready),
            (Staging, Failed),
            (Staging, Cancelled),
        ];
        for from in all {
            for to in all {
                let expected = from == to || steps.contains(&(from, to));
                assert_eq!(from.may_become(to), expected, "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn ready_is_out_of_reach_without_staging() {
        let mut progress = Progress::new(Platform::X);
        assert_eq!(progress.advance(Ready), Err(Failure::InvalidTransition));
        assert_eq!(progress.status(), Pending);
        progress.advance(Staging).unwrap();
        progress.advance(Ready).unwrap();
        for next in [Pending, Staging, Failed, Cancelled, Posted] {
            assert_eq!(progress.advance(next), Err(Failure::InvalidTransition));
        }
        assert_eq!(progress.status(), Ready);
    }

    #[test]
    fn names_are_those_of_the_server() {
        for platform in [Platform::Patreon, Platform::X, Platform::Bluesky] {
            assert_eq!(serde_json::to_value(platform).unwrap(), platform.name());
        }
        assert_eq!(serde_json::to_value(Cancelled).unwrap(), "cancelled");
        assert!(serde_json::from_str::<Status>("\"uploading\"").is_err());
    }
}
