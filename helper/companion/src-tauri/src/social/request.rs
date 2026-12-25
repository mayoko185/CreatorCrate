//! The parameters of `creatorcrate-social://prepare?v=2&server=<origin>&intent=<token>`.
//!
//! [`Activation`] has already checked everything before the question mark. This contract is
//! defined by `src/util/social-prep-uri.js` and by the older helper's `SocialUriRequest.cs`.

use super::secret::Secret;
use crate::activation::Activation;
use crate::open_locally::request::decode;
use crate::origin::InstallOrigin;

const VERSION: &str = "2";
/// Prepared posts in a browser that the older helper controlled.
const RETIRED_VERSION: &str = "1";

/// What a link asks for. The server isn't necessarily trusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub server: InstallOrigin,
    /// Can be exchanged for the content once.
    pub intent: Secret,
}

/// Why the parameters were refused. Never contains any part of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    MalformedParameter,
    UnknownParameter,
    DuplicateParameter,
    /// Not there, or empty.
    MissingParameter,
    /// `v=1`
    RetiredWorkflow,
    /// Newer than this Companion.
    UnknownVersion,
    InvalidServer,
    InvalidIntent,
}

impl LinkError {
    /// The code that the older helper uses for the same problem.
    pub fn code(self) -> &'static str {
        match self {
            Self::RetiredWorkflow => "unsupported_social_workflow",
            Self::UnknownVersion => "helper_update_required",
            _ => "social_uri_invalid",
        }
    }
}

impl Request {
    pub fn parse(activation: &Activation) -> Result<Self, LinkError> {
        let [mut version, mut server, mut intent] = [None; 3];
        for parameter in activation.query().split('&') {
            let (name, value) = parameter
                .split_once('=')
                .ok_or(LinkError::MalformedParameter)?;
            let slot = match name {
                "v" => &mut version,
                "server" => &mut server,
                "intent" => &mut intent,
                "" => return Err(LinkError::MalformedParameter),
                _ => return Err(LinkError::UnknownParameter),
            };
            if slot.replace(value).is_some() {
                return Err(LinkError::DuplicateParameter);
            }
        }
        let (Some(version), Some(server), Some(intent)) = (version, server, intent) else {
            return Err(LinkError::MissingParameter);
        };
        if [version, server, intent].contains(&"") {
            return Err(LinkError::MissingParameter);
        }
        match version {
            VERSION => {}
            RETIRED_VERSION => return Err(LinkError::RetiredWorkflow),
            _ => return Err(LinkError::UnknownVersion),
        }
        let intent = Secret::parse(intent).ok_or(LinkError::InvalidIntent)?;
        // `InstallOrigin` also accepts what a user types, with spaces around it.
        let server = decode(server)
            .filter(|server| server.bytes().all(|byte| byte.is_ascii_graphic()))
            .and_then(|server| InstallOrigin::parse(&server).ok())
            .ok_or(LinkError::InvalidServer)?;
        Ok(Self { server, intent })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTENT: &str = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_AbCdE";

    fn parse(query: &str) -> Result<Request, LinkError> {
        let link = format!("creatorcrate-social://prepare?{query}");
        Request::parse(&Activation::parse(&link).unwrap())
    }

    #[test]
    fn reads_what_the_server_creates() {
        for (server, expected) in [
            ("https%3A%2F%2Fcc.example", "https://cc.example"),
            ("http%3A%2F%2F192.168.1.20%3A3000", "http://192.168.1.20:3000"),
            ("https%3a%2f%2fCC.example%3a443%2f", "https://cc.example"),
            ("http://localhost:3000", "http://localhost:3000"),
            ("http%3A%2F%2F%5B%3A%3A1%5D%3A3000", "http://[::1]:3000"),
        ] {
            let request = parse(&format!("v=2&server={server}&intent={INTENT}")).unwrap();
            assert_eq!(request.server.to_string(), expected);
            assert_eq!(request.intent.expose(), INTENT);
        }
        assert!(parse(&format!("intent={INTENT}&v=2&server=http://a.example")).is_ok());
    }

    #[test]
    fn refuses_everything_else() {
        use LinkError::*;
        let server = "server=https%3A%2F%2Fcc.example";
        let intent = format!("intent={INTENT}");
        for (query, expected) in [
            (format!("v=2&{server}&{intent}&"), MalformedParameter),
            (format!("v=2&{server}&{intent}&=x"), MalformedParameter),
            (format!("v=2&{server}&{intent}&x"), MalformedParameter),
            (format!("v=2&{server}&{intent}&platform=x"), UnknownParameter),
            (format!("V=2&{server}&{intent}"), UnknownParameter),
            (format!("%76=2&{server}&{intent}"), UnknownParameter),
            (format!("v=2&v=2&{server}&{intent}"), DuplicateParameter),
            (format!("v=2&{server}&{server}&{intent}"), DuplicateParameter),
            (format!("v=2&{server}&{intent}&{intent}"), DuplicateParameter),
            (format!("{server}&{intent}"), MissingParameter),
            (format!("v=2&{intent}"), MissingParameter),
            (format!("v=2&{server}"), MissingParameter),
            (format!("v=&{server}&{intent}"), MissingParameter),
            (format!("v=2&server=&{intent}"), MissingParameter),
            (format!("v=2&{server}&intent="), MissingParameter),
            (format!("v=3&{server}&{intent}"), UnknownVersion),
            (format!("v=02&{server}&{intent}"), UnknownVersion),
            (format!("v=%32&{server}&{intent}"), UnknownVersion),
            (format!("v=2&{server}&{intent}A"), InvalidIntent),
            (format!("v=2&{server}&intent=short"), InvalidIntent),
            (format!("v=2&{server}&intent=%41{}", &INTENT[1..]), InvalidIntent),
        ] {
            assert_eq!(parse(&query), Err(expected), "{query}");
        }
        for bad in [
            "cc.example",
            "ftp%3A%2F%2Fcc.example",
            "file%3A%2F%2F%2Fetc",
            "https%3A%2F%2Fuser%40cc.example",
            "https%3A%2F%2Fuser%3Apass%40cc.example",
            "https%3A%2F%2Fcc.example%2Fpath",
            "https%3A%2F%2Fcc.example%3Fq",
            "https%3A%2F%2Fcc.example%23f",
            "https%3A%2F%2F",
            "%20https%3A%2F%2Fcc.example",
            "https%3A%2F%2Fcc.example%0A",
            "https%3A%2F%2Fcc.example%",
            "https%3A%2F%2Fcc.example%2",
            "https%3A%2F%2Fcc.example%zz",
            "https%3A%2F%2F%FF",
            // Decoded once only.
            "https%253A%252F%252Fcc.example",
        ] {
            let query = format!("v=2&server={bad}&{intent}");
            assert_eq!(parse(&query), Err(InvalidServer), "{bad}");
        }
    }

    #[test]
    fn the_retired_workflow_is_named_before_its_parameters_are_judged() {
        let error = parse("v=1&server=https%3A%2F%2Fcc.example&intent=whatever").unwrap_err();
        assert_eq!(error, LinkError::RetiredWorkflow);
        assert_eq!(error.code(), "unsupported_social_workflow");
        assert_eq!(LinkError::UnknownVersion.code(), "helper_update_required");
        assert_eq!(LinkError::InvalidIntent.code(), "social_uri_invalid");
    }

    #[test]
    fn neither_requests_nor_errors_show_the_intent() {
        let request = parse(&format!("v=2&server=http://a.example&intent={INTENT}"));
        assert!(!format!("{request:?}").contains(INTENT));
        let refused = parse(&format!("v=2&server=http://a.example&intent={INTENT}x"));
        assert!(!format!("{refused:?}").contains(&INTENT[..8]));
    }
}
