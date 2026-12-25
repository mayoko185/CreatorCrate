//! One-time intents and bearer tokens, and the removal of anything like them from messages.

use std::fmt;

const REDACTED: &str = "[REDACTED]";
/// 256 bits in base64url without padding, as `social-prep-tokens.js` creates them.
const TOKEN_LENGTH: usize = 43;
/// Shorter than a token, so that a truncated one is still caught.
const SUSPICIOUS_LENGTH: usize = 32;

/// A token of the server. Neither `Debug` nor `Display` shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// `None` unless this has exactly the form of a token.
    pub fn parse(value: &str) -> Option<Self> {
        (value.len() == TOKEN_LENGTH && value.bytes().all(is_token_byte))
            .then(|| Self(value.to_owned()))
    }

    /// Only for the request that sends it to its own server.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

/// Removes authorization headers, query strings, the fields of a login form and everything
/// that could be a token.
///
/// Every diagnostic message goes through this. The types above already keep secrets out of
/// messages, so this is for what a platform error or a later mistake might bring in.
pub fn redact(text: &str) -> String {
    let mut lines = text.split('\n').map(redact_line);
    let mut result = lines.next().unwrap_or_default();
    for line in lines {
        result.push('\n');
        result.push_str(&line);
    }
    result
}

fn redact_line(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    // Whatever follows belongs to the header.
    let header = ["authorization", "bearer "]
        .iter()
        .filter_map(|name| lower.find(name).map(|start| start + name.len()))
        .chain(login_field(&lower))
        .min();
    let (line, header) = match header {
        Some(end) if !line[end..].trim().is_empty() => (&line[..end], true),
        _ => (line, false),
    };

    let mut result = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(first) = rest.chars().next() {
        if first == '?' {
            let end = rest.find([' ', '\t', '"', '\'', '>', ')']).unwrap_or(rest.len());
            let query = &rest[1..end];
            result.push('?');
            // `Activation` has done this itself.
            if query.contains('=') {
                result.push_str(REDACTED);
            } else {
                result.push_str(&redact_runs(query));
            }
            rest = &rest[end..];
            continue;
        }
        let end = rest.find('?').unwrap_or(rest.len());
        result.push_str(&redact_runs(&rest[..end]));
        rest = &rest[end..];
    }
    if header {
        result.push(' ');
        result.push_str(REDACTED);
    }
    result
}

/// Where the value of the first field of a login starts, whether it is in a form or in JSON.
fn login_field(lower: &str) -> Option<usize> {
    ["username", "password"]
        .iter()
        .flat_map(|name| lower.match_indices(name).map(|(start, name)| start + name.len()))
        .filter_map(|end| {
            let rest = lower[end..].trim_start_matches(['"', '\'', ' ']);
            rest.starts_with(['=', ':']).then(|| lower.len() - rest.len() + 1)
        })
        .min()
}

fn redact_runs(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let run = rest.bytes().take_while(|byte| is_token_byte(*byte)).count();
        if run >= SUSPICIOUS_LENGTH {
            result.push_str(REDACTED);
        } else {
            result.push_str(&rest[..run]);
        }
        rest = &rest[run..];
        let other = rest.bytes().take_while(|byte| !is_token_byte(*byte)).count();
        result.push_str(&rest[..other]);
        rest = &rest[other..];
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_AbCdE";

    #[test]
    fn only_the_exact_form_of_a_token_is_accepted() {
        assert_eq!(Secret::parse(TOKEN).unwrap().expose(), TOKEN);
        for bad in [
            "",
            &TOKEN[1..],
            &format!("{TOKEN}A"),
            &TOKEN.replace('-', "+"),
            &TOKEN.replace('-', "="),
            &TOKEN.replace("Ab", "é"),
            &TOKEN.replace('-', "\n"),
        ] {
            assert_eq!(Secret::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_secret_never_shows_itself() {
        let secret = Secret::parse(TOKEN).unwrap();
        assert_eq!(format!("{secret} {secret:?} {:#?}", Some(&secret)).matches(REDACTED).count(), 3);
        assert!(!format!("{secret} {secret:?} {:#?}", Some(&secret)).contains("AbCd"));
    }

    #[test]
    fn messages_lose_their_secrets_and_nothing_else() {
        for text in [
            format!("Authorization: Bearer {TOKEN}"),
            format!("authorization: {TOKEN}\nnext line"),
            format!("sent bearer {}", &TOKEN[..20]),
            format!(r#"{{"mediaToken":"{TOKEN}"}}"#),
            format!(r#"{{"intent":"{TOKEN}"}}"#),
            format!("creatorcrate-social://prepare?v=2&server=x&intent={TOKEN}"),
            format!("https://cc.example/a?token={} failed", &TOKEN[..12]),
            format!("é{TOKEN}é"),
            format!("truncated {}", &TOKEN[..32]),
            format!("_csrf=a&username={0}&password={0}", &TOKEN[..9]),
            format!("Password: {}", &TOKEN[..9]),
            format!(r#"{{"username" : "{}"}}"#, &TOKEN[..9]),
            format!("the password is wrong, username={}", &TOKEN[..9]),
        ] {
            let clean = redact(&text);
            assert!(!clean.contains(&TOKEN[..8]), "{clean}");
            assert!(clean.contains(REDACTED), "{clean}");
        }
        assert!(redact(&format!("authorization: {TOKEN}\nnext line")).ends_with("\nnext line"));
        assert_eq!(
            redact("https://cc.example/a?token=abc failed"),
            "https://cc.example/a?[REDACTED] failed"
        );
        for harmless in [
            "",
            "link from Page accepted: creatorcrate-social://prepare?[redacted]",
            "handler for Open locally links: Some(CompanionCurrent)",
            "Größe? 猫 (really?)",
            "media_token_expired",
            "WebView2 password saving: false, form autofill: false",
        ] {
            assert_eq!(redact(harmless), harmless);
        }
    }
}
