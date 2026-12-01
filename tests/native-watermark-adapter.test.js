// The fixed codec adapter's Watermark operations run as the native worker
// runs them: one operation argument, a private prepared file as standard
// input, one encoded image or one inspection on standard output. Renditions
// are compared with the existing renderer run in this process with the
// application's own Sharp settings, by decoded pixels.
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { closeSync, mkdtempSync, openSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import sharp from 'sharp';
import { afterEach, describe, expect, it } from 'vitest';
import {
  normalizeWatermarkOptions, prepareWatermark, renderWatermarkedImage,
} from '../src/services/watermark-engine.js';

const ADAPTER = fileURLToPath(new URL('../src/native/codec-adapter.js', import.meta.url));
const MIB = 1024 * 1024;

const created = [];
function scratch() {
  const dir = mkdtempSync(path.join(tmpdir(), 'creatorcrate-watermark-adapter-'));
  created.push(dir);
  return dir;
}
afterEach(() => {
  while (created.length) rmSync(created.pop(), { recursive: true, force: true });
});

let files = 0;
// The prepared input layout the worker writes.
function framed(dir, parts, header) {
  const json = Buffer.from(JSON.stringify({ ...header, parts: parts.map((part) => part.length) }));
  const length = Buffer.alloc(4);
  length.writeUInt32BE(json.length);
  const file = path.join(dir, `framed-${++files}`);
  writeFileSync(file, Buffer.concat([...parts, json, length]));
  return file;
}

function raw(dir, bytes) {
  const file = path.join(dir, `raw-${++files}`);
  writeFileSync(file, bytes);
  return file;
}

function run(operation, inputFile) {
  const fd = openSync(inputFile, 'r');
  try {
    const result = spawnSync(process.execPath, [ADAPTER, operation], { stdio: [fd, 'pipe', 'pipe'], maxBuffer: 256 * MIB });
    return { status: result.status, stdout: result.stdout, stderr: result.stderr.toString('utf8') };
  } finally {
    closeSync(fd);
  }
}

const digest = (bytes) => createHash('sha256').update(bytes).digest('hex');

async function decoded(bytes) {
  const metadata = await sharp(bytes).metadata();
  const { data, info } = await sharp(bytes).raw().toBuffer({ resolveWithObject: true });
  return {
    format: metadata.format, width: info.width, height: info.height, channels: info.channels, pixels: digest(data),
  };
}

// A smooth gradient with a diagonal stripe: lossy encoders and resampling
// have real work, and orientation and placement change the pixels.
async function photo(width, height, format, { orientation } = {}) {
  const data = Buffer.alloc(width * height * 3);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const at = (y * width + x) * 3;
      data[at] = (x * 255) / width;
      data[at + 1] = (y * 255) / height;
      data[at + 2] = (x + y) % 64 < 8 ? 255 : 40;
    }
  }
  let image = sharp(data, { raw: { width, height, channels: 3 } });
  image = format === 'png' ? image.png() : format === 'jpeg' ? image.jpeg({ quality: 92 }) : image.webp({ quality: 90 });
  if (orientation) image = image.withMetadata({ orientation });
  return image.toBuffer();
}

// A watermark with a transparent border around a two-colour mark.
async function watermarkImage() {
  const mark = await sharp({ create: { width: 120, height: 40, channels: 4, background: { r: 250, g: 250, b: 250, alpha: 1 } } })
    .composite([{
      input: await sharp({ create: { width: 60, height: 40, channels: 4, background: { r: 200, g: 20, b: 20, alpha: 0.8 } } }).png().toBuffer(),
      left: 60,
      top: 0,
    }]).png().toBuffer();
  return sharp({ create: { width: 160, height: 80, channels: 4, background: { r: 0, g: 0, b: 0, alpha: 0 } } })
    .composite([{ input: mark, left: 20, top: 20 }]).png().toBuffer();
}

// The existing renderer as production calls it: the watermark prepared once,
// each output rendered with its own maximum dimension.
async function reference(source, watermark, rawOptions, format, maxDimension) {
  const options = normalizeWatermarkOptions(rawOptions, { requireOutputCategory: false });
  const prepared = await prepareWatermark(watermark, sharp, options.trimWatermark);
  return renderWatermarkedImage({
    baseInput: source, watermarkInput: prepared, options: { ...options, maxDimension }, outputFormat: format,
  });
}

function prepareThroughAdapter(dir, watermark, options) {
  const prepared = run('watermark_prepare', framed(dir, [watermark], { options }));
  expect(prepared.stderr).toBe('');
  expect(prepared.status).toBe(0);
  return prepared.stdout;
}

function renderThroughAdapter(dir, source, prepared, options, format, maxDimension) {
  return run('watermark_render', framed(dir, [source, prepared], { options, format, maxDimension }));
}

describe('codec adapter watermark_prepare', () => {
  it.each([[true], [false]])('prepares the watermark as prepareWatermark does (trim %s)', async (trimWatermark) => {
    const dir = scratch();
    const watermark = await watermarkImage();
    const prepared = prepareThroughAdapter(dir, watermark, { trimWatermark });
    const expected = await prepareWatermark(watermark, sharp, trimWatermark);
    expect(await decoded(prepared)).toEqual(await decoded(expected.buffer));
    expect((await sharp(prepared).metadata()).width).toBe(trimWatermark ? 120 : 160);
  });
});

describe('codec adapter watermark_render', () => {
  const cases = [
    {
      name: 'landscape PNG to WebP at full size, bottom right',
      source: [1600, 900, 'png'], options: { position: 'br', opacity: 0.65 }, format: 'webp', maxDimension: null, size: [1600, 900],
    },
    {
      name: 'EXIF-rotated portrait JPEG to JPEG, resized, top left',
      source: [900, 600, 'jpeg', { orientation: 6 }], options: { position: 'tl', quality: 85, scale: 0.3 }, format: 'jpeg', maxDimension: 500, size: [333, 500],
    },
    {
      name: 'square WebP to PNG, watermark before resize, centred and faint',
      source: [800, 800, 'webp'], options: { position: 'c', opacity: 0.4, watermarkBeforeResize: true }, format: 'png', maxDimension: 300, size: [300, 300],
    },
    {
      name: 'tall PNG to lossless WebP in social mode without trimming',
      source: [500, 1400, 'png'], options: { mode: 'social', position: 'bl', trimWatermark: false, webpLossless: true }, format: 'webp', maxDimension: 1100, size: [393, 1100],
    },
  ];

  it.each(cases)('renders $name as the existing renderer does', async ({ source: spec, options, format, maxDimension, size }) => {
    const dir = scratch();
    const source = await photo(...spec);
    const watermark = await watermarkImage();
    const prepared = prepareThroughAdapter(dir, watermark, options);
    const rendered = renderThroughAdapter(dir, source, prepared, options, format, maxDimension);
    expect(rendered.stderr).toBe('');
    expect(rendered.status).toBe(0);
    const expected = await reference(source, watermark, options, format, maxDimension);
    const actual = await decoded(rendered.stdout);
    expect(actual).toEqual(await decoded(expected.buffer));
    expect([actual.format, actual.width, actual.height]).toEqual([format, ...size]);
    // The watermark is there: the same source rendered without it differs.
    const unmarked = await sharp(source).rotate().resize(maxDimension ? { width: maxDimension, height: maxDimension, fit: 'inside' } : undefined)
      .raw().toBuffer();
    expect(actual.pixels).not.toBe(digest(unmarked));
  });

  it('places the watermark where the renderer geometry says', async () => {
    const dir = scratch();
    const source = await photo(1000, 600, 'png');
    const options = { position: 'br', opacity: 1 };
    const prepared = prepareThroughAdapter(dir, await watermarkImage(), options);
    const rendered = renderThroughAdapter(dir, source, prepared, options, 'png', null);
    const expected = await reference(source, await watermarkImage(), options, 'png', null);
    const { left, top, width, height } = expected.watermark.geometry.visibleOverlay;
    expect(left + width).toBeLessThanOrEqual(1000);
    expect(top + height).toBeLessThanOrEqual(600);
    expect(left).toBeGreaterThan(500);
    // Compositing adds an alpha channel to the opaque RGB source.
    const crop = (bytes, region) => sharp(bytes).extract(region).removeAlpha().raw().toBuffer();
    // Inside the overlay the rendition differs from the source; in the
    // opposite corner it does not.
    const inside = { left, top, width, height };
    expect(digest(await crop(rendered.stdout, inside))).not.toBe(digest(await crop(source, inside)));
    const corner = { left: 0, top: 0, width: 100, height: 100 };
    expect(digest(await crop(rendered.stdout, corner))).toBe(digest(await crop(source, corner)));
  });

  it('refuses invalid sources and watermarks', async () => {
    const dir = scratch();
    const source = await photo(300, 200, 'png');
    const watermark = await watermarkImage();
    const prepared = prepareThroughAdapter(dir, watermark, {});
    const notImage = Buffer.concat([Buffer.from('89504e470d0a1a0a', 'hex'), Buffer.from('not really a png')]);
    for (const [result, message] of [
      [renderThroughAdapter(dir, notImage, prepared, {}, 'png', null), /^codec-adapter watermark_render: /],
      [renderThroughAdapter(dir, source, notImage, {}, 'png', null), /^codec-adapter watermark_render: /],
      [run('watermark_prepare', framed(dir, [notImage], { options: {} })), /^codec-adapter watermark_prepare: /],
      [run('watermark_prepare', framed(dir, [Buffer.from('GIF89a')], { options: {} })), /^codec-adapter watermark_prepare: /],
      [renderThroughAdapter(dir, source, prepared, { position: 'nowhere' }, 'png', null), /watermark position is unsupported/],
      [renderThroughAdapter(dir, source, prepared, {}, 'gif', null), /names no output format/],
      [renderThroughAdapter(dir, source, prepared, {}, 'png', 0), /invalid maxDimension/],
      [run('watermark_render', framed(dir, [source], { options: {}, format: 'png' })), /must list 2 part sizes/],
      [run('watermark_render', raw(dir, Buffer.from('xx'))), /no header/],
    ]) {
      expect(result.status).toBe(1);
      expect(result.stdout.length).toBe(0);
      expect(result.stderr).toMatch(message);
    }
  }, 60_000);

  it('refuses images above the pixel and side bounds before decoding them', async () => {
    const dir = scratch();
    // Small compressed files that would decode to large rasters.
    const solid = (width, height) => sharp({ create: { width, height, channels: 3, background: '#808080' } }).png({ compressionLevel: 9 }).toBuffer();
    const huge = await solid(8000, 8000);
    expect(huge.length).toBeLessThan(2 * MIB);
    const wide = await solid(20_000, 8);
    const prepared = prepareThroughAdapter(dir, await watermarkImage(), {});
    const tooMany = renderThroughAdapter(dir, huge, prepared, {}, 'png', null);
    expect(tooMany.status).toBe(1);
    expect(tooMany.stderr).toMatch(/pixel limit/i);
    const tooWide = renderThroughAdapter(dir, wide, prepared, {}, 'png', null);
    expect(tooWide.status).toBe(1);
    expect(tooWide.stderr).toMatch(/20000x8, outside 1 to 16384 pixels per side/);
    const bigMark = run('watermark_prepare', framed(dir, [await solid(5000, 5000)], { options: {} }));
    expect(bigMark.status).toBe(1);
    expect(bigMark.stderr).toMatch(/pixel limit/i);
    // The decoder enforces the bound, not only the header check: a prepared
    // watermark is decoded under the watermark bound too.
    const viaRender = renderThroughAdapter(dir, await photo(300, 200, 'png'), await solid(5000, 5000), {}, 'png', null);
    expect(viaRender.status).toBe(1);
    expect(viaRender.stderr).toMatch(/pixel limit/i);
  }, 60_000);
});

// The scaled watermark overlay follows the composite size and the
// watermark's aspect ratio, so a small source and watermark can ask for an
// overlay beyond the decoded bounds. The trace preload reports each resize
// Sharp accepts and each resizing pipeline it executes.
describe('codec adapter intermediate bounds', () => {
  const TRACE = pathToFileURL(fileURLToPath(new URL('./helpers/sharp-resize-trace.js', import.meta.url))).href;
  const opaque = (width, height) => sharp({ create: { width, height, channels: 4, background: { r: 30, g: 60, b: 200, alpha: 1 } } }).png().toBuffer();
  const sourceImage = (width, height) => sharp({ create: { width, height, channels: 3, background: '#b0b0b0' } }).png().toBuffer();

  function renderTraced(dir, source, prepared, options, format, maxDimension) {
    const fd = openSync(framed(dir, [source, prepared], { options, format, maxDimension }), 'r');
    try {
      const result = spawnSync(process.execPath, ['--import', TRACE, ADAPTER, 'watermark_render'], { stdio: [fd, 'pipe', 'pipe'], maxBuffer: 256 * MIB });
      const stderr = result.stderr.toString('utf8');
      const traced = (event) => [...stderr.matchAll(new RegExp(`^trace: resize (\\d+)x(\\d+) ${event}$`, 'gm'))].map(([, w, h]) => `${w}x${h}`);
      return {
        status: result.status, stdout: result.stdout, accepted: traced('accepted'), executed: traced('executed'),
        errors: stderr.split('\n').filter((line) => line && !line.startsWith('trace: ')),
      };
    } finally {
      closeSync(fd);
    }
  }

  async function refused(overlay, message, { source, watermark, options, maxDimension = null }) {
    const dir = scratch();
    const prepared = prepareThroughAdapter(dir, watermark, options);
    const result = renderTraced(dir, source, prepared, options, 'png', maxDimension);
    expect(result.status).toBe(1);
    expect(result.stdout.length).toBe(0);
    expect(result.errors).toHaveLength(1);
    expect(result.errors[0]).toMatch(/^codec-adapter watermark_render: The selected image could not be watermarked\. /);
    expect(result.errors[0]).toContain(message);
    // Refused when requested: Sharp never accepted the overlay resize, so no
    // resizing pipeline ran (the source's own pipelines do not resize here).
    expect(result.errors[0]).toContain(overlay);
    expect(result.accepted).toEqual([]);
    expect(result.executed).toEqual([]);
  }

  it.each([
    ['after', null],
    ['before', 500],
  ])('refuses the extreme-aspect overlay before producing it (watermark %s resize)', async (_, maxDimension) => {
    // 16000x10 source, 10x200 watermark: a 10% width-basis overlay is
    // 1600x32000, 51.2 megapixels and 32000 pixels tall.
    const options = { scale: 4, scaleBasis: 'width', watermarkBeforeResize: maxDimension !== null };
    await refused('1600x32000', 'a resize to 1600x32000 is outside 1 to 16384 pixels per side', {
      source: await sourceImage(16_000, 10), watermark: await opaque(10, 200), options, maxDimension,
    });
  }, 60_000);

  it('refuses an overlay above the side bound within the pixel bound', async () => {
    // 1600x17600 is 28.2 megapixels.
    await refused('1600x17600', 'a resize to 1600x17600 is outside 1 to 16384 pixels per side', {
      source: await sourceImage(16_000, 10), watermark: await opaque(10, 110), options: { scaleBasis: 'width' },
    });
    await refused('16385x163', 'a resize to 16385x163 is outside 1 to 16384 pixels per side', {
      source: await sourceImage(200, 100), watermark: await opaque(1000, 10), options: { fixedWatermarkWidthPx: 16_385 },
    });
  }, 60_000);

  it('refuses an overlay above the pixel bound within the side bound', async () => {
    // 10002x5001 is 50,020,002 pixels, each side within 16384.
    await refused('10002x5001', 'a resize to 10002x5001 exceeds 50000000 pixels', {
      source: await sourceImage(200, 100), watermark: await opaque(2, 1), options: { fixedWatermarkWidthPx: 10_002 },
    });
  }, 60_000);

  it.each([
    ['a highly asymmetric source within the bounds', [16_000, 10], [10, 40], { scaleBasis: 'width' }, '1600x6400'],
    ['an overlay exactly at the side bound', [200, 100], [1000, 10], { fixedWatermarkWidthPx: 16_384 }, '16384x163'],
  ])('renders %s as the renderer does', async (_, [width, height], [wmWidth, wmHeight], options, overlay) => {
    const dir = scratch();
    const source = await sourceImage(width, height);
    const watermark = await opaque(wmWidth, wmHeight);
    const prepared = prepareThroughAdapter(dir, watermark, options);
    const result = renderTraced(dir, source, prepared, options, 'png', null);
    expect(result.errors).toEqual([]);
    expect(result.status).toBe(0);
    expect(result.accepted).toContain(overlay);
    expect(result.executed).toContain(overlay);
    const expected = await reference(source, watermark, options, 'png', null);
    expect(`${expected.watermark.width}x${expected.watermark.height}`).toBe(overlay);
    expect(await decoded(result.stdout)).toEqual(await decoded(expected.buffer));
  }, 120_000);
});

describe('codec adapter image_inspect', () => {
  it.each([['png'], ['jpeg'], ['webp']])('reports a %s image as an independent decode does', async (format) => {
    const dir = scratch();
    const image = await photo(640, 360, format);
    const result = run('image_inspect', raw(dir, image));
    expect(result.status).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual({ ...(await decoded(image)), orientation: null, exif: false, icc: false });
  });

  it('reports orientation and EXIF metadata', async () => {
    const dir = scratch();
    const result = run('image_inspect', raw(dir, await photo(64, 32, 'jpeg', { orientation: 6 })));
    expect(result.status).toBe(0);
    expect(JSON.parse(result.stdout)).toMatchObject({ width: 64, height: 32, orientation: 6, exif: true });
  });

  it('refuses incomplete and invalid images', async () => {
    const dir = scratch();
    const image = await photo(640, 360, 'png');
    for (const bytes of [image.subarray(0, image.length - 40), image.subarray(0, 30), Buffer.from('plain text'), Buffer.alloc(0)]) {
      const result = run('image_inspect', raw(dir, bytes));
      expect(result.status).toBe(1);
      expect(result.stdout.length).toBe(0);
      expect(result.stderr).toMatch(/^codec-adapter image_inspect: /);
    }
  });
});
