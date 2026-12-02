//! Watermark qualification workload: an ordered batch of contained source
//! images, each rendered with one contained watermark by the fixed codec into
//! a Rust-owned private stage and validated from the closed stage.
//!
//! This is the typed body behind the `watermark` job of the job qualification
//! composition. Rust owns the batch: it opens every input, decides the order,
//! prepares each codec input privately, admits the codec once per rendition,
//! streams the encoded image into a stage, has the closed stage decoded and
//! checks the result, reports progress, and removes every workspace. The codec
//! adapter runs the existing Watermark renderer on exactly one prepared input
//! per invocation; it never sees an input root, an original path or a
//! workspace, and publishes nothing.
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
//! adapter enforces the pixel and side bounds in the decoder itself (Sharp's
//! input pixel limit on every decode) and on every resize the renderer
//! requests before it runs (the scaled watermark overlay can be far larger
//! than either input), and Rust checks the decoded geometry the inspection
//! reports.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::codec::{Codec, Operation, Ran, Report};
use crate::filesystem::workspace::{self, CHUNK_BYTES, Flow, FsError, Stage, Workspace};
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
    let Some(source) = prepare_input(
        batch,
        "watermark-input",
        &[Part::Input(staging, &request.watermark, WATERMARK_BYTES)],
        header,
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
    let ran = codec.run(
        Operation::WatermarkPrepare,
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
    let Some(input) = prepare_input(
        workspace,
        "input",
        &[
            Part::Input(staging, &image.input, SOURCE_BYTES),
            Part::Stage(batch, prepared),
        ],
        header,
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
    let ran = codec.run(
        Operation::WatermarkRender,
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
    /// A contained input image, at most this many bytes.
    Input(&'a Staging, &'a str, u64),
    /// A completed stage of a workspace.
    Stage(&'a Workspace<'a>, &'a Stage),
}

/// Writes `parts` back to back into the stage `name`, then `header` with the
/// part sizes added as `parts`, then the header length. Returns `None` if a
/// stop was observed.
fn prepare_input(
    workspace: &Workspace,
    name: &str,
    parts: &[Part],
    mut header: Value,
    buffer: &mut [u8],
    execution: &Execution,
) -> Result<Option<Stage>, String> {
    let limit = parts
        .iter()
        .map(|part| match part {
            Part::Input(_, _, max) => *max,
            Part::Stage(_, stage) => stage.len(),
        })
        .sum::<u64>()
        + MAX_HEADER_BYTES
        + 4;
    let mut writer = workspace.create_stage(name, limit).map_err(fs)?;
    let mut sizes = Vec::with_capacity(parts.len());
    for part in parts {
        let (streamed, len, what) = match part {
            Part::Input(staging, path, max) => {
                let mut input = staging.inputs.open_regular_file(path).map_err(fs)?;
                let len = input.len();
                if len > *max {
                    return Err(format!(
                        "input {path} is {len} bytes, above the {max}-byte limit"
                    ));
                }
                // Refused before any byte is spooled or the codec is admitted.
                let mut head = [0u8; SIGNATURE_BYTES];
                let head_len = (len as usize).min(SIGNATURE_BYTES);
                input
                    .read_exact(&mut head[..head_len])
                    .map_err(|e| workspace::classify(format_args!("read input {path}"), e))
                    .map_err(fs)?;
                if image_type(&head[..head_len]).is_none() {
                    return Err(format!("input {path} is not a PNG, JPEG or WebP image"));
                }
                input
                    .seek(SeekFrom::Start(0))
                    .map_err(|e| workspace::classify(format_args!("rewind input {path}"), e))
                    .map_err(fs)?;
                let streamed = workspace::stream(&mut input, path, len, buffer, |chunk| {
                    writer.write(chunk)?;
                    Ok(if execution.stop_requested() {
                        Flow::Stop
                    } else {
                        Flow::Continue
                    })
                })
                .map_err(fs)?;
                (streamed, len, *path)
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
    if header.len() as u64 > MAX_HEADER_BYTES {
        return Err(format!(
            "the codec input header exceeds {MAX_HEADER_BYTES} bytes"
        ));
    }
    writer.write(header.as_bytes()).map_err(fs)?;
    writer
        .write(&(header.len() as u32).to_be_bytes())
        .map_err(fs)?;
    writer.finish().map(Some).map_err(fs)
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
