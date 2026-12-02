//! Archive qualification workload: ordered contained inputs become a ZIP or
//! CBZ container in a Rust-owned private stage, encoded by the fixed codec.
//!
//! This is the typed body behind the `archive` job of the job qualification
//! composition. Rust owns every step: it opens the inputs, decides entry order
//! and names, prepares one private input file, admits the codec, streams the
//! encoded output into a stage, has the closed stage validated, and removes
//! the workspace. The codec adapter only encodes the prepared entries in the
//! given order and lists or checks a closed archive; it never sees an input
//! root, an original path or the workspace, and publishes nothing.
//!
//! The prepared input file holds the entry bytes back to back, then a JSON
//! manifest `{"entries":[{"name","size"}]}`, then the manifest length as a
//! 4-byte big-endian integer. Entries are spooled one input at a time, so
//! sizes are known only after every input was opened; the trailer lets the
//! file be written strictly in order. Spooling reads each input once, in the
//! execution lane before codec admission, so a slow or blocked input never
//! holds the codec; it costs one private copy of the payload, which the
//! workspace bound accounts for. For a rendered archive the prepared entries
//! would be the rendered images, not copies.
//!
//! Ordinary completion requires a successful codec exit, the full output in a
//! finished stage, and an archive whose directory lists exactly the requested
//! entries, in order, with their sizes. `verify` (qualification only) also
//! decompresses every entry, compares its CRC-32 with one Rust computed from
//! the input, and checks the entry metadata the existing Archive writer sets.

use std::collections::HashMap;
use std::io::Write as _;

use serde_json::{Value, json};

use crate::codec::{Codec, Operation, Ran};
use crate::filesystem::workspace::{self, CHUNK_BYTES, Flow, FsError, Stage, Workspace};
use crate::jobs::Execution;
use crate::staging::Staging;

/// Entries per archive. The protocol frame limit bounds a request to fewer
/// in practice.
pub const MAX_ENTRIES: usize = 1000;
/// Qualification bound on the summed size of an archive's inputs.
pub const PAYLOAD_BYTES: u64 = 1 << 30;
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
const MAX_REPORT_BYTES: u64 = 2 << 20;
const PREPARED: &str = "prepared";
/// What the existing Archive writer gives every entry: deflate, mode
/// 0100664, and 1980-01-01T00:00:00Z in the Info-ZIP extended timestamp.
const DEFLATE: u64 = 8;
const ENTRY_MODE: u64 = 0o100_664;
const ENTRY_MTIME: i64 = 315_532_800;

/// Upper bound on the encoded size of `entries` entries holding `payload`
/// bytes. Deflate expands data it cannot compress by well under 1/2048 plus a
/// few bytes per entry; each entry adds at most a local header, a data
/// descriptor and a central directory record (under 4 KiB with names of at
/// most 1024 bytes), and the end records fit in 64 KiB.
pub fn output_limit(payload: u64, entries: usize) -> u64 {
    payload + payload / 2048 + entries as u64 * 4096 + (64 << 10)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Zip,
    /// A ZIP container with the comic book extension; encoded identically.
    Cbz,
}

impl Container {
    pub fn parse(format: &str) -> Result<Container, String> {
        match format {
            "zip" => Ok(Container::Zip),
            "cbz" => Ok(Container::Cbz),
            "7z" | "cb7" => Err(format!(
                "archive format \"{format}\" is not supported by native archive execution"
            )),
            other => Err(format!("unsupported archive format {other:?}")),
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Container::Zip => "zip",
            Container::Cbz => "cbz",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// Relative to the composition's input root.
    pub input: String,
    /// The entry's name inside the archive.
    pub name: String,
}

/// A validated `archive` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveJob {
    container: Container,
    entries: Vec<ArchiveEntry>,
    verify: bool,
}

impl ArchiveJob {
    /// Syntax checks only; inputs are opened in the execution lane. Entry
    /// names follow the relative-path rules, carry no drive prefix (which
    /// CreatorCrate's Archive reader refuses), and, compared ignoring case so
    /// the archive extracts safely on case-insensitive filesystems, neither
    /// repeat nor name a file that is also another entry's directory. Names
    /// are not Unicode-normalized here, for want of normalization tables; the
    /// completed-stage validation refuses names that are equal under NFC.
    pub fn new(
        container: Container,
        entries: Vec<ArchiveEntry>,
        verify: bool,
    ) -> Result<ArchiveJob, String> {
        if entries.is_empty() || entries.len() > MAX_ENTRIES {
            return Err(format!("an archive needs 1 to {MAX_ENTRIES} entries"));
        }
        let mut names = HashMap::new();
        for entry in &entries {
            workspace::relative_path(&entry.input).map_err(|e| format!("input: {e}"))?;
            workspace::relative_path(&entry.name).map_err(|e| format!("entry name: {e}"))?;
            if let [drive, b':', ..] = entry.name.as_bytes()
                && drive.is_ascii_alphabetic()
            {
                return Err(format!("entry name {:?} has a drive prefix", entry.name));
            }
            if let Some(other) = names.insert(entry.name.to_lowercase(), &entry.name) {
                return Err(format!(
                    "entry names {other:?} and {:?} collide ignoring case",
                    entry.name
                ));
            }
        }
        // Every name is known by now, so entry order cannot hide a conflict.
        for entry in &entries {
            let folded = entry.name.to_lowercase();
            for (end, _) in folded.match_indices('/') {
                if let Some(file) = names.get(&folded[..end]) {
                    return Err(format!(
                        "entry name {file:?} is also a directory of {:?}, ignoring case",
                        entry.name
                    ));
                }
            }
        }
        Ok(ArchiveJob {
            container,
            entries,
            verify,
        })
    }
}

/// What preparation established about each entry.
struct Prepared {
    stage: Stage,
    sizes: Vec<u64>,
    /// CRC-32 of each input, computed only for `verify`.
    crcs: Vec<u32>,
    payload: u64,
}

/// Runs an `archive` job. A stop is observed between input chunks, while
/// waiting for the codec, and by the codec supervision. The workspace is
/// removed after every handle in it is closed and the codec is reaped; a
/// cleanup failure is returned as an error, which settles the job as failed
/// even after a stop.
pub fn archive(
    staging: &Staging,
    codec: &Codec,
    request: &ArchiveJob,
    execution: &Execution,
) -> Result<(), String> {
    let workspace = staging.workspaces.create().map_err(|e| e.to_string())?;
    let outcome = archive_in(staging, codec, request, &workspace, execution);
    let used = workspace.used();
    match (outcome, workspace.remove()) {
        (Ok(()), Ok(())) => {
            let _ = writeln!(
                std::io::stderr(),
                "creatorcrate-native-worker: archive: {used} workspace bytes written; workspace removed"
            );
            Ok(())
        }
        (Err(e), Ok(())) => Err(e),
        (Ok(()), Err(cleanup)) => Err(format!("archive ended, but cleanup failed: {cleanup}")),
        (Err(e), Err(cleanup)) => Err(format!("{e}; cleanup failed: {cleanup}")),
    }
}

fn archive_in(
    staging: &Staging,
    codec: &Codec,
    request: &ArchiveJob,
    workspace: &Workspace,
    execution: &Execution,
) -> Result<(), String> {
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let Some(prepared) = prepare(staging, request, workspace, &mut buffer, execution)? else {
        return Ok(());
    };
    drop(buffer);
    let stopped = || execution.stop_requested();
    // Held until both codec runs have been reaped.
    let Some(_grant) = execution.codec_grant() else {
        return Ok(());
    };

    let total = 2 * prepared.payload;
    let limit = output_limit(prepared.payload, request.entries.len());
    let name = format!("archive.{}", request.container.extension());
    let mut writer = workspace.create_stage(&name, limit).map_err(fs)?;
    let input = workspace
        .open_stage(&prepared.stage)
        .map_err(fs)?
        .into_std();
    let mut encoded = 0u64;
    let ran = codec.run(
        Operation::ZipEncode,
        input,
        limit,
        &mut |chunk| {
            writer.write(chunk)?;
            encoded += chunk.len() as u64;
            // Encoded bytes stand in for input consumed, which only the codec
            // sees; capped so progress stays below its total until validated.
            execution.progress(
                prepared.payload + encoded.min(prepared.payload.saturating_sub(1)),
                total,
            );
            Ok(())
        },
        &stopped,
    )?;
    let Ran::Completed(encoding) = ran else {
        return Ok(());
    };
    let archive = writer.finish().map_err(fs)?;
    if execution.stop_requested() {
        return Ok(());
    }

    let operation = if request.verify {
        Operation::ZipVerify
    } else {
        Operation::ZipInspect
    };
    let mut report = Vec::new();
    let input = workspace.open_stage(&archive).map_err(fs)?.into_std();
    let ran = codec.run(
        operation,
        input,
        MAX_REPORT_BYTES,
        &mut |chunk| {
            report.extend_from_slice(chunk);
            Ok(())
        },
        &stopped,
    )?;
    let Ran::Completed(_) = ran else {
        return Ok(());
    };
    check_report(&report, request, &prepared)
        .map_err(|e| format!("archive validation failed: {e}"))?;
    execution.progress(total, total);
    let _ = writeln!(
        std::io::stderr(),
        "creatorcrate-native-worker: archive: {} entries, {} payload bytes prepared, {} archive bytes encoded and validated ({}), codec peak rss {}",
        request.entries.len(),
        prepared.payload,
        archive.len(),
        operation.name(),
        encoding
            .peak_rss_kib
            .map_or("unavailable".to_owned(), |kib| format!("{kib} kB")),
    );
    Ok(())
}

/// Spools every input, in request order, into the prepared input file and
/// appends the manifest. Returns `None` if a stop was observed.
fn prepare(
    staging: &Staging,
    request: &ArchiveJob,
    workspace: &Workspace,
    buffer: &mut [u8],
    execution: &Execution,
) -> Result<Option<Prepared>, String> {
    let mut writer = workspace
        .create_stage(PREPARED, PAYLOAD_BYTES + MAX_MANIFEST_BYTES + 4)
        .map_err(fs)?;
    let mut sizes = Vec::with_capacity(request.entries.len());
    let mut crcs = Vec::new();
    let mut payload = 0u64;
    for entry in &request.entries {
        let mut input = staging.inputs.open_regular_file(&entry.input).map_err(fs)?;
        let len = input.len();
        if len > staging.limits.input_bytes {
            return Err(format!(
                "input {} is {len} bytes, above the {}-byte limit",
                entry.input, staging.limits.input_bytes
            ));
        }
        if payload + len > PAYLOAD_BYTES {
            return Err(format!(
                "archive inputs exceed the {PAYLOAD_BYTES}-byte payload limit at {}",
                entry.input
            ));
        }
        let base = payload;
        payload += len;
        // The total grows as inputs are opened: their sizes are not known
        // before.
        let total = 2 * payload;
        let mut crc = Crc32::new();
        let mut done = 0u64;
        let streamed = workspace::stream(&mut input, &entry.input, len, buffer, |chunk| {
            writer.write(chunk)?;
            if request.verify {
                crc.update(chunk);
            }
            done += chunk.len() as u64;
            execution.progress(base + done, total);
            Ok(if execution.stop_requested() {
                Flow::Stop
            } else {
                Flow::Continue
            })
        })
        .map_err(fs)?;
        if streamed.stopped {
            return Ok(None);
        }
        if streamed.bytes != len {
            return Err(format!(
                "input {} ended after {} of the {len} bytes it had when opened",
                entry.input, streamed.bytes
            ));
        }
        sizes.push(len);
        if request.verify {
            crcs.push(crc.finish());
        }
        if execution.stop_requested() {
            return Ok(None);
        }
    }
    let manifest = json!({
        "entries": request
            .entries
            .iter()
            .zip(&sizes)
            .map(|(entry, size)| json!({ "name": entry.name, "size": size }))
            .collect::<Vec<_>>(),
    })
    .to_string();
    if manifest.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "the archive manifest exceeds {MAX_MANIFEST_BYTES} bytes"
        ));
    }
    writer.write(manifest.as_bytes()).map_err(fs)?;
    writer
        .write(&(manifest.len() as u32).to_be_bytes())
        .map_err(fs)?;
    let stage = writer.finish().map_err(fs)?;
    Ok(Some(Prepared {
        stage,
        sizes,
        crcs,
        payload,
    }))
}

/// Checks the validator's listing against what Rust prepared.
fn check_report(report: &[u8], request: &ArchiveJob, prepared: &Prepared) -> Result<(), String> {
    let report: Value =
        serde_json::from_slice(report).map_err(|e| format!("the report is not JSON: {e}"))?;
    let entries = report
        .get("entries")
        .and_then(Value::as_array)
        .ok_or("the report lists no entries")?;
    if entries.len() != request.entries.len() {
        return Err(format!(
            "the archive holds {} entries, not {}",
            entries.len(),
            request.entries.len()
        ));
    }
    for (index, (actual, expected)) in entries.iter().zip(&request.entries).enumerate() {
        let field = |name: &str| actual.get(name).and_then(Value::as_u64);
        let name = actual.get("name").and_then(Value::as_str);
        if name != Some(expected.name.as_str()) {
            return Err(format!(
                "entry {index} is {name:?}, not {:?}",
                expected.name
            ));
        }
        let size = prepared.sizes[index];
        if field("size") != Some(size) {
            return Err(format!(
                "entry {:?} holds {:?} bytes, not {size}",
                expected.name,
                field("size")
            ));
        }
        if request.verify {
            let crc = u64::from(prepared.crcs[index]);
            let checks = [
                ("crc32", field("crc32"), Some(crc)),
                ("method", field("method"), Some(DEFLATE)),
                ("mode", field("mode"), Some(ENTRY_MODE)),
            ];
            for (what, actual, expected_value) in checks {
                if actual != expected_value {
                    return Err(format!(
                        "entry {:?} has {what} {actual:?}, not {expected_value:?}",
                        expected.name
                    ));
                }
            }
            let mtime = actual.get("mtime").and_then(Value::as_i64);
            if mtime != Some(ENTRY_MTIME) {
                return Err(format!(
                    "entry {:?} has mtime {mtime:?}, not {ENTRY_MTIME}",
                    expected.name
                ));
            }
        }
    }
    Ok(())
}

fn fs(error: FsError) -> String {
    error.to_string()
}

/// CRC-32 (IEEE), the checksum ZIP stores per entry.
struct Crc32(u32);

impl Crc32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut n = 0;
        while n < 256 {
            let mut c = n as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            table[n] = c;
            n += 1;
        }
        table
    };

    fn new() -> Crc32 {
        Crc32(!0)
    }

    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = Self::TABLE[((self.0 ^ u32::from(byte)) & 0xff) as usize] ^ (self.0 >> 8);
        }
    }

    fn finish(&self) -> u32 {
        !self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::tests::script;
    use crate::jobs::{Engine, JobState, Limits as EngineLimits, Snapshot, Work};
    use crate::staging::tests::{Roots, pattern};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(20);

    fn engine() -> Arc<Engine> {
        Arc::new(Engine::new(EngineLimits::QUALIFICATION).unwrap())
    }

    fn write(roots: &Roots, name: &str, bytes: &[u8]) {
        let path = roots.scratch.path.join("in").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = Crc32::new();
        crc.update(bytes);
        crc.finish()
    }

    /// The listing the real validator would give for `entries`.
    fn report(entries: &[(&str, &[u8])]) -> String {
        json!({
            "entries": entries.iter().map(|(name, bytes)| json!({
                "name": name, "size": bytes.len(), "crc32": crc(bytes),
                "method": DEFLATE, "mode": ENTRY_MODE, "mtime": ENTRY_MTIME,
            })).collect::<Vec<_>>(),
        })
        .to_string()
    }

    /// Single-quotes `text` for the shell.
    fn quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    /// A stand-in codec: `zip_encode` runs `encode`, then copies the prepared
    /// input to its output and to `copy`; the listing operations print
    /// `listing`.
    fn codec(encode: &str, copy: &Path, listing: &str) -> Arc<Codec> {
        Arc::new(script(
            &format!(
                "case \"$1\" in zip_encode) {encode}; tee {} ;; zip_inspect|zip_verify) printf '%s' {} ;; *) exit 64 ;; esac",
                quote(&copy.display().to_string()),
                quote(listing)
            ),
            Duration::from_secs(30),
        ))
    }

    fn job(roots: &Roots, codec: &Arc<Codec>, entries: &[(&str, &str)], verify: bool) -> Work {
        let entries = entries
            .iter()
            .map(|(input, name)| ArchiveEntry {
                input: (*input).into(),
                name: (*name).into(),
            })
            .collect();
        Work::Archive {
            staging: Arc::clone(&roots.staging),
            codec: Arc::clone(codec),
            request: ArchiveJob::new(Container::Cbz, entries, verify).unwrap(),
        }
    }

    fn settled(engine: &Engine, id: u64) -> Snapshot {
        assert!(engine.wait_settled(WAIT).settled());
        engine.status(id).unwrap()
    }

    fn failure(snapshot: Snapshot) -> String {
        match snapshot.state {
            JobState::Failed(message) => message,
            other => panic!("{other:?}"),
        }
    }

    fn workspaces(roots: &Roots) -> Vec<String> {
        roots.scratch.names("work")
    }

    fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !condition() {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    struct Pages {
        first: Vec<u8>,
        second: Vec<u8>,
    }

    fn page_bytes() -> Pages {
        Pages {
            first: pattern(2 * CHUNK_BYTES + 17),
            second: b"second page".to_vec(),
        }
    }

    fn pages(roots: &Roots) -> Pages {
        let pages = page_bytes();
        write(roots, "pages/b.jpg", &pages.first);
        write(roots, "pages/a.jpg", &pages.second);
        write(roots, "pages/empty.jpg", b"");
        pages
    }

    /// Request order, not input names, decides entry order.
    const ENTRIES: [(&str, &str); 3] = [
        ("pages/b.jpg", "001.jpg"),
        ("pages/empty.jpg", "002 empty.jpg"),
        ("pages/a.jpg", "nested/003.jpg"),
    ];

    fn correct_listing(pages: &Pages) -> String {
        report(&[
            ("001.jpg", &pages.first),
            ("002 empty.jpg", b""),
            ("nested/003.jpg", &pages.second),
        ])
    }

    #[test]
    fn inputs_are_prepared_in_order_encoded_validated_and_the_workspace_removed() {
        let roots = Roots::new();
        let pages = pages(&roots);
        let copy = roots.scratch.path.join("prepared-copy");
        let codec = codec("true", &copy, &correct_listing(&pages));
        let engine = engine();
        engine
            .submit(1, "p", job(&roots, &codec, &ENTRIES, true))
            .unwrap();
        engine
            .submit(2, "p", job(&roots, &codec, &ENTRIES, false))
            .unwrap();
        let done = settled(&engine, 1);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(done.kind, "archive");
        let payload = (pages.first.len() + pages.second.len()) as u64;
        assert_eq!(
            (done.progress.completed, done.progress.total),
            (2 * payload, 2 * payload)
        );
        assert_eq!(engine.status(2).unwrap().state, JobState::Succeeded);
        assert!(workspaces(&roots).is_empty());
        assert_eq!(engine.summary().codec, 0);

        // The prepared input: entry bytes in request order, the manifest,
        // its length.
        let prepared = std::fs::read(&copy).unwrap();
        let (data, trailer) = prepared.split_at(prepared.len() - 4);
        let manifest_len = u32::from_be_bytes(trailer.try_into().unwrap()) as usize;
        let (entries, manifest) = data.split_at(data.len() - manifest_len);
        assert_eq!(entries, [&pages.first[..], &pages.second[..]].concat());
        assert_eq!(
            serde_json::from_slice::<Value>(manifest).unwrap(),
            json!({ "entries": [
                { "name": "001.jpg", "size": pages.first.len() },
                { "name": "002 empty.jpg", "size": 0 },
                { "name": "nested/003.jpg", "size": pages.second.len() },
            ]})
        );
        // Inputs are only read.
        assert_eq!(
            std::fs::read(roots.scratch.path.join("in/pages/b.jpg")).unwrap(),
            pages.first
        );
    }

    #[test]
    fn a_listing_that_differs_from_the_request_fails_the_job() {
        let roots = Roots::new();
        let pages = pages(&roots);
        let copy = roots.scratch.path.join("copy");
        let correct = [
            ("001.jpg", &pages.first[..]),
            ("002 empty.jpg", &b""[..]),
            ("nested/003.jpg", &pages.second[..]),
        ];
        let mut corrupted = pages.second.clone();
        corrupted[0] ^= 1;
        let cases = [
            (report(&correct[..2]), true, "holds 2 entries, not 3"),
            (
                report(&[correct[1], correct[0], correct[2]]),
                false,
                "entry 0 is Some(\"002 empty.jpg\"), not \"001.jpg\"",
            ),
            (
                report(&[correct[0], correct[1], ("nested/003.jpg", &pages.first)]),
                false,
                "entry \"nested/003.jpg\" holds",
            ),
            (
                report(&[correct[0], correct[1], ("nested/003.jpg", &corrupted)]),
                true,
                "entry \"nested/003.jpg\" has crc32",
            ),
            ("not json".to_owned(), false, "the report is not JSON"),
            (
                report(&correct).replace("33204", "33188"),
                true,
                "has mode Some(33188), not Some(33204)",
            ),
            (
                report(&correct).replace("315532800", "315532801"),
                true,
                "has mtime Some(315532801)",
            ),
        ];
        let engine = engine();
        for (n, (listing, verify, expected)) in cases.iter().enumerate() {
            let codec = codec("true", &copy, listing);
            let id = engine
                .submit(n as u64, "p", job(&roots, &codec, &ENTRIES, *verify))
                .unwrap()
                .id;
            let message = failure(settled(&engine, id));
            assert!(
                message.starts_with("archive validation failed: ") && message.contains(expected),
                "{message}"
            );
            assert!(workspaces(&roots).is_empty());
        }
        // The CRC-mismatched listing without verify passes: CRC and metadata
        // checks are qualification checks.
        let codec = codec("true", &copy, &cases[3].0);
        let id = engine
            .submit(100, "p", job(&roots, &codec, &ENTRIES, false))
            .unwrap()
            .id;
        assert_eq!(settled(&engine, id).state, JobState::Succeeded);
    }

    #[test]
    fn codec_input_and_limit_failures_fail_the_job_without_residue() {
        let roots = Roots::with_limits(crate::staging::Limits {
            input_bytes: 4 << 20,
            ..crate::staging::Limits::QUALIFICATION
        });
        let _ = pages(&roots);
        write(&roots, "big.jpg", &vec![0u8; (4 << 20) + 1]);
        std::fs::create_dir(roots.scratch.path.join("in/dir")).unwrap();
        let copy = roots.scratch.path.join("copy");
        let failing = codec("echo 'encoder exploded' >&2; exit 3", &copy, "");
        let flooding = Arc::new(script("head -c 300000 /dev/zero", Duration::from_secs(30)));
        let fine = codec("true", &copy, &report(&[("x", b"second page")]));
        let engine = engine();
        let cases: [(Work, &str); 5] = [
            (
                job(&roots, &failing, &ENTRIES, false),
                "codec zip_encode: exited with status 3; stderr: encoder exploded",
            ),
            (
                job(&roots, &flooding, &[("pages/a.jpg", "a")], false),
                "codec zip_encode: output failed: read codec output: more than 69643 bytes",
            ),
            (
                job(
                    &roots,
                    &fine,
                    &[("pages/a.jpg", "x"), ("missing.jpg", "y")],
                    false,
                ),
                "open input missing.jpg: not found",
            ),
            (
                job(&roots, &fine, &[("dir", "x")], false),
                "not a regular file",
            ),
            (
                job(&roots, &fine, &[("big.jpg", "x")], false),
                "is 4194305 bytes, above the 4194304-byte limit",
            ),
        ];
        for (n, (work, expected)) in cases.into_iter().enumerate() {
            let id = engine.submit(n as u64, "p", work).unwrap().id;
            let message = failure(settled(&engine, id));
            assert!(message.contains(expected), "{message}");
            assert!(workspaces(&roots).is_empty(), "{message}");
            assert!(roots.staging.workspaces.residue().is_none());
        }
        assert_eq!(engine.summary().codec, 0);
    }

    /// A codec whose `zip_encode` waits for `release` to exist, so the test
    /// controls how long it holds the codec grant.
    fn held_codec(roots: &Roots, release: &Path) -> Arc<Codec> {
        codec(
            &format!(
                "while [ ! -e {} ]; do sleep 0.01; done",
                quote(&release.display().to_string())
            ),
            &roots.scratch.path.join("copy"),
            &correct_listing(&page_bytes()),
        )
    }

    #[test]
    fn one_job_uses_the_codec_while_another_prepares_waits_and_can_be_cancelled() {
        let roots = Roots::new();
        let _ = pages(&roots);
        let release: PathBuf = roots.scratch.path.join("release");
        let codec = held_codec(&roots, &release);
        let engine = engine();
        engine
            .submit(1, "a", job(&roots, &codec, &ENTRIES, true))
            .unwrap();
        wait_until("job 1 holds the codec", || engine.summary().codec == 1);
        engine
            .submit(2, "b", job(&roots, &codec, &ENTRIES, true))
            .unwrap();
        // Job 2 prepares its input beside job 1, then waits for the codec.
        wait_until("job 2 prepared", || {
            let job = engine.status(2).unwrap();
            job.progress.total > 0 && job.progress.completed == job.progress.total / 2
        });
        thread::sleep(Duration::from_millis(50));
        let summary = engine.summary();
        assert_eq!((summary.running, summary.codec), (2, 1));
        assert_eq!(workspaces(&roots).len(), 2);

        // Cancelling the waiter ends its wait; its workspace is removed and
        // job 1 keeps the codec.
        assert!(engine.cancel(2).unwrap().stop_requested);
        wait_until("job 2 cancelled", || {
            engine.status(2).unwrap().state == JobState::Cancelled
        });
        assert_eq!(workspaces(&roots).len(), 1);
        assert_eq!(engine.summary().codec, 1);

        std::fs::write(&release, b"").unwrap();
        assert_eq!(settled(&engine, 1).state, JobState::Succeeded);
        assert!(workspaces(&roots).is_empty());
    }

    #[test]
    fn cancelling_a_job_during_encoding_kills_the_codec_and_cleans_up() {
        let roots = Roots::new();
        let _ = pages(&roots);
        let codec = held_codec(&roots, &roots.scratch.path.join("never"));
        let engine = engine();
        engine
            .submit(1, "p", job(&roots, &codec, &ENTRIES, false))
            .unwrap();
        engine
            .submit(2, "p", job(&roots, &codec, &ENTRIES, false))
            .unwrap();
        wait_until("job 1 holds the codec", || engine.summary().codec == 1);
        thread::sleep(Duration::from_millis(50));
        assert!(engine.cancel(1).unwrap().stop_requested);
        wait_until("job 1 settled", || {
            engine.status(1).unwrap().state == JobState::Cancelled
        });
        // Project order: job 2 started only after job 1 settled, and now
        // holds the codec itself.
        wait_until("job 2 holds the codec", || engine.summary().codec == 1);
        assert_eq!(engine.status(2).unwrap().state, JobState::Running);
        engine.cancel(2).unwrap();
        assert_eq!(settled(&engine, 2).state, JobState::Cancelled);
        assert!(workspaces(&roots).is_empty());
        assert_eq!(engine.summary().codec, 0);
    }

    #[test]
    fn requests_are_validated_without_filesystem_access() {
        let entry = |input: &str, name: &str| ArchiveEntry {
            input: input.into(),
            name: name.into(),
        };
        assert!(ArchiveJob::new(Container::Zip, vec![entry("a", "b")], false).is_ok());
        for entries in [
            vec![],
            (0..=MAX_ENTRIES)
                .map(|n| entry("a", &n.to_string()))
                .collect(),
            vec![entry("../a", "a")],
            vec![entry("a", "")],
            vec![entry("a", "x/../y")],
            vec![entry("a", "ü.jpg"), entry("b", "Ü.JPG")],
        ] {
            assert!(ArchiveJob::new(Container::Zip, entries, false).is_err());
        }
        assert!(
            Container::parse("7z")
                .unwrap_err()
                .contains("not supported")
        );
        assert!(Container::parse("cb7").is_err());
        assert_eq!(Container::parse("cbz"), Ok(Container::Cbz));
        assert_eq!(output_limit(0, 1), 4096 + 65536);
    }

    #[test]
    fn entry_names_must_not_conflict_on_case_insensitive_or_reader_paths() {
        let request = |names: &[&str]| {
            let entries = names
                .iter()
                .map(|name| ArchiveEntry {
                    input: "a".into(),
                    name: (*name).into(),
                })
                .collect();
            ArchiveJob::new(Container::Cbz, entries, false)
        };
        for names in [
            &["a.jpg", "a.jpg"][..],
            &["Page.JPG", "page.jpg"],
            &["pages", "pages/001.jpg"],
            &["pages/001.jpg", "pages"],
            &["pages", "Pages/001.jpg"],
            &["Pages/001.jpg", "pages"],
            &["a/b/c/d.jpg", "a/B"],
            &["A/b", "x.jpg", "a/B/c/d.jpg"],
            &["a/b/c", "a/b/c/d/e.jpg"],
            &["ÄÖ/x.jpg", "äö"],
            &["C:/abs.jpg"],
            &["c:abs.jpg"],
            &["a:b.jpg"],
            &["z:"],
        ] {
            assert!(request(names).is_err(), "{names:?} was accepted");
        }
        for names in [
            &["a/b.jpg", "a/c.jpg", "a/b/c.jpg", "b/b/b.jpg"][..],
            &["page", "pages/001.jpg", "page.jpg/x"],
            &["ü/ä.jpg", "ü/ö.jpg", "日本/頁.jpg", "Ü-2/ä.jpg"],
            &["1:/x.jpg", "dir/C:/x.jpg", "ab:c.jpg"],
            // NFC "é" beside NFD "e" + U+0301: Rust admission does not
            // normalize; the completed-stage validation rejects the pair.
            &["caf\u{e9}.jpg", "cafe\u{301}.jpg"],
        ] {
            assert!(request(names).is_ok(), "{names:?} was rejected");
        }
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc(b""), 0);
    }
}
