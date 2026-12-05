//! Qualification-only adapters showing that native contained reads can feed
//! an HTTP byte response and an existing decoder. Neither is an operator
//! interface or a production transport; nothing in the application runs them.
//!
//! `range_read` opens one file beneath a root with the shared no-follow open,
//! writes `size <n>\n` to standard output, reads one request line from
//! standard input (`<offset> <len>` or `none`) and streams exactly that window
//! of the same opened file to standard output. The payload therefore never
//! passes through the control protocol, and the consumer never opens the
//! path. A full pipe blocks the write, which is the backpressure; a closed
//! pipe ends the read between chunks. The final line on standard error is
//! written only after the input has been dropped.
//!
//! `decoder_input` opens a ZIP/CBZ container the same way and hands it to the
//! existing codec adapter's `zip_verify` as its standard input, the accepted
//! codec input pattern.

use std::io::{self, Read, Write};
use std::path::Path;

use crate::codec::{Codec, Operation, Ran};
use crate::filesystem::workspace::{CHUNK_BYTES, ContainedRoot, Flow, classify};

/// Longest request line accepted: two decimal `u64`s and a space.
const REQUEST_LINE_BYTES: usize = 48;
/// Bound on a `zip_verify` listing, far above a representative comic.
const LISTING_BYTES: u64 = 4 * 1024 * 1024;

fn request_line(input: &mut impl Read) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while input.read(&mut byte)? == 1 && byte[0] != b'\n' {
        if line.len() == REQUEST_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "request line too long",
            ));
        }
        line.push(byte[0]);
    }
    String::from_utf8(line).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not UTF-8"))
}

pub fn range_read(
    root: &Path,
    path: &str,
    input: &mut impl Read,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    let file = match ContainedRoot::open_ambient(root)
        .map_err(|e| classify("open root", e))
        .and_then(|root| root.open_regular_file_nofollow(path))
    {
        Ok(file) => file,
        Err(e) => {
            writeln!(err, "range: {e} [{:?}]", e.kind)?;
            return Ok(1);
        }
    };
    writeln!(out, "size {}", file.len())?;
    out.flush()?;
    let request = request_line(input)?;
    let window = match request.split_once(' ') {
        _ if request == "none" => None,
        Some((offset, len)) => match (offset.parse::<u64>(), len.parse::<u64>()) {
            (Ok(offset), Ok(len)) => Some((offset, len)),
            _ => None,
        },
        None => None,
    };
    let Some((offset, len)) = window else {
        drop(file);
        writeln!(err, "range: no window sent ({request:?}); input released")?;
        return Ok(if request == "none" { 0 } else { 2 });
    };
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let mut sent = 0u64;
    let result = file.read_range(path, offset, len, &mut buffer, |chunk| {
        out.write_all(chunk)
            .map_err(|e| classify(format_args!("write response at byte {sent}"), e))?;
        sent += chunk.len() as u64;
        Ok(Flow::Continue)
    });
    let flushed = result.and_then(|_| out.flush().map_err(|e| classify("flush response", e)));
    drop(file);
    match flushed {
        Ok(()) => {
            writeln!(
                err,
                "range: sent {sent} bytes from byte {offset}; input released"
            )?;
            Ok(0)
        }
        Err(e) => {
            writeln!(
                err,
                "range: stopped after {sent} of {len} bytes: {e} [{:?}]; input released",
                e.kind
            )?;
            Ok(1)
        }
    }
}

pub fn decoder_input(
    root: &Path,
    path: &str,
    node: &Path,
    adapter: &Path,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    let codec = match Codec::node(node, adapter, Some(Codec::QUALIFICATION_DEADLINE)) {
        Ok(codec) => codec,
        Err(e) => {
            writeln!(err, "decoder: cannot use the codec: {e}")?;
            return Ok(2);
        }
    };
    let file = match ContainedRoot::open_ambient(root)
        .map_err(|e| classify("open root", e))
        .and_then(|root| root.open_regular_file_nofollow(path))
    {
        Ok(file) => file,
        Err(e) => {
            writeln!(err, "decoder: {e} [{:?}]", e.kind)?;
            return Ok(1);
        }
    };
    let mut listing = Vec::new();
    // The codec takes the descriptor as its standard input; `run` returns
    // only after the child has been reaped, so the input is released then.
    let ran = codec.run(
        Operation::ZipVerify,
        file.into_std(),
        LISTING_BYTES,
        &mut |chunk| {
            listing.extend_from_slice(chunk);
            Ok(())
        },
        &|| false,
    );
    match ran {
        Ok(Ran::Completed(_)) => {
            out.write_all(&listing)?;
            writeln!(
                err,
                "decoder: zip_verify completed; child reaped; input released"
            )?;
            Ok(0)
        }
        Ok(Ran::Stopped(_)) => {
            writeln!(err, "decoder: zip_verify stopped")?;
            Ok(1)
        }
        Err(e) => {
            writeln!(err, "decoder: {e}; child reaped; input released")?;
            Ok(1)
        }
    }
}
