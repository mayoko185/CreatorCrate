//! `creatorcrate-open://` and `creatorcrate-social://` links, whichever way they arrive.
//!
//! A link names a local path or carries a one-time Social Poster token, so its query never
//! leaves [`Activation`] in readable form: `Debug`, `Display` and [`Rejection`] omit it.

use std::collections::VecDeque;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use url::Url;

/// Links that repeat an accepted one within this time are the same delivery: a double
/// click, or one click reported by both the page and the operating system.
const REPEAT_WINDOW: Duration = Duration::from_secs(1);
const MAX_RECENT: usize = 64;
/// How long a link waits for Companion to start. Later the user no longer expects anything to
/// open.
const HOLD_TIME: Duration = Duration::from_secs(5 * 60);
const MAX_HELD: usize = 8;
const MAX_LENGTH: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    OpenLocally,
    SocialPoster,
}

impl Kind {
    pub const ALL: [Self; 2] = [Self::OpenLocally, Self::SocialPoster];

    fn of(link: &str) -> Option<Self> {
        let (scheme, _) = link.split_once(':')?;
        Self::ALL.into_iter().find(|kind| scheme.eq_ignore_ascii_case(kind.scheme()))
    }

    pub fn scheme(self) -> &'static str {
        match self {
            Self::OpenLocally => "creatorcrate-open",
            Self::SocialPoster => "creatorcrate-social",
        }
    }

    fn action(self) -> &'static str {
        match self {
            Self::OpenLocally => "open",
            Self::SocialPoster => "prepare",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// A link or script on the CreatorCrate page shown in `main`.
    Page,
    /// The arguments Companion was started with.
    Startup,
    /// The arguments of a second launch while Companion was already running.
    SecondLaunch,
}

impl Source {
    /// Whether another app followed the link, so that Companion may not be in view.
    pub fn is_external(self) -> bool {
        match self {
            Self::Page => false,
            Self::Startup | Self::SecondLaunch => true,
        }
    }
}

/// A link with a supported scheme and shape. Its parameters are not validated yet.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Activation {
    kind: Kind,
    query: String,
}

/// Why a link was refused. Never contains any part of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    UnsupportedScheme,
    Malformed(Kind),
    /// One launch carried several links. Tells whether one of them was for Social Poster.
    Ambiguous { social: bool },
    /// The page wasn't CreatorCrate, or a server redirect produced the link.
    UntrustedPage,
}

impl Activation {
    pub fn parse(link: &str) -> Result<Self, Rejection> {
        let kind = Kind::of(link).ok_or(Rejection::UnsupportedScheme)?;

        // The URL parser would drop or repair these characters instead of refusing them.
        if link.len() > MAX_LENGTH || !link.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(Rejection::Malformed(kind));
        }
        // It would also resolve `open/x/..` and accept an empty user name or port.
        let address = link.split('?').next().unwrap_or(link);
        let host = address
            .split_once("://")
            .map(|(_, rest)| rest.strip_suffix('/').unwrap_or(rest));
        if host != Some(kind.action()) {
            return Err(Rejection::Malformed(kind));
        }
        let url = Url::parse(link).map_err(|_| Rejection::Malformed(kind))?;
        let plain = url.host_str() == Some(kind.action())
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && matches!(url.path(), "" | "/")
            && url.fragment().is_none();
        match url.query() {
            Some(query) if plain && !query.is_empty() => Ok(Self {
                kind,
                query: query.to_owned(),
            }),
            _ => Err(Rejection::Malformed(kind)),
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// Contains private data, so it must not be logged or shown.
    pub fn query(&self) -> &str {
        &self.query
    }
}

impl fmt::Display for Activation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}://{}?[redacted]",
            self.kind.scheme(),
            self.kind.action()
        )
    }
}

impl fmt::Debug for Activation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Finds the link in a process's arguments, the first of which is the program itself.
/// `None` means an ordinary launch, and so does [`Rejection::UnsupportedScheme`] when Companion
/// starts.
pub fn from_arguments(arguments: &[String]) -> Option<Result<Activation, Rejection>> {
    let links: Vec<_> = arguments.iter().skip(1).filter(|value| has_scheme(value)).collect();
    match links.as_slice() {
        [] => None,
        [link] => Some(Activation::parse(link)),
        links if links.iter().all(|link| Kind::of(link).is_none()) => {
            Some(Err(Rejection::UnsupportedScheme))
        }
        links => {
            let social = links.iter().any(|link| Kind::of(link) == Some(Kind::SocialPoster));
            Some(Err(Rejection::Ambiguous { social }))
        }
    }
}

/// A single letter before the colon is a Windows drive, not a scheme.
fn has_scheme(value: &str) -> bool {
    value.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.bytes().all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c))
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// To be acted on now.
    Dispatch(Activation),
    /// Kept until Companion has started.
    Held,
    Duplicate,
    /// Companion is being reset.
    Blocked,
}

/// Decides which links are acted on, and when.
///
/// Exists before any window or setting does, because a second launch can deliver a link
/// while the first is still starting.
#[derive(Default)]
pub struct Activations(Mutex<Inner>);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Gate {
    /// Companion is still starting, so links are held.
    #[default]
    Waiting,
    Open,
    Blocked,
}

#[derive(Default)]
struct Inner {
    gate: Gate,
    /// Hashes, so that tokens don't stay in memory for this.
    recent: VecDeque<(Instant, u64)>,
    hasher: RandomState,
    held: VecDeque<(Instant, Activation)>,
}

impl Activations {
    pub fn accept(&self, activation: Activation, now: Instant) -> Outcome {
        let mut inner = self.0.lock().unwrap();
        let inner = &mut *inner;
        if inner.gate == Gate::Blocked {
            return Outcome::Blocked;
        }

        inner
            .recent
            .retain(|(at, _)| now.saturating_duration_since(*at) < REPEAT_WINDOW);
        let hash = inner.hasher.hash_one(&activation);
        // Repeats don't extend the window, so persistent clicking still gets through.
        if inner.recent.iter().any(|(_, seen)| *seen == hash) {
            return Outcome::Duplicate;
        }
        push_bounded(&mut inner.recent, (now, hash), MAX_RECENT);

        if inner.gate == Gate::Open {
            return Outcome::Dispatch(activation);
        }
        inner.held.retain(|(_, held)| *held != activation);
        push_bounded(&mut inner.held, (now, activation), MAX_HELD);
        Outcome::Held
    }

    /// Forgets all links and refuses new ones until [`Self::restart`].
    pub fn block(&self) {
        *self.0.lock().unwrap() = Inner {
            gate: Gate::Blocked,
            ..Inner::default()
        };
    }

    /// The reset is complete, so links are acted on again. They don't need an install URL.
    pub fn restart(&self) {
        *self.0.lock().unwrap() = Inner {
            gate: Gate::Open,
            ..Inner::default()
        };
    }

    /// Acts on links from now on and returns those that waited for it. Whether an install URL is
    /// known doesn't matter, but a reset that is running or unfinished does.
    pub fn open(&self, now: Instant) -> Vec<Activation> {
        let mut inner = self.0.lock().unwrap();
        if inner.gate == Gate::Blocked {
            return Vec::new();
        }
        inner.gate = Gate::Open;
        std::mem::take(&mut inner.held)
            .into_iter()
            .filter(|(at, _)| now.saturating_duration_since(*at) < HOLD_TIME)
            .map(|(_, activation)| activation)
            .collect()
    }
}

/// Drops the oldest entry when full.
fn push_bounded<T>(queue: &mut VecDeque<T>, value: T, limit: usize) {
    if queue.len() == limit {
        queue.pop_front();
    }
    queue.push_back(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "SECRETabcdefghijklmnopqrstuvwxyz0123456789_";

    fn social(token: &str) -> String {
        format!("creatorcrate-social://prepare?v=2&server=https%3A%2F%2Fcc.example&intent={token}")
    }

    fn open(path: &str) -> String {
        format!("creatorcrate-open://open?v=2&path={path}&select=0")
    }

    fn parse(link: &str) -> Activation {
        Activation::parse(link).unwrap()
    }

    fn arguments(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn ready() -> Activations {
        let activations = Activations::default();
        assert!(activations.open(Instant::now()).is_empty());
        activations
    }

    #[test]
    fn classifies_supported_links() {
        for (link, kind) in [
            (open("C%3A%5CProjects%5Ca"), Kind::OpenLocally),
            (social(TOKEN), Kind::SocialPoster),
            // Browsers and the operating system may change these before delivery.
            ("CREATORCRATE-OPEN://open?v=2".into(), Kind::OpenLocally),
            ("creatorcrate-social://prepare/?v=2".into(), Kind::SocialPoster),
        ] {
            assert_eq!(parse(&link).kind(), kind);
        }
        assert_eq!(
            parse("creatorcrate-open://open/?v=2"),
            parse("CreatorCrate-Open://open?v=2")
        );
    }

    #[test]
    fn refuses_unsupported_and_malformed_links() {
        use Rejection::*;
        let long = open(&"a".repeat(MAX_LENGTH));
        for (link, expected) in [
            ("", UnsupportedScheme),
            ("creatorcrate-open", UnsupportedScheme),
            ("creatorcrate://open?v=2", UnsupportedScheme),
            ("creatorcrate-opens://open?v=2", UnsupportedScheme),
            (" creatorcrate-open://open?v=2", UnsupportedScheme),
            ("javascript:alert(1)", UnsupportedScheme),
            ("file:///C:/Windows", UnsupportedScheme),
            ("https://cc.example/", UnsupportedScheme),
            ("creatorcrate-open:", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open:open?v=2", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://open", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://open?", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://prepare?v=2", Malformed(Kind::OpenLocally)),
            ("creatorcrate-social://open?v=2", Malformed(Kind::SocialPoster)),
            ("creatorcrate-open://open/path?v=2", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://user@open?v=2", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://:pass@open?v=2", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://open:80?v=2", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://open?v=2#x", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://[?v=2", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://open?v=2 --flag", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://open?v=2\n", Malformed(Kind::OpenLocally)),
            ("creatorcrate-open://open?v=\u{0}2", Malformed(Kind::OpenLocally)),
            (&long, Malformed(Kind::OpenLocally)),
        ] {
            assert_eq!(Activation::parse(link), Err(expected), "{link:.80}");
        }
    }

    #[test]
    fn no_text_form_reveals_the_query() {
        let activation = parse(&social(TOKEN));
        let held = Outcome::Dispatch(activation.clone());
        for text in [
            format!("{activation}"),
            format!("{activation:?}"),
            format!("{activation:#?}"),
            format!("{held:?}"),
            format!("{:?}", Activation::parse(&format!("{}#x", social(TOKEN)))),
        ] {
            for secret in [TOKEN, "cc.example", "intent", "server"] {
                assert!(!text.contains(secret), "{secret}");
            }
        }
        assert_eq!(
            activation.to_string(),
            "creatorcrate-social://prepare?[redacted]"
        );
    }

    #[test]
    fn finds_the_link_among_process_arguments() {
        let link = open("a");
        for ordinary in [
            &[][..],
            &["companion"],
            &["creatorcrate-open://open?v=2"],
            &["companion", "--flag", r"C:\Projects", "/home/me", "--x:y"],
        ] {
            assert!(from_arguments(&arguments(ordinary)).is_none());
        }
        for with_link in [&["companion", &link][..], &["companion", "--flag", &link]] {
            assert_eq!(
                from_arguments(&arguments(with_link)),
                Some(Ok(parse(&link)))
            );
        }
        assert_eq!(
            from_arguments(&arguments(&["companion", &link, &social(TOKEN)])),
            Some(Err(Rejection::Ambiguous { social: true }))
        );
        assert_eq!(
            from_arguments(&arguments(&["companion", &link, "other-app://x"])),
            Some(Err(Rejection::Ambiguous { social: false }))
        );
        for foreign in [&["companion", "other-app://x"][..], &["companion", "x-y://x", "other-app://x"]] {
            assert_eq!(
                from_arguments(&arguments(foreign)),
                Some(Err(Rejection::UnsupportedScheme))
            );
        }
    }

    #[test]
    fn suppresses_a_rapid_repeat_but_not_a_later_one() {
        let activations = ready();
        let start = Instant::now();
        let link = parse(&open("a"));
        let at = |ms| activations.accept(link.clone(), start + Duration::from_millis(ms));

        assert_eq!(at(0), Outcome::Dispatch(link.clone()));
        assert_eq!(at(50), Outcome::Duplicate);
        assert_eq!(at(900), Outcome::Duplicate);
        assert_eq!(at(1000), Outcome::Dispatch(link.clone()));
        assert_eq!(at(1100), Outcome::Duplicate);
    }

    #[test]
    fn different_links_are_independent() {
        let activations = ready();
        let now = Instant::now();
        for link in [open("a"), open("b"), social(TOKEN), social("other")] {
            let link = parse(&link);
            assert_eq!(
                activations.accept(link.clone(), now),
                Outcome::Dispatch(link)
            );
        }
    }

    #[test]
    fn duplicate_memory_is_bounded() {
        let activations = ready();
        let now = Instant::now();
        for index in 0..MAX_RECENT * 3 {
            activations.accept(parse(&open(&index.to_string())), now);
        }
        assert_eq!(activations.0.lock().unwrap().recent.len(), MAX_RECENT);
    }

    #[test]
    fn early_links_wait_and_are_released_once() {
        let activations = Activations::default();
        let start = Instant::now();
        let first = parse(&open("a"));
        let second = parse(&social(TOKEN));
        assert_eq!(activations.accept(first.clone(), start), Outcome::Held);
        assert_eq!(activations.accept(first.clone(), start), Outcome::Duplicate);
        // Clicking again meanwhile must not open the folder twice afterwards.
        let later = start + Duration::from_secs(10);
        assert_eq!(activations.accept(first.clone(), later), Outcome::Held);
        assert_eq!(activations.accept(second.clone(), later), Outcome::Held);

        assert_eq!(activations.open(later), [first.clone(), second]);
        assert!(activations.open(later).is_empty());
        let after = later + Duration::from_secs(10);
        assert_eq!(
            activations.accept(first.clone(), after),
            Outcome::Dispatch(first)
        );
    }

    #[test]
    fn a_reset_drops_links_and_refuses_new_ones() {
        let now = Instant::now();
        let (first, second) = (parse(&open("a")), parse(&social(TOKEN)));
        let waiting = Activations::default();
        waiting.accept(first, now);
        for activations in [waiting, ready()] {
            activations.block();
            assert_eq!(activations.accept(second.clone(), now), Outcome::Blocked);
            assert!(activations.open(now).is_empty());
            assert_eq!(activations.accept(second.clone(), now), Outcome::Blocked);

            activations.restart();
            assert_eq!(
                activations.accept(second.clone(), now),
                Outcome::Dispatch(second.clone())
            );
        }
    }

    #[test]
    fn waiting_links_expire_and_are_bounded() {
        let activations = Activations::default();
        let start = Instant::now();
        activations.accept(parse(&open("old")), start);
        assert!(activations.open(start + HOLD_TIME).is_empty());

        let activations = Activations::default();
        for index in 0..MAX_HELD + 2 {
            activations.accept(parse(&open(&index.to_string())), start);
        }
        let released = activations.open(start);
        assert_eq!(released.len(), MAX_HELD);
        assert_eq!(released.last(), Some(&parse(&open(&(MAX_HELD + 1).to_string()))));
    }
}
