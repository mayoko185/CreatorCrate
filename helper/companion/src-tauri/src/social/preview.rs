//! Small pictures of the files of a post.
//!
//! The decoders are those of the operating system: Windows Imaging Component and gdk-pixbuf.
//! They get only files of a few common formats, and only if the decoded picture stays small
//! enough. A file without a preview can still be dragged, so nothing here says anything about
//! whether it is available.
//!
//! Nothing here downloads a file or counts as using one, so previews don't keep downloads
//! longer.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde::Serialize;
use tokio::sync::{Semaphore, SemaphorePermit};

use super::api::Asset;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(windows)]
use windows as system;

/// The longer side in pixels. The page shows half of that, which is sharp on dense screens.
pub const SIZE: u32 = 192;
/// Each worker may need the memory of one whole picture.
const WORKERS: usize = 2;
const MAX_FILE: u64 = 256 * 1024 * 1024;
const MAX_SIDE: u32 = 30_000;
/// 200 MB with 8 bits per channel.
const MAX_PIXELS: u64 = 50_000_000;

/// What a file is, as far as the page needs to know for a symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The only one with previews.
    Image,
    Video,
    Audio,
    Text,
    Archive,
    Other,
}

impl Kind {
    /// What the server says about the file. Its content decides later whether there is a preview.
    pub fn of(asset: &Asset) -> Self {
        let mime_type = asset.mime_type.to_ascii_lowercase();
        let extension = asset.extension.to_ascii_lowercase();
        match (mime_type.split('/').next(), extension.trim_start_matches('.')) {
            (Some("image"), _)
            | (_, "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff") => Self::Image,
            (Some("video"), _) => Self::Video,
            (Some("audio"), _) => Self::Audio,
            (_, "zip" | "7z" | "rar" | "tar" | "gz") => Self::Archive,
            (Some("text"), _) | (_, "txt" | "md" | "pdf") => Self::Text,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
    Gif,
    WebP,
    Bmp,
    Tiff,
}

impl Format {
    fn of(start: &[u8]) -> Option<Self> {
        match start {
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', ..] => Some(Self::Png),
            [0xFF, 0xD8, 0xFF, ..] => Some(Self::Jpeg),
            [b'G', b'I', b'F', b'8', ..] => Some(Self::Gif),
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(Self::WebP),
            [b'B', b'M', ..] => Some(Self::Bmp),
            [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => Some(Self::Tiff),
            _ => None,
        }
    }
}

/// There is no preview: another format, damaged, too large or without a decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoPreview;

/// Limits how many pictures are decoded at the same time, for all windows together.
pub struct Previews(Semaphore);

impl Default for Previews {
    fn default() -> Self {
        Self(Semaphore::new(WORKERS))
    }
}

impl Previews {
    /// Waits for a free worker, which is taken until the result is dropped.
    pub async fn worker(&self) -> Result<SemaphorePermit<'_>, NoPreview> {
        self.0.acquire().await.map_err(|_| NoPreview)
    }
}

/// The preview of `file` as a PNG image. Blocks while it decodes.
pub fn create(file: &Path) -> Result<Vec<u8>, NoPreview> {
    let mut file = File::open(file).map_err(|_| NoPreview)?;
    let metadata = file.metadata().map_err(|_| NoPreview)?;
    if !metadata.is_file() || metadata.len() > MAX_FILE {
        return Err(NoPreview);
    }
    let mut start = Vec::new();
    (&mut file).take(16).read_to_end(&mut start).map_err(|_| NoPreview)?;
    let format = Format::of(&start).ok_or(NoPreview)?;
    file.seek(SeekFrom::Start(0)).map_err(|_| NoPreview)?;
    system::create(file, format).ok_or(NoPreview)
}

/// The size of the preview of a picture of this size, or `None` if that is too large.
fn target_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let longer = width.max(height);
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || longer > MAX_SIDE || pixels > MAX_PIXELS {
        return None;
    }
    if longer <= SIZE {
        return Some((width, height));
    }
    let scale = |side: u32| (side * SIZE).div_ceil(longer).max(1);
    Some((scale(width), scale(height)))
}

#[cfg(test)]
pub mod tests {
    use std::fs;

    use super::*;
    use crate::social::media::tests::asset;
    use crate::test_dir::TempDir;

    /// 64 × 32 pixels, the left half red and the right half blue, with the note that it has to
    /// be turned clockwise.
    const TURNED: &[u8] = include_bytes!("preview/turned.jpg");

    /// An image of one colour, whose header says `size` while the data is that of `actual`.
    pub fn png_with(size: (u32, u32), actual: (u32, u32)) -> Vec<u8> {
        let mut rows = Vec::new();
        for _ in 0..actual.1 {
            rows.push(0);
            rows.extend([40, 120, 200, 255].repeat(actual.0 as usize));
        }
        // Deflate without compression.
        let mut data = vec![0x78, 0x01];
        let mut blocks = rows.chunks(0xFFFF).peekable();
        while let Some(block) = blocks.next() {
            data.push(u8::from(blocks.peek().is_none()));
            data.extend((block.len() as u16).to_le_bytes());
            data.extend((!(block.len() as u16)).to_le_bytes());
            data.extend(block);
        }
        let (a, b) = rows.iter().fold((1u32, 0u32), |(a, b), byte| {
            let a = (a + u32::from(*byte)) % 65521;
            (a, (b + a) % 65521)
        });
        data.extend((b << 16 | a).to_be_bytes());

        let mut header = Vec::new();
        header.extend(size.0.to_be_bytes());
        header.extend(size.1.to_be_bytes());
        header.extend([8, 6, 0, 0, 0]);
        let mut png = b"\x89PNG\r\n\x1A\n".to_vec();
        for (name, content) in [(b"IHDR", &header), (b"IDAT", &data), (b"IEND", &Vec::new())] {
            png.extend((content.len() as u32).to_be_bytes());
            let start = png.len();
            png.extend(name);
            png.extend(content);
            let checksum = png[start..].iter().fold(!0u32, |sum, byte| {
                (0..8).fold(sum ^ u32::from(*byte), |sum, _| {
                    if sum & 1 == 1 { sum >> 1 ^ 0xEDB8_8320 } else { sum >> 1 }
                })
            });
            png.extend((!checksum).to_be_bytes());
        }
        png
    }

    pub fn png(width: u32, height: u32) -> Vec<u8> {
        png_with((width, height), (width, height))
    }

    /// Width and height from the header of a PNG image.
    pub fn size_of(png: &[u8]) -> (u32, u32) {
        assert_eq!(Format::of(png), Some(Format::Png));
        let number = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        (number(16), number(20))
    }

    fn preview(dir: &TempDir, name: &str, content: &[u8]) -> Result<(u32, u32), NoPreview> {
        let file = dir.path().join(name);
        fs::write(&file, content).unwrap();
        create(&file).map(|png| size_of(&png))
    }

    #[test]
    fn pictures_become_small_and_keep_their_shape() {
        let dir = TempDir::new("preview-sizes");
        for ((width, height), expected) in [
            ((1000, 500), (192, 96)),
            ((300, 900), (64, 192)),
            ((20, 10), (20, 10)),
            ((2000, 1), (192, 1)),
        ] {
            let created = preview(&dir, "größe 猫.png", &png(width, height));
            assert_eq!(created, Ok(expected), "{width} × {height}");
        }
    }

    #[test]
    fn a_photo_is_turned_as_it_says() {
        let dir = TempDir::new("preview-turned");
        assert_eq!(preview(&dir, "a.jpg", TURNED), Ok((32, 64)));
        // The content decides, not the name.
        assert_eq!(preview(&dir, "a.png", TURNED), Ok((32, 64)));
    }

    #[test]
    fn whatever_cannot_be_decoded_safely_has_no_preview() {
        let dir = TempDir::new("preview-refused");
        let whole = png(100, 100);
        for (name, content) in [
            ("empty.png", &b""[..]),
            ("text.png", b"not an image at all"),
            ("header.png", &whole[..20]),
            ("damaged.jpg", &TURNED[..40]),
            ("wide.png", &png_with((MAX_SIDE + 1, 1), (1, 1))),
            ("bomb.png", &png_with((29_999, 29_999), (1, 1))),
            ("huge.png", &png_with((0x7FFF_FFFF, 0x7FFF_FFFF), (1, 1))),
            ("nothing.png", &png_with((0, 0), (1, 1))),
            ("drawing.svg", b"<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'/>"),
        ] {
            assert_eq!(preview(&dir, name, content), Err(NoPreview), "{name}");
        }
        assert_eq!(create(&dir.path().join("missing.png")), Err(NoPreview));
        assert_eq!(create(dir.path()), Err(NoPreview));
        // A sparse file, so this takes no space.
        let large = dir.path().join("large.png");
        fs::write(&large, &whole).unwrap();
        File::options().write(true).open(&large).unwrap().set_len(MAX_FILE + 1).unwrap();
        assert_eq!(create(&large), Err(NoPreview));
    }

    #[test]
    fn sizes_are_limited() {
        assert_eq!(target_size(10_000, 5_000), Some((192, 96)));
        assert_eq!(target_size(5_001, 10_000), None);
        assert_eq!(target_size(MAX_SIDE, 1), Some((192, 1)));
        assert_eq!(target_size(MAX_SIDE + 1, 1), None);
        assert_eq!(target_size(u32::MAX, u32::MAX), None);
        assert_eq!(target_size(0, 5), None);
    }

    #[test]
    fn the_kind_comes_from_the_server() {
        for (mime_type, extension, expected) in [
            ("image/png", ".png", Kind::Image),
            ("application/octet-stream", ".JPG", Kind::Image),
            ("image/vnd.adobe.photoshop", ".psd", Kind::Image),
            ("video/mp4", ".mp4", Kind::Video),
            ("audio/flac", ".flac", Kind::Audio),
            ("text/plain", ".txt", Kind::Text),
            ("application/pdf", ".pdf", Kind::Text),
            ("application/zip", ".zip", Kind::Archive),
            ("application/x-blender", ".blend", Kind::Other),
        ] {
            let asset = Asset {
                mime_type: mime_type.into(),
                extension: extension.into(),
                ..asset(1, "a", 1)
            };
            assert_eq!(Kind::of(&asset), expected, "{mime_type} {extension}");
        }
    }

    #[test]
    fn only_a_few_pictures_are_decoded_at_once() {
        let previews = Previews::default();
        tauri::async_runtime::block_on(async {
            let first = previews.worker().await.unwrap();
            let _second = previews.worker().await.unwrap();
            assert_eq!(previews.0.available_permits(), 0);
            drop(first);
            drop(previews.worker().await.unwrap());
        });
    }
}
