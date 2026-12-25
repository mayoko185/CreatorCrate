//! The parameters of `creatorcrate-open://open?v=2&path=<path>&select=<0|1>`.
//!
//! [`Activation`] has already checked everything before the question mark. This contract is
//! defined by `src/util/open-locally.js`.

use std::fmt;

use crate::activation::Activation;

const VERSION: &str = "2";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `select=0`: shows the contents of an existing folder.
    OpenFolder,
    /// `select=1`: shows an existing file, selected in its folder.
    SelectFile,
}

/// What a link asks for. The path is decoded but not validated.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub path: String,
    pub mode: Mode,
}

/// Why the parameters were refused. Never contains any part of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    MalformedParameter,
    UnknownParameter,
    DuplicateParameter,
    MissingParameter,
    EmptyParameter,
    UnsupportedVersion,
    InvalidSelect,
    /// `path` has an incomplete percent escape or isn't UTF-8.
    InvalidEncoding,
    ControlCharacter,
}

impl Request {
    pub fn parse(activation: &Activation) -> Result<Self, LinkError> {
        let [mut version, mut path, mut select] = [None; 3];
        for parameter in activation.query().split('&') {
            let (name, value) = parameter
                .split_once('=')
                .ok_or(LinkError::MalformedParameter)?;
            let slot = match name {
                "v" => &mut version,
                "path" => &mut path,
                "select" => &mut select,
                "" => return Err(LinkError::MalformedParameter),
                _ => return Err(LinkError::UnknownParameter),
            };
            if slot.replace(value).is_some() {
                return Err(LinkError::DuplicateParameter);
            }
        }
        let (Some(version), Some(path), Some(select)) = (version, path, select) else {
            return Err(LinkError::MissingParameter);
        };
        if [version, path, select].contains(&"") {
            return Err(LinkError::EmptyParameter);
        }
        if version != VERSION {
            return Err(LinkError::UnsupportedVersion);
        }
        let mode = match select {
            "0" => Mode::OpenFolder,
            "1" => Mode::SelectFile,
            _ => return Err(LinkError::InvalidSelect),
        };
        let path = decode(path).ok_or(LinkError::InvalidEncoding)?;
        if path.contains(char::is_control) {
            return Err(LinkError::ControlCharacter);
        }
        Ok(Self { path, mode })
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Request({:?}, [redacted])", self.mode)
    }
}

/// Decodes percent escapes exactly once. `+` stays as it is. `None` if an escape is
/// incomplete or the result isn't UTF-8.
pub fn decode(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.bytes();
    while let Some(byte) = rest.next() {
        bytes.push(if byte == b'%' {
            hex(rest.next()?)? << 4 | hex(rest.next()?)?
        } else {
            byte
        });
    }
    String::from_utf8(bytes).ok()
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit).to_digit(16).map(|value| value as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activation::{Kind, Rejection};

    fn parse(query: &str) -> Result<Request, LinkError> {
        let link = format!("creatorcrate-open://open?{query}");
        Request::parse(&Activation::parse(&link).unwrap())
    }

    #[test]
    fn reads_both_modes_and_decodes_once() {
        for (query, path, mode) in [
            // Exactly as `buildOpenLocallyUri` creates them.
            (
                "v=2&path=D%3A%5CProjects%5CMy%20Art&select=0",
                r"D:\Projects\My Art",
                Mode::OpenFolder,
            ),
            (
                "v=2&path=D%3A%5CP%5Cwm%2Fa%20%231%26b%3Dc.png&select=1",
                r"D:\P\wm/a #1&b=c.png",
                Mode::SelectFile,
            ),
            (
                "v=2&path=D%3A%5CGr%C3%B6%C3%9Fe%5C%E7%8C%AB%F0%9F%8E%A8&select=0",
                r"D:\Größe\猫🎨",
                Mode::OpenFolder,
            ),
            ("select=1&path=C:/a+b%2Bc&v=2", "C:/a+b+c", Mode::SelectFile),
            // An escaped percent sign must not start another escape.
            (
                "v=2&path=C%3A%5C100%2525%5C%252e%252e%255Cx&select=0",
                r"C:\100%25\%2e%2e%5Cx",
                Mode::OpenFolder,
            ),
            ("v=2&path=C%3A%5Ca%2500&select=0", r"C:\a%00", Mode::OpenFolder),
        ] {
            let path = path.to_owned();
            assert_eq!(parse(query), Ok(Request { path, mode }), "{query}");
        }
    }

    #[test]
    fn refuses_every_deviation_from_the_contract() {
        use LinkError::*;
        for (query, expected) in [
            ("path=C&select=0", MissingParameter),
            ("v=2&select=0", MissingParameter),
            ("v=2&path=C", MissingParameter),
            ("v=2&path=C&select=0&extra=1", UnknownParameter),
            ("v=2&PATH=C&select=0", UnknownParameter),
            ("v=2&p%61th=C&select=0", UnknownParameter),
            ("v=2&path=C&path=D&select=0", DuplicateParameter),
            ("v=2&v=2&path=C&select=0", DuplicateParameter),
            ("v=2&path=C&select=0&select=1", DuplicateParameter),
            ("v=2&path=C&select=0&", MalformedParameter),
            ("v=2&&path=C&select=0", MalformedParameter),
            ("v=2&path=C&select", MalformedParameter),
            ("v=2&path=C&select=0&=x", MalformedParameter),
            ("v=&path=C&select=0", EmptyParameter),
            ("v=2&path=&select=0", EmptyParameter),
            ("v=2&path=C&select=", EmptyParameter),
            ("v=1&path=C&select=0", UnsupportedVersion),
            ("v=3&path=C&select=0", UnsupportedVersion),
            ("v=02&path=C&select=0", UnsupportedVersion),
            ("v=%32&path=C&select=0", UnsupportedVersion),
            ("v=2&path=C&select=2", InvalidSelect),
            ("v=2&path=C&select=true", InvalidSelect),
            ("v=2&path=C&select=00", InvalidSelect),
            ("v=2&path=C%&select=0", InvalidEncoding),
            ("v=2&path=C%3&select=0", InvalidEncoding),
            ("v=2&path=C%zz&select=0", InvalidEncoding),
            ("v=2&path=C%+1&select=0", InvalidEncoding),
            ("v=2&path=C%FF&select=0", InvalidEncoding),
            ("v=2&path=C%C0%AF&select=0", InvalidEncoding),
            ("v=2&path=C%00&select=0", ControlCharacter),
            ("v=2&path=C%0A&select=0", ControlCharacter),
            ("v=2&path=C%7F&select=0", ControlCharacter),
        ] {
            assert_eq!(parse(query), Err(expected), "{query}");
        }
    }

    #[test]
    fn links_that_only_look_like_the_contract_never_get_here() {
        const QUERY: &str = "v=2&path=C&select=0";
        for start in [
            "creatorcrate-opens://open?",
            "creatorcrate-open://other?",
            "creatorcrate-open://OPEN?",
            "creatorcrate-open://%6fpen?",
            "creatorcrate-open:open?",
            "creatorcrate-open:///open?",
            "creatorcrate-open://open//?",
            "creatorcrate-open://open/extra?",
            "creatorcrate-open://open/x/..?",
            "creatorcrate-open://open/.?",
            "creatorcrate-open://open:80?",
            "creatorcrate-open://open:?",
            "creatorcrate-open://user@open?",
            "creatorcrate-open://@open?",
            "creatorcrate-open://:@open?",
        ] {
            assert!(Activation::parse(&format!("{start}{QUERY}")).is_err(), "{start}");
        }
        for end in ["#", "#x", " ", "\0", "\n", "\u{7f}", "é"] {
            assert_eq!(
                Activation::parse(&format!("creatorcrate-open://open?{QUERY}{end}")),
                Err(Rejection::Malformed(Kind::OpenLocally)),
                "{end:?}"
            );
        }
    }

    #[test]
    fn the_debug_form_hides_the_path() {
        let request = parse("v=2&path=C%3A%5CSecret&select=1");
        assert_eq!(
            format!("{request:?}"),
            "Ok(Request(SelectFile, [redacted]))"
        );
    }
}
