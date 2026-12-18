//! Bounded reply encoding: every reply is encoded straight into the frame
//! storage of its exchange, which never grows beyond one complete frame
//! ([`FRAME_BYTES`]). A reply that does not fit stops encoding at the limit
//! and is replaced by the existing `message_too_large` error, so no reply,
//! however many outputs it would list, is ever built whole first to find out
//! that it cannot be sent, and none is ever truncated.
//!
//! JSON objects are written with their members in the byte order of their
//! names, as a `serde_json::Value` object (a `BTreeMap`) writes them, so a
//! reply encoded here is byte-for-byte the reply the tree would have been.

use std::io::{self, Write};

use serde::Serialize;
use serde::ser::SerializeMap;
use serde_json::{Map, Value};

use super::{HEADER_BYTES, MAX_MESSAGE_BYTES};

/// One complete frame: its header and the largest payload.
pub const FRAME_BYTES: usize = HEADER_BYTES + MAX_MESSAGE_BYTES;

/// Frame storage that refuses to grow beyond one complete frame. Its
/// capacity is taken as encoding needs it, never above [`FRAME_BYTES`].
#[derive(Default)]
pub struct Backing {
    bytes: Vec<u8>,
}

impl Backing {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_bytes(mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }

    pub fn capacity(&self) -> usize {
        self.bytes.capacity()
    }

    /// Empties the storage. On Linux, where a reply may carry an issued
    /// session token (ALLOC-R3), what it held is cleared first,
    /// and again when the storage is released.
    fn clear(&mut self) {
        #[cfg(target_os = "linux")]
        zeroize::Zeroize::zeroize(&mut self.bytes);
        self.bytes.clear();
    }

    /// The payload bytes written so far into a frame [`open`] started.
    pub fn payload_len(&self) -> usize {
        self.bytes.len().saturating_sub(HEADER_BYTES)
    }
}

#[cfg(target_os = "linux")]
impl Drop for Backing {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.bytes);
    }
}

/// Starts a frame whose payload is written piece by piece through
/// [`Write`], by an encoder that establishes every piece's exact length
/// before writing it, so it never writes past its budget ([`close`]).
pub fn open(backing: &mut Backing) -> io::Result<()> {
    backing.clear();
    backing.write_all(&[0; HEADER_BYTES])
}

/// Completes a frame [`open`] started by writing its header. Refused, the
/// storage then holding no frame, when the payload exceeds the frame limit.
pub fn close(backing: &mut Backing) -> io::Result<()> {
    let payload = backing.payload_len();
    if backing.bytes.len() < HEADER_BYTES || payload > MAX_MESSAGE_BYTES {
        backing.clear();
        return Err(io::Error::other(Overflow));
    }
    backing.bytes[..HEADER_BYTES].copy_from_slice(&(payload as u32).to_be_bytes());
    Ok(())
}

impl Write for Backing {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let needed = self.bytes.len() + buf.len();
        if needed > FRAME_BYTES {
            return Err(io::Error::other(Overflow));
        }
        if needed > self.bytes.capacity() {
            let wanted = needed.max(self.bytes.capacity() * 2).clamp(256, FRAME_BYTES);
            self.bytes.reserve_exact(wanted - self.bytes.len());
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
struct Overflow;

impl std::fmt::Display for Overflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the reply exceeds one frame")
    }
}

impl std::error::Error for Overflow {}

/// Encodes `message` as one complete frame into `backing`. A message whose
/// payload exceeds [`MAX_MESSAGE_BYTES`] is replaced by the
/// `message_too_large` error naming `id`, as every reply always was.
pub fn frame(backing: &mut Backing, message: &impl Serialize, id: Option<u64>) {
    if encode_frame(backing, message).is_err() {
        let replacement = serde_json::json!({
            "type": "error",
            "id": id,
            "code": "message_too_large",
            "message": "response exceeds the frame limit",
        });
        // Bounded far below the frame: it cannot fail.
        if encode_frame(backing, &replacement).is_err() {
            backing.clear();
        }
    }
}

fn encode_frame(backing: &mut Backing, message: &impl Serialize) -> io::Result<()> {
    backing.clear();
    backing.write_all(&[0; HEADER_BYTES])?;
    serde_json::to_writer(&mut *backing, message).map_err(io::Error::other)?;
    let payload = backing.bytes.len() - HEADER_BYTES;
    if payload > MAX_MESSAGE_BYTES {
        return Err(io::Error::other(Overflow));
    }
    backing.bytes[..HEADER_BYTES].copy_from_slice(&(payload as u32).to_be_bytes());
    Ok(())
}

/// An object written as `members` with one more member, `name`: `value`,
/// in the position a `serde_json::Value` object would hold it (a member of
/// `members` with the same name is replaced). The extra member is the one
/// too large to build as a tree.
pub struct WithMember<'a, T: ?Sized> {
    pub members: &'a Map<String, Value>,
    pub name: &'a str,
    pub value: &'a T,
}

impl<T: Serialize + ?Sized> Serialize for WithMember<'_, T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let replaced = self.members.contains_key(self.name);
        let len = self.members.len() + usize::from(!replaced);
        let mut map = serializer.serialize_map(Some(len))?;
        let mut written = false;
        for (name, value) in self.members {
            if !written && name.as_str() >= self.name {
                map.serialize_entry(self.name, self.value)?;
                written = true;
                if name == self.name {
                    continue;
                }
            }
            map.serialize_entry(name, value)?;
        }
        if !written {
            map.serialize_entry(self.name, self.value)?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload(backing: &Backing) -> Value {
        let bytes = backing.bytes();
        let len = u32::from_be_bytes(bytes[..HEADER_BYTES].try_into().unwrap()) as usize;
        assert_eq!(len, bytes.len() - HEADER_BYTES);
        serde_json::from_slice(&bytes[HEADER_BYTES..]).unwrap()
    }

    #[test]
    fn a_member_is_written_where_the_tree_would_hold_it() {
        let Value::Object(members) = json!({ "b": 1, "d": [2], "f": null }) else {
            unreachable!()
        };
        for name in ["a", "b", "c", "d", "e", "f", "g"] {
            let mut tree = Value::Object(members.clone());
            tree[name] = json!({ "z": 1, "a": 2 });
            let streamed = serde_json::to_vec(&WithMember {
                members: &members,
                name,
                value: &json!({ "z": 1, "a": 2 }),
            })
            .unwrap();
            assert_eq!(streamed, serde_json::to_vec(&tree).unwrap(), "member {name}");
        }
    }

    #[test]
    fn storage_never_grows_beyond_one_frame_and_a_reply_that_outgrows_it_is_replaced() {
        let mut backing = Backing::default();
        let fits = "x".repeat(MAX_MESSAGE_BYTES - r#"{"payload":""}"#.len());
        frame(&mut backing, &json!({ "payload": fits }), Some(7));
        assert_eq!(backing.bytes().len(), FRAME_BYTES);
        assert!(backing.capacity() <= FRAME_BYTES);
        assert_eq!(payload(&backing)["payload"].as_str().unwrap().len(), fits.len());

        let mut backing = Backing::default();
        let too_large = "x".repeat(MAX_MESSAGE_BYTES);
        frame(&mut backing, &json!({ "payload": too_large }), Some(7));
        assert!(backing.capacity() <= FRAME_BYTES);
        assert_eq!(
            payload(&backing),
            json!({
                "type": "error",
                "id": 7,
                "code": "message_too_large",
                "message": "response exceeds the frame limit",
            })
        );
    }

    /// An encoding that cannot fit stops at the frame limit: a sequence of
    /// a million elements is never produced, only as much as one frame holds.
    #[test]
    fn an_unbounded_sequence_stops_at_the_frame_limit() {
        struct Endless(std::cell::Cell<usize>);
        impl Serialize for Endless {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq;
                let mut sequence = serializer.serialize_seq(None)?;
                for index in 0..1_000_000usize {
                    self.0.set(index);
                    sequence.serialize_element(&json!({ "path": format!("outputs/{index}") }))?;
                }
                sequence.end()
            }
        }
        let endless = Endless(std::cell::Cell::new(0));
        let mut backing = Backing::default();
        frame(&mut backing, &endless, None);
        assert!(endless.0.get() < 5_000, "stopped after {} elements", endless.0.get());
        assert_eq!(payload(&backing)["code"], "message_too_large");
        assert!(backing.capacity() <= FRAME_BYTES);
    }
}
