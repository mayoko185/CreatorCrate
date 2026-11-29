//! Private Node-to-worker protocol over the worker's stdin and stdout.
//!
//! Each frame is a 4-byte big-endian payload length followed by that many
//! bytes of UTF-8 JSON holding one object with a string `type`. stdout carries
//! only frames; every human-readable diagnostic goes to stderr so logging can
//! never corrupt the stream. Unknown object fields are ignored.
//!
//! The first client frame must be `hello` with this worker's exact protocol
//! version. Framing errors (oversized or truncated frames) and handshake
//! failures end the session with exit status 1, because the stream position or
//! peer compatibility can no longer be trusted. After the handshake, a
//! well-framed but malformed or unsupported message is answered with an error
//! and the session continues. End of input at a frame boundary ends the
//! session with exit status 0.

use std::io::{self, ErrorKind, Read, Write};

use serde_json::{Map, Value, json};

pub const PROTOCOL_VERSION: u64 = 1;
pub const HEADER_BYTES: usize = 4;
/// Upper bound on a frame payload in either direction. The length is checked
/// before any payload buffer is allocated.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Request IDs stay within the range JavaScript numbers represent exactly.
const MAX_REQUEST_ID: u64 = (1 << 53) - 1;

pub struct Identity {
    pub name: &'static str,
    pub version: &'static str,
    pub target: &'static str,
    pub profile: &'static str,
}

enum Frame {
    Message(Vec<u8>),
    End,
}

struct Failure {
    code: &'static str,
    message: String,
    id: Option<u64>,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Failure {
            code,
            message: message.into(),
            id: None,
        }
    }
}

enum ReadError {
    Fatal(Failure),
    Io(io::Error),
}

/// Fills `buf` completely, tolerating short reads. Returns how many bytes were
/// read before end of input, so a partial frame can be told apart from a clean
/// end at a frame boundary.
fn read_full(input: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn read_frame(input: &mut impl Read) -> Result<Frame, ReadError> {
    let mut header = [0u8; HEADER_BYTES];
    match read_full(input, &mut header).map_err(ReadError::Io)? {
        0 => return Ok(Frame::End),
        HEADER_BYTES => {}
        n => {
            return Err(ReadError::Fatal(Failure::new(
                "truncated_message",
                format!("input ended after {n} of {HEADER_BYTES} frame header bytes"),
            )));
        }
    }
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_MESSAGE_BYTES {
        return Err(ReadError::Fatal(Failure::new(
            "message_too_large",
            format!("frame of {len} bytes exceeds the {MAX_MESSAGE_BYTES}-byte limit"),
        )));
    }
    let mut payload = vec![0u8; len];
    let got = read_full(input, &mut payload).map_err(ReadError::Io)?;
    if got < len {
        return Err(ReadError::Fatal(Failure::new(
            "truncated_message",
            format!("input ended after {got} of {len} frame payload bytes"),
        )));
    }
    Ok(Frame::Message(payload))
}

/// Writes one frame. A response that would exceed the limit is replaced by an
/// error so the peer never receives a frame it must reject.
fn write_frame(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let mut payload = serde_json::to_vec(message).map_err(io::Error::other)?;
    if payload.len() > MAX_MESSAGE_BYTES {
        payload = serde_json::to_vec(&error_message(&Failure {
            code: "message_too_large",
            message: "response exceeds the frame limit".into(),
            id: message.get("id").and_then(Value::as_u64),
        }))
        .map_err(io::Error::other)?;
    }
    let mut frame = Vec::with_capacity(HEADER_BYTES + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&payload);
    output.write_all(&frame)?;
    output.flush()
}

fn error_message(failure: &Failure) -> Value {
    json!({
        "type": "error",
        "id": failure.id,
        "code": failure.code,
        "message": failure.message,
    })
}

fn parse_object(payload: &[u8]) -> Result<Map<String, Value>, Failure> {
    match serde_json::from_slice::<Value>(payload) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(Failure::new(
            "malformed_message",
            "message is not a JSON object",
        )),
        Err(e) => Err(Failure::new(
            "malformed_message",
            format!("message is not valid JSON: {e}"),
        )),
    }
}

fn message_type(object: &Map<String, Value>) -> Result<&str, Failure> {
    object
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new("malformed_message", "message has no string \"type\""))
}

/// A request id is a JSON number written as a non-negative integer, without a
/// fraction, exponent or sign: serde_json parses `1.0`, `1e0` and `-0` as
/// floats, which `as_u64` refuses. The Node decoder enforces the same spelling
/// on the source text, because JavaScript would round `9007199254740990.5` to
/// an integer.
fn request_id(object: &Map<String, Value>) -> Option<u64> {
    object
        .get("id")
        .and_then(Value::as_u64)
        .filter(|id| *id <= MAX_REQUEST_ID)
}

fn handshake(payload: &[u8], identity: &Identity) -> Result<Value, Failure> {
    let object = parse_object(payload)?;
    if message_type(&object)? != "hello" {
        return Err(Failure::new(
            "handshake_required",
            "the first message must be \"hello\"",
        ));
    }
    let protocol = object
        .get("protocol")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            Failure::new(
                "malformed_message",
                "\"hello\" requires a non-negative integer \"protocol\"",
            )
        })?;
    if protocol != PROTOCOL_VERSION {
        return Err(Failure::new(
            "incompatible_protocol",
            format!(
                "client protocol {protocol} is not supported; this worker supports protocol {PROTOCOL_VERSION}"
            ),
        ));
    }
    Ok(json!({
        "type": "hello",
        "protocol": PROTOCOL_VERSION,
        "worker": {
            "name": identity.name,
            "version": identity.version,
            "target": identity.target,
            "profile": identity.profile,
        },
    }))
}

fn respond(payload: &[u8]) -> Result<Value, Failure> {
    let object = parse_object(payload)?;
    let id = request_id(&object);
    let fail = |code, message: &str| Failure {
        code,
        message: message.into(),
        id,
    };
    let kind = message_type(&object).map_err(|failure| fail(failure.code, &failure.message))?;
    match kind {
        "ping" => {
            let id = id.ok_or_else(|| {
                fail(
                    "malformed_message",
                    "\"ping\" requires an integer \"id\" from 0 to 2^53-1",
                )
            })?;
            let mut pong = json!({ "type": "pong", "id": id });
            match object.get("payload") {
                None => {}
                Some(Value::String(text)) => {
                    pong["payload"] = Value::String(text.clone());
                }
                Some(_) => {
                    return Err(fail("malformed_message", "\"payload\" must be a string"));
                }
            }
            Ok(pong)
        }
        "hello" => Err(fail(
            "unsupported_message",
            "the handshake has already completed",
        )),
        other => Err(fail(
            "unsupported_message",
            &format!("unsupported message type \"{other}\""),
        )),
    }
}

/// Runs one protocol session and returns the process exit status.
pub fn serve(
    input: &mut impl Read,
    output: &mut impl Write,
    diagnostics: &mut impl Write,
    identity: &Identity,
) -> u8 {
    // Diagnostics are best effort: a closed stderr must not end the session.
    let _ = writeln!(
        diagnostics,
        "{}: protocol session started (protocol {PROTOCOL_VERSION})",
        identity.name
    );
    let mut ready = false;
    loop {
        let fatal = match read_frame(input) {
            Ok(Frame::End) => {
                let _ = writeln!(diagnostics, "{}: input ended; exiting", identity.name);
                return 0;
            }
            Ok(Frame::Message(payload)) if !ready => match handshake(&payload, identity) {
                Ok(hello) => {
                    ready = true;
                    match write_frame(output, &hello) {
                        Ok(()) => continue,
                        Err(e) => return output_failed(diagnostics, identity, &e),
                    }
                }
                Err(failure) => failure,
            },
            Ok(Frame::Message(payload)) => {
                let reply = respond(&payload).unwrap_or_else(|failure| {
                    let _ = writeln!(
                        diagnostics,
                        "{}: rejected message: {}: {}",
                        identity.name, failure.code, failure.message
                    );
                    error_message(&failure)
                });
                match write_frame(output, &reply) {
                    Ok(()) => continue,
                    Err(e) => return output_failed(diagnostics, identity, &e),
                }
            }
            Err(ReadError::Fatal(failure)) => failure,
            Err(ReadError::Io(e)) => {
                let _ = writeln!(diagnostics, "{}: input failed: {e}", identity.name);
                return 1;
            }
        };
        let _ = writeln!(
            diagnostics,
            "{}: protocol session failed: {}: {}",
            identity.name, fatal.code, fatal.message
        );
        // The peer may already be gone; the exit status still reports the failure.
        let _ = write_frame(output, &error_message(&fatal));
        return 1;
    }
}

fn output_failed(diagnostics: &mut impl Write, identity: &Identity, e: &io::Error) -> u8 {
    let _ = writeln!(diagnostics, "{}: output failed: {e}", identity.name);
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDENTITY: Identity = Identity {
        name: "creatorcrate-native-worker",
        version: "0.1.0",
        target: "test-target",
        profile: "debug",
    };

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(payload);
        out
    }

    fn json_frame(value: Value) -> Vec<u8> {
        frame(&serde_json::to_vec(&value).unwrap())
    }

    fn hello() -> Vec<u8> {
        json_frame(json!({ "type": "hello", "protocol": PROTOCOL_VERSION }))
    }

    /// Delivers at most `step` bytes per read to exercise partial reads.
    struct Trickle<'a> {
        data: &'a [u8],
        step: usize,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.step.min(buf.len()).min(self.data.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    /// Splits worker output into decoded frames, failing on any stray byte.
    fn decode(mut out: &[u8]) -> Vec<Value> {
        let mut messages = Vec::new();
        while !out.is_empty() {
            assert!(out.len() >= HEADER_BYTES, "stray bytes on output");
            let len = u32::from_be_bytes(out[..HEADER_BYTES].try_into().unwrap()) as usize;
            assert!(len <= MAX_MESSAGE_BYTES);
            let end = HEADER_BYTES + len;
            messages.push(serde_json::from_slice(&out[HEADER_BYTES..end]).unwrap());
            out = &out[end..];
        }
        messages
    }

    fn session_with(input: &mut impl Read) -> (u8, Vec<Value>, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = serve(input, &mut out, &mut err, &IDENTITY);
        (code, decode(&out), String::from_utf8(err).unwrap())
    }

    fn session(input: &[u8]) -> (u8, Vec<Value>, String) {
        session_with(&mut &input[..])
    }

    fn concat(frames: &[Vec<u8>]) -> Vec<u8> {
        frames.concat()
    }

    fn assert_error(message: &Value, code: &str, id: Value) {
        assert_eq!(message["type"], "error");
        assert_eq!(message["code"], code);
        assert_eq!(message["id"], id);
        assert!(message["message"].as_str().is_some_and(|m| !m.is_empty()));
    }

    #[test]
    fn handshake_reports_protocol_and_identity() {
        let (code, messages, err) = session(&hello());
        assert_eq!(code, 0);
        assert_eq!(
            messages,
            [json!({
                "type": "hello",
                "protocol": 1,
                "worker": {
                    "name": "creatorcrate-native-worker",
                    "version": "0.1.0",
                    "target": "test-target",
                    "profile": "debug",
                },
            })]
        );
        assert!(err.contains("protocol session started"));
        assert!(err.contains("input ended"));
    }

    #[test]
    fn empty_input_ends_cleanly_without_output() {
        let (code, messages, _) = session(&[]);
        assert_eq!(code, 0);
        assert!(messages.is_empty());
    }

    #[test]
    fn incompatible_protocol_is_fatal() {
        for protocol in [0, 2] {
            let input = concat(&[
                json_frame(json!({ "type": "hello", "protocol": protocol })),
                hello(),
            ]);
            let (code, messages, err) = session(&input);
            assert_eq!(code, 1);
            assert_eq!(messages.len(), 1);
            assert_error(&messages[0], "incompatible_protocol", Value::Null);
            assert!(err.contains("incompatible_protocol"));
        }
    }

    #[test]
    fn handshake_must_come_first_and_be_well_formed() {
        let cases = [
            (json!({ "type": "ping", "id": 1 }), "handshake_required"),
            (json!({ "type": "hello" }), "malformed_message"),
            (
                json!({ "type": "hello", "protocol": "1" }),
                "malformed_message",
            ),
            (
                json!({ "type": "hello", "protocol": 1.5 }),
                "malformed_message",
            ),
            (json!({ "protocol": 1 }), "malformed_message"),
            (json!([1]), "malformed_message"),
        ];
        for (message, expected) in cases {
            let (code, messages, _) = session(&json_frame(message));
            assert_eq!(code, 1);
            assert_eq!(messages.len(), 1);
            assert_error(&messages[0], expected, Value::Null);
        }
    }

    #[test]
    fn ping_is_answered_with_matching_id_and_payload() {
        let input = concat(&[
            hello(),
            json_frame(json!({ "type": "ping", "id": 7 })),
            json_frame(json!({ "type": "ping", "id": 0, "payload": "abc", "extra": true })),
            json_frame(json!({ "type": "ping", "id": MAX_REQUEST_ID })),
        ]);
        let (code, messages, _) = session(&input);
        assert_eq!(code, 0);
        assert_eq!(messages[1], json!({ "type": "pong", "id": 7 }));
        assert_eq!(
            messages[2],
            json!({ "type": "pong", "id": 0, "payload": "abc" })
        );
        assert_eq!(messages[3], json!({ "type": "pong", "id": MAX_REQUEST_ID }));
    }

    #[test]
    fn partial_reads_are_reassembled() {
        let input = concat(&[hello(), json_frame(json!({ "type": "ping", "id": 3 }))]);
        for step in [1, 2, 3, 5] {
            let (code, messages, _) = session_with(&mut Trickle { data: &input, step });
            assert_eq!(code, 0);
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[1], json!({ "type": "pong", "id": 3 }));
        }
    }

    #[test]
    fn frame_of_exactly_the_limit_is_accepted_and_echoed() {
        let skeleton = serde_json::to_vec(&json!({ "type": "ping", "id": 1, "payload": "" }))
            .unwrap()
            .len();
        let payload = "x".repeat(MAX_MESSAGE_BYTES - skeleton);
        let request = json_frame(json!({ "type": "ping", "id": 1, "payload": payload }));
        assert_eq!(request.len(), HEADER_BYTES + MAX_MESSAGE_BYTES);
        let mut out = Vec::new();
        let code = serve(
            &mut &concat(&[hello(), request])[..],
            &mut out,
            &mut io::sink(),
            &IDENTITY,
        );
        assert_eq!(code, 0);
        let messages = decode(&out);
        assert_eq!(
            messages[1]["payload"].as_str().unwrap().len(),
            payload.len()
        );
        let hello_len = HEADER_BYTES + serde_json::to_vec(&messages[0]).unwrap().len();
        assert_eq!(out.len() - hello_len, HEADER_BYTES + MAX_MESSAGE_BYTES);
    }

    #[test]
    fn oversized_frame_is_rejected_from_its_header() {
        for len in [MAX_MESSAGE_BYTES as u32 + 1, u32::MAX] {
            // Only the header is supplied: rejection must not wait for or buffer the payload.
            let input = concat(&[hello(), len.to_be_bytes().to_vec()]);
            let (code, messages, err) = session(&input);
            assert_eq!(code, 1);
            assert_eq!(messages.len(), 2);
            assert_error(&messages[1], "message_too_large", Value::Null);
            assert!(err.contains("message_too_large"));
        }
    }

    #[test]
    fn truncated_input_is_fatal() {
        let ping = json_frame(json!({ "type": "ping", "id": 1 }));
        for cut in [1, 3, HEADER_BYTES, HEADER_BYTES + 2, ping.len() - 1] {
            let input = concat(&[hello(), ping[..cut].to_vec()]);
            let (code, messages, _) = session(&input);
            assert_eq!(code, 1);
            assert_eq!(messages.len(), 2);
            assert_error(&messages[1], "truncated_message", Value::Null);
        }
    }

    #[test]
    fn malformed_and_unsupported_messages_do_not_end_the_session() {
        let input = concat(&[
            hello(),
            frame(b"not json"),
            frame(b""),
            frame(&[0xff, 0xfe]),
            json_frame(json!("text")),
            json_frame(json!({ "id": 4 })),
            json_frame(json!({ "type": "ping" })),
            json_frame(json!({ "type": "ping", "id": -1 })),
            json_frame(json!({ "type": "ping", "id": MAX_REQUEST_ID + 1 })),
            json_frame(json!({ "type": "ping", "id": 5, "payload": 9 })),
            json_frame(json!({ "type": "frobnicate", "id": 6 })),
            json_frame(json!({ "type": "hello", "protocol": 1 })),
            json_frame(json!({ "type": "ping", "id": 8 })),
        ]);
        let (code, messages, err) = session(&input);
        assert_eq!(code, 0);
        assert_eq!(messages.len(), 13);
        for message in &messages[1..5] {
            assert_error(message, "malformed_message", Value::Null);
        }
        assert_error(&messages[5], "malformed_message", json!(4));
        for message in &messages[6..9] {
            assert_error(message, "malformed_message", Value::Null);
        }
        assert_error(&messages[9], "malformed_message", json!(5));
        assert_error(&messages[10], "unsupported_message", json!(6));
        assert_error(&messages[11], "unsupported_message", Value::Null);
        assert_eq!(messages[12], json!({ "type": "pong", "id": 8 }));
        assert!(err.contains("rejected message: unsupported_message"));
    }

    #[test]
    fn request_ids_must_be_written_as_non_negative_integers() {
        let invalid = [
            "9007199254740990.5",
            "9007199254740990.0",
            "1.0",
            "1e0",
            "1E2",
            "-0",
            "-1",
            "9007199254740992",
            "18446744073709551616",
            "\"1\"",
            "null",
        ];
        let mut input = hello();
        for id in invalid {
            input.extend(frame(format!(r#"{{"type":"ping","id":{id}}}"#).as_bytes()));
        }
        for id in ["0", "9007199254740991"] {
            input.extend(frame(format!(r#"{{"type":"ping","id":{id}}}"#).as_bytes()));
        }
        let (code, messages, _) = session(&input);
        assert_eq!(code, 0);
        assert_eq!(messages.len(), 1 + invalid.len() + 2);
        for message in &messages[1..=invalid.len()] {
            assert_error(message, "malformed_message", Value::Null);
        }
        assert_eq!(
            messages[invalid.len() + 1],
            json!({ "type": "pong", "id": 0 })
        );
        assert_eq!(
            messages[invalid.len() + 2],
            json!({ "type": "pong", "id": MAX_REQUEST_ID })
        );
    }

    #[test]
    fn escaped_lone_surrogate_is_rejected() {
        let input = concat(&[
            hello(),
            frame(br#"{"type":"ping","id":1,"payload":"\ud800"}"#),
            frame(r#"{"type":"ping","id":2,"payload":"é漢😀"}"#.as_bytes()),
        ]);
        let (code, messages, _) = session(&input);
        assert_eq!(code, 0);
        assert_error(&messages[1], "malformed_message", Value::Null);
        assert_eq!(
            messages[2],
            json!({ "type": "pong", "id": 2, "payload": "é漢😀" })
        );
    }

    #[test]
    fn oversized_response_is_replaced_by_an_error() {
        let mut out = Vec::new();
        let big = json!({ "type": "pong", "id": 2, "payload": "x".repeat(MAX_MESSAGE_BYTES) });
        write_frame(&mut out, &big).unwrap();
        let messages = decode(&out);
        assert_error(&messages[0], "message_too_large", json!(2));
    }
}
