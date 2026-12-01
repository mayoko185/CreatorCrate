#!/usr/bin/env node
// Fixed one-shot codec adapter for the native worker. The worker launches it as
//
//   <node> src/native/codec-adapter.js <operation>
//
// with a private prepared file as standard input, reads its standard output and
// supervises, kills and reaps it. It performs exactly one bounded codec
// operation with existing application codec functionality and exits: it never
// opens a path, chooses inputs, writes a file, starts a process or decides a
// job outcome. Operations:
//
// - zip_encode: standard input holds entry bytes back to back, then a JSON
//   manifest {"entries":[{"name","size"}]}, then the manifest length as a
//   4-byte big-endian integer. The ZIP container of those entries, in manifest
//   order, is streamed to standard output (streamZipArchive).
// - zip_inspect: standard input is a ZIP container. Lists its entries from the
//   central directory, checking that each local header and data descriptor
//   agrees and that the member paths pass CreatorCrate's Archive reader rules.
// - zip_verify: as zip_inspect, and decompresses every entry, checking its
//   size and CRC-32.
//
// A listing is one JSON object on standard output:
// {"entries":[{"name","size","compressedSize","crc32","method","mode","mtime"}]}
// where mode is the Unix mode from the external attributes and mtime the
// Info-ZIP extended timestamp in seconds (null if absent).
//
// Watermark operations use the existing Watermark renderer, one image per
// invocation. Their prepared input holds parts back to back, then a JSON
// header {"parts":[sizes],"options",...}, then the header length as a 4-byte
// big-endian integer. `options` are raw renderer options, normalized here by
// the renderer's own normalizeWatermarkOptions.
//
// - watermark_prepare: one part, the watermark image. Writes the prepared
//   (trimmed or alpha-ensured) watermark PNG (prepareWatermark).
// - watermark_render: two parts, the source image and a prepared watermark;
//   the header also names "format" (png, jpeg or webp) and "maxDimension"
//   (null or the longest side). Writes the encoded rendition
//   (renderWatermarkedImage).
// - image_inspect: standard input is an encoded image. Decodes it and writes
//   {"format","width","height","channels","pixels","orientation","exif","icc"}
//   where pixels is the SHA-256 of the decoded pixels in hex.
//
// Sharp runs with one libvips thread and no operation cache, and every decode
// is limited to the worker's pixel bounds, so the decoder refuses an image
// whose header announces too many pixels before allocating for it. Every
// resize the renderer requests is checked against the same bounds before its
// pipeline runs, so no intermediate raster exceeds them either.
//
// Exit status: 0 done, 1 the operation failed (reason on standard error),
// 2 usage error.

import { createHash } from 'node:crypto';
import { createReadStream, fstatSync, readSync } from 'node:fs';
import process from 'node:process';
import { Readable } from 'node:stream';
import { crc32 } from 'node:zlib';
import yauzl from 'yauzl';
import { assertSafeMemberPath, assertUnambiguous } from '../services/archive-member-listing.js';
import { streamZipArchive } from '../services/archive-processing.js';

// The worker's own bounds; the adapter checks them again so a malformed input
// cannot make it allocate more.
const MAX_ENTRIES = 1000;
const MAX_MANIFEST_BYTES = 1 << 20;
const READ_CHUNK_BYTES = 1 << 20;
const STDIN = 0;
// The CBZ page reader's member path bound.
const MAX_PATH_LENGTH = 1024;
// The worker's Watermark qualification bounds (native watermark.rs).
const SOURCE_BYTES = 64 * 1024 * 1024;
const WATERMARK_BYTES = 16 * 1024 * 1024;
const SOURCE_PIXELS = 50_000_000;
const SOURCE_SIDE = 16_384;
const WATERMARK_PIXELS = 16_777_216;
const PREPARED_WATERMARK_BYTES = 8 * WATERMARK_PIXELS + 1024 * 1024;
const OUTPUT_BYTES = 8 * SOURCE_PIXELS + 16 * 1024 * 1024;
const MAX_HEADER_BYTES = 64 * 1024;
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

function preparedEntries() {
  const stats = fstatSync(STDIN);
  if (!stats.isFile()) throw new CodecInputError('standard input is not a regular file');
  const size = stats.size;
  if (size < 4) throw new CodecInputError('the prepared input has no manifest');
  const manifestBytes = readExactly(size - 4, 4).readUInt32BE(0);
  if (manifestBytes > MAX_MANIFEST_BYTES || manifestBytes > size - 4) {
    throw new CodecInputError('the prepared manifest length is invalid');
  }
  let manifest;
  try {
    manifest = JSON.parse(readExactly(size - 4 - manifestBytes, manifestBytes).toString('utf8'));
  } catch {
    throw new CodecInputError('the prepared manifest is not JSON');
  }
  const entries = manifest?.entries;
  if (!Array.isArray(entries) || entries.length === 0 || entries.length > MAX_ENTRIES) {
    throw new CodecInputError(`the manifest must list 1 to ${MAX_ENTRIES} entries`);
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

async function zipEncode() {
  const entries = preparedEntries().map(({ name, offset, size }) => ({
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

async function zipList(verify) {
  const zipfile = await openArchive();
  if (zipfile.entryCount > MAX_ENTRIES) throw new CodecInputError(`the archive lists more than ${MAX_ENTRIES} entries`);
  // Before any entry is read, yauzl's entry cursor is the central directory
  // offset (the CBZ page reader relies on the same).
  const centralDirectoryOffset = zipfile.readEntryCursor;
  const listed = [];
  const members = [];
  try {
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
      assertSafeMemberPath(memberPath, MAX_PATH_LENGTH);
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

// The header and parts of a Watermark prepared input with `count` parts.
function framedInput(count, limit) {
  const size = inputSize(limit);
  if (size < 4) throw new CodecInputError('the prepared input has no header');
  const headerBytes = readExactly(size - 4, 4).readUInt32BE(0);
  if (headerBytes > MAX_HEADER_BYTES || headerBytes > size - 4) {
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

// The output of a resize the renderer requests, checked against the decoded
// bounds before the pipeline runs. A resize that cannot enlarge (fit inside
// without enlargement) is at most its input, which the decoder bounds; any
// other must name both sides, and its output is at most that box. Every other
// form is refused rather than modelled.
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
  if (width > SOURCE_SIDE || height > SOURCE_SIDE) {
    throw new CodecInputError(`a resize to ${width}x${height} is outside 1 to ${SOURCE_SIDE} pixels per side`);
  }
  // Both sides are at most SOURCE_SIDE, so the product is exact.
  if (width * height > pixels) {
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

async function watermarkPrepare() {
  const { header, parts: [watermark] } = framedInput(1, WATERMARK_BYTES + MAX_HEADER_BYTES + 4);
  const { engine, bounded } = await imaging();
  const options = engine.normalizeWatermarkOptions(header.options, { requireOutputCategory: false });
  const construct = bounded(WATERMARK_PIXELS);
  await checkedImage(construct, watermark, 'watermark');
  const prepared = await engine.prepareWatermark(watermark, construct, options.trimWatermark);
  await emit(prepared.buffer);
}

async function watermarkRender() {
  const { header, parts: [source, watermark] } = framedInput(
    2, SOURCE_BYTES + PREPARED_WATERMARK_BYTES + MAX_HEADER_BYTES + 4,
  );
  if (!IMAGE_FORMATS.includes(header.format)) throw new CodecInputError('the prepared header names no output format');
  const { maxDimension = null } = header;
  if (maxDimension !== null && !(Number.isSafeInteger(maxDimension) && maxDimension > 0 && maxDimension <= SOURCE_SIDE)) {
    throw new CodecInputError('the prepared header has an invalid maxDimension');
  }
  const { engine, bounded } = await imaging();
  const options = engine.normalizeWatermarkOptions(header.options, { requireOutputCategory: false });
  const construct = bounded(SOURCE_PIXELS);
  await checkedImage(construct, source, 'source image');
  const prepared = await checkedImage(bounded(WATERMARK_PIXELS), watermark, 'prepared watermark');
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

const OPERATIONS = Object.freeze({
  zip_encode: zipEncode,
  zip_inspect: () => zipList(false),
  zip_verify: () => zipList(true),
  watermark_prepare: watermarkPrepare,
  watermark_render: watermarkRender,
  image_inspect: imageInspect,
});

const args = process.argv.slice(2);
const operation = args.length === 1 && Object.hasOwn(OPERATIONS, args[0]) ? OPERATIONS[args[0]] : null;
if (!operation) {
  process.stderr.write(`usage: codec-adapter.js ${Object.keys(OPERATIONS).join(' | ')}\n`);
  process.exitCode = 2;
} else {
  try {
    await operation();
  } catch (err) {
    // The renderer wraps decoder errors; their cause says what failed.
    const cause = err.cause?.message ? ` (${err.cause.message})` : '';
    process.stderr.write(`codec-adapter ${args[0]}: ${err.message}${cause}\n`);
    process.exitCode = 1;
  }
}
