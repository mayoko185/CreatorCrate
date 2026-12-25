//! Previews with gdk-pixbuf, which GTK already brings along.

use std::cell::Cell;
use std::fs::File;
use std::io::Read;
use std::rc::Rc;

use gtk::gdk_pixbuf::prelude::PixbufLoaderExt;
use gtk::gdk_pixbuf::{InterpType, Pixbuf, PixbufLoader};

use super::{Format, SIZE, target_size};

pub fn create(mut file: File, format: Format) -> Option<Vec<u8>> {
    let loader = PixbufLoader::with_mime_type(mime_type(format)).ok()?;
    let refused = Rc::new(Cell::new(false));
    let too_large = refused.clone();
    loader.connect_size_prepared(move |loader, width, height| {
        let size = u32::try_from(width).ok().zip(u32::try_from(height).ok());
        match size.and_then(|(width, height)| target_size(width, height)) {
            Some((width, height)) => loader.set_size(width as i32, height as i32),
            None => {
                too_large.set(true);
                // Makes loaders stop before they reserve memory for the picture.
                loader.set_size(0, 0);
            }
        }
    });
    let loaded = load(&loader, &mut file, &refused);
    // Required in any case, and fails if the picture is incomplete.
    let closed = loader.close().is_ok();
    if !loaded || !closed || refused.get() {
        return None;
    }
    let picture = loader.pixbuf()?;
    let picture = picture.apply_embedded_orientation().unwrap_or(picture);
    small(picture)?.save_to_bufferv("png", &[]).ok()
}

fn load(loader: &PixbufLoader, file: &mut File, refused: &Cell<bool>) -> bool {
    let mut piece = vec![0; 64 * 1024];
    loop {
        match file.read(&mut piece) {
            Ok(0) => return true,
            Ok(size) => {
                if loader.write(&piece[..size]).is_err() || refused.get() {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
}

/// Not every loader follows `set_size`.
fn small(picture: Pixbuf) -> Option<Pixbuf> {
    let (width, height) = (picture.width() as u32, picture.height() as u32);
    if width.max(height) <= SIZE {
        return Some(picture);
    }
    let (width, height) = target_size(width, height)?;
    picture.scale_simple(width as i32, height as i32, InterpType::Bilinear)
}

fn mime_type(format: Format) -> &'static str {
    match format {
        Format::Png => "image/png",
        Format::Jpeg => "image/jpeg",
        Format::Gif => "image/gif",
        Format::WebP => "image/webp",
        Format::Bmp => "image/bmp",
        Format::Tiff => "image/tiff",
    }
}
