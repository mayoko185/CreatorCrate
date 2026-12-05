//! Watermark rendering: ordered source images, each rendered with one
//! watermark by the fixed codec into a Rust-owned private stage.
//!
//! Two bodies use it. Production Watermark image staging
//! ([`production::stage_watermarks`]) stages the planned outputs of a
//! project inside a durable operation's private directory, with each output's
//! SHA-256 computed as its stage is written; the gated `watermark_create` job
//! ([`production::run_create`]) then publishes and registers them through the
//! shared generated-output execution (`crate::generated`). The
//! qualification workload ([`watermark`]) is the typed body behind the
//! `watermark` job of the job qualification composition, which keeps its
//! bounds and also decodes and checks every closed stage.
//!
//! Rust owns the batch: it opens every input, decides the order, prepares
//! each codec input privately, admits the codec once per rendition, streams
//! the encoded image into a stage, reports progress, and removes what it no
//! longer needs. The codec adapter runs the existing Watermark renderer on
//! exactly one prepared input per invocation, and the renderer checks the
//! format and size of what it returns; the adapter never sees a root, an
//! original path or a workspace, and publishes nothing.
//!
//! The rest of this documentation describes the qualification workload.
//!
//! Workspaces. A batch workspace holds the watermark as read from its input
//! and the prepared (trimmed) watermark the codec made from it, which every
//! rendition uses, as production prepares it once per batch. Each rendition
//! gets its own workspace holding its prepared input and its encoded output;
//! it is removed as soon as the output is validated, so private bytes do not
//! accumulate with batch length. At most the batch workspace and one rendition
//! workspace exist at a time; their stage limits bound the job's private bytes
//! (see `PRIVATE_BYTES`).
//!
//! A prepared input holds its parts back to back (the source image and the
//! prepared watermark for a rendition; the watermark alone for preparation),
//! then a JSON header naming the part sizes, the renderer options and the
//! rendition, then the header length as a 4-byte big-endian integer: the
//! layout of the Archive prepared input. Inputs are spooled in the execution
//! lane before codec admission, so a slow or blocked input never holds the
//! codec; that costs one private copy of each source and of the prepared
//! watermark per rendition.
//!
//! The codec grant is held from the start of a rendition through the
//! inspection of its output (two child lifetimes) and released before the
//! next source is spooled, so another job's codec work can run between
//! renditions and no input read ever holds the grant.
//!
//! Image bounds are qualification settings, not production limits. Rust
//! checks compressed sizes and the image signature before admission; the
//! adapter renders under production's decoder pixel limit, and the
//! inspection decodes the result within the qualification bounds, whose
//! geometry Rust checks.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::codec::{Codec, Operation, Ran, Report};
use crate::filesystem::workspace::{self, CHUNK_BYTES, Flow, FsError, InputFile, Stage, Workspace};
use crate::jobs::Execution;
use crate::staging::Staging;

/// Images per batch. The protocol frame limit bounds a request to fewer when
/// every image carries expectations.
pub const MAX_IMAGES: usize = 100;
/// Compressed size of one source image.
pub const SOURCE_BYTES: u64 = 64 << 20;
/// Compressed size of the watermark image.
pub const WATERMARK_BYTES: u64 = 16 << 20;
/// Decoded source bounds, enforced by the adapter on every decode (its
/// `SOURCE_PIXELS` and `SOURCE_SIDE` must match). 50 megapixels admits
/// current high-resolution camera and illustration output; every rendition
/// is at most as large as its oriented source.
pub const SOURCE_PIXELS: u64 = 50_000_000;
pub const SOURCE_SIDE: u64 = 16_384;
/// Decoded watermark bounds, likewise enforced by the adapter.
pub const WATERMARK_PIXELS: u64 = 16_777_216;
/// Encoded rendition: never larger in pixels than its source; 8 bytes per
/// pixel covers an incompressible 16-bit RGBA PNG.
pub const OUTPUT_BYTES: u64 = 8 * SOURCE_PIXELS + (16 << 20);
/// Encoded prepared watermark (PNG), on the same basis.
const PREPARED_WATERMARK_BYTES: u64 = 8 * WATERMARK_PIXELS + (1 << 20);
const MAX_HEADER_BYTES: u64 = 64 << 10;
const MAX_REPORT_BYTES: u64 = 4096;
/// Most private bytes one job can hold at once: the batch workspace and one
/// rendition workspace, each at its stage limits (about 736 MiB). Each of the
/// two is also within the per-workspace qualification bound.
const PRIVATE_BYTES: u64 = (WATERMARK_BYTES + MAX_HEADER_BYTES + 4)
    + PREPARED_WATERMARK_BYTES
    + (SOURCE_BYTES + PREPARED_WATERMARK_BYTES + MAX_HEADER_BYTES + 4)
    + OUTPUT_BYTES;
const _: () = assert!(PRIVATE_BYTES < crate::staging::Limits::QUALIFICATION.workspace_bytes);
const SIGNATURE_BYTES: usize = 12;

/// The renderer options a request may set, passed verbatim to the existing
/// renderer's own normalization; everything else takes the renderer's
/// default. Output category, naming, archive, source handling and scale map
/// options belong to production planning and are refused.
const OPTIONS: [&str; 11] = [
    "mode",
    "position",
    "opacity",
    "scale",
    "scaleBasis",
    "marginRatio",
    "quality",
    "trimWatermark",
    "watermarkBeforeResize",
    "webpLossless",
    "jpegBackground",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Webp,
}

impl Format {
    pub fn parse(format: &str) -> Result<Format, String> {
        match format {
            "png" => Ok(Format::Png),
            "jpeg" => Ok(Format::Jpeg),
            "webp" => Ok(Format::Webp),
            other => Err(format!("unsupported image format {other:?}")),
        }
    }

    /// The renderer's and the decoder's name for the format.
    fn name(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpeg => "jpeg",
            Format::Webp => "webp",
        }
    }
}

/// What a qualification run expects the decoded rendition to be, taken from
/// the existing renderer's output for the same input and options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expected {
    pub width: u64,
    pub height: u64,
    pub channels: u64,
    /// SHA-256 of the decoded pixels, lowercase hex.
    pub pixels: String,
    pub exif: bool,
    pub icc: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatermarkImage {
    /// Relative to the composition's input root.
    pub input: String,
    pub format: Format,
    /// Longest side of the rendition; `None` keeps the source size.
    pub max_dimension: Option<u64>,
    pub expect: Option<Expected>,
}

/// A validated `watermark` request.
#[derive(Clone, Debug, PartialEq)]
pub struct WatermarkJob {
    watermark: String,
    options: Map<String, Value>,
    images: Vec<WatermarkImage>,
}

impl WatermarkJob {
    /// Syntax, type and range checks only; inputs are opened in the
    /// execution lane and option semantics are the renderer's.
    pub fn new(
        watermark: String,
        options: Map<String, Value>,
        images: Vec<WatermarkImage>,
    ) -> Result<WatermarkJob, String> {
        workspace::relative_path(&watermark).map_err(|e| format!("watermark: {e}"))?;
        check_options(&options)?;
        if images.is_empty() || images.len() > MAX_IMAGES {
            return Err(format!("a watermark batch needs 1 to {MAX_IMAGES} images"));
        }
        // The renderer validates a watermark-before-resize rendition against
        // its maximum dimension and fails one without it, so the combination
        // is refused here rather than after a codec run. An image's
        // max_dimension is the only maximum the rendition gets: it is always
        // sent explicitly, so no mode default applies.
        let before_resize = options.get("watermarkBeforeResize") == Some(&Value::Bool(true));
        for image in &images {
            workspace::relative_path(&image.input).map_err(|e| format!("image input: {e}"))?;
            if image
                .max_dimension
                .is_some_and(|max| max == 0 || max > SOURCE_SIDE)
            {
                return Err(format!("max_dimension must be 1 to {SOURCE_SIDE}"));
            }
            if before_resize && image.max_dimension.is_none() {
                return Err(
                    "watermarkBeforeResize requires every image to have a max_dimension".into(),
                );
            }
            if let Some(expect) = &image.expect {
                let hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
                if expect.pixels.len() != 64 || !expect.pixels.chars().all(hex) {
                    return Err("expect.pixels must be a lowercase SHA-256 hex digest".into());
                }
            }
        }
        Ok(WatermarkJob {
            watermark,
            options,
            images,
        })
    }

    /// Parses the fields of a `watermark` job object.
    pub fn parse(job: &Map<String, Value>) -> Result<WatermarkJob, String> {
        let watermark = job
            .get("watermark")
            .and_then(Value::as_str)
            .ok_or("a \"watermark\" job requires a string \"watermark\" input")?;
        let options = match job.get("options") {
            None => Map::new(),
            Some(Value::Object(options)) => options.clone(),
            Some(_) => return Err("\"options\" must be an object".into()),
        };
        let Some(Value::Array(images)) = job.get("images") else {
            return Err("a \"watermark\" job requires an \"images\" array".into());
        };
        if images.len() > MAX_IMAGES {
            return Err(format!("a watermark batch needs 1 to {MAX_IMAGES} images"));
        }
        let images = images.iter().map(image).collect::<Result<_, _>>()?;
        WatermarkJob::new(watermark.to_owned(), options, images)
    }
}

fn image(value: &Value) -> Result<WatermarkImage, String> {
    let Value::Object(fields) = value else {
        return Err("each image must be an object".into());
    };
    if let Some(key) = fields
        .keys()
        .find(|key| !["input", "format", "max_dimension", "expect"].contains(&key.as_str()))
    {
        return Err(format!("unsupported image field {key:?}"));
    }
    let text = |name| fields.get(name).and_then(Value::as_str);
    let (Some(input), Some(format)) = (text("input"), text("format")) else {
        return Err("each image requires a string \"input\" and \"format\"".into());
    };
    let max_dimension = match fields.get("max_dimension") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .ok_or("max_dimension must be a positive integer or null")?,
        ),
    };
    let expect = match fields.get("expect") {
        None => None,
        Some(Value::Object(expect)) => {
            let count = |name: &str| {
                expect
                    .get(name)
                    .and_then(Value::as_u64)
                    .ok_or(format!("expect.{name} must be an integer"))
            };
            let flag = |name: &str| {
                expect
                    .get(name)
                    .and_then(Value::as_bool)
                    .ok_or(format!("expect.{name} must be a boolean"))
            };
            Some(Expected {
                width: count("width")?,
                height: count("height")?,
                channels: count("channels")?,
                pixels: expect
                    .get("pixels")
                    .and_then(Value::as_str)
                    .ok_or("expect.pixels must be a string")?
                    .to_owned(),
                exif: flag("exif")?,
                icc: flag("icc")?,
            })
        }
        Some(_) => return Err("\"expect\" must be an object".into()),
    };
    Ok(WatermarkImage {
        input: input.to_owned(),
        format: Format::parse(format)?,
        max_dimension,
        expect,
    })
}

/// Types and ranges of the supported renderer options.
fn check_options(options: &Map<String, Value>) -> Result<(), String> {
    let one_of =
        |value: &Value, allowed: &[&str]| value.as_str().is_some_and(|v| allowed.contains(&v));
    let within = |value: &Value, low: f64, high: f64, low_inclusive: bool| {
        value
            .as_f64()
            .is_some_and(|v| v <= high && (v > low || (low_inclusive && v == low)))
    };
    for (key, value) in options {
        let valid = match key.as_str() {
            "mode" => one_of(value, &["patreon", "social", "custom"]),
            "position" => one_of(value, &["br", "bl", "tr", "tl", "c"]),
            "opacity" => within(value, 0.0, 1.0, true),
            "scale" => within(value, 0.0, 4.0, false),
            "scaleBasis" => one_of(
                value,
                &[
                    "width", "height", "short", "long", "geo", "diagonal", "window",
                ],
            ),
            "marginRatio" => within(value, 0.0, 0.5, true),
            "quality" => value.as_u64().is_some_and(|q| (1..=100).contains(&q)),
            "trimWatermark" | "watermarkBeforeResize" | "webpLossless" => value.is_boolean(),
            "jpegBackground" => value.as_str().is_some_and(|v| {
                v.len() == 7 && v.starts_with('#') && v[1..].chars().all(|c| c.is_ascii_hexdigit())
            }),
            _ => {
                return Err(format!(
                    "unsupported watermark option {key:?}; supported: {}",
                    OPTIONS.join(", ")
                ));
            }
        };
        if !valid {
            return Err(format!("watermark option {key:?} has an unsupported value"));
        }
    }
    Ok(())
}

/// What a completed batch measured.
#[derive(Default)]
struct Tally {
    input_bytes: u64,
    output_bytes: u64,
    peak_private: u64,
    peak_render_rss_kib: u64,
}

/// Runs a `watermark` job. A stop is observed between input chunks, before
/// each rendition, while waiting for the codec, and by the codec supervision.
/// Every workspace is removed after its handles are closed and its codec runs
/// are reaped; a cleanup failure is returned as an error, which settles the
/// job as failed even after a stop.
pub fn watermark(
    staging: &Staging,
    codec: &Codec,
    request: &WatermarkJob,
    execution: &Execution,
) -> Result<(), String> {
    let started = Instant::now();
    execution.progress(0, 1 + request.images.len() as u64);
    let batch = staging.workspaces.create().map_err(fs)?;
    let mut tally = Tally::default();
    let outcome = batch_in(staging, codec, request, &batch, execution, &mut tally);
    let completed = matches!(outcome, Ok(true));
    with_cleanup(outcome, batch.remove())?;
    if completed {
        let _ = writeln!(
            std::io::stderr(),
            "creatorcrate-native-worker: watermark: {} images rendered and validated in {} ms; {} private input bytes, {} output bytes, peak {} private bytes, render codec peak rss {} kB; workspaces removed",
            request.images.len(),
            started.elapsed().as_millis(),
            tally.input_bytes,
            tally.output_bytes,
            tally.peak_private,
            tally.peak_render_rss_kib,
        );
    }
    Ok(())
}

/// Combines a body's outcome with its workspace removal; a cleanup failure
/// is always a failure.
fn with_cleanup<T>(outcome: Result<T, String>, cleanup: Result<(), FsError>) -> Result<T, String> {
    match (outcome, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(e), Ok(())) => Err(e),
        (Ok(_), Err(cleanup)) => Err(format!("watermark ended, but cleanup failed: {cleanup}")),
        (Err(e), Err(cleanup)) => Err(format!("{e}; cleanup failed: {cleanup}")),
    }
}

/// Returns whether every image was rendered and validated; `false` means a
/// stop was observed.
fn batch_in(
    staging: &Staging,
    codec: &Codec,
    request: &WatermarkJob,
    batch: &Workspace,
    execution: &Execution,
    tally: &mut Tally,
) -> Result<bool, String> {
    let total = 1 + request.images.len() as u64;
    let stopped = || execution.stop_requested();
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let header = json!({ "options": request.options });
    let watermark = open_input(staging, &request.watermark, WATERMARK_BYTES)?;
    let Some((source, header_bytes)) = prepare_input(
        batch,
        "watermark-input",
        vec![Part::File(watermark, &request.watermark)],
        header,
        MAX_HEADER_BYTES,
        &mut buffer,
        execution,
    )?
    else {
        return Ok(false);
    };
    let Some(grant) = execution.codec_grant() else {
        return Ok(false);
    };
    let mut writer = batch
        .create_stage("watermark.png", PREPARED_WATERMARK_BYTES)
        .map_err(fs)?;
    let ran = codec.run_expecting(
        Operation::WatermarkPrepare,
        header_bytes,
        batch.open_stage(&source).map_err(fs)?.into_std(),
        PREPARED_WATERMARK_BYTES,
        &mut |chunk| writer.write(chunk),
        &stopped,
    )?;
    drop(grant);
    let Ran::Completed(_) = ran else {
        return Ok(false);
    };
    let prepared = writer.finish().map_err(fs)?;
    if prepared.len() == 0 {
        return Err("watermark preparation produced no image".into());
    }
    if execution.stop_requested() {
        return Ok(false);
    }
    execution.progress(1, total);

    for (index, image) in request.images.iter().enumerate() {
        if execution.stop_requested() {
            return Ok(false);
        }
        let workspace = staging.workspaces.create().map_err(fs)?;
        let outcome = rendition(
            codec,
            request,
            image,
            (staging, batch, &prepared),
            &workspace,
            &mut buffer,
            execution,
        );
        let used = workspace.used();
        let rendered = with_cleanup(outcome, workspace.remove())?;
        let Some(rendered) = rendered else {
            return Ok(false);
        };
        tally.input_bytes += rendered.input_bytes;
        tally.output_bytes += rendered.output_bytes;
        tally.peak_private = tally.peak_private.max(batch.used() + used);
        tally.peak_render_rss_kib = tally
            .peak_render_rss_kib
            .max(rendered.render.peak_rss_kib.unwrap_or(0));
        execution.progress(2 + index as u64, total);
        let _ = writeln!(
            std::io::stderr(),
            "creatorcrate-native-worker: watermark: image {}/{} {}: {} {}x{} ch{}, {} input bytes prepared, {} output bytes, rendered in {} ms, render peak rss {}, pixels {}",
            index + 1,
            request.images.len(),
            image.input,
            image.format.name(),
            rendered.width,
            rendered.height,
            rendered.channels,
            rendered.input_bytes,
            rendered.output_bytes,
            rendered.render_ms,
            rendered
                .render
                .peak_rss_kib
                .map_or("unavailable".to_owned(), |kib| format!("{kib} kB")),
            rendered.pixels,
        );
    }
    Ok(true)
}

struct Rendition {
    input_bytes: u64,
    output_bytes: u64,
    width: u64,
    height: u64,
    channels: u64,
    pixels: String,
    render_ms: u128,
    render: Report,
}

/// Renders and validates one image inside its own workspace. Returns `None`
/// if a stop was observed.
fn rendition(
    codec: &Codec,
    request: &WatermarkJob,
    image: &WatermarkImage,
    (staging, batch, prepared): (&Staging, &Workspace, &Stage),
    workspace: &Workspace,
    buffer: &mut [u8],
    execution: &Execution,
) -> Result<Option<Rendition>, String> {
    let stopped = || execution.stop_requested();
    let header = json!({
        "options": request.options,
        "format": image.format.name(),
        "maxDimension": image.max_dimension,
    });
    let source = open_input(staging, &image.input, SOURCE_BYTES)?;
    let Some((input, header_bytes)) = prepare_input(
        workspace,
        "input",
        vec![
            Part::File(source, &image.input),
            Part::Stage(batch, prepared),
        ],
        header,
        MAX_HEADER_BYTES,
        buffer,
        execution,
    )?
    else {
        return Ok(None);
    };
    // Held until both codec runs of this rendition have been reaped.
    let Some(_grant) = execution.codec_grant() else {
        return Ok(None);
    };
    let started = Instant::now();
    let mut writer = workspace
        .create_stage(&format!("output.{}", image.format.name()), OUTPUT_BYTES)
        .map_err(fs)?;
    let ran = codec.run_expecting(
        Operation::WatermarkRender,
        header_bytes,
        workspace.open_stage(&input).map_err(fs)?.into_std(),
        OUTPUT_BYTES,
        &mut |chunk| writer.write(chunk),
        &stopped,
    )?;
    let Ran::Completed(render) = ran else {
        return Ok(None);
    };
    let output = writer.finish().map_err(fs)?;
    let render_ms = started.elapsed().as_millis();
    if execution.stop_requested() {
        return Ok(None);
    }

    let mut report = Vec::new();
    let ran = codec.run(
        Operation::ImageInspect,
        workspace.open_stage(&output).map_err(fs)?.into_std(),
        MAX_REPORT_BYTES,
        &mut |chunk| {
            report.extend_from_slice(chunk);
            Ok(())
        },
        &stopped,
    )?;
    let Ran::Completed(_) = ran else {
        return Ok(None);
    };
    let (width, height, channels, pixels) = check_report(&report, image, output.len())
        .map_err(|e| format!("watermark validation of {} failed: {e}", image.input))?;
    Ok(Some(Rendition {
        input_bytes: input.len(),
        output_bytes: output.len(),
        width,
        height,
        channels,
        pixels,
        render_ms,
        render,
    }))
}

/// One part of a prepared input.
enum Part<'a> {
    /// An opened input file, streamed from its start, and what it is.
    File(InputFile, &'a str),
    /// A completed stage of a workspace.
    Stage(&'a Workspace<'a>, &'a Stage),
}

/// Opens the qualification input `path` of at most `max` bytes. Its image
/// signature is checked before any byte is spooled or the codec admitted.
fn open_input(staging: &Staging, path: &str, max: u64) -> Result<InputFile, String> {
    let mut input = staging.inputs.open_regular_file(path).map_err(fs)?;
    let len = input.len();
    if len > max {
        return Err(format!(
            "input {path} is {len} bytes, above the {max}-byte limit"
        ));
    }
    if leading_type(&mut input, path)?.is_none() {
        return Err(format!("input {path} is not a PNG, JPEG or WebP image"));
    }
    Ok(input)
}

/// The image type the leading bytes of `input` announce; `input` is rewound.
fn leading_type(input: &mut InputFile, what: &str) -> Result<Option<Format>, String> {
    let mut head = [0u8; SIGNATURE_BYTES];
    let head_len = (input.len() as usize).min(SIGNATURE_BYTES);
    input
        .read_exact(&mut head[..head_len])
        .map_err(|e| workspace::classify(format_args!("read input {what}"), e))
        .map_err(fs)?;
    input
        .seek(SeekFrom::Start(0))
        .map_err(|e| workspace::classify(format_args!("rewind input {what}"), e))
        .map_err(fs)?;
    Ok(image_type(&head[..head_len]))
}

/// Writes `parts` back to back into the stage `name`, then `header` with the
/// part sizes added as `parts`, then the header length, which the codec is
/// told. The header may have at most `header_limit` bytes. Returns the stage
/// and the header length, or `None` if a stop was observed.
fn prepare_input(
    workspace: &Workspace,
    name: &str,
    parts: Vec<Part>,
    mut header: Value,
    header_limit: u64,
    buffer: &mut [u8],
    execution: &Execution,
) -> Result<Option<(Stage, u64)>, String> {
    let limit = parts
        .iter()
        .map(|part| match part {
            Part::File(input, _) => input.len(),
            Part::Stage(_, stage) => stage.len(),
        })
        .fold(header_limit.saturating_add(4), u64::saturating_add);
    let mut writer = workspace.create_stage(name, limit).map_err(fs)?;
    let mut sizes = Vec::with_capacity(parts.len());
    for part in parts {
        let (streamed, len, what) = match part {
            Part::File(mut input, what) => {
                let len = input.len();
                let streamed = workspace::stream(&mut input, what, len, buffer, |chunk| {
                    writer.write(chunk)?;
                    Ok(if execution.stop_requested() {
                        Flow::Stop
                    } else {
                        Flow::Continue
                    })
                })
                .map_err(fs)?;
                (streamed, len, what)
            }
            Part::Stage(owner, stage) => {
                let mut file = owner.open_stage(stage).map_err(fs)?;
                let streamed = workspace::stream(
                    &mut file,
                    "prepared watermark",
                    stage.len(),
                    buffer,
                    |chunk| {
                        writer.write(chunk)?;
                        Ok(Flow::Continue)
                    },
                )
                .map_err(fs)?;
                (streamed, stage.len(), "prepared watermark")
            }
        };
        if streamed.stopped {
            return Ok(None);
        }
        if streamed.bytes != len {
            return Err(format!(
                "{what} ended after {} of the {len} bytes it had when opened",
                streamed.bytes
            ));
        }
        sizes.push(len);
        if execution.stop_requested() {
            return Ok(None);
        }
    }
    header["parts"] = json!(sizes);
    let header = header.to_string();
    let header_bytes = u32::try_from(header.len())
        .ok()
        .filter(|bytes| u64::from(*bytes) <= header_limit)
        .ok_or_else(|| {
            format!(
                "the codec input header of {} bytes exceeds {}",
                header.len(),
                header_limit.min(u32::MAX.into())
            )
        })?;
    writer.write(header.as_bytes()).map_err(fs)?;
    writer.write(&header_bytes.to_be_bytes()).map_err(fs)?;
    let stage = writer.finish().map_err(fs)?;
    Ok(Some((stage, header_bytes.into())))
}

/// The image type a file's leading bytes announce, if it is one the
/// workload accepts. The decoder still decides whether the image is valid.
fn image_type(head: &[u8]) -> Option<Format> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some(Format::Webp)
    } else {
        None
    }
}

/// Checks the inspection of a closed rendition: the requested format, an
/// upright image within the bounds and the requested size, and, when the
/// request carries expectations, exactly the existing renderer's result.
/// Returns the decoded width, height, channels and pixel digest.
fn check_report(
    report: &[u8],
    image: &WatermarkImage,
    encoded: u64,
) -> Result<(u64, u64, u64, String), String> {
    let report: Value =
        serde_json::from_slice(report).map_err(|e| format!("the report is not JSON: {e}"))?;
    let count = |name: &str| {
        report
            .get(name)
            .and_then(Value::as_u64)
            .ok_or(format!("the report has no {name}"))
    };
    let flag = |name: &str| {
        report
            .get(name)
            .and_then(Value::as_bool)
            .ok_or(format!("the report has no {name}"))
    };
    let format = report.get("format").and_then(Value::as_str);
    if format != Some(image.format.name()) {
        return Err(format!(
            "the output is {format:?}, not {:?}",
            image.format.name()
        ));
    }
    let (width, height, channels) = (count("width")?, count("height")?, count("channels")?);
    if width == 0 || height == 0 || width > SOURCE_SIDE || height > SOURCE_SIDE {
        return Err(format!("the output is {width}x{height}"));
    }
    if width * height > SOURCE_PIXELS {
        return Err(format!("the output has more than {SOURCE_PIXELS} pixels"));
    }
    if let Some(max) = image.max_dimension
        && width.max(height) > max
    {
        return Err(format!(
            "the output is {width}x{height}, above max_dimension {max}"
        ));
    }
    match report.get("orientation") {
        None | Some(Value::Null) => {}
        Some(value) if value.as_u64() == Some(1) => {}
        Some(value) => return Err(format!("the output has EXIF orientation {value}")),
    }
    if encoded == 0 {
        return Err("the output is empty".into());
    }
    let pixels = report
        .get("pixels")
        .and_then(Value::as_str)
        .ok_or("the report has no pixels")?
        .to_owned();
    let (exif, icc) = (flag("exif")?, flag("icc")?);
    if let Some(expect) = &image.expect {
        let actual = Expected {
            width,
            height,
            channels,
            pixels: pixels.clone(),
            exif,
            icc,
        };
        if &actual != expect {
            return Err(format!(
                "the output differs from the existing renderer's: {actual:?}, expected {expect:?}"
            ));
        }
    }
    Ok((width, height, channels, pixels))
}

fn fs(error: FsError) -> String {
    error.to_string()
}

/// Production Watermark: the planned outputs of a project, rendered with the
/// current managed Watermark into the private directory of a durable
/// operation, then published or authorizedly replaced and registered
/// ([`production::run_create`], the gated `watermark_create` job).
pub mod production {
    use std::collections::HashMap;
    use std::io::ErrorKind;

    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    use super::{Format, Part, fs, leading_type, prepare_input};
    use crate::codec::{Codec, Operation, Ran};
    use crate::durable::{self, OperationDir};
    use crate::filesystem::directory::create_directories;
    use crate::filesystem::workspace::{
        self, CHUNK_BYTES, ContainedRoot, Flow, FsError, InputFile, Stage, Workspace,
    };
    use crate::generated::{self, Destination};
    use crate::jobs::Execution;
    use crate::recovery::job::{Composition, Project};

    /// One planned output, in plan order.
    #[derive(Clone, Debug, PartialEq)]
    pub struct WatermarkOutput {
        /// The source's path beneath the project directory.
        pub source: String,
        /// The destination beneath the project directory.
        pub path: String,
        /// The output format, as the existing planner names it; the
        /// renderer decides what it accepts.
        pub format: String,
        /// The output's longest side; `None` keeps the source size.
        pub max_dimension: Option<u64>,
        /// The generated output recorded at the destination, offered for
        /// replacement; without it the destination must be free.
        pub incumbent: Option<generated::Incumbent>,
        /// The output's registration context: opaque here.
        pub registration: Value,
    }

    /// The validated execution-time specification of Watermark image
    /// staging: `{ "scope": { "project_id", "directory", "archived" },
    /// "registration", "watermark", "options", "scale_map", "outputs": [{
    /// "source", "path", "format", "max_dimension", "incumbent"?,
    /// "registration" }] }`, built by Node.js with the existing Watermark
    /// planning, which decides every output, name and format and leaves out
    /// the outputs it skips. `watermark` is a path beneath the managed
    /// Watermark root; `options` are the raw renderer options and
    /// `scale_map` the managed scale map (or null for none), both normalized
    /// by the renderer itself. Rust checks syntax, safety and the outputs'
    /// own consistency; no qualification bound applies.
    #[derive(Debug, PartialEq)]
    pub struct WatermarkRequest {
        pub project: Project,
        /// The operation's registration context: opaque here.
        pub registration: Value,
        pub watermark: String,
        options: Value,
        scale_map: Value,
        pub outputs: Vec<WatermarkOutput>,
    }

    impl WatermarkRequest {
        /// Parses `bytes` for the job of project grant `grant`.
        pub fn parse(bytes: &[u8], grant: &str) -> Result<WatermarkRequest, String> {
            let value: Value = serde_json::from_slice(bytes)
                .map_err(|e| format!("the specification is not JSON: {e}"))?;
            let project = Project::parse(value.get("scope"))?;
            if project.grant() != grant {
                return Err(format!(
                    "the specification is for project {}, not the job's project {grant:?}",
                    project.id
                ));
            }
            if project.archived {
                return Err("archived projects cannot be processed".to_owned());
            }
            let object = |name: &str| match value.get(name) {
                Some(object @ Value::Object(_)) => Ok(object.clone()),
                _ => Err(format!("\"{name}\" must be an object")),
            };
            let registration = generated::registration_context(
                value.get("registration"),
                generated::MAX_OPERATION_CONTEXT_BYTES,
            )
            .map_err(|e| format!("\"registration\" {e}"))?;
            let options = object("options")?;
            let scale_map = match value.get("scale_map") {
                Some(map @ (Value::Object(_) | Value::Null)) => map.clone(),
                _ => return Err("\"scale_map\" must be an object or null".to_owned()),
            };
            let watermark = value
                .get("watermark")
                .and_then(Value::as_str)
                .ok_or("the specification requires a string \"watermark\"")?;
            workspace::relative_path(watermark).map_err(|e| format!("watermark: {e}"))?;
            let outputs = value
                .get("outputs")
                .and_then(Value::as_array)
                .ok_or("the specification requires an \"outputs\" array")?
                .iter()
                .enumerate()
                .map(|(index, output)| {
                    parse_output(output).map_err(|e| format!("outputs[{index}]: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            // Exact, as the existing planner compares destinations on the
            // Linux hosts the worker runs on.
            let mut destinations = HashMap::new();
            for (index, output) in outputs.iter().enumerate() {
                if let Some(other) = destinations.insert(output.path.as_str(), index) {
                    return Err(format!(
                        "outputs[{index}]: destination {:?} duplicates outputs[{other}]",
                        output.path
                    ));
                }
            }
            Ok(WatermarkRequest {
                project,
                registration,
                watermark: watermark.to_owned(),
                options,
                scale_map,
                outputs,
            })
        }

        /// The paths the request may affect: its destinations. Sources and
        /// the Watermark are only read.
        pub fn affected_paths(&self) -> usize {
            self.outputs.len()
        }
    }

    fn parse_output(output: &Value) -> Result<WatermarkOutput, String> {
        let text = |name: &str| {
            output
                .get(name)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("requires a string {name:?}"))
        };
        let source = text("source")?;
        workspace::relative_path(source).map_err(|e| format!("source: {e}"))?;
        // A destination is a path of the project that publication creates
        // and recovery records, so the shared relative-path rules apply.
        let path = text("path")?;
        workspace::relative_path(path).map_err(|e| format!("destination: {e}"))?;
        let format = text("format")?;
        if format.is_empty() {
            return Err("requires a non-empty \"format\"".to_owned());
        }
        let max_dimension = match output.get("max_dimension") {
            Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|max| *max > 0)
                    .ok_or("\"max_dimension\" must be a positive integer or null")?,
            ),
            None => return Err("requires \"max_dimension\"".to_owned()),
        };
        let generated::Publication {
            incumbent,
            registration,
        } = generated::Publication::parse(output)?;
        Ok(WatermarkOutput {
            source: source.to_owned(),
            path: path.to_owned(),
            format: format.to_owned(),
            max_dimension,
            incumbent,
            registration,
        })
    }

    /// A staged output and what its publication needs: its destination, the
    /// completed stage of exactly its rendered bytes and their SHA-256,
    /// computed as they were written. An output to a free destination is
    /// staged in the operation directory itself; one that replaces the
    /// authorized incumbent is staged in its own candidate workspace of the
    /// operation's area, which the shared replacement takes.
    pub struct StagedWatermark<'d> {
        pub path: String,
        pub stage: Stage,
        pub sha256: [u8; 32],
        pub candidate: Option<Workspace<'d>>,
    }

    /// What staging has written to the operation directory so far.
    struct Staged<'d> {
        outputs: Vec<StagedWatermark<'d>>,
        /// The output stage being written to the operation directory.
        unfinished: Option<String>,
    }

    /// Stages every output of `request`, in order, in the private directory
    /// of `dir`, whose operation was prepared under the project scope whose
    /// root `sources` is. `watermark` is the managed Watermark as the
    /// composition opened it, read as it is now: it must be a PNG, as Scan
    /// admits, and the renderer decides whether it is a valid image.
    /// `destinations` is each output's eligibility, as
    /// [`generated::eligibility`] established it before any rendering, which
    /// decides where the output is staged.
    ///
    /// One scratch workspace of the operation's area holds the Watermark's
    /// codec input, the Watermark prepared once for the batch and the codec
    /// input of the output being rendered, each discarded once used; it is
    /// removed before this returns. Each source is read without following a
    /// link at any component, as the existing Archive reads its sources, and
    /// is only read. A codec grant is requested only around each codec run,
    /// once its input is prepared. Each output's SHA-256 is computed while
    /// its stage is written, and the renderer's own check of its format and
    /// size is the only validation: nothing is decoded or read back.
    ///
    /// Returns `None` once a stop was observed, checked before each output
    /// and immediately before each codec run, which a stop also ends. On a
    /// stop or failure, every stage this wrote is removed, so the operation
    /// directory holds nothing of the batch; a removal failure is reported
    /// with the error. Otherwise every output is staged when this returns.
    pub fn stage_watermarks<'d>(
        sources: &ContainedRoot,
        watermark: InputFile,
        dir: &'d OperationDir<'_>,
        codec: &Codec,
        request: &WatermarkRequest,
        destinations: &[Destination],
        execution: &Execution,
    ) -> Result<Option<Vec<StagedWatermark<'d>>>, String> {
        if destinations.len() != request.outputs.len() {
            return Err(format!(
                "{} destinations were given for {} outputs",
                destinations.len(),
                request.outputs.len()
            ));
        }
        if request.outputs.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let scratch = dir.area().create().map_err(fs)?;
        let mut staged = Staged {
            outputs: Vec::with_capacity(request.outputs.len()),
            unfinished: None,
        };
        let outcome = stage_in(
            (sources, watermark, dir, &scratch),
            codec,
            request,
            destinations,
            execution,
            &mut staged,
        );
        let removed = scratch.remove();
        let (outcome, removed) = match (outcome, removed) {
            (Ok(true), Ok(())) => return Ok(Some(staged.outputs)),
            other => other,
        };
        let discarded = discard(dir, staged);
        let errors: Vec<String> = [
            outcome.err(),
            removed
                .err()
                .map(|e| format!("the scratch workspace was not removed: {e}")),
            discarded
                .err()
                .map(|e| format!("a private stage was not removed: {e}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if errors.is_empty() {
            Ok(None)
        } else {
            Err(errors.join("; "))
        }
    }

    /// Returns whether every output was staged; `false` once a stop was
    /// observed.
    fn stage_in<'d>(
        (sources, mut watermark, dir, scratch): (
            &ContainedRoot,
            InputFile,
            &'d OperationDir<'_>,
            &Workspace<'d>,
        ),
        codec: &Codec,
        request: &WatermarkRequest,
        destinations: &[Destination],
        execution: &Execution,
        staged: &mut Staged<'d>,
    ) -> Result<bool, String> {
        let total = 1 + request.outputs.len() as u64;
        execution.progress(0, total);
        let mut buffer = vec![0u8; CHUNK_BYTES];
        if leading_type(&mut watermark, "the managed Watermark")? != Some(Format::Png) {
            return Err("the managed Watermark is not a PNG image".to_owned());
        }
        let header = json!({ "options": request.options });
        let Some((input, header_bytes)) = prepare_input(
            scratch,
            "watermark-input",
            vec![Part::File(watermark, "the managed Watermark")],
            header,
            u64::MAX,
            &mut buffer,
            execution,
        )?
        else {
            return Ok(false);
        };
        let Some((prepared, _)) = run_to_stage(
            codec,
            (Operation::WatermarkPrepare, header_bytes),
            (scratch, &input),
            (scratch, "watermark.png"),
            execution,
        )?
        else {
            return Ok(false);
        };
        // Nonessential: whatever stays goes with the scratch workspace.
        let _ = scratch.discard(input);
        if prepared.len() == 0 {
            return Err("Watermark preparation produced no image".to_owned());
        }
        execution.progress(1, total);

        for (index, (output, destination)) in
            request.outputs.iter().zip(destinations).enumerate()
        {
            if execution.stop_requested() {
                return Ok(false);
            }
            let source = sources
                .open_regular_file_nofollow(&output.source)
                .map_err(fs)?;
            let header = json!({
                "options": request.options,
                "scaleMap": request.scale_map,
                "format": output.format,
                "maxDimension": output.max_dimension,
            });
            let Some((input, header_bytes)) = prepare_input(
                scratch,
                &format!("input-{index}"),
                vec![
                    Part::File(source, &output.source),
                    Part::Stage(scratch, &prepared),
                ],
                header,
                u64::MAX,
                &mut buffer,
                execution,
            )?
            else {
                return Ok(false);
            };
            let candidate = match destination {
                Destination::Free => None,
                Destination::Incumbent => Some(dir.area().create().map_err(fs)?),
            };
            let name = format!("watermark-{index}");
            if candidate.is_none() {
                staged.unfinished = Some(name.clone());
            }
            let target: &Workspace<'_> = match &candidate {
                Some(candidate) => candidate,
                None => dir.workspace(),
            };
            let Some((stage, sha256)) = run_to_stage(
                codec,
                (Operation::WatermarkRender, header_bytes),
                (scratch, &input),
                (target, &name),
                execution,
            )?
            else {
                return Ok(false);
            };
            staged.unfinished = None;
            let empty = stage.len() == 0;
            staged.outputs.push(StagedWatermark {
                path: output.path.clone(),
                stage,
                sha256,
                candidate,
            });
            if empty {
                return Err(format!(
                    "the Watermark renderer returned no bytes for {}",
                    output.source
                ));
            }
            // Nonessential: whatever stays goes with the scratch workspace.
            let _ = scratch.discard(input);
            execution.progress(2 + index as u64, total);
        }
        Ok(true)
    }

    /// Runs `operation`, told the header length of its input, on the
    /// completed `input` under a codec grant, writing its output to the new
    /// stage `name` of `target` and hashing exactly the bytes written.
    /// `None` once a stop was observed; the incomplete stage stays for the
    /// caller to remove.
    fn run_to_stage(
        codec: &Codec,
        (operation, header_bytes): (Operation, u64),
        (owner, input): (&Workspace<'_>, &Stage),
        (target, name): (&Workspace<'_>, &str),
        execution: &Execution,
    ) -> Result<Option<(Stage, [u8; 32])>, String> {
        let stopped = || execution.stop_requested();
        let Some(_grant) = execution.codec_grant() else {
            return Ok(None);
        };
        let file = owner.open_stage(input).map_err(fs)?.into_std();
        let mut writer = target.create_stage(name, u64::MAX).map_err(fs)?;
        if stopped() {
            return Ok(None);
        }
        let mut hasher = Sha256::new();
        // A rendition has no bound of its own beyond the storage.
        let ran = codec.run_expecting(
            operation,
            header_bytes,
            file,
            u64::MAX,
            &mut |chunk| {
                writer.write(chunk)?;
                hasher.update(chunk);
                Ok(())
            },
            &stopped,
        )?;
        let Ran::Completed(_) = ran else {
            return Ok(None);
        };
        let stage = writer.finish().map_err(fs)?;
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&hasher.finalize());
        Ok(Some((stage, sha256)))
    }

    /// Removes what staging wrote to the operation directory, through its
    /// own handle: every completed output stage and the one being written.
    /// A candidate workspace is removed with everything in it.
    fn discard(dir: &OperationDir<'_>, staged: Staged<'_>) -> Result<(), FsError> {
        let mut first = None;
        for output in staged.outputs {
            let removed = match output.candidate {
                Some(candidate) => candidate.remove(),
                None => dir.workspace().discard(output.stage),
            };
            if let Err(error) = removed {
                first.get_or_insert(error);
            }
        }
        if let Some(name) = staged.unfinished {
            match dir.workspace().dir().remove_file(&name) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => {
                    first.get_or_insert(workspace::classify(
                        format_args!("remove stage {name}"),
                        e,
                    ));
                }
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// What a durable Watermark operation is called where it is recorded and
    /// reported.
    pub const CREATE: generated::Kind = generated::Kind {
        label: "Watermark",
        operation: "watermark_create",
        output: "image",
        outputs: "images",
    };

    /// Runs a `watermark_create` job of project grant `grant`: the planned
    /// Watermark outputs as one durable native operation
    /// ([`generated::create`]), settled as [`generated::settle`] settles it.
    ///
    /// The specification delivered at the gate ([`WatermarkRequest`]) is
    /// validated against the paths it declared. A specification whose every
    /// output the planner skipped has nothing to render, publish or register,
    /// so the job succeeds without a durable operation. Otherwise, inside the
    /// operation's private directory, the managed Watermark is opened and the
    /// batch's eligibility established before anything is rendered
    /// ([`generated::eligible`]): any missing or linked source, or a
    /// destination that is neither free nor the generated output the
    /// application authorized replacing, refuses the whole job before codec
    /// work or public change. Every output is then staged
    /// ([`stage_watermarks`]), each destination's missing directories
    /// created, and every output published or replaced, registered and
    /// cleaned up. Sources are only read.
    pub fn run_create(
        composition: &Composition,
        codec: &Codec,
        grant: &str,
        execution: &Execution,
    ) -> Result<(), String> {
        let specification = execution
            .specification()
            .ok_or("the job received no specification")?;
        let request = WatermarkRequest::parse(&specification.bytes, grant)?;
        let affected = request.affected_paths();
        if affected > specification.declared.paths {
            return Err(format!(
                "the specification affects {affected} paths, more than the {} it declared",
                specification.declared.paths
            ));
        }
        drop(specification);
        if request.outputs.is_empty() {
            return Ok(());
        }
        let scope = composition.project_scope(&request.project, generated::WORKSPACE_BYTES)?;
        let mut store = composition.store()?;
        let contexts: Vec<&Value> = request
            .outputs
            .iter()
            .map(|output| &output.registration)
            .collect();
        let result = generated::create(
            &mut store,
            &scope,
            &CREATE,
            &request.registration,
            &contexts,
            execution,
            |dir, decide| {
                stage_for_publication(composition, &scope, dir, codec, &request, execution, decide)
            },
        );
        generated::settle(execution, store, result)
    }

    /// Opens the managed Watermark, establishes the batch's eligibility,
    /// stages every output and creates each destination's missing
    /// directories. `None` once a stop was observed. Nothing public changes
    /// but the creation of empty directories; on a stop or failure after
    /// staging, every stage is discarded through [`discard`].
    fn stage_for_publication<'d>(
        composition: &Composition,
        scope: &durable::Scope,
        dir: &'d OperationDir<'_>,
        codec: &Codec,
        request: &WatermarkRequest,
        execution: &Execution,
        decide: &mut dyn FnMut() -> Flow,
    ) -> Result<Option<Vec<generated::Output<'d>>>, String> {
        let watermark = composition.open_watermark(&request.watermark)?;
        let outputs = &request.outputs;
        let Some(destinations) = generated::eligible(
            scope.root(),
            &CREATE,
            outputs.iter().map(|output| output.source.as_str()),
            outputs
                .iter()
                .map(|output| (output.path.as_str(), output.incumbent.as_ref())),
            execution,
        )?
        else {
            return Ok(None);
        };
        let Some(staged) =
            stage_watermarks(scope.root(), watermark, dir, codec, request, &destinations, execution)?
        else {
            return Ok(None);
        };
        let created = create_parents(scope.root(), request, decide);
        if created != Ok(true) || execution.stop_requested() {
            let staged = Staged {
                outputs: staged,
                unfinished: None,
            };
            let discarded =
                discard(dir, staged).map_err(|e| format!("a private stage was not removed: {e}"));
            return match (created, discarded) {
                (Err(error), Ok(())) => Err(error),
                (Err(error), Err(discard)) => Err(format!("{error}; {discard}")),
                (Ok(_), Err(discard)) => Err(discard),
                (Ok(_), Ok(())) => Ok(None),
            };
        }
        Ok(Some(
            staged
                .into_iter()
                .zip(destinations)
                .map(|(output, destination)| generated::Output {
                    path: output.path,
                    stage: output.stage,
                    sha256: output.sha256,
                    destination,
                    workspace: output.candidate,
                })
                .collect(),
        ))
    }

    /// Creates each destination's missing directories; `false` once `decide`
    /// stopped before a creation.
    fn create_parents(
        root: &ContainedRoot,
        request: &WatermarkRequest,
        decide: &mut dyn FnMut() -> Flow,
    ) -> Result<bool, String> {
        for output in &request.outputs {
            if let Some((parent, _)) = output.path.rsplit_once('/')
                && create_directories(root, parent, &mut *decide)
                    .map_err(|e| format!("image {:?}: {e}", output.path))?
                    .is_none()
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::codec::tests::script;
        use crate::durable::{self, OperationSpec};
        use crate::filesystem::workspace::tests::Scratch;
        use crate::archive::tests::{commit, gated_engine, operations, presented, waiting_token};
        use crate::jobs::{Attempt, Declared, Engine, JobState, Limits as EngineLimits, Registration, Snapshot, Work};
        use crate::persistence::records::{Effect, OperationId};
        use crate::persistence::tests::{GENERATION, database};
        use std::io::Read as _;
        use std::path::{Path, PathBuf};
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        const WAIT: Duration = Duration::from_secs(20);
        const EFFECTS_SQL: &str = include_str!("../schema/effects.sql");
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

        /// Project 7 (`7-p`) and the managed Watermark root beneath a
        /// projects root, a separate native workspace area, and the
        /// stand-in codec's call log and render copies beside them.
        struct Fixture {
            scratch: Scratch,
            composition: Arc<Composition>,
        }

        impl Fixture {
            fn new() -> Fixture {
                let scratch = Scratch::new();
                let projects = scratch.subdir("projects");
                std::fs::create_dir(projects.join("7-p")).unwrap();
                std::fs::create_dir(projects.join("watermarks")).unwrap();
                let native = scratch.subdir("native");
                let database = database(&scratch, "app.db", Some(EFFECTS_SQL));
                let composition =
                    Composition::open(&database, GENERATION, &projects, &native, "projects")
                        .unwrap();
                Fixture {
                    scratch,
                    composition: Arc::new(composition),
                }
            }

            fn path(&self, path: &str) -> PathBuf {
                self.scratch.path.join("projects").join(path)
            }

            fn write(&self, path: &str, bytes: &[u8]) {
                let path = self.path(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, bytes).unwrap();
            }

            fn calls(&self) -> Vec<String> {
                std::fs::read_to_string(self.scratch.path.join("calls"))
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_owned)
                    .collect()
            }

            /// A stand-in codec that logs each run's arguments:
            /// `watermark_prepare` returns its input, and `watermark_render`
            /// copies its input to `$f`, runs `render`, then returns `$f`.
            fn codec(&self, render: &str) -> Arc<Codec> {
                let quote = |path: &Path| format!("'{}'", path.display());
                let renders = self.scratch.subdir("renders");
                Arc::new(script(
                    &format!(
                        "echo \"$*\" >> {}; case \"$1\" in watermark_prepare) cat ;; watermark_render) f={}/$(ls {} | wc -l); cat > \"$f\"; {render}; cat \"$f\" ;; *) exit 64 ;; esac",
                        quote(&self.scratch.path.join("calls")),
                        quote(&renders),
                        quote(&renders),
                    ),
                    Duration::from_secs(30),
                ))
            }
        }

        /// Every file beneath `root`, by relative path, with its bytes.
        fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
            let mut found = Vec::new();
            let mut pending = vec![PathBuf::new()];
            while let Some(relative) = pending.pop() {
                for entry in std::fs::read_dir(root.join(&relative)).unwrap() {
                    let entry = entry.unwrap();
                    let path = relative.join(entry.file_name());
                    if entry.file_type().unwrap().is_dir() {
                        pending.push(path);
                    } else {
                        let bytes = std::fs::read(root.join(&path)).unwrap();
                        found.push((path.display().to_string(), bytes));
                    }
                }
            }
            found.sort();
            found
        }

        fn names(root: &Path) -> Vec<String> {
            tree(root).into_iter().map(|(name, _)| name).collect()
        }

        fn specification(watermark: &str, outputs: Value) -> Value {
            json!({
                "scope": { "project_id": 7, "directory": "7-p", "archived": false },
                "registration": { "operation": "watermark", "watermarkId": 3, "mode": "custom" },
                "watermark": watermark,
                "options": {
                    "position": "br", "marginPx": 4, "fixedWatermarkWidthPx": 120,
                    "allowOffCanvas": true, "containment": "shrink", "nudgeX": 3,
                    "windowAspect": 1.5, "outputCategorySlug": "wm",
                },
                "scale_map": { "300x200": 0.5, "default": 0.1 },
                "outputs": outputs,
            })
        }

        fn output(source: &str, path: &str, format: &str, max: Option<u64>) -> Value {
            json!({
                "source": source, "path": path, "format": format, "max_dimension": max,
                "registration": { "sourceAssetId": 1, "variant": "unresized" },
            })
        }

        /// One staged output as a test reads it back from its stage.
        #[derive(Debug)]
        struct Captured {
            path: String,
            bytes: Vec<u8>,
            sha256: [u8; 32],
            candidate: bool,
        }

        /// What a staging run left: its outcome and staged outputs, the
        /// native area while they existed, whether the preparation could
        /// then be abandoned, and the native area afterwards.
        #[derive(Debug, Default)]
        struct Ran {
            outcome: Option<Result<bool, String>>,
            outputs: Vec<Captured>,
            during: Vec<String>,
            abandoned: Option<Result<(), String>>,
            after: Vec<String>,
        }

        /// Stages `spec` for project 7 inside a prepared durable operation,
        /// each destination's eligibility established first, then removes
        /// what was staged and abandons the preparation. `cancel` runs on
        /// the test thread once the job is submitted.
        fn stage(
            fx: &Fixture,
            codec: &Arc<Codec>,
            spec: Value,
            cancel: impl FnOnce(&Engine, u64),
        ) -> (Snapshot, Ran) {
            let ran = Arc::new(Mutex::new(Ran::default()));
            let (composition, codec, out) =
                (Arc::clone(&fx.composition), Arc::clone(codec), Arc::clone(&ran));
            let native = fx.scratch.path.join("native");
            let body = Work::Test(Box::new(move |execution| {
                let request = WatermarkRequest::parse(spec.to_string().as_bytes(), "7")?;
                let scope = composition.project_scope(&request.project, u64::MAX)?;
                let mut store = composition.store()?;
                let id = store
                    .write(|w| w.random_operation_id())
                    .map_err(|e| e.to_string())?;
                let operation = OperationSpec {
                    id,
                    label: "Watermark".to_owned(),
                    registration_context: Some(request.registration.to_string()),
                };
                let (prepared, dir) = durable::prepare(&mut store, &scope, operation, u64::MAX)
                    .map_err(|e| e.to_string())?;
                let mut buffer = vec![0u8; CHUNK_BYTES];
                let destinations = request
                    .outputs
                    .iter()
                    .map(|output| {
                        generated::eligibility(
                            scope.root(),
                            &output.path,
                            output.incumbent.as_ref(),
                            &mut buffer,
                            &|| false,
                        )
                        .map(|destination| destination.unwrap())
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let watermark = composition.open_watermark(&request.watermark)?;
                let staged = stage_watermarks(
                    scope.root(),
                    watermark,
                    &dir,
                    &codec,
                    &request,
                    &destinations,
                    execution,
                );
                let mut out = out.lock().unwrap();
                out.during = names(&native);
                out.outcome = Some(staged.as_ref().map(Option::is_some).map_err(Clone::clone));
                for output in staged.ok().flatten().unwrap_or_default() {
                    let owner = output.candidate.as_ref().unwrap_or(dir.workspace());
                    let mut bytes = Vec::new();
                    owner
                        .open_stage(&output.stage)
                        .map_err(fs)?
                        .into_std()
                        .read_to_end(&mut bytes)
                        .map_err(|e| e.to_string())?;
                    out.outputs.push(Captured {
                        path: output.path,
                        bytes,
                        sha256: output.sha256,
                        candidate: output.candidate.is_some(),
                    });
                    match output.candidate {
                        Some(candidate) => candidate.remove().map_err(fs)?,
                        None => dir.workspace().discard(output.stage).map_err(fs)?,
                    }
                }
                out.abandoned = Some(prepared.abandon(dir).map_err(|e| e.to_string()));
                out.after = names(&native);
                Ok(())
            }));
            let engine = Arc::new(Engine::new(EngineLimits::QUALIFICATION).unwrap());
            let id = engine.submit(1, "7", body).unwrap().id;
            cancel(&engine, id);
            assert!(engine.wait_settled(WAIT).settled());
            assert_eq!(engine.summary().codec, 0);
            let snapshot = engine.status(id).unwrap();
            let ran = std::mem::take(&mut *ran.lock().unwrap());
            (snapshot, ran)
        }

        fn no_cancel(_: &Engine, _: u64) {}

        /// The parts and header of a prepared codec input.
        fn split(prepared: &[u8]) -> (Vec<&[u8]>, Value, usize) {
            let (data, trailer) = prepared.split_at(prepared.len() - 4);
            let len = u32::from_be_bytes(trailer.try_into().unwrap()) as usize;
            let (mut parts, header) = data.split_at(data.len() - len);
            let header: Value = serde_json::from_slice(header).unwrap();
            let mut split = Vec::new();
            for size in header["parts"].as_array().unwrap() {
                let (part, rest) = parts.split_at(size.as_u64().unwrap() as usize);
                split.push(part);
                parts = rest;
            }
            assert!(parts.is_empty());
            (split, header, len)
        }

        /// The outputs are staged in plan order with the Watermark prepared
        /// once: a free destination's in the operation directory itself,
        /// the authorized incumbent's replacement in its own candidate
        /// workspace, each with the digest of exactly its staged bytes; the
        /// scratch workspace is gone and nothing public changed. The current
        /// Watermark is used, with nothing compared with an earlier one.
        #[test]
        fn outputs_are_staged_in_order_with_their_digests_where_publication_takes_them() {
            let fx = Fixture::new();
            fx.write("watermarks/brand/logo.png", &[PNG, b" version 1"].concat());
            fx.write("7-p/pages/a.png", b"source a");
            // Production renders TIFF sources; the renderer, not Rust, decides.
            fx.write("7-p/pages/b.tif", b"II*\0 source b");
            fx.write("7-p/wm/b_wm.webp", b"the generated output recorded here");
            let before = tree(&fx.path("7-p"));
            let mut replaced = output("pages/b.tif", "wm/b_wm.webp", "webp", None);
            replaced["incumbent"] = json!({
                "sha256": hex(&Sha256::digest(b"the generated output recorded here")),
            });
            let spec = specification(
                "brand/logo.png",
                json!([
                    output("pages/a.png", "wm/a_wm.png", "png", None),
                    output("pages/a.png", "wm/a_lq_wm.jpeg", "jpeg", Some(1100)),
                    replaced,
                ]),
            );
            let codec = fx.codec("true");
            let (done, ran) = stage(&fx, &codec, spec.clone(), no_cancel);
            assert_eq!(done.state, JobState::Succeeded, "{done:?}");
            assert_eq!((done.progress.completed, done.progress.total), (4, 4));
            assert_eq!(ran.outcome, Some(Ok(true)));

            // One preparation, then one render per output, each told the
            // length of the header Rust wrote.
            let calls = fx.calls();
            assert_eq!(calls.len(), 4, "{calls:?}");
            assert!(calls[0].starts_with("watermark_prepare "));
            let mut sources = Vec::new();
            for ((captured, call), (expected, format, max)) in ran.outputs.iter().zip(&calls[1..]).zip([
                ("wm/a_wm.png", "png", Value::Null),
                ("wm/a_lq_wm.jpeg", "jpeg", json!(1100)),
                ("wm/b_wm.webp", "webp", Value::Null),
            ]) {
                assert_eq!(captured.path, expected);
                assert_eq!(captured.sha256[..], Sha256::digest(&captured.bytes)[..], "{expected}");
                let (parts, header, header_bytes) = split(&captured.bytes);
                assert_eq!(*call, format!("watermark_render {header_bytes}"));
                assert_eq!(header["options"], spec["options"]);
                assert_eq!(header["scaleMap"], spec["scale_map"]);
                assert_eq!((&header["format"], &header["maxDimension"]), (&json!(format), &max));
                // The prepared Watermark (the stand-in returns its input) is
                // the current Watermark framed for preparation.
                let (watermark, prepare_header, prepare_bytes) = split(parts[1]);
                assert_eq!(watermark, [&[PNG, b" version 1"].concat()[..]]);
                assert_eq!(prepare_header["options"], spec["options"]);
                assert_eq!(calls[0], format!("watermark_prepare {prepare_bytes}"));
                sources.push(parts[0].to_vec());
            }
            assert_eq!(sources, [b"source a".to_vec(), b"source a".to_vec(), b"II*\0 source b".to_vec()]);
            assert_eq!(
                ran.outputs.iter().map(|output| output.candidate).collect::<Vec<_>>(),
                [false, false, true]
            );

            // While staged: the operation directory holds its marker and
            // the two free outputs; one candidate workspace holds the
            // replacement; the scratch workspace and every codec input are
            // gone.
            let during: Vec<&str> = ran.during.iter().map(String::as_str).collect();
            assert_eq!(during.len(), 4, "{during:?}");
            let op = during[0].split('/').next().unwrap();
            assert!(op.starts_with("op-"), "{during:?}");
            assert_eq!(
                &during[..3],
                [
                    format!("{op}/.creatorcrate-operation"),
                    format!("{op}/watermark-0"),
                    format!("{op}/watermark-1"),
                ]
            );
            let candidate = during[3].strip_prefix(&format!("{op}/work-")).unwrap();
            assert!(candidate.ends_with("/watermark-2"), "{during:?}");
            assert_eq!(ran.abandoned, Some(Ok(())));
            assert!(ran.after.is_empty(), "{:?}", ran.after);
            assert_eq!(tree(&fx.path("7-p")), before);

            // Edited between operations, the Watermark is used as it is now.
            fx.write("watermarks/brand/logo.png", &[PNG, b" version 2, edited"].concat());
            let spec = specification(
                "brand/logo.png",
                json!([output("pages/a.png", "wm/a_wm.png", "png", None)]),
            );
            let (done, ran) = stage(&fx, &codec, spec, no_cancel);
            assert_eq!(done.state, JobState::Succeeded, "{done:?}");
            let (parts, _, _) = split(&ran.outputs[0].bytes);
            let (watermark, _, _) = split(parts[1]);
            assert_eq!(watermark, [&[PNG, b" version 2, edited"].concat()[..]]);
            assert!(ran.after.is_empty());
        }

        /// A failure or a stop leaves nothing of the batch private or public:
        /// every stage written to the operation directory is removed with
        /// the candidate and scratch workspaces, so the preparation can be
        /// abandoned at once.
        #[test]
        fn a_failure_or_stop_removes_every_stage_of_the_batch() {
            let fx = Fixture::new();
            fx.write("watermarks/logo.png", &[PNG, b" mark"].concat());
            fx.write("watermarks/not-png.png", b"GIF89a really a GIF");
            fx.write("7-p/a.png", b"source a");
            fx.write("7-p/b.png", b"source b FAIL");
            fx.write("7-p/c.png", b"source c HOLD");
            fx.write("7-p/old.png", b"recorded output");
            let before = tree(&fx.path("7-p"));
            let started = fx.scratch.path.join("started");
            let codec = fx.codec(&format!(
                "if grep -q FAIL \"$f\"; then echo render exploded >&2; exit 1; fi; if grep -q HOLD \"$f\"; then touch '{}'; while :; do sleep 0.01; done; fi",
                started.display()
            ));
            let mut replaced = output("a.png", "old.png", "png", None);
            replaced["incumbent"] = json!({ "sha256": hex(&Sha256::digest(b"recorded output")) });
            let free = |source: &str, path: &str| output(source, path, "png", None);
            let cases: [(&str, Value, Option<&str>); 4] = [
                (
                    "logo.png",
                    json!([free("a.png", "a_wm.png"), replaced.clone(), free("b.png", "b_wm.png")]),
                    Some("codec watermark_render: exited with status 1; stderr: render exploded"),
                ),
                (
                    "logo.png",
                    json!([free("a.png", "a_wm.png"), replaced, free("c.png", "c_wm.png")]),
                    None,
                ),
                (
                    "logo.png",
                    json!([free("a.png", "a_wm.png"), free("missing.png", "m_wm.png")]),
                    Some("open input missing.png: not found"),
                ),
                (
                    "not-png.png",
                    json!([free("a.png", "a_wm.png")]),
                    Some("the managed Watermark is not a PNG image"),
                ),
            ];
            for (watermark, outputs, failure) in cases {
                let _ = std::fs::remove_file(&started);
                let cancel = |engine: &Engine, id: u64| {
                    if failure.is_none() {
                        let deadline = Instant::now() + WAIT;
                        while !started.exists() {
                            assert!(Instant::now() < deadline, "the render never started");
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        assert!(engine.cancel(id).unwrap().stop_requested);
                    }
                };
                let (done, ran) = stage(&fx, &codec, specification(watermark, outputs), cancel);
                match failure {
                    Some(message) => {
                        let error = ran.outcome.clone().unwrap().unwrap_err();
                        assert!(error.contains(message), "{error}");
                    }
                    None => {
                        assert_eq!(ran.outcome, Some(Ok(false)));
                        assert_eq!(done.state, JobState::Cancelled);
                    }
                }
                // Only the operation's marker stayed, so it was abandoned.
                assert_eq!(ran.during.len(), 1, "{:?}", ran.during);
                assert!(ran.during[0].ends_with("/.creatorcrate-operation"));
                assert_eq!(ran.abandoned, Some(Ok(())));
                assert!(ran.after.is_empty(), "{:?}", ran.after);
                assert_eq!(tree(&fx.path("7-p")), before);
            }
            assert!(fx.calls().iter().all(|call| call.starts_with("watermark_")));
        }

        /// The composition opens only a regular file beneath the managed
        /// Watermark root, reached without following a link.
        #[test]
        fn the_managed_watermark_is_opened_only_as_a_contained_regular_file() {
            let fx = Fixture::new();
            fx.write("watermarks/brand/logo.png", b"current bytes");
            fx.write("7-p/a.png", b"a project file");
            std::os::unix::fs::symlink(
                fx.path("watermarks/brand/logo.png"),
                fx.path("watermarks/link.png"),
            )
            .unwrap();
            std::os::unix::fs::symlink(fx.path("watermarks/brand"), fx.path("watermarks/dir-link"))
                .unwrap();
            let mut bytes = Vec::new();
            fx.composition
                .open_watermark("brand/logo.png")
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            assert_eq!(bytes, b"current bytes");
            for path in [
                "missing.png",
                "brand",
                "link.png",
                "dir-link/logo.png",
                "../7-p/a.png",
                "/etc/passwd",
                "",
            ] {
                assert!(fx.composition.open_watermark(path).is_err(), "{path}");
            }
        }

        #[test]
        fn requests_are_validated_without_qualification_bounds() {
            let parse = |spec: &Value| WatermarkRequest::parse(spec.to_string().as_bytes(), "7");
            let many: Vec<Value> = (0..1500)
                .map(|n| output("a.tif", &format!("wm/{n}.webp"), "webp", Some(100_000)))
                .collect();
            let base = specification("brand/logo.png", json!(many));
            let request = parse(&base).unwrap();
            assert_eq!(request.affected_paths(), 1500);
            assert_eq!(request.outputs[0].max_dimension, Some(100_000));
            let mut none = specification("logo.png", json!([]));
            none["scale_map"] = Value::Null;
            assert!(parse(&none).unwrap().outputs.is_empty());
            let with = |pointer: &str, value: Value| {
                let mut spec = specification("logo.png", json!([output("a.png", "wm/a.png", "png", None)]));
                spec["outputs"][0]["incumbent"] = json!({ "sha256": hex(&Sha256::digest(b"x")) });
                *spec.pointer_mut(pointer).unwrap() = value;
                spec
            };
            assert!(parse(&with("/outputs/0/incumbent/sha256", json!(hex(&Sha256::digest(b"y"))))).is_ok());
            for (spec, message) in [
                (with("/scope/archived", json!(true)), "archived"),
                (with("/scope/project_id", json!(8)), "not the job's project"),
                (with("/registration", json!(null)), "\"registration\""),
                (with("/options", json!([])), "\"options\""),
                (with("/scale_map", json!([])), "\"scale_map\""),
                (with("/watermark", json!("../logo.png")), "watermark:"),
                (with("/outputs", json!({})), "\"outputs\""),
                (with("/outputs/0/source", json!("/srv/a.png")), "source:"),
                (with("/outputs/0/path", json!("../a.png")), "destination:"),
                (with("/outputs/0/format", json!("")), "\"format\""),
                (with("/outputs/0/max_dimension", json!(0)), "\"max_dimension\""),
                (with("/outputs/0/registration", json!("x")), "\"registration\""),
                (with("/outputs/0/incumbent", json!({ "sha256": "ABC" })), "\"incumbent\""),
                (with("/outputs/0/incumbent", json!(null)), "\"incumbent\""),
                (
                    with("/outputs/0/registration", json!({ "x": "y".repeat(generated::MAX_OUTPUT_CONTEXT_BYTES) })),
                    "exceeds 15360 bytes",
                ),
                (
                    with("/registration", json!({ "x": "y".repeat(generated::MAX_OPERATION_CONTEXT_BYTES) })),
                    "exceeds 65536 bytes",
                ),
                (
                    specification(
                        "logo.png",
                        json!([output("a.png", "wm/a.png", "png", None), output("b.png", "wm/a.png", "png", None)]),
                    ),
                    "duplicates outputs[0]",
                ),
            ] {
                let error = parse(&spec).unwrap_err();
                assert!(error.contains(message), "{error} ({message})");
            }
        }

        fn hex(bytes: &[u8]) -> String {
            bytes.iter().map(|byte| format!("{byte:02x}")).collect()
        }

        /// The real codec adapter, when `CREATORCRATE_CODEC_NODE` and
        /// `CREATORCRATE_CODEC_ADAPTER` name it: the existing renderer
        /// stages a watermark-before-resize output that composites before
        /// it shrinks (200x100 at most 100 wide, which failed before) and a
        /// scale-mapped full-size output, each digest over exactly the
        /// staged bytes, with no inspection run.
        #[test]
        fn the_real_codec_adapter_stages_watermarked_images() {
            let (Some(node), Some(adapter)) = (
                std::env::var_os("CREATORCRATE_CODEC_NODE"),
                std::env::var_os("CREATORCRATE_CODEC_ADAPTER"),
            ) else {
                eprintln!("skipped: CREATORCRATE_CODEC_NODE and CREATORCRATE_CODEC_ADAPTER are not set");
                return;
            };
            let codec = Arc::new(Codec::node(Path::new(&node), Path::new(&adapter), None).unwrap());
            let fx = Fixture::new();
            fx.write("watermarks/logo.png", &crate::archive::tests::png(40, 20));
            fx.write("7-p/wide.png", &crate::archive::tests::png(200, 100));
            fx.write("7-p/photo.png", &crate::archive::tests::png(30, 20));
            let before = tree(&fx.path("7-p"));
            let mut spec = specification(
                "logo.png",
                json!([
                    output("wide.png", "wm/wide_lq_wm.png", "png", Some(100)),
                    output("photo.png", "wm/photo_lq_wm.webp", "webp", Some(30)),
                ]),
            );
            spec["options"] = json!({ "watermarkBeforeResize": true, "position": "br", "opacity": 1 });
            spec["scale_map"] = json!({ "30x20": 0.9, "default": 0.5 });
            let (done, ran) = stage(&fx, &codec, spec, no_cancel);
            assert_eq!(done.state, JobState::Succeeded, "{done:?}");
            assert_eq!(ran.outcome, Some(Ok(true)));
            assert!(ran.outputs[0].bytes.starts_with(PNG));
            assert!(ran.outputs[1].bytes.starts_with(b"RIFF") && &ran.outputs[1].bytes[8..12] == b"WEBP");
            for output in &ran.outputs {
                assert_eq!(output.sha256[..], Sha256::digest(&output.bytes)[..]);
                eprintln!(
                    "real adapter: {}: {} bytes staged, sha256 {}",
                    output.path,
                    output.bytes.len(),
                    hex(&output.sha256)
                );
            }
            assert!(!fx.scratch.path.join("calls").exists());
            assert_eq!(ran.abandoned, Some(Ok(())));
            assert!(ran.after.is_empty());
            assert_eq!(tree(&fx.path("7-p")), before);
        }

        // Durable production Watermark.

        impl Fixture {
            fn database(&self) -> PathBuf {
                self.scratch.path.join("app.db")
            }

            fn native(&self) -> Vec<String> {
                names(&self.scratch.path.join("native"))
            }

            fn pending(&self) -> usize {
                let store = crate::persistence::Store::open_expecting(&self.database(), GENERATION)
                    .unwrap();
                store.pending(Some(7), "projects").unwrap().len()
            }

            /// Submits a `watermark_create` job and authorizes `spec` at its
            /// gate.
            fn submit_create(&self, engine: &Engine, codec: &Arc<Codec>, submission: u64, spec: &Value) -> u64 {
                let work = Work::WatermarkCreate {
                    composition: Arc::clone(&self.composition),
                    codec: Arc::clone(codec),
                    project: "7".to_owned(),
                };
                let id = engine.submit_gated(submission, "7", work).unwrap().id;
                let token = waiting_token(engine, id);
                let bytes = spec.to_string().into_bytes();
                let paths = spec["outputs"].as_array().unwrap().len();
                let declared = Declared { bytes: bytes.len(), paths };
                engine.proceed(id, &token, Some(declared), 0, &bytes, true).unwrap();
                id
            }

            /// Commits the round job `id` presents, as Node.js does.
            fn register(&self, engine: &Engine, id: u64) -> Registration {
                let (token, registration) = presented(engine, id);
                commit(&self.database(), &registration);
                engine
                    .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
                    .unwrap();
                registration
            }
        }

        fn settled(engine: &Engine, id: u64) -> Snapshot {
            assert!(engine.wait_settled(WAIT).settled());
            engine.status(id).unwrap()
        }

        fn outcome(snapshot: &Snapshot) -> Value {
            generated::summary(snapshot.result.as_ref().expect("a retained outcome"))
                .expect("a Watermark outcome")
        }

        fn states(outcome: &Value) -> Vec<(String, String)> {
            outcome["images"]
                .as_array()
                .unwrap()
                .iter()
                .map(|image| (image["path"].as_str().unwrap().to_owned(), image["state"].as_str().unwrap().to_owned()))
                .collect()
        }

        fn resolved() -> Vec<(String, Option<String>)> {
            vec![("settled".to_owned(), Some("resolved".to_owned()))]
        }

        /// One durable operation publishes a new image beneath a directory it
        /// creates and replaces the generated output the application recorded
        /// and authorized replacing. Each output's registration context
        /// carries its plan under `"plan"` with the published facts; once
        /// the round commits the captured incumbent is disposed of, the
        /// operation settles resolved, nothing private stays and the sources
        /// are unchanged.
        #[test]
        fn a_create_job_publishes_replaces_and_registers_watermarked_images() {
            let fx = Fixture::new();
            fx.write("watermarks/logo.png", &[PNG, b" mark"].concat());
            fx.write("7-p/pages/a.png", b"source a");
            fx.write("7-p/pages/b.tif", b"II*\0 source b");
            fx.write("7-p/wm/b_wm.webp", b"the generated output recorded here");
            let mut replaced = output("pages/b.tif", "wm/b_wm.webp", "webp", None);
            replaced["incumbent"] = json!({ "sha256": hex(&Sha256::digest(b"the generated output recorded here")) });
            let spec = specification(
                "logo.png",
                json!([output("pages/a.png", "wm/new/a_wm.png", "png", Some(1100)), replaced]),
            );
            let codec = fx.codec("true");
            let engine = gated_engine();
            let id = fx.submit_create(&engine, &codec, 1, &spec);

            let (token, registration) = presented(&engine, id);
            let operation = OperationId::parse(&registration.operation_id).unwrap();
            let store = crate::persistence::Store::open_expecting(&fx.database(), GENERATION).unwrap();
            let record = store.operation(&operation).unwrap().unwrap();
            let items = store.items(&operation).unwrap();
            store.close().unwrap();
            assert_eq!(record.label, "Watermark");
            assert_eq!(record.registration_context.as_deref().map(serde_json::from_str::<Value>).unwrap().unwrap(), spec["registration"]);
            let kinds: Vec<_> = items.iter().map(|item| (item.effect, item.path.as_str())).collect();
            assert_eq!(
                kinds,
                [(Effect::Publish, "wm/new/a_wm.png"), (Effect::Capture, "wm/b_wm.webp"), (Effect::Replace, "wm/b_wm.webp")]
            );
            assert_eq!(items[1].registration_context.as_deref(), Some(generated::SUPERSEDED));
            commit(&fx.database(), &registration);
            engine
                .registered(id, &token, &registration.operation_id, registration.round, Attempt::Committed)
                .unwrap();

            let done = settled(&engine, id);
            assert_eq!(done.state, JobState::Succeeded, "{done:?}");
            assert_eq!(done.kind, "watermark_create");
            let outcome = outcome(&done);
            assert_eq!((outcome["phase"].as_str(), outcome["registered"].as_bool()), (Some("settled"), Some(true)));
            assert_eq!(
                states(&outcome),
                [("wm/new/a_wm.png".into(), "published".into()), ("wm/b_wm.webp".into(), "replaced".into())]
            );
            for (item, index) in [(&items[0], 0), (&items[2], 1)] {
                let context: Value = serde_json::from_str(item.registration_context.as_deref().unwrap()).unwrap();
                let bytes = std::fs::read(fx.path(&format!("7-p/{}", item.path))).unwrap();
                assert_eq!(context["plan"], spec["outputs"][index]["registration"]);
                assert_eq!(context["sha256"], json!(hex(&Sha256::digest(&bytes))));
                assert_eq!(context["size_bytes"], json!(bytes.len()));
                assert_eq!(outcome["images"][index]["sha256"], context["sha256"]);
            }
            assert_eq!(std::fs::read(fx.path("7-p/pages/a.png")).unwrap(), b"source a");
            assert_eq!(std::fs::read(fx.path("7-p/pages/b.tif")).unwrap(), b"II*\0 source b");
            assert_eq!(operations(&fx.database()), resolved());
            assert!(fx.native().is_empty(), "{:?}", fx.native());
            assert_eq!(fx.pending(), 0);
            assert_eq!(engine.summary().codec, 0);
        }

        /// A stop accepted while the first image's outcome is being recorded
        /// keeps that published image and leaves the others unattempted: the
        /// job settles cancelled, their stages in the operation directory are
        /// discarded and the withheld round stays due. Once recovery
        /// registers it, the emptied directory retires and the operation
        /// settles resolved, with no residue to report.
        #[test]
        fn a_stop_during_publication_discards_unattempted_stages_and_retires_the_operation() {
            let fx = Fixture::new();
            fx.write("watermarks/logo.png", &[PNG, b" mark"].concat());
            fx.write("7-p/a.png", b"source a");
            fx.write("7-p/b.png", b"source b");
            fx.write("7-p/c.png", b"source c HOLD");
            let (started, release) = (fx.scratch.path.join("started"), fx.scratch.path.join("release"));
            let codec = fx.codec(&format!(
                "if grep -q HOLD \"$f\"; then touch '{}'; while [ ! -e '{}' ]; do sleep 0.01; done; fi",
                started.display(),
                release.display()
            ));
            let free = |source: &str, path: &str| output(source, path, "png", None);
            let spec = specification(
                "logo.png",
                json!([free("a.png", "a_wm.png"), free("b.png", "b_wm.png"), free("c.png", "c_wm.png")]),
            );
            let engine = gated_engine();
            let id = fx.submit_create(&engine, &codec, 1, &spec);

            // Staged up to the last image, with the job's connection open:
            // recording the first image's outcome is then made slow, so the
            // stop arrives once it is public and before the next is attempted.
            let deadline = Instant::now() + WAIT;
            while !started.exists() {
                assert!(Instant::now() < deadline, "the last render never started");
                std::thread::sleep(Duration::from_millis(2));
            }
            rusqlite::Connection::open(fx.database())
                .unwrap()
                .execute_batch(
                    "CREATE TABLE slow (x INTEGER);
                     WITH RECURSIVE n(x) AS (VALUES (1) UNION ALL SELECT x + 1 FROM n WHERE x < 250)
                     INSERT INTO slow SELECT x FROM n;
                     CREATE TRIGGER slow_first_outcome BEFORE UPDATE ON native_operation_items
                     WHEN OLD.ordinal = 0 AND OLD.state = 'planned'
                     BEGIN SELECT count(*) FROM slow AS a, slow AS b, slow AS c; END;",
                )
                .unwrap();
            std::fs::write(&release, b"").unwrap();
            while !fx.path("7-p/a_wm.png").exists() {
                assert!(Instant::now() < deadline, "the first image was never published");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(engine.cancel(id).unwrap().stop_requested);

            let done = settled(&engine, id);
            assert_eq!(done.state, JobState::Cancelled, "{done:?}");
            rusqlite::Connection::open(fx.database())
                .unwrap()
                .execute_batch("DROP TRIGGER slow_first_outcome; DROP TABLE slow;")
                .unwrap();
            let outcome = outcome(&done);
            assert_eq!(outcome["registered"], false);
            assert_eq!(
                states(&outcome),
                [
                    ("a_wm.png".into(), "published".into()),
                    ("b_wm.png".into(), "not_attempted".into()),
                    ("c_wm.png".into(), "not_attempted".into()),
                ]
            );
            // Only the operation's marker stays beside nothing of the batch.
            let native = fx.native();
            assert_eq!(native.len(), 1, "{native:?}");
            assert!(native[0].ends_with("/.creatorcrate-operation"), "{native:?}");
            assert_eq!(operations(&fx.database()), [("registering".to_owned(), None)]);

            let check = json!({
                "kind": "recovery", "project": "7", "action": "check",
                "scope": { "project_id": 7, "directory": "7-p", "archived": false },
            });
            let request = crate::recovery::job::parse(check.as_object().unwrap(), "7", &engine).unwrap();
            let work = Work::Recovery { composition: Arc::clone(&fx.composition), request };
            let check = engine.submit(2, "7", work).unwrap().id;
            fx.register(&engine, check);
            assert_eq!(settled(&engine, check).state, JobState::Succeeded);
            assert_eq!(operations(&fx.database()), resolved());
            assert!(fx.native().is_empty(), "{:?}", fx.native());
            assert_eq!(fx.pending(), 0);
            assert_eq!(names(&fx.path("7-p")), ["a.png", "a_wm.png", "b.png", "c.png"]);
        }

        /// A publication refused once its destination is taken (here by the
        /// directory a later image needed) fails the job; the later image is
        /// still published and registered, the refused image's stage is
        /// discarded and the operation settles resolved.
        #[test]
        fn a_refused_publication_discards_its_stage_and_the_rest_settles() {
            let fx = Fixture::new();
            fx.write("watermarks/logo.png", &[PNG, b" mark"].concat());
            fx.write("7-p/a.png", b"source a");
            fx.write("7-p/b.png", b"source b");
            let spec = specification(
                "logo.png",
                json!([output("a.png", "x", "png", None), output("b.png", "x/b_wm.png", "png", None)]),
            );
            let engine = gated_engine();
            let id = fx.submit_create(&engine, &fx.codec("true"), 1, &spec);
            fx.register(&engine, id);
            let done = settled(&engine, id);
            let JobState::Failed(failure) = &done.state else { panic!("{done:?}") };
            assert!(failure.contains("image \"x\" was not published (not_published)"), "{failure}");
            let outcome = outcome(&done);
            assert_eq!(outcome["registered"], true);
            assert_eq!(
                states(&outcome),
                [("x".into(), "not_published".into()), ("x/b_wm.png".into(), "published".into())]
            );
            assert_eq!(operations(&fx.database()), resolved());
            assert!(fx.native().is_empty(), "{:?}", fx.native());
            assert_eq!(names(&fx.path("7-p")), ["a.png", "b.png", "x/b_wm.png"]);
        }

        /// Every output skipped by the planner leaves nothing to do: the job
        /// succeeds without a durable operation or codec run.
        #[test]
        fn a_specification_without_outputs_records_no_operation() {
            let fx = Fixture::new();
            let engine = gated_engine();
            let codec = fx.codec("true");
            let id = fx.submit_create(&engine, &codec, 1, &specification("logo.png", json!([])));
            let done = settled(&engine, id);
            assert_eq!(done.state, JobState::Succeeded, "{done:?}");
            assert!(done.result.is_none());
            assert!(operations(&fx.database()).is_empty());
            assert!(fx.calls().is_empty());
        }

        /// The durable body with the real codec adapter, under the same
        /// environment gate: a new PNG published beneath a directory it
        /// creates and a WebP replacing the generated output recorded at its
        /// destination, registered in one committed round, every published
        /// byte the digest the operation recorded and the sources unchanged.
        #[test]
        fn the_real_codec_adapter_creates_publishes_and_registers_watermarked_images() {
            let (Some(node), Some(adapter)) = (
                std::env::var_os("CREATORCRATE_CODEC_NODE"),
                std::env::var_os("CREATORCRATE_CODEC_ADAPTER"),
            ) else {
                eprintln!("skipped: CREATORCRATE_CODEC_NODE and CREATORCRATE_CODEC_ADAPTER are not set");
                return;
            };
            let codec = Arc::new(Codec::node(Path::new(&node), Path::new(&adapter), None).unwrap());
            let fx = Fixture::new();
            let png = crate::archive::tests::png;
            fx.write("watermarks/logo.png", &png(40, 20));
            fx.write("7-p/wide.png", &png(200, 100));
            fx.write("7-p/photo.png", &png(30, 20));
            fx.write("7-p/wm/photo_wm.webp", b"the generated output recorded here");
            let mut replaced = output("photo.png", "wm/photo_wm.webp", "webp", None);
            replaced["incumbent"] = json!({ "sha256": hex(&Sha256::digest(b"the generated output recorded here")) });
            let mut spec = specification(
                "logo.png",
                json!([output("wide.png", "wm/new/wide_lq_wm.png", "png", Some(100)), replaced]),
            );
            spec["options"] = json!({ "position": "br", "opacity": 1 });
            spec["scale_map"] = json!({ "30x20": 0.9, "default": 0.5 });
            let engine = gated_engine();
            let id = fx.submit_create(&engine, &codec, 1, &spec);
            fx.register(&engine, id);
            let done = settled(&engine, id);
            assert_eq!(done.state, JobState::Succeeded, "{done:?}");
            let outcome = outcome(&done);
            assert_eq!((outcome["phase"].as_str(), outcome["registered"].as_bool()), (Some("settled"), Some(true)));
            for (image, (state, webp)) in outcome["images"].as_array().unwrap().iter().zip([("published", false), ("replaced", true)]) {
                let path = image["path"].as_str().unwrap();
                let bytes = std::fs::read(fx.path(&format!("7-p/{path}"))).unwrap();
                assert_eq!(image["state"], state);
                if webp {
                    assert!(bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP", "{path}");
                } else {
                    assert!(bytes.starts_with(PNG), "{path}");
                }
                assert_eq!(image["sha256"], json!(hex(&Sha256::digest(&bytes))));
                assert_eq!(image["size_bytes"], json!(bytes.len()));
                eprintln!("real adapter: {path} {state}: {} bytes, sha256 {}", bytes.len(), image["sha256"].as_str().unwrap());
            }
            assert_eq!(std::fs::read(fx.path("7-p/wide.png")).unwrap(), png(200, 100));
            assert_eq!(std::fs::read(fx.path("7-p/photo.png")).unwrap(), png(30, 20));
            assert_eq!(operations(&fx.database()), resolved());
            assert!(fx.native().is_empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::tests::script;
    use crate::jobs::{Engine, JobState, Limits as EngineLimits, Snapshot, Work};
    use crate::staging::tests::Roots;
    use std::path::Path;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(20);
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

    fn engine() -> Arc<Engine> {
        Arc::new(Engine::new(EngineLimits::QUALIFICATION).unwrap())
    }

    fn write(roots: &Roots, name: &str, bytes: &[u8]) {
        let path = roots.scratch.path.join("in").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// A PNG-signed input whose body is `body`.
    fn png(body: &str) -> Vec<u8> {
        [PNG, body.as_bytes()].concat()
    }

    fn quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    const PIXELS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

    fn report(format: &str, width: u64, height: u64) -> String {
        json!({
            "format": format, "width": width, "height": height, "channels": 4,
            "pixels": PIXELS, "orientation": null, "exif": false, "icc": false,
        })
        .to_string()
    }

    /// A stand-in codec. `watermark_prepare` prints `PREPARED`;
    /// `watermark_render` runs `render`, then copies its prepared input into
    /// `dir` as the next numbered file and prints `RENDERED`;
    /// `image_inspect` prints `listing`.
    fn codec(render: &str, dir: &Path, listing: &str) -> Arc<Codec> {
        Arc::new(script_codec(render, dir, listing))
    }

    fn script_codec(render: &str, dir: &Path, listing: &str) -> Codec {
        std::fs::create_dir_all(dir).unwrap();
        let dir = quote(&dir.display().to_string());
        script(
            &format!(
                "case \"$1\" in \
                 watermark_prepare) cat >/dev/null; printf PREPARED ;; \
                 watermark_render) {render}; n=$(ls {dir} | wc -l); cat > {dir}/$n; printf RENDERED ;; \
                 image_inspect) cat >/dev/null; printf '%s' {} ;; \
                 *) exit 64 ;; esac",
                quote(listing)
            ),
            Duration::from_secs(30),
        )
    }

    fn image(input: &str) -> WatermarkImage {
        WatermarkImage {
            input: input.into(),
            format: Format::Png,
            max_dimension: None,
            expect: None,
        }
    }

    fn job(roots: &Roots, codec: &Arc<Codec>, images: &[&str]) -> Work {
        Work::Watermark {
            staging: Arc::clone(&roots.staging),
            codec: Arc::clone(codec),
            request: WatermarkJob::new(
                "wm.png".into(),
                Map::new(),
                images.iter().map(|input| image(input)).collect(),
            )
            .unwrap(),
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

    fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !condition() {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn inputs(roots: &Roots) {
        write(roots, "wm.png", &png("watermark"));
        write(roots, "b.png", &png("second source"));
        write(roots, "a.png", &png("first"));
    }

    /// The parts and header of a prepared input.
    fn split(prepared: &[u8]) -> (Vec<&[u8]>, Value) {
        let (data, trailer) = prepared.split_at(prepared.len() - 4);
        let len = u32::from_be_bytes(trailer.try_into().unwrap()) as usize;
        let (mut parts, header) = data.split_at(data.len() - len);
        let header: Value = serde_json::from_slice(header).unwrap();
        let mut split = Vec::new();
        for size in header["parts"].as_array().unwrap() {
            let (part, rest) = parts.split_at(size.as_u64().unwrap() as usize);
            split.push(part);
            parts = rest;
        }
        assert!(parts.is_empty());
        (split, header)
    }

    #[test]
    fn images_are_rendered_in_request_order_validated_and_every_workspace_removed() {
        let roots = Roots::new();
        inputs(&roots);
        let dir = roots.scratch.path.join("renders");
        let codec = codec("true", &dir, &report("png", 640, 480));
        let engine = engine();
        let id = engine
            .submit(1, "p", job(&roots, &codec, &["b.png", "a.png", "b.png"]))
            .unwrap()
            .id;
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Succeeded, "{done:?}");
        assert_eq!(done.kind, "watermark");
        assert_eq!((done.progress.completed, done.progress.total), (4, 4));
        assert!(roots.scratch.names("work").is_empty());
        assert_eq!(engine.summary().codec, 0);

        // Each rendition got its source and the prepared watermark, in order.
        let sources: Vec<Vec<u8>> = (0..3)
            .map(|n| {
                let prepared = std::fs::read(dir.join(n.to_string())).unwrap();
                let (parts, header) = split(&prepared);
                assert_eq!(parts[1], b"PREPARED");
                assert_eq!(header["format"], "png");
                assert_eq!(header["maxDimension"], Value::Null);
                parts[0].to_vec()
            })
            .collect();
        assert_eq!(
            sources,
            [png("second source"), png("first"), png("second source")]
        );
        // Inputs are only read.
        assert_eq!(
            std::fs::read(roots.scratch.path.join("in/a.png")).unwrap(),
            png("first")
        );
    }

    #[test]
    fn options_and_rendition_settings_reach_the_codec_header() {
        let roots = Roots::new();
        inputs(&roots);
        let dir = roots.scratch.path.join("renders");
        let codec = codec("true", &dir, &report("webp", 100, 50));
        let options: Map<String, Value> = serde_json::from_value(json!({
            "position": "tr", "opacity": 0.5, "scale": 0.3, "quality": 80, "webpLossless": false,
        }))
        .unwrap();
        let request = WatermarkJob::new(
            "wm.png".into(),
            options.clone(),
            vec![WatermarkImage {
                format: Format::Webp,
                max_dimension: Some(100),
                ..image("a.png")
            }],
        )
        .unwrap();
        let engine = engine();
        let work = Work::Watermark {
            staging: Arc::clone(&roots.staging),
            codec,
            request,
        };
        let id = engine.submit(1, "p", work).unwrap().id;
        assert_eq!(settled(&engine, id).state, JobState::Succeeded);
        let (_, header) = split(&std::fs::read(dir.join("0")).unwrap());
        assert_eq!(header["options"], Value::Object(options));
        assert_eq!(header["format"], "webp");
        assert_eq!(header["maxDimension"], 100);
    }

    #[test]
    fn an_inspection_that_differs_from_the_request_fails_the_job() {
        let roots = Roots::new();
        inputs(&roots);
        let dir = roots.scratch.path.join("renders");
        let expected = Expected {
            width: 640,
            height: 480,
            channels: 4,
            pixels: PIXELS.into(),
            exif: false,
            icc: false,
        };
        let cases: [(String, Option<u64>, Option<Expected>, &str); 7] = [
            (
                report("jpeg", 640, 480),
                None,
                None,
                "the output is Some(\"jpeg\"), not \"png\"",
            ),
            (report("png", 0, 480), None, None, "the output is 0x480"),
            (
                report("png", 20_000, 480),
                None,
                None,
                "the output is 20000x480",
            ),
            (
                report("png", 640, 480),
                Some(500),
                None,
                "above max_dimension 500",
            ),
            (
                report("png", 640, 480).replace("\"orientation\":null", "\"orientation\":6"),
                None,
                None,
                "EXIF orientation 6",
            ),
            (
                report("png", 640, 481),
                None,
                Some(expected.clone()),
                "differs from the existing renderer's",
            ),
            ("not json".into(), None, None, "the report is not JSON"),
        ];
        let engine = engine();
        for (n, (listing, max_dimension, expect, message)) in cases.into_iter().enumerate() {
            let request = WatermarkJob::new(
                "wm.png".into(),
                Map::new(),
                vec![WatermarkImage {
                    max_dimension,
                    expect,
                    ..image("a.png")
                }],
            )
            .unwrap();
            let work = Work::Watermark {
                staging: Arc::clone(&roots.staging),
                codec: codec("true", &dir, &listing),
                request,
            };
            let id = engine.submit(n as u64, "p", work).unwrap().id;
            let failure = failure(settled(&engine, id));
            assert!(
                failure.starts_with("watermark validation of a.png failed: ")
                    && failure.contains(message),
                "{failure}"
            );
            assert!(roots.scratch.names("work").is_empty());
        }
        // The matching expectation passes.
        let request = WatermarkJob::new(
            "wm.png".into(),
            Map::new(),
            vec![WatermarkImage {
                expect: Some(expected),
                ..image("a.png")
            }],
        )
        .unwrap();
        let work = Work::Watermark {
            staging: Arc::clone(&roots.staging),
            codec: codec("true", &dir, &report("png", 640, 480)),
            request,
        };
        let id = engine.submit(100, "p", work).unwrap().id;
        assert_eq!(settled(&engine, id).state, JobState::Succeeded);
    }

    #[test]
    fn input_codec_and_limit_failures_fail_the_job_without_residue() {
        let roots = Roots::new();
        inputs(&roots);
        write(&roots, "text.png", b"plain text, not an image");
        write(&roots, "empty.png", b"");
        write(&roots, "big.png", &vec![0x89; (SOURCE_BYTES + 1) as usize]);
        std::fs::create_dir(roots.scratch.path.join("in/dir")).unwrap();
        let dir = roots.scratch.path.join("renders");
        let fine = codec("true", &dir, &report("png", 1, 1));
        let failing = codec("echo 'render exploded' >&2; exit 1", &dir, "");
        // Every operation prints 5000 bytes: within the prepared watermark and
        // rendition limits, above the inspection report limit.
        let flooding = Arc::new(script(
            "cat >/dev/null; head -c 5000 /dev/zero",
            Duration::from_secs(30),
        ));
        let engine = engine();
        let cases: [(Work, &str); 7] = [
            (
                job(&roots, &failing, &["a.png"]),
                "codec watermark_render: exited with status 1; stderr: render exploded",
            ),
            (
                job(&roots, &flooding, &["a.png"]),
                "codec image_inspect: output failed: read codec output: more than 4096 bytes",
            ),
            (
                job(&roots, &fine, &["a.png", "missing.png"]),
                "open input missing.png: not found",
            ),
            (job(&roots, &fine, &["dir"]), "not a regular file"),
            (
                job(&roots, &fine, &["text.png"]),
                "input text.png is not a PNG, JPEG or WebP image",
            ),
            (
                job(&roots, &fine, &["empty.png"]),
                "input empty.png is not a PNG, JPEG or WebP image",
            ),
            (
                job(&roots, &fine, &["big.png"]),
                "input big.png is 67108865 bytes, above the 67108864-byte limit",
            ),
        ];
        for (n, (work, expected)) in cases.into_iter().enumerate() {
            let id = engine.submit(n as u64, "p", work).unwrap().id;
            let message = failure(settled(&engine, id));
            assert!(message.contains(expected), "{message}");
            assert!(roots.scratch.names("work").is_empty(), "{message}");
            assert!(roots.staging.workspaces.residue().is_none());
        }
        // A watermark that is not an image is refused the same way.
        write(&roots, "wm.png", b"GIF89a....");
        let id = engine
            .submit(100, "p", job(&roots, &fine, &["a.png"]))
            .unwrap()
            .id;
        assert!(failure(settled(&engine, id)).contains("input wm.png is not a PNG"));
        assert_eq!(engine.summary().codec, 0);
    }

    #[test]
    fn the_workspace_bound_applies_to_every_private_stage() {
        let roots = Roots::with_limits(crate::staging::Limits {
            input_bytes: 1 << 30,
            workspace_bytes: 64,
        });
        write(&roots, "wm.png", &png("w"));
        write(&roots, "a.png", &png(&"x".repeat(100)));
        let dir = roots.scratch.path.join("renders");
        let engine = engine();
        let id = engine
            .submit(
                1,
                "p",
                job(
                    &roots,
                    &codec("true", &dir, &report("png", 1, 1)),
                    &["a.png"],
                ),
            )
            .unwrap()
            .id;
        let message = failure(settled(&engine, id));
        assert!(
            message.contains("write stage input: workspace exceeds its 64-byte limit"),
            "{message}"
        );
        assert!(roots.scratch.names("work").is_empty());
    }

    /// A codec whose `watermark_render` signals `started`, waits for
    /// `release`, then runs `then` before it renders. Its first `kills` kill
    /// requests fail, so a stop can be accepted while it keeps running.
    fn held_codec(roots: &Roots, release: &Path, then: &str, kills: usize) -> Arc<Codec> {
        let started = roots.scratch.path.join("started");
        Arc::new(crate::codec::tests::failing_kills(
            script_codec(
                &format!(
                    "touch {}; while [ ! -e {} ]; do sleep 0.01; done; {then}",
                    quote(&started.display().to_string()),
                    quote(&release.display().to_string())
                ),
                &roots.scratch.path.join("renders"),
                &report("png", 1, 1),
            ),
            kills,
        ))
    }

    /// The stop is accepted while the first rendition runs, which then
    /// finishes successfully because it cannot be killed: its late result is
    /// not accepted, nothing is validated, and no later image starts.
    #[test]
    fn a_late_successful_rendition_after_a_stop_ends_the_batch_cancelled() {
        let roots = Roots::new();
        inputs(&roots);
        let release = roots.scratch.path.join("release");
        let codec = held_codec(&roots, &release, "true", usize::MAX);
        let engine = engine();
        let id = engine
            .submit(1, "p", job(&roots, &codec, &["a.png", "b.png", "a.png"]))
            .unwrap()
            .id;
        wait_until("the first rendition started", || {
            roots.scratch.path.join("started").exists()
        });
        assert!(engine.cancel(id).unwrap().stop_requested);
        thread::sleep(Duration::from_millis(50));
        std::fs::write(&release, b"").unwrap();
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Cancelled);
        assert_eq!((done.progress.completed, done.progress.total), (1, 4));
        // Only the first rendition ever ran.
        assert_eq!(roots.scratch.names("renders").len(), 1);
        assert!(roots.scratch.names("work").is_empty());
        assert_eq!(engine.summary().codec, 0);
    }

    #[test]
    fn cancelling_an_active_rendition_kills_the_codec_and_cleans_up() {
        let roots = Roots::new();
        inputs(&roots);
        let codec = held_codec(&roots, &roots.scratch.path.join("never"), "true", 0);
        let engine = engine();
        let id = engine
            .submit(1, "p", job(&roots, &codec, &["a.png", "b.png"]))
            .unwrap()
            .id;
        wait_until("the rendition holds the codec", || {
            roots.scratch.path.join("started").exists() && engine.summary().codec == 1
        });
        assert!(engine.cancel(id).unwrap().stop_requested);
        let done = settled(&engine, id);
        assert_eq!(done.state, JobState::Cancelled);
        assert_eq!(done.progress.completed, 1);
        assert!(roots.scratch.names("renders").is_empty());
        assert!(roots.scratch.names("work").is_empty());
        assert_eq!(engine.summary().codec, 0);
    }

    #[test]
    fn a_genuine_failure_after_a_stop_is_still_a_failure() {
        let roots = Roots::new();
        inputs(&roots);
        let release = roots.scratch.path.join("release");
        // The stop is accepted, the kill cannot be delivered, and the codec
        // then fails on its own.
        let codec = held_codec(
            &roots,
            &release,
            "echo late failure >&2; exit 3",
            usize::MAX,
        );
        let engine = engine();
        let id = engine
            .submit(1, "p", job(&roots, &codec, &["a.png", "b.png"]))
            .unwrap()
            .id;
        wait_until("the rendition started", || {
            roots.scratch.path.join("started").exists()
        });
        assert!(engine.cancel(id).unwrap().stop_requested);
        thread::sleep(Duration::from_millis(50));
        std::fs::write(&release, b"").unwrap();
        let message = failure(settled(&engine, id));
        assert!(
            message.contains(
                "codec watermark_render: exited with status 3; killing it for a stop failed"
            ),
            "{message}"
        );
        assert!(message.contains("late failure"), "{message}");
        assert!(roots.scratch.names("work").is_empty());
    }

    #[test]
    fn a_watermark_job_waits_for_the_codec_an_archive_job_holds_and_can_be_cancelled() {
        let roots = Roots::new();
        inputs(&roots);
        write(&roots, "page.bin", b"page");
        let release = roots.scratch.path.join("release");
        let archive_codec = Arc::new(script(
            &format!(
                "case \"$1\" in zip_encode) while [ ! -e {} ]; do sleep 0.01; done; cat ;; *) printf '%s' '{{\"entries\":[{{\"name\":\"p\",\"size\":4}}]}}' ;; esac",
                quote(&release.display().to_string())
            ),
            Duration::from_secs(30),
        ));
        let engine = engine();
        let archive = Work::Archive {
            staging: Arc::clone(&roots.staging),
            codec: archive_codec,
            request: crate::archive::ArchiveJob::new(
                crate::archive::Container::Zip,
                vec![crate::archive::ArchiveEntry {
                    input: "page.bin".into(),
                    name: "p".into(),
                }],
                false,
            )
            .unwrap(),
        };
        engine.submit(1, "a", archive).unwrap();
        wait_until("the archive holds the codec", || {
            engine.summary().codec == 1
        });
        let dir = roots.scratch.path.join("renders");
        let id = engine
            .submit(
                2,
                "b",
                job(
                    &roots,
                    &codec("true", &dir, &report("png", 1, 1)),
                    &["a.png"],
                ),
            )
            .unwrap()
            .id;
        // The watermark job runs beside the archive, spools its watermark,
        // and then waits for the one codec grant.
        wait_until("the watermark job waits", || {
            let summary = engine.summary();
            summary.running == 2
                && roots.scratch.names("work").len() == 2
                && engine.status(id).unwrap().state == JobState::Running
        });
        thread::sleep(Duration::from_millis(50));
        assert_eq!(engine.summary().codec, 1);
        assert_eq!(engine.status(id).unwrap().progress.completed, 0);
        assert!(engine.cancel(id).unwrap().stop_requested);
        wait_until("the watermark job cancelled", || {
            engine.status(id).unwrap().state == JobState::Cancelled
        });
        assert_eq!(engine.summary().codec, 1);
        std::fs::write(&release, b"").unwrap();
        assert_eq!(settled(&engine, 1).state, JobState::Succeeded);
        assert!(roots.scratch.names("work").is_empty());
        assert!(roots.scratch.names("renders").is_empty());
    }

    #[test]
    fn requests_are_validated_without_filesystem_access() {
        let parse = |job: Value| WatermarkJob::parse(job.as_object().unwrap());
        let base = || {
            json!({
                "watermark": "wm.png",
                "options": { "position": "br", "opacity": 0.65, "quality": 90 },
                "images": [{ "input": "a.png", "format": "jpeg", "max_dimension": 1100 }],
            })
        };
        assert!(parse(base()).is_ok());
        let too_many: Vec<Value> = (0..=MAX_IMAGES)
            .map(|_| json!({ "input": "a.png", "format": "png" }))
            .collect();
        let with = |key: &str, value: Value| {
            let mut job = base();
            job[key] = value;
            job
        };
        let option = |key: &str, value: Value| with("options", json!({ key: value }));
        let image_with = |key: &str, value: Value| {
            let mut entry = json!({ "input": "a.png", "format": "png" });
            entry[key] = value;
            with("images", json!([entry]))
        };
        let expect = |pixels: &str| json!({ "width": 1, "height": 1, "channels": 4, "pixels": pixels, "exif": false, "icc": false });
        for job in [
            with("watermark", json!(null)),
            with("watermark", json!("../wm.png")),
            with("watermark", json!("/wm.png")),
            with("options", json!([])),
            with("images", json!([])),
            with("images", json!(too_many)),
            with("images", json!([{ "input": "a.png" }])),
            with("images", json!(["a.png"])),
            image_with("input", json!("../a.png")),
            image_with("input", json!("a\\b.png")),
            image_with("format", json!("gif")),
            image_with("format", json!("jpg")),
            image_with("max_dimension", json!(0)),
            image_with("max_dimension", json!(SOURCE_SIDE + 1)),
            image_with("max_dimension", json!(-1)),
            image_with("output", json!("/srv/out.png")),
            image_with("expect", json!({ "width": 1 })),
            image_with("expect", expect("ABC")),
            image_with("expect", expect(&"A".repeat(64))),
            option("watermarkPath", json!("/etc/passwd")),
            option("outputCategorySlug", json!("wm")),
            option("deleteSource", json!(true)),
            option("scaleMap", json!({})),
            option("mode", json!("other")),
            option("position", json!("bottom-left")),
            option("opacity", json!(1.5)),
            option("opacity", json!("0.5")),
            option("scale", json!(0)),
            option("scale", json!(5)),
            option("quality", json!(0)),
            option("quality", json!(80.5)),
            option("marginRatio", json!(-0.1)),
            option("webpLossless", json!("yes")),
            option("jpegBackground", json!("white")),
        ] {
            assert!(parse(job.clone()).is_err(), "{job} was accepted");
        }
        assert!(parse(image_with("expect", expect(&"a".repeat(64)))).is_ok());
        assert!(parse(image_with("max_dimension", json!(null))).is_ok());
        assert!(parse(option("jpegBackground", json!("#FFaa00"))).is_ok());
        assert!(parse(option("opacity", json!(0))).is_ok());
    }

    #[test]
    fn watermark_before_resize_requires_a_maximum_for_every_image() {
        let parse = |before: Value, images: Value| {
            WatermarkJob::parse(
                json!({ "watermark": "wm.png", "options": { "watermarkBeforeResize": before }, "images": images })
                    .as_object()
                    .unwrap(),
            )
        };
        let sized = json!({ "input": "a.png", "format": "png", "max_dimension": 500 });
        let omitted = json!({ "input": "b.png", "format": "png" });
        let nulled = json!({ "input": "c.png", "format": "png", "max_dimension": null });
        let refused = "watermarkBeforeResize requires every image to have a max_dimension";
        assert_eq!(parse(json!(true), json!([omitted])).unwrap_err(), refused);
        assert_eq!(parse(json!(true), json!([nulled])).unwrap_err(), refused);
        assert_eq!(
            parse(json!(true), json!([sized, sized, omitted])).unwrap_err(),
            refused
        );
        assert!(parse(json!(true), json!([sized, sized])).is_ok());
        for images in [
            json!([omitted]),
            json!([nulled]),
            json!([sized]),
            json!([sized, omitted]),
        ] {
            assert!(parse(json!(false), images).is_ok());
        }
        // Absent means the renderer's default, false.
        let absent = json!({ "watermark": "wm.png", "options": {}, "images": [omitted] });
        assert!(WatermarkJob::parse(absent.as_object().unwrap()).is_ok());
    }

    #[test]
    fn signatures_select_only_the_supported_image_types() {
        assert_eq!(image_type(b"\x89PNG\r\n\x1a\nrest"), Some(Format::Png));
        assert_eq!(image_type(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(Format::Jpeg));
        assert_eq!(image_type(b"RIFF\0\0\0\0WEBPVP8 "), Some(Format::Webp));
        for head in [
            &b""[..],
            b"\x89PNG",
            b"GIF89a",
            b"RIFF\0\0\0\0WAVE",
            b"BM",
            b"\0\0\0\x0cJXL ",
        ] {
            assert_eq!(image_type(head), None, "{head:?}");
        }
    }
}
