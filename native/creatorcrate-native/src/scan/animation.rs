//! Whether a GIF or WebP file holds more than one frame, read through one
//! fixed buffer however large the file is.
//!
//! The answers are those of the application's own inspection
//! (`src/services/source-animation.js`), which a recorded file's
//! `source_animated` was made by: a different answer for an unchanged file
//! would make it a new source instance. A file that is not exactly one
//! well-formed image is unknown (`None`), never still.

use std::io::{self, ErrorKind, Read, Seek, SeekFrom};

const BUFFER_BYTES: usize = 4096;

/// Why an inspection did not answer.
#[derive(Debug)]
pub(crate) enum Unread {
    Failed(io::Error),
    /// Asked to stop.
    Stopped,
}

/// What of a file does not make an image of its format.
enum Not {
    Image,
    Read(Unread),
}

impl From<Unread> for Not {
    fn from(unread: Unread) -> Not {
        Not::Read(unread)
    }
}

/// Whether a file of `extension`, `len` bytes long, is animated; `None` for
/// any other format and where that is unknown. `stop` is asked before each
/// read.
pub(crate) fn inspect<R: Read + Seek>(
    file: &mut R,
    len: u64,
    extension: &str,
    stop: &dyn Fn() -> bool,
) -> Result<Option<bool>, Unread> {
    let mut bytes = Bytes { file, len, buffer: [0; BUFFER_BYTES], start: 0, filled: 0, at: None, stop };
    let animated = match extension {
        "gif" => gif(&mut bytes),
        "webp" => webp(&mut bytes),
        _ => return Ok(None),
    };
    match animated {
        Ok(animated) => Ok(animated),
        Err(Not::Image) => Ok(None),
        Err(Not::Read(unread)) => Err(unread),
    }
}

/// The file's bytes through one buffer, by their offset.
struct Bytes<'f, R> {
    file: &'f mut R,
    len: u64,
    buffer: [u8; BUFFER_BYTES],
    /// Where in the file the buffer's bytes are from.
    start: u64,
    filled: usize,
    /// Where the file's own position is, once known.
    at: Option<u64>,
    stop: &'f dyn Fn() -> bool,
}

impl<R: Read + Seek> Bytes<'_, R> {
    /// `N` bytes from `offset`, which lie within the file.
    fn take<const N: usize>(&mut self, offset: u64) -> Result<[u8; N], Not> {
        if offset + N as u64 > self.len {
            return Err(Not::Image);
        }
        if offset < self.start || offset + N as u64 > self.start + self.filled as u64 {
            self.fill(offset, N)?;
        }
        let from = (offset - self.start) as usize;
        let mut taken = [0; N];
        taken.copy_from_slice(&self.buffer[from..from + N]);
        Ok(taken)
    }

    fn byte(&mut self, offset: u64) -> Result<u8, Not> {
        Ok(self.take::<1>(offset)?[0])
    }

    fn u16(&mut self, offset: u64) -> Result<u16, Not> {
        Ok(u16::from_le_bytes(self.take(offset)?))
    }

    fn u32(&mut self, offset: u64) -> Result<u32, Not> {
        Ok(u32::from_le_bytes(self.take(offset)?))
    }

    /// Four bytes as the application compares them: decoded as ASCII, which
    /// drops each byte's highest bit.
    fn name(&mut self, offset: u64) -> Result<[u8; 4], Not> {
        Ok(self.take::<4>(offset)?.map(|byte| byte & 0x7f))
    }

    /// Reads from `offset` until at least `least` bytes are there.
    fn fill(&mut self, offset: u64, least: usize) -> Result<(), Not> {
        if self.at != Some(offset) {
            self.file.seek(SeekFrom::Start(offset)).map_err(Unread::Failed)?;
        }
        (self.start, self.filled) = (offset, 0);
        while self.filled < least {
            if (self.stop)() {
                return Err(Unread::Stopped.into());
            }
            match self.file.read(&mut self.buffer[self.filled..]) {
                // Shorter than when it was opened: whatever it is now, it was
                // not read whole.
                Ok(0) => return Err(Not::Image),
                Ok(n) => self.filled += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(Unread::Failed(e).into()),
            }
        }
        self.at = Some(offset + self.filled as u64);
        Ok(())
    }
}

/// Whether `length` bytes from `start` begin a WebP image payload of `kind`.
fn webp_payload<R: Read + Seek>(bytes: &mut Bytes<'_, R>, start: u64, length: u64, kind: [u8; 4]) -> Result<bool, Not> {
    if &kind == b"VP8L" {
        return Ok(length > 5 && bytes.byte(start)? == 0x2f);
    }
    if &kind != b"VP8 " || length < 11 {
        return Ok(false);
    }
    let head: [u8; 6] = bytes.take(start)?;
    if head[0] & 1 != 0 || head[3..] != [0x9d, 0x01, 0x2a] {
        return Ok(false);
    }
    let first = u64::from(u32::from_le_bytes([head[0], head[1], head[2], 0]) >> 5);
    Ok(first > 0 && first <= length - 10)
}

fn webp<R: Read + Seek>(bytes: &mut Bytes<'_, R>) -> Result<Option<bool>, Not> {
    if bytes.len < 20 || &bytes.name(0)? != b"RIFF" || &bytes.name(8)? != b"WEBP" {
        return Err(Not::Image);
    }
    let end = u64::from(bytes.u32(4)?) + 8;
    if end != bytes.len {
        return Err(Not::Image);
    }
    let (mut frames, mut still) = (0u64, false);
    let mut offset = 12;
    while offset < end {
        if offset + 8 > end {
            return Err(Not::Image);
        }
        let length = u64::from(bytes.u32(offset + 4)?);
        let next = offset + 8 + length + length % 2;
        if next > end {
            return Err(Not::Image);
        }
        let kind = bytes.name(offset)?;
        if &kind == b"VP8 " || &kind == b"VP8L" {
            if !webp_payload(bytes, offset + 8, length, kind)? {
                return Err(Not::Image);
            }
            still = true;
        }
        if &kind == b"ANMF" {
            if length < 24 {
                return Err(Not::Image);
            }
            let frame_end = offset + 8 + length;
            let mut frame = offset + 8 + 16;
            let mut frame_kind = bytes.name(frame)?;
            let mut frame_length = u64::from(bytes.u32(frame + 4)?);
            if &frame_kind == b"ALPH" {
                frame += 8 + frame_length + frame_length % 2;
                if frame + 8 > frame_end {
                    return Err(Not::Image);
                }
                frame_kind = bytes.name(frame)?;
                frame_length = u64::from(bytes.u32(frame + 4)?);
            }
            if frame + 8 + frame_length > frame_end || !webp_payload(bytes, frame + 8, frame_length, frame_kind)? {
                return Err(Not::Image);
            }
            frames += 1;
        }
        offset = next;
    }
    Ok(match (frames, still) {
        (0, false) => None,
        (0, true) => Some(false),
        (frames, _) => Some(frames > 1),
    })
}

/// The bytes of a colour table whose size `packed` tells.
fn colours(packed: u8) -> u64 {
    3 << ((packed & 7) + 1)
}

fn gif<R: Read + Seek>(bytes: &mut Bytes<'_, R>) -> Result<Option<bool>, Not> {
    if bytes.len < 14 {
        return Err(Not::Image);
    }
    let signature = bytes.take::<6>(0)?.map(|byte| byte & 0x7f);
    if &signature != b"GIF87a" && &signature != b"GIF89a" {
        return Err(Not::Image);
    }
    if bytes.u16(6)? == 0 || bytes.u16(8)? == 0 {
        return Err(Not::Image);
    }
    let packed = bytes.byte(10)?;
    let global = packed & 0x80 != 0;
    let mut offset = 13 + if global { colours(packed) } else { 0 };
    let mut frames = 0u64;
    while offset < bytes.len {
        let marker = bytes.byte(offset)?;
        offset += 1;
        match marker {
            0x3b => {
                return if offset == bytes.len && frames > 0 { Ok(Some(frames > 1)) } else { Err(Not::Image) };
            }
            // The extension's label, whatever it is.
            0x21 => {
                bytes.byte(offset)?;
                offset += 1;
            }
            0x2c => {
                let descriptor: [u8; 9] = bytes.take(offset)?;
                if descriptor[4..6] == [0, 0] || descriptor[6..8] == [0, 0] {
                    return Err(Not::Image);
                }
                let packed = descriptor[8];
                let local = packed & 0x80 != 0;
                if !global && !local {
                    return Err(Not::Image);
                }
                offset += 9 + if local { colours(packed) } else { 0 };
                if !(2..=12).contains(&bytes.byte(offset)?) {
                    return Err(Not::Image);
                }
                offset += 1;
                frames += 1;
            }
            _ => return Err(Not::Image),
        }
        let mut data = false;
        loop {
            let length = u64::from(bytes.byte(offset)?);
            offset += 1;
            if length == 0 {
                break;
            }
            if offset + length > bytes.len {
                return Err(Not::Image);
            }
            data = true;
            offset += length;
        }
        if marker == 0x2c && !data {
            return Err(Not::Image);
        }
    }
    Err(Not::Image)
}
