#!/usr/bin/env node
// Fixed one-shot codec adapter for the native worker. The worker launches it as
//
//   <node> src/native/codec-adapter.js <operation> [<expected>]
//
// with a private prepared file, or for krita_merged_probe the document itself,
// as standard input, reads its standard output and supervises, kills and reaps
// it. It performs exactly one bounded codec
// operation with existing application codec functionality and exits: it never
// opens a path, chooses inputs, writes a file, starts a process or decides a
// job outcome. <expected> is a decimal value the worker knows from the input it
// produced; the operations that take one refuse an input that disagrees with
// it before allocating for what the input claims. Operations:
//
// - zip_encode <manifest-bytes>: standard input holds entry bytes back to
//   back, then a JSON manifest {"entries":[{"name","size"}]}, then the
//   manifest length as a 4-byte big-endian integer, which must equal
//   <manifest-bytes>. The ZIP container of those entries, in manifest order,
//   is streamed to standard output (streamZipArchive).
// - zip_inspect <entries>: standard input is a ZIP container, which must
//   declare <entries> entries. Lists its entries from the central directory,
//   checking that each local header and data descriptor agrees and that the
//   member paths pass the path safety and ambiguity rules of CreatorCrate's
//   Archive reader.
// - zip_verify [<entries>]: as zip_inspect, and decompresses every entry,
//   checking its size and CRC-32. The count is optional: the read
//   qualification verifies archives the worker did not produce.
//
// A listing is one JSON object on standard output:
// {"entries":[{"name","size","compressedSize","crc32","method","mode","mtime"}]}
// where mode is the Unix mode from the external attributes and mtime the
// Info-ZIP extended timestamp in seconds (null if absent).
//
// Watermark operations use the existing Watermark renderer, one image per
// invocation, with production's own Sharp decoding. Their prepared input holds
// parts back to back, then a JSON header {"parts":[sizes],"options",...}, then
// the header length as a 4-byte big-endian integer, which must equal
// <header-bytes>. `options` are raw renderer options, normalized here by the
// renderer's own normalizeWatermarkOptions.
//
// - watermark_prepare <header-bytes>: one part, the watermark image. Writes
//   the prepared (trimmed or alpha-ensured) watermark PNG (prepareWatermark).
// - watermark_render <header-bytes>: two parts, the source image and a
//   prepared watermark; the header also names "format" (a renderer output
//   format), "maxDimension" (null or the longest side) and optionally
//   "scaleMap" (the managed scale map, or null for none; absent means the
//   built-in map). Writes the encoded rendition (renderWatermarkedImage),
//   whose format and size the renderer checks before returning it.
// - image_inspect: standard input is an encoded image. Decodes it within the
//   Watermark qualification bounds and writes
//   {"format","width","height","channels","pixels","orientation","exif","icc"}
//   where pixels is the SHA-256 of the decoded pixels in hex.
//
// Archive operations use the existing Archive member renderer and 7z encoder.
//
// - archive_render: a Watermark-style prepared input with one part, the
//   source image; the header names "sourceExtension" (the lower-case
//   extension of the source's name, which selects the BMP decoder as in
//   production) and "options" {"imageFormat","quality","lossless"} as an
//   Archive plan carries them. Writes the encoded member (renderArchiveImage).
// - sevenzip_encode <manifest-bytes>: the zip_encode prepared input and
//   argument. Writes the 7z container of
//   those entries, in manifest order (create7zArchive). The encoder holds
//   every entry, the whole container and a verifying extraction of it in
//   memory at once, inside a WebAssembly heap of at most 2 GiB per instance,
//   and writes nothing until the container is complete.
//
// - convert_render <header-bytes>: a Watermark-style prepared input with one
//   part, the source image; the header names "sourceExtension" (the lower-case
//   extension of the source's name) and "options" {"format","quality"} as
//   Convert takes them. Writes the length of a JSON object as a 4-byte
//   big-endian integer, the object
//   {"width","height","byte_size","mime_type","source_animated"}, and then the
//   converted image (renderConvertedImage), which those facts are read back
//   from. They come first, so the worker knows how many bytes must follow.
//
// - prompt_edit <header-bytes>: a Watermark-style prepared input with one part,
//   the source PNG; the header's "options" are the rules of a Workflow Prompt,
//   {"positive":[rules],"negative":[rules]}. Edits the prompt in the image's
//   tEXt, zTXt or iTXt metadata as Workflow Prompt does
//   (editWorkflowPromptsInPng), every other chunk kept byte for byte. Writes as
//   convert_render does, first
//   {"changed","metadata_key","positive_changed","negative_changed","width",
//   "height","byte_size"}, and then the edited image; an image the rules do not
//   change is not written, and its byte_size is 0. A refusal begins with the
//   editor's own code.
//
// - krita_merged_probe <bytes>: standard input is a .kra document, opened by
//   the worker for reading alone and exactly <bytes> long. Tells which image it
//   holds, {"quality":"merged"|"thumbnail"|null}, by the application's own
//   reader and its limits (probeKritaPreview); null for a document that is no
//   readable archive, is encrypted, exceeds a limit or holds neither image. That
//   is an answer about the document, not a failure. Entries are read through the
//   descriptor and discarded: nothing is extracted or held.
//
// Sharp runs with one libvips thread and no operation cache. Watermark
// rendering decodes under Sharp's default input pixel limit, as production
// does, so the decoder refuses an image whose header announces more pixels
// before allocating for it. Every resize the renderer requests is checked
// against the same limit before its pipeline runs, so no intermediate raster
// exceeds it either. archive_render and convert_render keep their renderers'
// own decoding: Sharp's default pixel limit, and a BMP decoded whole by its
// JavaScript decoder before Sharp sees it.
//
// Exit status: 0 done, 1 the operation failed (reason on standard error),
// 2 usage error.

import { createHash } from 'node:crypto';
import { createReadStream, fstatSync, readSync } from 'node:fs';
import process from 'node:process';
import { Readable } from 'node:stream';
import { crc32 } from 'node:zlib';
import yauzl from 'yauzl';

// The application's code is imported by the operations that use it: the start of
// this process is part of every run.

// An Archive holds as many entries as its plan names, so the worker's expected
// manifest length and entry count, not a cap, bound what the adapter holds.
const READ_CHUNK_BYTES = 1 << 20;
const STDIN = 0;
// What a ZIP name field can hold (16-bit length). Member names follow the
// Archive writer's rules, not the CBZ page reader's tighter path bound.
const ZIP_NAME_LENGTH = 0xffff;
// Sharp's default input pixel limit (0x3FFF * 0x3FFF), under which production
// renders Watermark images.
const RENDER_PIXELS = 268_402_689;
// The Watermark qualification bounds of image_inspect (native watermark.rs).
const SOURCE_PIXELS = 50_000_000;
const SOURCE_SIDE = 16_384;
const OUTPUT_BYTES = 8 * SOURCE_PIXELS + 16 * 1024 * 1024;
// The header of an archive_render input, which names only a source extension
// and member settings. convert_render and prompt_edit are told their header's
// length instead.
const MAX_HEADER_BYTES = 64 * 1024;
// The renderers read a source whole and production sets no size bound on it;
// what the worker prepares is the worker's to bound.
const UNBOUNDED_INPUT_BYTES = Number.MAX_SAFE_INTEGER;
const IMAGE_FORMATS = Object.freeze(['png', 'jpeg', 'webp']);
const DATA_DESCRIPTOR_FLAG = 0x8;
const DATA_DESCRIPTOR_SIGNATURE = 0x08074b50;
const ZIP64_EXTRA_FIELD = 0x0001;
const UINT32_MAX = 0xffffffff;

class CodecInputError extends Error {}

function readExactly(position, length) {
  const buffer = Buffer.alloc(length);
  for (let filled = 0; filled < length;) {
    const n = readSync(STDIN, buffer, filled, length - filled, position + filled);
    if (n === 0) throw new CodecInputError('the prepared input ended early');
    filled += n;
  }
  return buffer;
}

function preparedEntries(expectedManifestBytes) {
  const stats = fstatSync(STDIN);
  if (!stats.isFile()) throw new CodecInputError('standard input is not a regular file');
  const size = stats.size;
  if (size < 4) throw new CodecInputError('the prepared input has no manifest');
  const manifestBytes = readExactly(size - 4, 4).readUInt32BE(0);
  // The trailer only claims where the manifest starts, so it never sizes the
  // manifest buffer: the worker's length does.
  if (manifestBytes !== expectedManifestBytes) {
    throw new CodecInputError(`the prepared manifest length ${manifestBytes} is not the expected ${expectedManifestBytes}`);
  }
  if (manifestBytes > size - 4) {
    throw new CodecInputError('the prepared manifest length is invalid');
  }
  let manifest;
  try {
    manifest = JSON.parse(readExactly(size - 4 - manifestBytes, manifestBytes).toString('utf8'));
  } catch {
    throw new CodecInputError('the prepared manifest is not JSON');
  }
  const entries = manifest?.entries;
  if (!Array.isArray(entries) || entries.length === 0) {
    throw new CodecInputError('the manifest must list at least one entry');
  }
  let offset = 0;
  const placed = entries.map((entry) => {
    if (typeof entry?.name !== 'string' || entry.name === '' || !Number.isSafeInteger(entry.size) || entry.size < 0) {
      throw new CodecInputError('each manifest entry needs a name and a size');
    }
    const placedEntry = { name: entry.name, offset, size: entry.size };
    offset += entry.size;
    return placedEntry;
  });
  if (offset !== size - 4 - manifestBytes) {
    throw new CodecInputError('the manifest sizes do not match the prepared input');
  }
  return placed;
}

async function zipEncode(expectedManifestBytes) {
  const { streamZipArchive } = await import('../services/archive-processing.js');
  const entries = preparedEntries(expectedManifestBytes).map(({ name, offset, size }) => ({
    name,
    // Positioned reads of the shared standard input; it is never closed here.
    open: () => (size === 0 ? Readable.from([])
      : createReadStream(null, {
        fd: STDIN, start: offset, end: offset + size - 1, autoClose: false, highWaterMark: READ_CHUNK_BYTES,
      })),
  }));
  await streamZipArchive(process.stdout, entries);
}

// The Info-ZIP extended timestamp (0x5455) modification time, if present.
function extendedMtime(entry) {
  const field = entry.extraFields.find(({ id }) => id === 0x5455);
  if (!field || field.data.length < 5 || (field.data[0] & 1) === 0) return null;
  return field.data.readInt32LE(1);
}

function openArchive() {
  return new Promise((resolve, reject) => {
    yauzl.fromFd(STDIN, {
      lazyEntries: true, autoClose: false, validateEntrySizes: true, strictFileNames: true, decodeStrings: true,
    }, (err, zipfile) => (err ? reject(err) : resolve(zipfile)));
  });
}

async function checkedCrc(zipfile, entry) {
  const stream = await new Promise((resolve, reject) => {
    zipfile.openReadStream(entry, (err, readStream) => (err ? reject(err) : resolve(readStream)));
  });
  let checksum = 0;
  for await (const chunk of stream) checksum = crc32(chunk, checksum);
  if (checksum >>> 0 !== entry.crc32 >>> 0) {
    throw new CodecInputError(`entry ${JSON.stringify(entry.fileName)} fails its CRC-32 check`);
  }
}

// The 8-byte sizes of a local header's ZIP64 extra field, or null without one.
// In a local header the field holds both sizes, uncompressed first.
function localZip64Sizes(extraField, name) {
  for (let at = 0; at + 4 <= extraField.length;) {
    const id = extraField.readUInt16LE(at);
    const size = extraField.readUInt16LE(at + 2);
    const data = extraField.subarray(at + 4, at + 4 + size);
    if (data.length !== size) break;
    if (id === ZIP64_EXTRA_FIELD) {
      if (size < 16) throw new CodecInputError(`entry ${name} has a local ZIP64 field without both sizes`);
      return { uncompressed: data.readBigUInt64LE(0), compressed: data.readBigUInt64LE(8) };
    }
    at += 4 + size;
  }
  return null;
}

// yauzl reads sizes and CRC from the central directory only, so where the
// local header records them they are checked against it here. A size that
// does not fit 32 bits is 0xffffffff in the header and the actual value is in
// its ZIP64 extra field; yazl, which writes such sizes only for streamed
// entries, puts the actual values of every buffered entry in the header.
function checkLocalSizes(entry, local, name) {
  const zip64 = localZip64Sizes(local.extraField, name);
  const recorded = (value, wide) => (value === UINT32_MAX && zip64 ? wide : BigInt(value));
  if (local.crc32 !== entry.crc32 >>> 0
    || recorded(local.compressedSize, zip64?.compressed) !== BigInt(entry.compressedSize)
    || recorded(local.uncompressedSize, zip64?.uncompressed) !== BigInt(entry.uncompressedSize)) {
    throw new CodecInputError(`entry ${name} has a local CRC or size that disagrees with the directory`);
  }
}

// A streamed entry (general purpose bit 3) defers its CRC and sizes to a data
// descriptor directly after its compressed data. yazl, the encoder used here,
// leaves the local header's CRC and sizes zero, always writes the descriptor
// signature, and uses the ZIP64 form (8-byte sizes) exactly when the entry's
// central directory record carries a ZIP64 extra field. The descriptor is
// checked with one positional read of at most 24 bytes, which must end before
// the central directory. Any other entry is checked by its local header.
function checkLocalMetadata(entry, local, centralDirectoryOffset) {
  const name = JSON.stringify(entry.fileName);
  const streamed = (entry.generalPurposeBitFlag & DATA_DESCRIPTOR_FLAG) !== 0;
  if (streamed !== ((local.generalPurposeBitFlag & DATA_DESCRIPTOR_FLAG) !== 0)) {
    throw new CodecInputError(`entry ${name} has local and directory flags that disagree about a data descriptor`);
  }
  if (!streamed) {
    checkLocalSizes(entry, local, name);
    return;
  }
  if (local.crc32 !== 0 || local.compressedSize !== 0 || local.uncompressedSize !== 0) {
    throw new CodecInputError(`entry ${name} defers to a data descriptor but its local header records a CRC or size`);
  }
  const zip64 = entry.extraFields.some(({ id }) => id === ZIP64_EXTRA_FIELD);
  const length = zip64 ? 24 : 16;
  const start = local.fileDataStart + entry.compressedSize;
  if (!Number.isSafeInteger(start + length) || start + length > centralDirectoryOffset) {
    throw new CodecInputError(`entry ${name} has no complete data descriptor before the central directory`);
  }
  const descriptor = readExactly(start, length);
  const [compressedSize, uncompressedSize] = zip64
    ? [descriptor.readBigUInt64LE(8), descriptor.readBigUInt64LE(16)]
    : [BigInt(descriptor.readUInt32LE(8)), BigInt(descriptor.readUInt32LE(12))];
  if (descriptor.readUInt32LE(0) !== DATA_DESCRIPTOR_SIGNATURE
    || descriptor.readUInt32LE(4) !== entry.crc32 >>> 0
    || compressedSize !== BigInt(entry.compressedSize)
    || uncompressedSize !== BigInt(entry.uncompressedSize)) {
    throw new CodecInputError(`entry ${name} has a data descriptor that disagrees with the directory`);
  }
}

// `expectedEntries` is null only for the read qualification's zip_verify.
async function zipList(verify, expectedEntries) {
  const { assertSafeMemberPath, assertUnambiguous } = await import('../services/archive-member-listing.js');
  const zipfile = await openArchive();
  // Before any entry is read, yauzl's entry cursor is the central directory
  // offset (the CBZ page reader relies on the same).
  const centralDirectoryOffset = zipfile.readEntryCursor;
  const listed = [];
  const members = [];
  try {
    // yauzl takes the count from the end records as it opens the archive;
    // refused here, no more entries are held than the worker expects.
    if (expectedEntries !== null && zipfile.entryCount !== expectedEntries) {
      throw new CodecInputError(`the archive declares ${zipfile.entryCount} entries, not the expected ${expectedEntries}`);
    }
    for (;;) {
      const entry = await new Promise((resolve, reject) => {
        const onEntry = (value) => { zipfile.off('error', onError); zipfile.off('end', onEnd); resolve(value); };
        const onEnd = () => { zipfile.off('error', onError); zipfile.off('entry', onEntry); resolve(null); };
        const onError = (err) => { zipfile.off('entry', onEntry); zipfile.off('end', onEnd); reject(err); };
        zipfile.once('entry', onEntry).once('end', onEnd).once('error', onError);
        zipfile.readEntry();
      });
      if (!entry) break;
      if ((entry.generalPurposeBitFlag & 0x1) !== 0) {
        throw new CodecInputError(`entry ${JSON.stringify(entry.fileName)} is encrypted`);
      }
      const directory = entry.fileName.endsWith('/');
      const memberPath = directory ? entry.fileName.slice(0, -1) : entry.fileName;
      assertSafeMemberPath(memberPath, ZIP_NAME_LENGTH);
      members.push({ path: memberPath, type: directory ? 'directory' : 'file' });
      // Reading the local header proves it agrees with the central directory.
      const local = await new Promise((resolve, reject) => {
        zipfile.readLocalFileHeader(entry, (err, header) => (err ? reject(err) : resolve(header)));
      });
      if (!local.fileName.equals(entry.fileNameRaw) || local.compressionMethod !== entry.compressionMethod) {
        throw new CodecInputError(`entry ${JSON.stringify(entry.fileName)} has a local header that disagrees with the directory`);
      }
      checkLocalMetadata(entry, local, centralDirectoryOffset);
      if (verify) await checkedCrc(zipfile, entry);
      listed.push({
        name: entry.fileName,
        size: entry.uncompressedSize,
        compressedSize: entry.compressedSize,
        crc32: entry.crc32 >>> 0,
        method: entry.compressionMethod,
        mode: (entry.externalFileAttributes >>> 16) & 0xffff,
        mtime: extendedMtime(entry),
      });
    }
  } finally {
    zipfile.close();
  }
  // The reader's own rules: no exact duplicates, no names equal under NFC and
  // case folding, no file that is also a directory of another entry.
  assertUnambiguous(members);
  // The same with every path folded first, which also refuses a file that is
  // a directory of another entry only ignoring case or normalization.
  assertUnambiguous(members.map(({ path: memberPath, type }) => ({
    path: memberPath.normalize('NFC').toLowerCase(), type,
  })));
  process.stdout.write(JSON.stringify({ entries: listed }));
}

function inputSize(limit) {
  const stats = fstatSync(STDIN);
  if (!stats.isFile()) throw new CodecInputError('standard input is not a regular file');
  if (stats.size > limit) throw new CodecInputError(`the input exceeds ${limit} bytes`);
  return stats.size;
}

// The header and parts of a Watermark-style prepared input with `count` parts.
// With `expectedHeaderBytes` the header must have exactly the length the
// worker wrote; without it, at most MAX_HEADER_BYTES.
function framedInput(count, expectedHeaderBytes = null) {
  const size = inputSize(UNBOUNDED_INPUT_BYTES);
  if (size < 4) throw new CodecInputError('the prepared input has no header');
  const headerBytes = readExactly(size - 4, 4).readUInt32BE(0);
  if (expectedHeaderBytes !== null && headerBytes !== expectedHeaderBytes) {
    throw new CodecInputError(`the prepared header length ${headerBytes} is not the expected ${expectedHeaderBytes}`);
  }
  if ((expectedHeaderBytes === null && headerBytes > MAX_HEADER_BYTES) || headerBytes > size - 4) {
    throw new CodecInputError('the prepared header length is invalid');
  }
  let header;
  try {
    header = JSON.parse(readExactly(size - 4 - headerBytes, headerBytes).toString('utf8'));
  } catch {
    throw new CodecInputError('the prepared header is not JSON');
  }
  const sizes = header?.parts;
  if (!Array.isArray(sizes) || sizes.length !== count
    || !sizes.every((part) => Number.isSafeInteger(part) && part >= 0)
    || sizes.reduce((sum, part) => sum + part, 0) !== size - 4 - headerBytes) {
    throw new CodecInputError(`the prepared header must list ${count} part sizes matching the input`);
  }
  if (header.options === null || typeof header.options !== 'object' || Array.isArray(header.options)) {
    throw new CodecInputError('the prepared header has no options object');
  }
  let offset = 0;
  const parts = sizes.map((part) => {
    const bytes = readExactly(offset, part);
    offset += part;
    return bytes;
  });
  return { header, parts };
}

// The output of a resize the renderer requests, checked against the decoder's
// pixel limit before the pipeline runs. A resize that cannot enlarge (fit
// inside without enlargement) is at most its input, which the decoder bounds;
// any other must name both sides, and its output is at most that box. Every
// other form is refused rather than modelled.
const NON_ENLARGING_FITS = Object.freeze(['fill', 'cover', 'contain', 'inside']);
function checkResize(args, pixels) {
  const [options] = args;
  if (args.length !== 1 || options === null || typeof options !== 'object' || Array.isArray(options)) {
    throw new CodecInputError('the renderer requested an unsupported resize form');
  }
  if (options.withoutEnlargement === true && options.fit === 'inside') return;
  const { width, height, fit = 'cover' } = options;
  if (!NON_ENLARGING_FITS.includes(fit) || !Number.isSafeInteger(width) || !Number.isSafeInteger(height)
    || width < 1 || height < 1) {
    throw new CodecInputError('the renderer requested a resize without a bounded output size');
  }
  // Each side is checked first, so the product compared is exact.
  if (width > pixels || height > pixels || width * height > pixels) {
    throw new CodecInputError(`a resize to ${width}x${height} exceeds ${pixels} pixels`);
  }
}

// Sharp and the existing renderer, loaded only by image operations. One
// rendition per process: a single libvips thread and no operation cache keep
// the process to one image's working set.
async function imaging() {
  const [{ default: sharp }, engine] = await Promise.all([
    import('sharp'), import('../services/watermark-engine.js'),
  ]);
  sharp.concurrency(1);
  sharp.cache(false);
  // The renderer constructs every pipeline through this, so each decode,
  // including of its own intermediate buffers, is limited, and each resize is
  // checked when it is requested. Sharp runs a pipeline only when its output
  // is requested, so a refused resize allocates nothing: the decoder limit
  // alone would refuse an oversized intermediate (the scaled watermark
  // overlay, whose size follows the source and the watermark's aspect ratio)
  // only on its next decode, after producing it.
  const bounded = (limitInputPixels) => (input, options) => {
    const image = sharp(input, { ...options, limitInputPixels });
    const resize = image.resize;
    image.resize = (...args) => {
      checkResize(args, limitInputPixels);
      return resize.apply(image, args);
    };
    return image;
  };
  return { engine, bounded };
}

async function checkedImage(construct, bytes, what) {
  const metadata = await construct(bytes).metadata();
  if (!IMAGE_FORMATS.includes(metadata.format)) {
    throw new CodecInputError(`the ${what} is ${metadata.format ?? 'not an image'}, not PNG, JPEG or WebP`);
  }
  if (!(metadata.width > 0 && metadata.height > 0 && metadata.width <= SOURCE_SIDE && metadata.height <= SOURCE_SIDE)) {
    throw new CodecInputError(`the ${what} is ${metadata.width}x${metadata.height}, outside 1 to ${SOURCE_SIDE} pixels per side`);
  }
  return metadata;
}

function emit(bytes) {
  return new Promise((resolve, reject) => {
    process.stdout.write(bytes, (err) => (err ? reject(err) : resolve()));
  });
}

// An image and, before it, what is told of it: the length of a JSON object as a
// 4-byte big-endian integer, and the object.
async function emitImage(told, image) {
  const facts = Buffer.from(JSON.stringify(told));
  const length = Buffer.alloc(4);
  length.writeUInt32BE(facts.length);
  await emit(Buffer.concat([length, facts]));
  await emit(image);
}

async function watermarkPrepare(expectedHeaderBytes) {
  const { header, parts: [watermark] } = framedInput(1, expectedHeaderBytes);
  const { engine, bounded } = await imaging();
  const options = engine.normalizeWatermarkOptions(header.options, { requireOutputCategory: false });
  const prepared = await engine.prepareWatermark(watermark, bounded(RENDER_PIXELS), options.trimWatermark);
  await emit(prepared.buffer);
}

async function watermarkRender(expectedHeaderBytes) {
  const { header, parts: [source, watermark] } = framedInput(2, expectedHeaderBytes);
  if (typeof header.format !== 'string') throw new CodecInputError('the prepared header names no output format');
  const { maxDimension = null } = header;
  if (maxDimension !== null && !(Number.isSafeInteger(maxDimension) && maxDimension > 0)) {
    throw new CodecInputError('the prepared header has an invalid maxDimension');
  }
  const { engine, bounded } = await imaging();
  const scaleMap = Object.hasOwn(header, 'scaleMap') ? header.scaleMap : engine.WATERMARK_WINDOW_SCALE_MAP;
  const options = engine.normalizeWatermarkOptions(header.options, { scaleMap, requireOutputCategory: false });
  const construct = bounded(RENDER_PIXELS);
  const prepared = await construct(watermark).metadata();
  // As production renders each output: the batch's prepared watermark and
  // the rendition's own maximum dimension.
  const rendered = await engine.renderWatermarkedImage({
    baseInput: source,
    watermarkInput: { buffer: watermark, width: prepared.width, height: prepared.height },
    options: { ...options, maxDimension },
    outputFormat: header.format,
    sharpImplementation: construct,
  });
  await emit(rendered.buffer);
}

async function imageInspect() {
  const bytes = readExactly(0, inputSize(OUTPUT_BYTES));
  const { bounded } = await imaging();
  const construct = bounded(SOURCE_PIXELS);
  const metadata = await checkedImage(construct, bytes, 'image');
  const { data, info } = await construct(bytes).raw().toBuffer({ resolveWithObject: true });
  if (info.width !== metadata.width || info.height !== metadata.height) {
    throw new CodecInputError('the decoded image size differs from its header');
  }
  await emit(JSON.stringify({
    format: metadata.format,
    width: info.width,
    height: info.height,
    channels: info.channels,
    pixels: createHash('sha256').update(data).digest('hex'),
    orientation: metadata.orientation ?? null,
    exif: metadata.exif !== undefined,
    icc: metadata.icc !== undefined,
  }));
}

// The member settings of an Archive plan (deriveArchivePlans): JPEG and WebP
// carry a quality from 1 to 100, WebP also lossless, PNG neither. Any other
// image format is left to the renderer, which refuses it.
const ARCHIVE_MEMBER_SETTINGS = Object.freeze({ jpeg: ['quality'], webp: ['quality', 'lossless'], png: [] });

function archiveMemberSettings(options) {
  const { imageFormat, ...settings } = options;
  if (!Object.hasOwn(ARCHIVE_MEMBER_SETTINGS, imageFormat)) return { imageFormat };
  const expected = ARCHIVE_MEMBER_SETTINGS[imageFormat];
  const { quality, lossless } = settings;
  if (Object.keys(settings).length !== expected.length || !expected.every((name) => Object.hasOwn(settings, name))
    || (expected.includes('quality') && !(Number.isInteger(quality) && quality >= 1 && quality <= 100))
    || (expected.includes('lossless') && typeof lossless !== 'boolean')) {
    throw new CodecInputError(`the prepared header has invalid ${imageFormat} member settings`);
  }
  return options;
}

async function archiveRender() {
  const { header, parts: [source] } = framedInput(1);
  const { sourceExtension } = header;
  const { ARCHIVE_SOURCE_IMAGE_EXTENSIONS } = await import('../services/archive-processing.js');
  if (typeof sourceExtension !== 'string' || !ARCHIVE_SOURCE_IMAGE_EXTENSIONS.has(sourceExtension)) {
    throw new CodecInputError('the prepared header names no Archive source extension');
  }
  const options = archiveMemberSettings(header.options);
  const [{ default: sharp }, { renderArchiveImage }] = await Promise.all([
    import('sharp'), import('../services/archive-image.js'),
  ]);
  sharp.concurrency(1);
  sharp.cache(false);
  const rendered = await renderArchiveImage({
    sourceBuffer: source, sourceExtension, ...options, sharpImplementation: sharp,
  });
  // Production refuses an empty member before it stages the archive.
  if (!Buffer.isBuffer(rendered) || rendered.length === 0) throw new Error('the Archive renderer returned no bytes');
  await emit(rendered);
}

async function convertRender(expectedHeaderBytes) {
  const { header, parts: [source] } = framedInput(1, expectedHeaderBytes);
  const { sourceExtension, options } = header;
  const { format, quality } = options;
  if (typeof sourceExtension !== 'string' || Object.keys(options).length !== 2
    || typeof format !== 'string' || !Number.isInteger(quality)) {
    throw new CodecInputError('the prepared header has invalid Convert settings');
  }
  const [{ default: sharp }, { renderConvertedImage }] = await Promise.all([
    import('sharp'), import('../services/conversion-image.js'),
  ]);
  sharp.concurrency(1);
  sharp.cache(false);
  const converted = await renderConvertedImage({
    sourceBuffer: source, sourceExtension, format, quality, sharpImplementation: sharp,
  });
  await emitImage({
    width: converted.width,
    height: converted.height,
    byte_size: converted.buffer.length,
    mime_type: converted.mimeType,
    source_animated: converted.sourceAnimated,
  }, converted.buffer);
}

async function promptEdit(expectedHeaderBytes) {
  const { header, parts: [source] } = framedInput(1, expectedHeaderBytes);
  const { editWorkflowPromptsInPng, parsePngChunks, WorkflowPromptMetadataError } = await import('../services/workflow-prompt-editor.js');
  let edited;
  let ihdr;
  try {
    edited = editWorkflowPromptsInPng(source, header.options);
    // What is written is checked whole; the first chunk of a PNG is its IHDR.
    [{ data: ihdr }] = parsePngChunks(edited.buffer);
  } catch (err) {
    if (!(err instanceof WorkflowPromptMetadataError)) throw err;
    throw new CodecInputError(`${err.code}: ${err.message}`, { cause: err.cause });
  }
  const image = edited.changed ? edited.buffer : Buffer.alloc(0);
  await emitImage({
    changed: edited.changed,
    metadata_key: edited.metadataKey,
    positive_changed: edited.positiveChanged,
    negative_changed: edited.negativeChanged,
    width: ihdr.readUInt32BE(0),
    height: ihdr.readUInt32BE(4),
    byte_size: image.length,
  }, image);
}

async function sevenZipEncode(expectedManifestBytes) {
  const { create7zArchive } = await import('../services/watermark-7z.js');
  // The existing encoder takes every entry whole.
  const entries = preparedEntries(expectedManifestBytes).map(({ name, offset, size }) => ({ name, buffer: readExactly(offset, size) }));
  await emit(await create7zArchive(entries));
}

async function kritaMergedProbe(expectedBytes) {
  const { KritaPreviewExtractionError, probeKritaPreview } = await import('../storage/krita-preview-extractor.js');
  const size = inputSize(UNBOUNDED_INPUT_BYTES);
  if (size !== expectedBytes) throw new CodecInputError(`the document has ${size} bytes, not the expected ${expectedBytes}`);
  let quality = null;
  try {
    ({ quality } = await probeKritaPreview({ handle: STDIN, stat: { size } }, { extension: 'kra' }));
  } catch (err) {
    if (!(err instanceof KritaPreviewExtractionError)) throw err;
  }
  await emit(JSON.stringify({ quality }));
}

// Each operation and the expected value it takes: required, optional
// (bracketed) or none.
const OPERATIONS = Object.freeze({
  zip_encode: [zipEncode, '<manifest-bytes>'],
  zip_inspect: [(entries) => zipList(false, entries), '<entries>'],
  zip_verify: [(entries) => zipList(true, entries), '[<entries>]'],
  watermark_prepare: [watermarkPrepare, '<header-bytes>'],
  watermark_render: [watermarkRender, '<header-bytes>'],
  image_inspect: [imageInspect, null],
  archive_render: [archiveRender, null],
  convert_render: [convertRender, '<header-bytes>'],
  prompt_edit: [promptEdit, '<header-bytes>'],
  sevenzip_encode: [sevenZipEncode, '<manifest-bytes>'],
  krita_merged_probe: [kritaMergedProbe, '<bytes>'],
});
const DECIMAL = /^(0|[1-9][0-9]*)$/;

// The operation and its expected value (null when absent), or null for a
// usage error: an unknown operation, or a missing, extra or invalid value.
function invocation([name, ...values]) {
  if (!Object.hasOwn(OPERATIONS, name) || values.length > 1) return null;
  const [operation, argument] = OPERATIONS[name];
  if (values.length === 0) return argument === null || argument.startsWith('[') ? { operation, expected: null } : null;
  const expected = DECIMAL.test(values[0]) ? Number(values[0]) : NaN;
  return argument !== null && Number.isSafeInteger(expected) ? { operation, expected } : null;
}

const args = process.argv.slice(2);
const invoked = invocation(args);
if (!invoked) {
  const forms = Object.entries(OPERATIONS).map(([name, [, argument]]) => (argument ? `${name} ${argument}` : name));
  process.stderr.write(`usage: codec-adapter.js ${forms.join(' | ')}\n`);
  process.exitCode = 2;
} else {
  try {
    await invoked.operation(invoked.expected);
  } catch (err) {
    // The renderer wraps decoder errors; their cause says what failed.
    const cause = err.cause?.message ? ` (${err.cause.message})` : '';
    process.stderr.write(`codec-adapter ${args[0]}: ${err.message}${cause}\n`);
    process.exitCode = 1;
  }
}
