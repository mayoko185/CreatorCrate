//! What the user can read, copy and pass on about a session that failed.

use std::time::{Duration, SystemTime};

use serde::Serialize;

use super::failure::Failure;
use super::secret::redact;
use super::session::Step;
use super::state::Platform;

/// Characters. Everything in a report is short, so this only is a safety net.
const MAX_LENGTH: usize = 4000;

/// What was known when the session failed.
pub struct Circumstances {
    pub failure: Failure,
    pub platform: Option<Platform>,
    /// Missing if the link was refused before the session began.
    pub step: Option<Step>,
    pub server: Option<String>,
    pub release: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    pub summary: &'static str,
    pub code: &'static str,
    pub classification: &'static str,
    pub phase: &'static str,
    pub platform: Option<&'static str>,
    /// For copying. Contains the rest as well.
    pub text: String,
}

impl Report {
    pub fn new(circumstances: &Circumstances, now: SystemTime) -> Self {
        let Circumstances {
            failure,
            platform,
            step,
            server,
            release,
        } = circumstances;
        let phase = step.map_or("Reading the link", Step::label);
        let platform = platform.map(Platform::label);
        let mut lines = vec![
            "CreatorCrate Companion: Social Poster report".to_owned(),
            format!("Problem: {}", failure.message()),
            format!("Code: {}", failure.code()),
            format!("Classification: {}", failure.classification()),
            format!("Phase: {phase}"),
        ];
        lines.extend(platform.map(|platform| format!("Platform: {platform}")));
        lines.extend(server.as_ref().map(|server| format!("Server: {server}")));
        lines.extend(release.map(|release| format!("Release: {release}")));
        lines.extend(failure.remedy().text().map(|text| format!("Next step: {text}")));
        lines.push(format!("Companion: {} on {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS));
        lines.push(format!("Time: {}", utc(now)));
        Self {
            summary: failure.message(),
            code: failure.code(),
            classification: failure.classification(),
            phase,
            platform,
            text: redact(&lines.join("\n")).chars().take(MAX_LENGTH).collect(),
        }
    }
}

impl Step {
    pub fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking the server",
            Self::Connecting => "Getting the post from CreatorCrate",
            Self::Files { .. } => "Checking the files on this computer",
            Self::Downloading { .. } => "Downloading files",
            Self::Finishing => "Finishing",
        }
    }
}

impl Platform {
    pub fn label(self) -> &'static str {
        match self {
            Self::Patreon => "Patreon",
            Self::X => "X",
            Self::Bluesky => "Bluesky",
        }
    }
}

/// `2026-12-24 15:24 UTC`
fn utc(time: SystemTime) -> String {
    let seconds = time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs();
    // The inverse of `moment` in `api`: years begin in March, so that the leap day is the last.
    let days = seconds / 86_400 + 719_468;
    let era = days / 146_097;
    let day = days % 146_097;
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let (year, month) = match month {
        0..10 => (year, month + 3),
        _ => (year + 1, month - 9),
    };
    let year = era * 400 + year;
    let (hour, minute) = (seconds % 86_400 / 3600, seconds % 3600 / 60);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::social::failure::MediaFailure;
    use crate::social::mock_server::TOKEN;
    use crate::social::request::LinkError;

    #[test]
    fn a_report_names_everything_that_helps() {
        let report = Report::new(
            &Circumstances {
                failure: Failure::Media(MediaFailure::Unavailable),
                platform: Some(Platform::Bluesky),
                step: Some(Step::Downloading { done: 1, total: 3 }),
                server: Some("https://cc.example".into()),
                release: Some(12),
            },
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_125_893),
        );
        for line in [
            "Code: media_unavailable",
            "Classification: media",
            "Phase: Downloading files",
            "Platform: Bluesky",
            "Server: https://cc.example",
            "Release: 12",
            "Time: 2026-12-24 15:24 UTC",
        ] {
            assert!(report.text.lines().any(|it| it == line), "{line}: {}", report.text);
        }
        assert_eq!((report.platform, report.code), (Some("Bluesky"), "media_unavailable"));
    }

    #[test]
    fn a_refused_link_has_neither_server_nor_platform() {
        let report = Report::new(
            &Circumstances {
                failure: Failure::Link(LinkError::RetiredWorkflow),
                platform: None,
                step: None,
                server: None,
                release: None,
            },
            SystemTime::now(),
        );
        assert_eq!(report.code, "unsupported_social_workflow");
        assert_eq!(report.phase, "Reading the link");
        assert!(!report.text.contains("Server:") && !report.text.contains("Platform:"));
        assert!(report.text.contains("Next step: Update CreatorCrate."));
    }

    #[test]
    fn secrets_and_endless_texts_do_not_get_into_a_report() {
        let with = |server: String| {
            let circumstances = Circumstances {
                failure: Failure::Unreachable,
                platform: None,
                step: Some(Step::Connecting),
                server: Some(server),
                release: None,
            };
            Report::new(&circumstances, SystemTime::now()).text
        };
        let text = with(format!("creatorcrate-social://prepare?v=2&intent={TOKEN} Bearer {TOKEN}"));
        assert!(!text.contains(&TOKEN[..8]), "{text}");
        assert!(with("a.".repeat(10_000)).chars().count() <= MAX_LENGTH);
    }

    #[test]
    fn dates_follow_the_calendar() {
        for (seconds, expected) in [
            (0, "1970-01-01 00:00 UTC"),
            (951_782_400, "2000-02-29 00:00 UTC"),
            (951_868_799, "2000-02-29 23:59 UTC"),
            (1_735_689_599, "2024-12-31 23:59 UTC"),
            (1_772_323_200, "2026-03-01 00:00 UTC"),
        ] {
            assert_eq!(utc(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)), expected);
        }
    }
}
