//! What a PNG says of itself before its image data, checked as its bytes pass
//! by. Nothing is decoded and nothing of the file is kept.
//!
//! A file is accepted exactly where the renderer that will use it can open it,
//! which reads its signature, its header and every chunk up to the image data.
//! So this is as lenient as that is, and not what the format asks for: no
//! checksum is compared, and a palette is looked at only where the image needs
//! one. A stricter check would take away Watermarks that are in use. What the
//! image data holds is the renderer's to find out, as it always was.

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
const HEADER_BYTES: usize = 13;
/// The longest a chunk may say it is.
const CHUNK_BYTES: u32 = i32::MAX as u32;
/// The longest side the renderer opens, and the most pixels (its
/// `limitInputPixels`).
const SIDE: u32 = 100_000_000;
const PIXELS: u64 = 0x3FFF * 0x3FFF;
const CHECKSUM_BYTES: u64 = 4;
/// The colour type of an image whose pixels are places in a palette, those of
/// one that may suggest a palette, and the longest palette.
const INDEXED: u8 = 3;
const COLOURED: [u8; 2] = [2, 6];
const PALETTE_BYTES: u32 = 3 * 256;
/// The optional chunks the renderer knows, which it refuses before the header,
/// where it passes over any other.
const KNOWN: [&[u8; 4]; 21] = [
    b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB", b"tEXt", b"zTXt", b"iTXt", b"bKGD", b"hIST", b"tRNS", b"pHYs", b"sPLT", b"tIME", b"eXIf", b"oFFs",
    b"pCAL", b"sCAL", b"cICP", b"mDCV", b"cLLI",
];

/// The file is no PNG the renderer opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Invalid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    Signature,
    /// A chunk's length and type.
    Chunk,
    /// The image header.
    Header,
    /// So many bytes that are not looked at.
    Skipped(u64),
    /// The image data begins: everything that is checked was.
    Data,
}

/// The check of one file, fed its bytes in order.
pub(super) struct Check {
    at: At,
    /// The bytes at hand of what is read whole.
    held: [u8; HEADER_BYTES],
    count: usize,
    size: Option<(u32, u32)>,
    colour: u8,
    /// Whether there was a sound palette.
    palette: bool,
}

impl Check {
    pub(super) fn new() -> Check {
        Check { at: At::Signature, held: [0; HEADER_BYTES], count: 0, size: None, colour: 0, palette: false }
    }

    /// Takes the next bytes of the file.
    pub(super) fn feed(&mut self, mut bytes: &[u8]) -> Result<(), Invalid> {
        while !bytes.is_empty() {
            let wanted = match self.at {
                At::Data => return Ok(()),
                At::Skipped(left) => {
                    let passed = left.min(bytes.len() as u64);
                    bytes = &bytes[passed as usize..];
                    self.at = if passed == left { At::Chunk } else { At::Skipped(left - passed) };
                    continue;
                }
                At::Signature | At::Chunk => 8,
                At::Header => HEADER_BYTES,
            };
            let (taken, rest) = bytes.split_at(bytes.len().min(wanted - self.count));
            self.held[self.count..self.count + taken.len()].copy_from_slice(taken);
            self.count += taken.len();
            bytes = rest;
            if self.count == wanted {
                self.count = 0;
                self.at = self.next()?;
            }
        }
        Ok(())
    }

    /// The image's width and height, once the whole file was fed.
    pub(super) fn finish(&self) -> Result<(u32, u32), Invalid> {
        self.size.filter(|_| self.at == At::Data).ok_or(Invalid)
    }

    fn number(&self, at: usize) -> u32 {
        u32::from_be_bytes([self.held[at], self.held[at + 1], self.held[at + 2], self.held[at + 3]])
    }

    /// What follows what was just read whole.
    fn next(&mut self) -> Result<At, Invalid> {
        match self.at {
            At::Signature => if self.held[..8] == SIGNATURE { Ok(At::Chunk) } else { Err(Invalid) },
            At::Chunk => self.chunk(),
            At::Header => self.header(),
            At::Skipped(_) | At::Data => Err(Invalid),
        }
    }

    fn chunk(&mut self) -> Result<At, Invalid> {
        let length = self.number(0);
        let name = [self.held[4], self.held[5], self.held[6], self.held[7]];
        // The third letter is small in no chunk there is.
        if length > CHUNK_BYTES || !name.iter().all(u8::is_ascii_alphabetic) || name[2].is_ascii_lowercase() {
            return Err(Invalid);
        }
        let optional = name[0].is_ascii_lowercase();
        match &name {
            b"IHDR" if self.size.is_none() && length as usize == HEADER_BYTES => return Ok(At::Header),
            _ if self.size.is_none() => if !optional || KNOWN.contains(&&name) { return Err(Invalid) },
            b"IDAT" => return if self.colour == INDEXED && !self.palette { Err(Invalid) } else { Ok(At::Data) },
            b"PLTE" => {
                let sound = length > 0 && length % 3 == 0 && length <= PALETTE_BYTES;
                let refused = if self.colour == INDEXED {
                    self.palette || !sound
                } else {
                    COLOURED.contains(&self.colour) && length == 0 && !self.palette
                };
                if refused {
                    return Err(Invalid);
                }
                self.palette |= sound;
            }
            // Another header, an end before any image data, or a chunk the
            // image needs and nobody knows.
            _ => if !optional { return Err(Invalid) },
        }
        Ok(At::Skipped(u64::from(length) + CHECKSUM_BYTES))
    }

    fn header(&mut self) -> Result<At, Invalid> {
        let (width, height) = (self.number(0), self.number(4));
        let [depth, colour, compression, filter, interlace] = [8, 9, 10, 11, 12].map(|at| self.held[at]);
        let depths: &[u8] = match colour {
            0 => &[1, 2, 4, 8, 16],
            INDEXED => &[1, 2, 4, 8],
            2 | 4 | 6 => &[8, 16],
            _ => &[],
        };
        let sound = depths.contains(&depth) && compression == 0 && filter == 0 && interlace <= 1;
        let sides = [width, height].iter().all(|side| (1..=SIDE).contains(side));
        if !sound || !sides || u64::from(width) * u64::from(height) > PIXELS {
            return Err(Invalid);
        }
        (self.size, self.colour) = (Some((width, height)), colour);
        Ok(At::Skipped(CHECKSUM_BYTES))
    }
}
