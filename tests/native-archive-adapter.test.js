// The fixed codec adapter's Archive operations run as the native worker runs
// them: the operation and the value the worker expects, a private prepared
// file as standard input, one encoded member, one container or a listing on
// standard output. Members are compared with the existing Archive renderer run
// in this process, by decoded pixels.
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync, openSync, closeSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import sharp from 'sharp';
import { encode as encodeBmp } from '@nktkas/bmp';
import { afterEach, describe, expect, it } from 'vitest';
import { renderArchiveImage } from '../src/services/asset-processing-service.js';
import { read7zArchiveEntries } from '../src/services/watermark-7z.js';
import { read7zEntryNames } from './helpers/seven-zip.js';

const ADAPTER = fileURLToPath(new URL('../src/native/codec-adapter.js', import.meta.url));
const SEVEN_Z_SIGNATURE = Buffer.from([0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]);

const created = [];
afterEach(() => {
  while (created.length) rmSync(created.pop(), { recursive: true, force: true });
});

function prepared(bytes) {
  const dir = mkdtempSync(path.join(tmpdir(), 'creatorcrate-archive-adapter-'));
  created.push(dir);
  const file = path.join(dir, 'input');
  writeFileSync(file, bytes);
  return file;
}

function withLength(json) {
  const length = Buffer.alloc(4);
  length.writeUInt32BE(json.length);
  return [json, length];
}

// The archive_render prepared input: the source, then its header.
function renderInput(source, sourceExtension, options) {
  const json = Buffer.from(JSON.stringify({ parts: [source.length], sourceExtension, options }));
  return prepared(Buffer.concat([source, ...withLength(json)]));
}

// The zip_encode prepared input, which sevenzip_encode shares, and the
// manifest length the worker passes with it.
function encodeInput(entries) {
  const json = Buffer.from(JSON.stringify({ entries: entries.map(({ name, buffer }) => ({ name, size: buffer.length })) }));
  return [prepared(Buffer.concat([...entries.map(({ buffer }) => buffer), ...withLength(json)])), String(json.length)];
}

function run(operation, inputFile, ...values) {
  const fd = openSync(inputFile, 'r');
  try {
    const result = spawnSync(process.execPath, [ADAPTER, operation, ...values], { stdio: [fd, 'pipe', 'pipe'] });
    return { status: result.status, stdout: result.stdout, stderr: result.stderr.toString('utf8') };
  } finally {
    closeSync(fd);
  }
}

async function decoded(bytes) {
  const { format } = await sharp(bytes).metadata();
  const { data, info } = await sharp(bytes).raw().toBuffer({ resolveWithObject: true });
  return { format, width: info.width, height: info.height, channels: info.channels, data };
}

// A translucent gradient, so lossy encoders have real work and alpha survives
// only where the format keeps it.
async function source(format, { orientation } = {}) {
  const pixels = Buffer.alloc(48 * 32 * 4);
  for (let i = 0; i < pixels.length; i += 4) {
    pixels[i] = (i * 17 + (i >> 4)) % 256;
    pixels[i + 1] = (i * 31 + (i >> 6)) % 256;
    pixels[i + 2] = (i * 47 + (i >> 8)) % 256;
    pixels[i + 3] = 100 + (i % 156);
  }
  let image = sharp(pixels, { raw: { width: 48, height: 32, channels: 4 } })[format]();
  if (orientation) image = image.withMetadata({ orientation });
  return image.toBuffer();
}

const bmp = Buffer.from(encodeBmp({
  width: 2, height: 2, channels: 3, data: new Uint8Array([255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]),
}, { bitsPerPixel: 24 }));

describe('codec adapter archive_render', () => {
  it.each([
    ['PNG to JPEG', 'png', { imageFormat: 'jpeg', quality: 80 }],
    ['EXIF-rotated JPEG to lossy WebP', 'jpeg', { imageFormat: 'webp', quality: 37, lossless: false }],
    ['PNG to lossless WebP', 'png', { imageFormat: 'webp', quality: 90, lossless: true }],
    ['WebP to PNG', 'webp', { imageFormat: 'png' }],
  ])('renders %s as the Archive renderer does', async (_, sourceFormat, options) => {
    const sourceBuffer = await source(sourceFormat, { orientation: sourceFormat === 'jpeg' ? 6 : undefined });
    const extension = sourceFormat === 'jpeg' ? 'jpg' : sourceFormat;
    const result = run('archive_render', renderInput(sourceBuffer, extension, options));
    expect(result.stderr).toBe('');
    expect(result.status).toBe(0);
    const expected = await renderArchiveImage({ sourceBuffer, sourceExtension: extension, ...options });
    const actual = await decoded(result.stdout);
    expect(actual).toEqual(await decoded(expected));
    expect(actual.format).toBe(options.imageFormat);
    expect([actual.width, actual.height]).toEqual(sourceFormat === 'jpeg' ? [32, 48] : [48, 32]);
    if (options.lossless || options.imageFormat === 'png') {
      expect(actual.data).toEqual((await decoded(sourceBuffer)).data);
    }
  });

  it('applies the requested quality', async () => {
    const sourceBuffer = await source('png');
    const [low, high] = [5, 100].map((quality) => run('archive_render',
      renderInput(sourceBuffer, 'png', { imageFormat: 'jpeg', quality })).stdout);
    expect(high.length).toBeGreaterThan(low.length);
    expect(await decoded(low)).toEqual(await decoded(await renderArchiveImage({
      sourceBuffer, sourceExtension: 'png', imageFormat: 'jpeg', quality: 5,
    })));
  });

  it('decodes a BMP source by its extension', async () => {
    const result = run('archive_render', renderInput(bmp, 'bmp', { imageFormat: 'png' }));
    expect(result.status).toBe(0);
    const actual = await decoded(result.stdout);
    expect([actual.width, actual.height]).toEqual([2, 2]);
    expect(await sharp(result.stdout).removeAlpha().raw().toBuffer())
      .toEqual(Buffer.from([255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]));
  });

  it.each([
    ['an unsupported member format', 'png', { imageFormat: 'gif' }, /Archive imageFormat must be jpeg, webp, or png/],
    ['a quality outside 1 to 100', 'png', { imageFormat: 'jpeg', quality: 0 }, /invalid jpeg member settings/],
    ['a PNG member with a quality', 'png', { imageFormat: 'png', quality: 80 }, /invalid png member settings/],
    ['a source extension Archive does not take', 'svg', { imageFormat: 'png' }, /no Archive source extension/],
  ])('refuses %s', async (_, extension, options, reason) => {
    const result = run('archive_render', renderInput(await source('png'), extension, options));
    expect(result.status).toBe(1);
    expect(result.stdout.length).toBe(0);
    expect(result.stderr).toMatch(reason);
  });

  it('fails on a source that does not decode', () => {
    const result = run('archive_render', renderInput(Buffer.from('not an image'), 'png', { imageFormat: 'png' }));
    expect(result.status).toBe(1);
    expect(result.stdout.length).toBe(0);
    expect(result.stderr).toMatch(/^codec-adapter archive_render: /);
  });
});

describe('codec adapter sevenzip_encode', () => {
  it('encodes the entries as a 7z container in manifest order', async () => {
    const names = ['page_03.jpg', 'a/page_01.jpg', 'page_01.jpg', 'z/nested/page_02.jpg'];
    const entries = await Promise.all(names.map(async (name, index) => ({
      name,
      buffer: await sharp({ create: { width: index + 1, height: 2, channels: 3, background: { r: index * 60, g: 20, b: 40 } } })
        .jpeg().toBuffer(),
    })));
    const result = run('sevenzip_encode', ...encodeInput(entries));
    expect(result.stderr).toBe('');
    expect(result.status).toBe(0);
    expect(result.stdout.subarray(0, 6)).toEqual(SEVEN_Z_SIGNATURE);
    expect(await read7zEntryNames(result.stdout)).toEqual(names);
    const members = await read7zArchiveEntries(result.stdout);
    expect(members).toHaveLength(entries.length);
    for (const member of members) expect(member.buffer).toEqual(entries.find(({ name }) => name === member.name).buffer);
  });

  it('refuses an unsafe member name', () => {
    const result = run('sevenzip_encode', ...encodeInput([{ name: '../escape.jpg', buffer: Buffer.from('member') }]));
    expect(result.status).toBe(1);
    expect(result.stdout.length).toBe(0);
    expect(result.stderr).toMatch(/Archive entry path is unsafe/);
  });
});

// The trailer's manifest length is compared with the worker's before the
// manifest is read, so a trailer reaching into member bytes, or past the
// input, never sizes the manifest buffer.
describe('codec adapter prepared manifest', () => {
  const member = Buffer.from('{"entries":[] member text');
  const json = Buffer.from(JSON.stringify({ entries: [{ name: 'a.jpg', size: member.length }] }));

  it.each([
    ['reaching into member bytes', member.length + json.length],
    ['beyond the input', 0xffffffff],
  ])('refuses a trailer length %s that differs from the expected length', (_, claimed) => {
    const length = Buffer.alloc(4);
    length.writeUInt32BE(claimed);
    for (const operation of ['zip_encode', 'sevenzip_encode']) {
      const result = run(operation, prepared(Buffer.concat([member, json, length])), String(json.length));
      expect(result.status).toBe(1);
      expect(result.stdout.length).toBe(0);
      expect(result.stderr).toBe(
        `codec-adapter ${operation}: the prepared manifest length ${claimed} is not the expected ${json.length}\n`,
      );
    }
  });

  it.each([
    ['no expected length', []],
    ['a negative length', ['-1']],
    ['a fractional length', ['1.5']],
    ['a length that is not a number', ['n']],
    ['two lengths', ['1', '1']],
  ])('is a usage error with %s', (_, values) => {
    const [file, expected] = encodeInput([{ name: 'a.jpg', buffer: member }]);
    expect(run('zip_encode', file, expected).status).toBe(0);
    for (const operation of ['zip_encode', 'sevenzip_encode']) {
      const result = run(operation, file, ...values);
      expect(result.status).toBe(2);
      expect(result.stdout.length).toBe(0);
      expect(result.stderr).toMatch(/^usage: codec-adapter\.js zip_encode <manifest-bytes> \| zip_inspect <entries> /);
    }
  });
});

// The worker names the entry count of the archive it encoded; the existing
// ZIP reader's count from the end records is compared with it before any entry
// is listed.
describe('codec adapter listing entry count', () => {
  const entries = [{ name: 'a.jpg', buffer: Buffer.from('page a') }, { name: 'b.jpg', buffer: Buffer.from('page b') }];
  const archive = () => prepared(run('zip_encode', ...encodeInput(entries)).stdout);

  it('lists an archive that declares the expected count', () => {
    const file = archive();
    for (const [operation, values] of [['zip_inspect', ['2']], ['zip_verify', ['2']], ['zip_verify', []]]) {
      const result = run(operation, file, ...values);
      expect(result.stderr).toBe('');
      expect(result.status).toBe(0);
      expect(JSON.parse(result.stdout.toString('utf8')).entries.map(({ name }) => name)).toEqual(['a.jpg', 'b.jpg']);
    }
  });

  it.each([['fewer', 1], ['more', 3]])('refuses an archive that declares %s entries than expected', (_, expected) => {
    const file = archive();
    for (const operation of ['zip_inspect', 'zip_verify']) {
      const result = run(operation, file, String(expected));
      expect(result.status).toBe(1);
      expect(result.stdout.length).toBe(0);
      expect(result.stderr).toBe(`codec-adapter ${operation}: the archive declares 2 entries, not the expected ${expected}\n`);
    }
  });

  it('requires the count for zip_inspect', () => {
    const result = run('zip_inspect', archive());
    expect(result.status).toBe(2);
    expect(result.stdout.length).toBe(0);
  });
});
