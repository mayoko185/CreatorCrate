//! What the menu of a right click offers, in every window of Companion.
//!
//! The WebViews come with the menu of a browser. Most of that makes no sense here, and an update of
//! the WebView can add to it at any time. So Companion names what may stay, and everything else goes.
//! What stays is still the item of the WebView: it is in the language of the system, and the WebView
//! decides whether it works, for example that nobody can copy a password.
//!
//! This module only decides, and knows no WebView. A platform module tells what was clicked, as a
//! [`Target`], and what the WebView would offer, as [`Offered`]. [`Policy::plan`] chooses, and
//! [`Plan::arrange`] puts it in order. [`Action`]s are Companion's own items.
//!
//! The WebView doesn't tell everything. If it matters, [`Policy::question`] names what the page has to
//! be asked. The page can answer whatever it likes, so an answer can only give the user what they could
//! have done with that link anyway. Without one, the menu is as if it was the less favourable.

use tauri::Url;

use crate::activation::{Activation, Kind};
use crate::external_links::ExternalLink;
use crate::guard;
use crate::origin::InstallOrigin;

/// Whether the developer tools exist. Never in a release.
pub const DEVTOOLS: bool = cfg!(debug_assertions);

/// What kind of window the user has clicked in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRole {
    /// `main`, `main-2` and so on, which show CreatorCrate.
    Main,
    /// A dialog of CreatorCrate in a window of its own, see `detached`.
    Dialog,
    /// Shows a video, pictures or a comic of CreatorCrate on its own, see `media`.
    Media,
    Social,
    /// Setup, connection recovery and an unfinished reset.
    Setup,
}

/// What was clicked, as far as it is known.
///
/// Has no `Debug`, because the address of a link can contain a secret.
#[derive(Clone, Default, PartialEq)]
pub struct Target {
    /// The page, not the frame in it.
    pub document: Option<Url>,
    /// In a frame of the page, which may be from anywhere.
    pub in_subframe: bool,
    /// A field that the user can type in. The WebView knows whether it is one for a password.
    pub editable: bool,
    /// There is selected text.
    pub selection: bool,
    /// A picture, a video or a sound.
    pub media: bool,
    /// Where the link leads, exactly as the WebView tells it.
    pub link: Option<String>,
    /// The page's answer to [`Question::LeadsToPage`].
    pub leads_to_page: Option<bool>,
    /// The page's answer to [`Question::IsBesideFiles`].
    pub beside_files: Option<bool>,
}

/// What only the page knows. Has no `Debug` either.
#[derive(Clone, PartialEq, Eq)]
pub enum Question {
    /// Whether the link that was clicked, which has this address, leads to a page that a window can
    /// show. It could also be a download, or a button that is made of a link.
    LeadsToPage(String),
    /// Whether the click was somewhere else than on a file of Social Poster. Those are there to be
    /// dragged, and never have a menu.
    IsBesideFiles,
}

impl Question {
    pub fn answer(&self, target: &mut Target, yes: bool) {
        match self {
            Self::LeadsToPage(_) => target.leads_to_page = Some(yes),
            Self::IsBesideFiles => target.beside_files = Some(yes),
        }
    }
}

/// An item of Companion's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    OpenInWindow,
    OpenInBrowser,
    CopyLink,
    /// Follows a link of Companion's own, exactly like a click on it.
    Follow(Kind),
    /// Only if the WebView has no such item. WebView2 offers one for fields only.
    SelectAll,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenInWindow => "Open in new window",
            Self::OpenInBrowser => "Open in browser",
            Self::CopyLink => "Copy link address",
            Self::Follow(Kind::OpenLocally) => "Open locally",
            Self::Follow(Kind::SocialPoster) => "Open in Social Poster",
            Self::SelectAll => "Select all",
        }
    }
}

/// An item of the WebView that may stay somewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Native {
    /// A better spelling of the word that was clicked.
    Spelling,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    PastePlain,
    SelectAll,
    Back,
    Forward,
    Reload,
    Inspect,
}

const EDITING: &[Native] = &[
    Native::Spelling,
    Native::Undo,
    Native::Redo,
    Native::Cut,
    Native::Copy,
    Native::Paste,
    Native::PastePlain,
    Native::SelectAll,
];
const SELECTION: &[Native] = &[Native::Copy, Native::SelectAll];
const NAVIGATION: &[Native] = &[Native::Back, Native::Forward, Native::Reload];

/// An item that the WebView wants to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offered {
    Item { native: Native, enabled: bool },
    Separator,
    /// Everything that Companion doesn't know.
    Unknown,
}

/// A line of the menu that is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Own(Action),
    /// The one with this index of those that the WebView has offered, which also may be a separator.
    Offered(usize),
    /// A new one.
    Separator,
}

/// What a menu may contain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    own: Vec<Action>,
    native: &'static [Native],
    /// Companion can select everything itself.
    selects_all: bool,
    inspect: bool,
}

/// Where a link leads.
enum Link {
    /// To CreatorCrate.
    Own(Url),
    /// To another site, and is safe for the browser.
    External,
    /// A link of Companion's own, with everything it needs.
    Protocol(Kind),
    /// Anywhere else, or nowhere.
    Other,
}

impl Link {
    fn of(address: &str, origin: Option<&InstallOrigin>, document: Option<&Url>) -> Self {
        // Its address contains a local path or a secret, so nothing below may ever see it.
        if let Ok(activation) = Activation::parse(address) {
            return Self::Protocol(activation.kind());
        }
        let Ok(url) = Url::parse(address) else {
            return Self::Other;
        };
        let is_own = origin.is_some_and(|origin| {
            origin.is_origin_of(&url)
                // A proxy has switched to `https`, and this is a link there.
                || origin.is_upgraded_to(&url)
                    && document.is_some_and(|document| document.origin() == url.origin())
        });
        if is_own && matches!(url.scheme(), "http" | "https") {
            Self::Own(url)
        } else if ExternalLink::new(&url).is_some() {
            Self::External
        } else {
            Self::Other
        }
    }
}

/// Decides for one window at one moment.
pub struct Policy<'a> {
    pub role: WindowRole,
    /// The configured server. There is none before setup and during a reset.
    pub origin: Option<&'a InstallOrigin>,
    /// The server that a window of [`WindowRole::Media`] shows something of.
    pub media_origin: Option<&'a InstallOrigin>,
    /// CreatorCrate is shown, and not setup, connection recovery or a reset.
    pub connected: bool,
    /// [`DEVTOOLS`]
    pub devtools: bool,
}

impl Policy<'_> {
    /// What the page has to be asked before [`Self::plan`]. `None` if the answer would change nothing.
    pub fn question(&self, target: &Target) -> Option<Question> {
        match self.role {
            WindowRole::Main | WindowRole::Media if target.leads_to_page.is_none() => {
                let favourable = Target { leads_to_page: Some(true), ..target.clone() };
                let link = target.link.as_ref()?;
                let own = self.plan(&favourable).own;
                own.contains(&Action::OpenInWindow).then(|| Question::LeadsToPage(link.clone()))
            }
            WindowRole::Social if target.beside_files.is_none() => {
                let favourable = Target { beside_files: Some(true), ..target.clone() };
                (!self.plan(&favourable).is_nothing()).then_some(Question::IsBesideFiles)
            }
            _ => None,
        }
    }

    /// What the menu of `target` may contain. If that is nothing, there must be no menu.
    pub fn plan(&self, target: &Target) -> Plan {
        if self.role == WindowRole::Social && target.beside_files != Some(true) {
            return Plan::default();
        }
        let (own, native) = if target.editable {
            (Vec::new(), EDITING)
        } else if let Some(link) = &target.link {
            // Its text may be selected.
            (self.link(link, target), if target.selection { &[Native::Copy][..] } else { &[] })
        } else if target.media {
            (Vec::new(), &[][..])
        } else if target.selection {
            (Vec::new(), self.selection())
        } else if self.role == WindowRole::Main {
            (Vec::new(), NAVIGATION)
        } else {
            (Vec::new(), &[][..])
        };
        let is_empty = own.is_empty() && native.is_empty();
        // The other windows have no menu where there is nothing to offer, not even for developers.
        let inspect = self.devtools && (self.role == WindowRole::Main || !is_empty);
        // A script would select the page around a frame.
        let selects_all = native == SELECTION && !target.in_subframe;
        Plan { own, native, selects_all, inspect }
    }

    fn selection(&self) -> &'static [Native] {
        if self.role == WindowRole::Main {
            SELECTION
        } else {
            &[Native::Copy]
        }
    }

    fn link(&self, address: &str, target: &Target) -> Vec<Action> {
        let document = target.document.as_ref();
        // Only what CreatorCrate itself shows, like for a click.
        let is_trusted = self.connected
            && match self.role {
                WindowRole::Main => {
                    !target.in_subframe && guard::page_may_activate(self.origin, document, false)
                }
                // Has no address and no frames. Nothing but one of CreatorCrate's viewers is ever in there.
                WindowRole::Media => self.origin.is_some() && self.media_origin == self.origin,
                WindowRole::Dialog | WindowRole::Social | WindowRole::Setup => false,
            };
        match Link::of(address, self.origin, document) {
            Link::Own(url) => {
                let opens = is_trusted
                    && target.leads_to_page == Some(true)
                    && self.origin.is_some_and(|origin| guard::may_open_in_window(origin, &url));
                opens.then_some(Action::OpenInWindow).into_iter().chain([Action::CopyLink]).collect()
            }
            Link::External => vec![Action::OpenInBrowser, Action::CopyLink],
            // Never to be copied, see `Link::of`.
            Link::Protocol(kind) if is_trusted => vec![Action::Follow(kind)],
            Link::Protocol(_) | Link::Other => Vec::new(),
        }
    }
}

impl Plan {
    pub fn offers(&self, action: Action) -> bool {
        self.own.contains(&action) || self.selects_all && action == Action::SelectAll
    }

    pub fn is_nothing(&self) -> bool {
        *self == Self::default()
    }

    /// The whole menu, from top to bottom: Companion's own items, those of the WebView in their order,
    /// and the one for developers. An empty one must not be shown.
    pub fn arrange(&self, offered: &[Offered]) -> Vec<Entry> {
        let mut menu: Vec<_> = self.own.iter().copied().map(Entry::Own).collect();
        let mut separator = (!menu.is_empty()).then_some(Entry::Separator);
        let (mut selects_all, mut inspect) = (self.selects_all, None);
        for (index, item) in offered.iter().enumerate() {
            match *item {
                // One of the WebView may still take the place of a new one.
                Offered::Separator if !menu.is_empty() => separator = Some(Entry::Offered(index)),
                Offered::Item { native: Native::Inspect, .. } if self.inspect => {
                    inspect = Some(Entry::Offered(index));
                }
                Offered::Item { native, enabled } if self.keeps(native, enabled) => {
                    menu.extend(separator.take());
                    menu.push(Entry::Offered(index));
                    selects_all &= native != Native::SelectAll;
                }
                _ => {}
            }
        }
        if selects_all {
            menu.push(Entry::Own(Action::SelectAll));
        }
        if let Some(inspect) = inspect {
            if !menu.is_empty() {
                menu.push(Entry::Separator);
            }
            menu.push(inspect);
        }
        menu
    }

    fn keeps(&self, native: Native, enabled: bool) -> bool {
        // Those that can't work are only in the way, unlike in a field, where they have fixed places.
        self.native.contains(&native) && (enabled || !NAVIGATION.contains(&native))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROLES: [WindowRole; 5] = [
        WindowRole::Main,
        WindowRole::Dialog,
        WindowRole::Media,
        WindowRole::Social,
        WindowRole::Setup,
    ];
    /// Every one but `main`.
    const OTHERS: [WindowRole; 4] =
        [WindowRole::Dialog, WindowRole::Media, WindowRole::Social, WindowRole::Setup];
    /// Those whose links lead somewhere in Companion, and all others.
    const TRUSTED: [WindowRole; 2] = [WindowRole::Main, WindowRole::Media];
    const UNTRUSTED: [WindowRole; 3] = [WindowRole::Dialog, WindowRole::Social, WindowRole::Setup];
    const ORIGIN: &str = "https://cc.example";
    const PAGE: &str = "https://cc.example/projects/1?tab=files";
    const OPENS: &str = "creatorcrate-open://open?v=2&path=C%3A%5Cprivate";
    const PREPARES: &str =
        "creatorcrate-social://prepare?v=2&server=https%3A%2F%2Fcc.example&intent=SECRET";
    const PROTOCOL: [&str; 2] = [OPENS, PREPARES];
    /// Of CreatorCrate, and pages that a window can show.
    const OWN: [&str; 4] = [
        "https://cc.example/",
        "https://cc.example/projects/2?tab=files#notes",
        "https://CC.example:443/projects/2",
        PAGE,
    ];
    const EXTERNAL: [&str; 6] = [
        "https://www.patreon.com/posts/my-art-1?a=b&c=%20d#top",
        "http://other.example/",
        // Not the same origin.
        "http://cc.example/",
        "https://cc.example:8443/",
        "https://sub.cc.example/",
        "http://192.168.1.20:3000/",
    ];
    /// Nobody can open or copy these with an item of Companion's own.
    const REFUSED: [&str; 21] = [
        "",
        " ",
        "#",
        "/projects/2",
        "https://",
        "//cc.example/",
        "not an address",
        "file:///C:/Windows/System32/calc.exe",
        "file://server/share/a.exe",
        "javascript:alert(1)",
        "javascript:void(0)",
        "data:text/html,hi",
        "blob:https://cc.example/0123",
        "about:blank",
        // What WebView2 makes of links that a page may not follow.
        "about:blank#blocked",
        "mailto:someone@cc.example",
        "ms-settings:privacy",
        "https://cc.example@evil.example/",
        "http://tauri.localhost/index.html",
        // Not links that Companion could follow. They may still contain something private.
        "creatorcrate-social://prepare",
        "creatorcrate-companion:reset?0123",
    ];

    const fn item(native: Native) -> Offered {
        Offered::Item { native, enabled: true }
    }
    const fn off(native: Native) -> Offered {
        Offered::Item { native, enabled: false }
    }
    use Offered::{Separator as Line, Unknown};

    /// What WebView2 159 really offers. The unknown ones are, for example, to save, to print, to copy a
    /// link and other tools.
    const PAGE_MENU: &[Offered] = &[
        off(Native::Back), item(Native::Forward), item(Native::Reload), Line, Unknown, Unknown, Line, Unknown, Line,
        item(Native::Inspect),
    ];
    const LINK_MENU: &[Offered] = &[Unknown, Line, Unknown, Unknown, Line, Unknown, Line, item(Native::Inspect)];
    const IMAGE_MENU: &[Offered] = LINK_MENU;
    const TEXT_MENU: &[Offered] =
        &[item(Native::Copy), Unknown, Line, Unknown, Line, Unknown, Line, item(Native::Inspect)];
    const FIELD_MENU: &[Offered] = &[
        Unknown, Line, item(Native::Undo), item(Native::Redo), Line, item(Native::Cut), item(Native::Copy),
        item(Native::Paste), item(Native::PastePlain), item(Native::SelectAll), Line, Unknown, Line, Unknown, Line,
        item(Native::Inspect),
    ];
    const PASSWORD_MENU: &[Offered] = &[
        Unknown, Line, Unknown, Line, off(Native::Undo), off(Native::Redo), Line, off(Native::Cut), off(Native::Copy),
        item(Native::Paste), item(Native::PastePlain), item(Native::SelectAll), Line, Unknown, Line,
        item(Native::Inspect),
    ];
    const SPELLING_MENU: &[Offered] = &[
        item(Native::Spelling), item(Native::Spelling), Line, item(Native::Cut), item(Native::Copy),
        item(Native::Paste), item(Native::PastePlain), Line, Unknown, Line, item(Native::Inspect),
    ];
    const MENUS: [&[Offered]; 6] = [PAGE_MENU, LINK_MENU, TEXT_MENU, FIELD_MENU, PASSWORD_MENU, SPELLING_MENU];

    fn origin() -> InstallOrigin {
        InstallOrigin::parse(ORIGIN).unwrap()
    }

    /// What the user could be doing with Companion. Only the first one shows CreatorCrate.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum State {
        Connected,
        Recovery,
        /// Or not set up yet.
        Resetting,
    }
    const STATES: [State; 3] = [State::Connected, State::Recovery, State::Resetting];

    fn with_policy<T>(role: WindowRole, state: State, devtools: bool, ask: impl FnOnce(&Policy) -> T) -> T {
        let origin = origin();
        ask(&Policy {
            role,
            origin: (state != State::Resetting).then_some(&origin),
            media_origin: (role == WindowRole::Media).then_some(&origin),
            connected: state == State::Connected,
            devtools,
        })
    }

    fn describe(entries: &[Entry], offered: &[Offered]) -> Vec<String> {
        let line = |entry: &Entry| match *entry {
            Entry::Own(action) => action.label().to_owned(),
            Entry::Separator => "-".to_owned(),
            Entry::Offered(index) => match offered[index] {
                Offered::Item { native, .. } => format!("{native:?}"),
                Offered::Separator => "-".to_owned(),
                Offered::Unknown => panic!("something unknown stays"),
            },
        };
        entries.iter().map(line).collect()
    }

    /// The menu of a release while CreatorCrate is shown.
    fn menu(role: WindowRole, target: &Target, offered: &[Offered]) -> Vec<String> {
        with_policy(role, State::Connected, false, |policy| {
            describe(&policy.plan(target).arrange(offered), offered)
        })
    }

    /// A page of CreatorCrate that says yes to everything.
    fn on_page() -> Target {
        Target {
            document: PAGE.parse().ok(),
            leads_to_page: Some(true),
            beside_files: Some(true),
            ..Target::default()
        }
    }

    fn link(address: &str) -> Target {
        Target { link: Some(address.to_owned()), ..on_page() }
    }

    /// Everything that can be clicked, however unlikely.
    fn targets() -> Vec<Target> {
        let links = OWN.iter().chain(&EXTERNAL).chain(&PROTOCOL).chain(&REFUSED).map(|it| Some((*it).to_owned()));
        let mut targets = Vec::new();
        for link in links.chain([None]) {
            for bits in 0..16_u8 {
                let bit = |index: u8| bits & (1 << index) != 0;
                for (leads_to_page, beside_files) in
                    [(None, None), (Some(false), Some(false)), (Some(true), Some(true))]
                {
                    targets.push(Target {
                        document: PAGE.parse().ok(),
                        in_subframe: bit(0),
                        editable: bit(1),
                        selection: bit(2),
                        media: bit(3),
                        link: link.clone(),
                        leads_to_page,
                        beside_files,
                    });
                }
            }
        }
        targets
    }

    #[test]
    fn links_to_creatorcrate_open_in_another_window() {
        for address in OWN {
            let expected = ["Open in new window", "Copy link address"];
            for role in TRUSTED {
                assert_eq!(menu(role, &link(address), LINK_MENU), expected, "{role:?}: {address}");
                // A picture that is a link is a link.
                let picture = Target { media: true, ..link(address) };
                assert_eq!(menu(role, &picture, LINK_MENU), expected, "{role:?}: {address}");
            }
            // The others can't open windows.
            for role in UNTRUSTED {
                assert_eq!(menu(role, &link(address), LINK_MENU), ["Copy link address"], "{role:?}: {address}");
            }
        }
        let selected = Target { selection: true, ..link(PAGE) };
        assert_eq!(
            menu(WindowRole::Main, &selected, TEXT_MENU),
            ["Open in new window", "Copy link address", "-", "Copy"]
        );
    }

    #[test]
    fn only_pages_open_in_another_window() {
        let copies = ["Copy link address"];
        // The page knows downloads, buttons made of links, and links to nowhere. No answer means no.
        for (role, answer) in TRUSTED.iter().flat_map(|role| [(*role, None), (*role, Some(false))]) {
            let download = Target { leads_to_page: answer, ..link("https://cc.example/files/a.zip") };
            assert_eq!(menu(role, &download, LINK_MENU), copies);
        }
        // Companion Settings belongs into this window, whatever the page says.
        for address in [
            "https://cc.example/projects/1?tab=files#companion-settings",
            "https://cc.example/#companion-settings/social-permissions",
            "https://cc.example/#companion-settings-later",
        ] {
            for role in TRUSTED {
                assert_eq!(menu(role, &link(address), LINK_MENU), copies, "{role:?}: {address}");
            }
        }
        // Would open with a login that the user doesn't see.
        for role in TRUSTED {
            assert_eq!(menu(role, &link("https://me:pw@cc.example/"), LINK_MENU), copies, "{role:?}");
        }
    }

    #[test]
    fn only_the_page_of_creatorcrate_itself_is_trusted() {
        let elsewhere = ["https://auth.example/", "http://cc.example/", "https://cc.example:8443/", "about:blank"];
        let mut untrusted: Vec<_> = elsewhere.iter().map(|it| (it.parse().ok(), false)).collect();
        untrusted.extend([(None, false), (PAGE.parse().ok(), true)]);
        for (document, in_subframe) in untrusted {
            let at = |address: &str| Target { document: document.clone(), in_subframe, ..link(address) };
            assert_eq!(menu(WindowRole::Main, &at(OWN[1]), LINK_MENU), ["Copy link address"]);
            for address in PROTOCOL {
                assert!(menu(WindowRole::Main, &at(address), LINK_MENU).is_empty());
            }
        }
    }

    /// The WebView tells its address, which is an empty page, and may take it for a frame.
    #[test]
    fn a_window_with_media_is_trusted_for_the_server_that_it_shows() {
        let (configured, other) = (origin(), InstallOrigin::parse("https://other.example").unwrap());
        let targets = [on_page(), Target { document: "about:blank".parse().ok(), in_subframe: true, ..on_page() }];
        for (origin, media_origin, expected) in [
            (Some(&configured), Some(&configured), true),
            // Another server was configured, there is none, or the window is about to close.
            (Some(&other), Some(&configured), false),
            (None, Some(&configured), false),
            (Some(&configured), None, false),
            (None, None, false),
        ] {
            let policy =
                Policy { role: WindowRole::Media, origin, media_origin, connected: true, devtools: false };
            for target in &targets {
                let at = |address: &str| Target { link: Some(address.to_owned()), ..target.clone() };
                assert_eq!(policy.plan(&at(OWN[1])).offers(Action::OpenInWindow), expected);
                let follows = policy.plan(&at(OPENS));
                assert_eq!(follows.offers(Action::Follow(Kind::OpenLocally)), expected);
                assert!(!follows.offers(Action::CopyLink));
            }
        }
    }

    #[test]
    fn links_to_other_sites_open_in_the_browser() {
        for (role, address) in ROLES.iter().flat_map(|role| EXTERNAL.map(|address| (*role, address))) {
            let expected = ["Open in browser", "Copy link address"];
            assert_eq!(menu(role, &link(address), LINK_MENU), expected, "{role:?}: {address}");
        }
    }

    #[test]
    fn links_behind_a_switch_to_https_belong_to_creatorcrate() {
        let origin = InstallOrigin::parse("http://cc.example").unwrap();
        let policy =
            Policy { role: WindowRole::Main, origin: Some(&origin), media_origin: None, connected: true, devtools: false };
        let own = |target: &Target| policy.plan(target).own;
        // Only the exact origin has other windows.
        assert_eq!(own(&link("https://cc.example/projects/2")), [Action::CopyLink]);
        let on_exact = Target { document: "http://cc.example/".parse().ok(), ..link("https://cc.example/") };
        assert_eq!(own(&on_exact), [Action::OpenInBrowser, Action::CopyLink]);
    }

    #[test]
    fn protocol_links_do_the_same_as_a_click_and_are_never_copied() {
        for (address, label) in [(OPENS, "Open locally"), (PREPARES, "Open in Social Poster")] {
            for role in TRUSTED {
                assert_eq!(menu(role, &link(address), LINK_MENU), [label], "{role:?}");
            }
            for role in UNTRUSTED {
                assert!(menu(role, &link(address), LINK_MENU).is_empty(), "{role:?}");
            }
        }
        for state in STATES {
            for (role, target) in ROLES.iter().flat_map(|role| targets().into_iter().map(|it| (*role, it))) {
                let is_protocol = target.link.as_ref().is_some_and(|it| it.starts_with("creatorcrate-"));
                if !is_protocol {
                    continue;
                }
                with_policy(role, state, true, |policy| {
                    let plan = policy.plan(&target);
                    for action in [Action::CopyLink, Action::OpenInBrowser, Action::OpenInWindow] {
                        assert!(!plan.offers(action), "{role:?} {state:?} {action:?}");
                    }
                    // Nor does the page have to be asked about them.
                    assert!(!matches!(policy.question(&target), Some(Question::LeadsToPage(_))));
                });
            }
        }
    }

    #[test]
    fn dangerous_and_broken_links_offer_nothing() {
        for (role, address) in ROLES.iter().flat_map(|role| REFUSED.map(|address| (*role, address))) {
            assert!(menu(role, &link(address), LINK_MENU).is_empty(), "{role:?}: {address:?}");
        }
    }

    #[test]
    fn without_a_connection_no_link_leads_into_companion() {
        for state in [State::Recovery, State::Resetting] {
            for (role, target) in ROLES.iter().flat_map(|role| targets().into_iter().map(|it| (*role, it))) {
                with_policy(role, state, false, |policy| {
                    let plan = policy.plan(&target);
                    for action in [
                        Action::OpenInWindow,
                        Action::Follow(Kind::OpenLocally),
                        Action::Follow(Kind::SocialPoster),
                    ] {
                        assert!(!plan.offers(action), "{role:?} {state:?} {action:?}");
                    }
                });
            }
        }
        // A field works all the same, for example that for the address in setup.
        let field = Target { editable: true, ..on_page() };
        with_policy(WindowRole::Setup, State::Resetting, false, |policy| {
            assert_eq!(
                describe(&policy.plan(&field).arrange(FIELD_MENU), FIELD_MENU),
                menu(WindowRole::Setup, &field, FIELD_MENU)
            );
        });
    }

    #[test]
    fn fields_keep_the_items_of_the_webview() {
        let field = Target { editable: true, ..on_page() };
        for role in ROLES {
            assert_eq!(
                menu(role, &field, FIELD_MENU),
                ["Undo", "Redo", "-", "Cut", "Copy", "Paste", "PastePlain", "SelectAll"],
                "{role:?}"
            );
            let selected = Target { selection: true, ..field.clone() };
            assert_eq!(
                menu(role, &selected, SPELLING_MENU),
                ["Spelling", "Spelling", "-", "Cut", "Copy", "Paste", "PastePlain"],
                "{role:?}"
            );
            // Whatever else there is, nothing of Companion's own gets in between.
            for other in [link(PAGE), link(OPENS), link(EXTERNAL[0])] {
                let target = Target { editable: true, media: true, selection: true, ..other };
                with_policy(role, State::Connected, false, |policy| {
                    let entries = policy.plan(&target).arrange(FIELD_MENU);
                    assert!(!entries.iter().any(|entry| matches!(entry, Entry::Own(_))), "{role:?}");
                });
            }
        }
    }

    /// The WebView has switched off what would copy a password. Companion must not replace these items,
    /// and leaves them where they are.
    #[test]
    fn a_password_can_not_be_copied() {
        let password = Target { editable: true, selection: true, ..on_page() };
        for role in ROLES {
            with_policy(role, State::Connected, false, |policy| {
                let entries = policy.plan(&password).arrange(PASSWORD_MENU);
                for native in [Native::Cut, Native::Copy] {
                    let index = PASSWORD_MENU.iter().position(|it| *it == off(native)).unwrap();
                    assert_eq!(entries.iter().filter(|it| **it == Entry::Offered(index)).count(), 1);
                }
                assert!(entries.iter().all(|it| matches!(it, Entry::Offered(_))));
            });
        }
        let source = include_str!("platform/windows/context_menu.rs");
        assert!(!source.contains(concat!("SetIs", "Enabled")));
    }

    #[test]
    fn selected_text_can_be_copied() {
        let text = Target { selection: true, ..on_page() };
        // WebView2 has no item for the second one, so that is Companion's.
        assert_eq!(menu(WindowRole::Main, &text, TEXT_MENU), ["Copy", "Select all"]);
        // One of the WebView is better, if there is one.
        let offered = [item(Native::Copy), item(Native::SelectAll)];
        assert_eq!(menu(WindowRole::Main, &text, &offered), ["Copy", "SelectAll"]);
        for role in OTHERS {
            assert_eq!(menu(role, &text, TEXT_MENU), ["Copy"], "{role:?}");
            assert_eq!(menu(role, &text, &offered), ["Copy"], "{role:?}");
        }
        let in_subframe = Target { in_subframe: true, ..text };
        assert_eq!(menu(WindowRole::Main, &in_subframe, TEXT_MENU), ["Copy"]);
    }

    #[test]
    fn pictures_and_videos_have_no_menu() {
        for (role, selection) in ROLES.iter().flat_map(|role| [(*role, false), (*role, true)]) {
            let media = Target { media: true, selection, ..on_page() };
            assert!(menu(role, &media, IMAGE_MENU).is_empty(), "{role:?}");
            assert!(menu(role, &media, TEXT_MENU).is_empty(), "{role:?}");
        }
    }

    #[test]
    fn only_main_has_a_menu_in_empty_places() {
        assert_eq!(menu(WindowRole::Main, &on_page(), PAGE_MENU), ["Forward", "Reload"]);
        let everywhere = [item(Native::Back), item(Native::Forward), item(Native::Reload), Line, Unknown];
        assert_eq!(menu(WindowRole::Main, &on_page(), &everywhere), ["Back", "Forward", "Reload"]);
        let nowhere = [off(Native::Back), off(Native::Forward), item(Native::Reload), Line, Unknown];
        assert_eq!(menu(WindowRole::Main, &on_page(), &nowhere), ["Reload"]);
        for role in OTHERS {
            for (devtools, state) in [true, false].iter().flat_map(|it| STATES.map(|state| (*it, state))) {
                with_policy(role, state, devtools, |policy| {
                    assert!(policy.plan(&on_page()).arrange(PAGE_MENU).is_empty(), "{role:?}");
                    let media = Target { media: true, ..on_page() };
                    assert!(policy.plan(&media).arrange(IMAGE_MENU).is_empty(), "{role:?}");
                });
            }
        }
    }

    /// Also not for developers, and also not if nobody knows whether it was one.
    #[test]
    fn files_of_social_poster_never_have_a_menu() {
        for target in targets().into_iter().filter(|it| it.beside_files != Some(true)) {
            for (devtools, offered) in [true, false].iter().flat_map(|it| MENUS.map(|menu| (*it, menu))) {
                with_policy(WindowRole::Social, State::Connected, devtools, |policy| {
                    assert!(policy.plan(&target).arrange(offered).is_empty());
                });
            }
        }
    }

    /// The whole table, for a release and for a debug build.
    #[test]
    fn nothing_of_a_browser_is_ever_left() {
        for (role, target) in ROLES.iter().flat_map(|role| targets().into_iter().map(|it| (*role, it))) {
            for (state, offered) in STATES.iter().flat_map(|state| MENUS.map(|menu| (*state, menu))) {
                let menu = |devtools| {
                    with_policy(role, state, devtools, |policy| policy.plan(&target).arrange(offered))
                };
                let (release, debug) = (menu(false), menu(true));
                // Fails for everything unknown.
                assert!(!describe(&release, offered).contains(&"Inspect".to_owned()));
                assert!(!describe(&debug, offered)[..debug.len().saturating_sub(1)].contains(&"Inspect".to_owned()));

                // A debug build only adds one item, at the bottom and separated.
                let inspect = Entry::Offered(offered.iter().position(|it| *it == item(Native::Inspect)).unwrap());
                let mut expected = release.clone();
                if !release.is_empty() {
                    expected.push(Entry::Separator);
                }
                if role == WindowRole::Main || !with_policy(role, state, false, |it| it.plan(&target)).is_nothing() {
                    expected.push(inspect);
                }
                assert_eq!(debug, expected, "{role:?} {state:?}");
            }
        }
        assert_eq!(DEVTOOLS, cfg!(debug_assertions));
    }

    /// Every menu with up to five items, of every kind that matters here.
    #[test]
    fn separators_only_separate() {
        let kinds =
            [Line, Unknown, item(Native::Copy), item(Native::SelectAll), off(Native::Copy), item(Native::Inspect)];
        let text = Target { selection: true, ..on_page() };
        let selected_link = Target { selection: true, ..link(PAGE) };
        for length in 0..=5 {
            for number in 0..kinds.len().pow(length) {
                let offered: Vec<_> =
                    (0..length).map(|place| kinds[number / kinds.len().pow(place) % kinds.len()]).collect();
                for (target, devtools) in [(&text, false), (&text, true), (&selected_link, false), (&selected_link, true)] {
                    with_policy(WindowRole::Main, State::Connected, devtools, |policy| {
                        let menu = describe(&policy.plan(target).arrange(&offered), &offered);
                        assert_ne!(menu.first().map(String::as_str), Some("-"), "{offered:?}");
                        assert_ne!(menu.last().map(String::as_str), Some("-"), "{offered:?}");
                        assert!(!menu.windows(2).any(|pair| pair == ["-", "-"]), "{offered:?}: {menu:?}");
                    });
                }
            }
        }
    }

    /// What stays must not be moved, see `platform`.
    #[test]
    fn the_items_of_the_webview_stay_in_their_order() {
        for (role, target) in ROLES.iter().flat_map(|role| targets().into_iter().map(|it| (*role, it))) {
            for offered in MENUS {
                let entries =
                    with_policy(role, State::Connected, true, |policy| policy.plan(&target).arrange(offered));
                let kept: Vec<_> = entries
                    .iter()
                    .filter_map(|entry| if let Entry::Offered(index) = entry { Some(*index) } else { None })
                    .collect();
                assert!(kept.is_sorted() && kept.windows(2).all(|pair| pair[0] != pair[1]), "{kept:?}");
            }
        }
    }

    #[test]
    fn the_page_is_only_asked_what_matters() {
        let unknown = |target: Target| Target { leads_to_page: None, beside_files: None, ..target };
        let text = || Target { selection: true, ..on_page() };
        let field = || Target { editable: true, ..on_page() };
        let asks = |role, target: Target| {
            with_policy(role, State::Connected, true, |policy| policy.question(&unknown(target)))
        };
        for role in TRUSTED {
            assert!(asks(role, link(PAGE)) == Some(Question::LeadsToPage(PAGE.to_owned())));
            for target in [text(), field(), on_page(), link(OPENS), link(EXTERNAL[0]), link("javascript:alert(1)")] {
                assert!(asks(role, target).is_none());
            }
        }
        for target in [text(), field()] {
            assert!(asks(WindowRole::Social, target) == Some(Question::IsBesideFiles));
        }
        // There is no menu anyway.
        assert!(asks(WindowRole::Social, on_page()).is_none());
        for role in [WindowRole::Dialog, WindowRole::Setup] {
            for target in [text(), field(), on_page(), link(PAGE)] {
                assert!(asks(role, target).is_none(), "{role:?}");
            }
        }

        let mut target = unknown(link(PAGE));
        Question::LeadsToPage(PAGE.to_owned()).answer(&mut target, true);
        assert!(target.leads_to_page == Some(true) && target.beside_files.is_none());
        // Asked only once.
        assert!(with_policy(WindowRole::Main, State::Connected, true, |it| it.question(&target)).is_none());
        Question::IsBesideFiles.answer(&mut target, false);
        assert!(target.beside_files == Some(false));
    }

    /// The menus need no new permission. `main` and the dialogs still are in no capability.
    #[test]
    fn menus_give_pages_nothing_to_call() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(config["app"]["withGlobalTauri"], false);
        for capability in
            [include_str!("../capabilities/setup.json"), include_str!("../capabilities/social-poster.json")]
        {
            let capability: serde_json::Value = serde_json::from_str(capability).unwrap();
            for label in capability["windows"].as_array().unwrap() {
                let label = label.as_str().unwrap();
                assert!(["main", "dialog", "media", "*"].iter().all(|other| !label.starts_with(other)), "{label}");
            }
            assert!(!capability["permissions"].to_string().contains("menu"));
        }
    }

    /// Every window that is ever created gets these menus before anybody can use it.
    #[test]
    fn every_window_has_these_menus() {
        for (source, windows, role) in [
            (include_str!("shell/windows.rs"), 1, "Main"),
            (include_str!("detached.rs"), 1, "Dialog"),
            (include_str!("media.rs"), 1, "Media"),
            (include_str!("social/window.rs"), 1, "Social"),
            (include_str!("shell.rs"), 1, "Setup"),
        ] {
            assert_eq!(source.matches("WebviewWindowBuilder::new(").count(), windows, "{role}");
            assert_eq!(source.matches("replace_context_menus(").count(), windows, "{role}");
            assert_eq!(source.matches(&format!(", WindowRole::{role})")).count(), windows, "{role}");
        }
        let source = include_str!("platform/windows/context_menu.rs");
        assert!(source.contains(
            "#[cfg(not(debug_assertions))]\n    unsafe {\n        settings.SetAreDevToolsEnabled(false)?"
        ));
    }
}
