//! Validation and canonicalisation of the CreatorCrate install URL.

use std::fmt;

use url::{Host, Url};

use crate::guard::is_reserved_host;

/// A canonical `scheme://host[:port]` origin.
///
/// CreatorCrate is served from the root of its origin, so an address with a path, query
/// or fragment is rejected rather than trimmed: trimming would quietly connect somewhere
/// other than the address that was entered. A single trailing `/` is accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallOrigin(Url);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginError {
    Empty,
    UnsupportedScheme,
    Credentials,
    NotAnOrigin,
    Malformed,
}

impl OriginError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Empty => "Enter the address of your CreatorCrate server.",
            Self::UnsupportedScheme => "The address must start with http:// or https://.",
            Self::Credentials => {
                "Remove the user name and password from the address. You can sign in after connecting."
            }
            Self::NotAnOrigin => {
                "Enter only the server address, without anything after it. For example: https://creatorcrate.example"
            }
            Self::Malformed => {
                "That address isn’t valid. Check it and try again. For example: http://192.168.1.20:3000"
            }
        }
    }
}

impl InstallOrigin {
    pub fn parse(input: &str) -> Result<Self, OriginError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(OriginError::Empty);
        }

        let (scheme, rest) = input
            .split_once("://")
            .ok_or(OriginError::UnsupportedScheme)?;
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(OriginError::UnsupportedScheme);
        }

        // The URL parser silently repairs these forms, for example by dropping tabs and
        // line breaks or reading `\` as `/`, so they have to be refused before parsing.
        if rest.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\') {
            return Err(OriginError::Malformed);
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.contains('@') {
            return Err(OriginError::Credentials);
        }
        if authority.is_empty() || authority.ends_with(':') {
            return Err(OriginError::Malformed);
        }

        let url = Url::parse(input).map_err(|_| OriginError::Malformed)?;
        if url.port() == Some(0) {
            return Err(OriginError::Malformed);
        }
        match url.host().ok_or(OriginError::Malformed)? {
            Host::Domain(domain) => {
                if domain.split('.').any(str::is_empty) || is_reserved_host(domain) {
                    return Err(OriginError::Malformed);
                }
            }
            Host::Ipv4(_) | Host::Ipv6(_) => {}
        }
        if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return Err(OriginError::NotAnOrigin);
        }
        Ok(Self(url))
    }

    pub fn url(&self) -> &Url {
        &self.0
    }

    /// Whether a login may be saved for this server.
    pub fn is_https(&self) -> bool {
        self.0.scheme() == "https"
    }

    /// Whether the server runs on this computer.
    pub fn is_loopback(&self) -> bool {
        match self.0.host() {
            Some(Host::Domain(domain)) => domain == "localhost",
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        }
    }

    pub fn is_origin_of(&self, url: &Url) -> bool {
        self.0.origin() == url.origin()
    }

    /// Whether `url` belongs to the `https` address that a reverse proxy commonly redirects the
    /// configured `http` address to. Both use the default port of their scheme.
    pub fn is_upgraded_to(&self, url: &Url) -> bool {
        self.0.scheme() == "http"
            && url.scheme() == "https"
            && self.same_host(url)
            && self.0.port().is_none()
            && url.port().is_none()
    }

    /// Whether `url` is on the configured host. The scheme and port are ignored because
    /// reverse proxies commonly redirect the configured address from http to https.
    pub fn same_host(&self, url: &Url) -> bool {
        self.0.host() == url.host()
    }
}

impl fmt::Display for InstallOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str().trim_end_matches('/'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_usual_switch_to_https_counts_as_an_upgrade() {
        let upgraded = |origin: &str, url: &str| {
            InstallOrigin::parse(origin).unwrap().is_upgraded_to(&url.parse().unwrap())
        };
        assert!(upgraded("http://cc.example", "https://cc.example/projects"));
        assert!(upgraded("http://cc.example:80", "https://cc.example:443/"));
        for (origin, url) in [
            ("http://cc.example", "http://cc.example/"),
            ("https://cc.example", "https://cc.example/"),
            ("https://cc.example", "http://cc.example/"),
            ("http://cc.example", "https://cc.example:8443/"),
            ("http://cc.example:3000", "https://cc.example/"),
            ("http://cc.example", "https://sub.cc.example/"),
            ("http://cc.example", "https://evil.example/"),
        ] {
            assert!(!upgraded(origin, url), "{origin} {url}");
        }
    }

    fn canonical(input: &str) -> String {
        InstallOrigin::parse(input)
            .unwrap_or_else(|e| panic!("{input:?} was rejected: {e:?}"))
            .to_string()
    }

    #[test]
    fn normalises_valid_addresses() {
        for (input, expected) in [
            ("http://creatorcrate.local", "http://creatorcrate.local"),
            ("https://creatorcrate.local/", "https://creatorcrate.local"),
            ("  \thttps://cc.example \r\n", "https://cc.example"),
            ("HTTPS://CC.Example", "https://cc.example"),
            ("http://cc.example:80", "http://cc.example"),
            ("https://cc.example:443/", "https://cc.example"),
            ("http://cc.example:443", "http://cc.example:443"),
            ("https://cc.example:80", "https://cc.example:80"),
            ("http://192.168.1.20:3000", "http://192.168.1.20:3000"),
            ("http://localhost:3000", "http://localhost:3000"),
            ("http://[::1]:3000", "http://[::1]:3000"),
            ("https://bücher.example", "https://xn--bcher-kva.example"),
        ] {
            assert_eq!(canonical(input), expected, "{input:?}");
            assert_eq!(canonical(expected), expected, "canonical form is stable");
        }
    }

    #[test]
    fn rejects_unsafe_or_malformed_addresses() {
        use OriginError::*;
        for (input, expected) in [
            ("", Empty),
            (" \n ", Empty),
            ("cc.example", UnsupportedScheme),
            ("localhost:3000", UnsupportedScheme),
            ("//cc.example", UnsupportedScheme),
            ("javascript:alert(1)", UnsupportedScheme),
            ("javascript://cc.example/%0aalert(1)", UnsupportedScheme),
            ("file:///C:/Windows", UnsupportedScheme),
            ("data:text/html,hi", UnsupportedScheme),
            ("ftp://cc.example", UnsupportedScheme),
            ("creatorcrate-open://cc.example", UnsupportedScheme),
            ("tauri://localhost", UnsupportedScheme),
            ("http:cc.example", UnsupportedScheme),
            ("https://user:pass@cc.example", Credentials),
            ("https://user@cc.example", Credentials),
            ("https://@cc.example", Credentials),
            ("https://cc.example@evil.example/", Credentials),
            ("http://", Malformed),
            ("http:///cc.example", Malformed),
            ("http://:3000", Malformed),
            ("http://cc.example:", Malformed),
            ("http://cc.example:0", Malformed),
            ("http://cc.example:99999", Malformed),
            ("http://cc.example:port", Malformed),
            ("http://cc example", Malformed),
            ("http://cc.exa\nmple", Malformed),
            ("http://cc.example\\@evil.example", Malformed),
            ("http://cc..example", Malformed),
            ("http://.", Malformed),
            ("http://[::1", Malformed),
            ("http://999.1.1.1", Malformed),
        ] {
            assert_eq!(InstallOrigin::parse(input), Err(expected), "{input:?}");
        }
    }

    #[test]
    fn rejects_paths_queries_and_fragments() {
        for input in [
            "https://cc.example/projects",
            "https://cc.example//",
            "https://cc.example/?",
            "https://cc.example?next=/",
            "https://cc.example/#top",
        ] {
            assert_eq!(
                InstallOrigin::parse(input),
                Err(OriginError::NotAnOrigin),
                "{input:?}"
            );
        }
    }

    #[test]
    fn rejects_hosts_that_serve_companion_itself() {
        for input in [
            "http://tauri.localhost",
            "http://TAURI.localhost:8080",
            "http://ipc.localhost",
        ] {
            assert_eq!(
                InstallOrigin::parse(input),
                Err(OriginError::Malformed),
                "{input:?}"
            );
        }
    }
}
