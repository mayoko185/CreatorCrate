// `convert_render` of the codec adapter (src/native/codec-adapter.js): every
// Convert format from still and animated sources, the facts it reports of the
// image it writes, and how it refuses and dies. That its images are those the
// outgoing Convert publishes is compared in asset-processing-service.test.js.
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { closeSync, mkdtempSync, openSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { decode as decodeBmp, encode as encodeBmp } from '@nktkas/bmp';
import sharp from 'sharp';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { CONVERSION_FORMATS } from '../src/services/asset-processing-contracts.js';
import { inspectSourceAnimation } from '../src/services/source-animation.js';
import { CODEC_ADAPTER, convertRender, prepareConversion } from './helpers/convert-adapter.js';

const MIME = { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', bmp: 'image/bmp', gif: 'image/gif', webp: 'image/webp' };
const ANIMATED_FORMATS = ['gif', 'webp'];

let dir;
const sources = {};

beforeAll(async () => {
  dir = mkdtempSync(path.join(tmpdir(), 'creatorcrate-convert-render-'));
  // Half transparent, so that flattening to JPEG and BMP is visible.
  const translucent = Buffer.alloc(6 * 4 * 4);
  for (let at = 0; at < translucent.length; at += 4) translucent.set([200, 40, 10, at % 8 ? 255 : 0], at);
  const still = sharp(translucent, { raw: { width: 6, height: 4, channels: 4 } });
  const frames = Buffer.concat([[255, 0, 0], [0, 0, 255]].map((rgb) => Buffer.concat(Array.from({ length: 6 * 4 }, () => Buffer.from(rgb)))));
  const animated = () => sharp(frames, { raw: { width: 6, height: 8, channels: 3, pageHeight: 4 } });
  sources.png = await still.clone().png().toBuffer();
  sources.webp = await still.clone().webp({ quality: 90 }).toBuffer();
  sources.gif = await still.clone().gif().toBuffer();
  sources.jpg = await still.clone().jpeg().toBuffer();
  // Orientation 6 stands the image on its side for a viewer that reads it.
  sources.jpeg = await still.clone().jpeg().withMetadata({ orientation: 6 }).toBuffer();
  sources.bmp = Buffer.from(encodeBmp(
    { width: 6, height: 4, channels: 3, data: new Uint8Array(await still.clone().removeAlpha().raw().toBuffer()) },
    { bitsPerPixel: 24, compression: 0 },
  ));
  sources.animatedGif = await animated().gif({ delay: [100, 100] }).toBuffer();
  sources.animatedWebp = await animated().webp({ loop: 0, delay: [100, 100], lossless: true }).toBuffer();
});
afterAll(() => rmSync(dir, { recursive: true, force: true }));

const render = (source, sourceExtension, format, quality = 85) => convertRender(dir, source, { sourceExtension, options: { format, quality } });

async function pixels(image, format) {
  if (format === 'bmp') {
    const { width, height, channels, data } = decodeBmp(new Uint8Array(image));
    return { width, height, channels, data: Buffer.from(data) };
  }
  const { data, info } = await sharp(image, { animated: true }).raw().toBuffer({ resolveWithObject: true });
  return { width: info.width, height: info.height, channels: info.channels, data };
}

describe('codec adapter convert_render', () => {
  it('covers exactly the formats Convert offers', () => {
    expect([...CONVERSION_FORMATS].sort()).toEqual(Object.keys(MIME).sort());
  });

  describe.each(CONVERSION_FORMATS)('to %s', (format) => {
    it.each(['png', 'jpg', 'jpeg', 'bmp', 'gif', 'webp', 'animatedGif', 'animatedWebp'])('converts %s and reports what it wrote', async (name) => {
      const extension = name.startsWith('animated') ? name.slice('animated'.length).toLowerCase() : name;
      const { status, stderr, facts, image } = render(sources[name], extension, format);
      expect([status, stderr]).toEqual([0, '']);
      expect(facts).toEqual({
        width: 6,
        height: 4,
        byte_size: image.length,
        mime_type: MIME[format],
        // What a scan of the published file would record, so that it finds nothing to update.
        source_animated: ANIMATED_FORMATS.includes(format) ? false : null,
      });
      expect(facts.source_animated).toBe(inspectSourceAnimation(image, format));
      const written = await pixels(image, format);
      // One frame, and an orientation that is not applied, as Convert does it.
      expect([written.width, written.height]).toEqual([6, 4]);
      if (name.startsWith('animated')) {
        expect(written.data[0]).toBeGreaterThan(200);
        expect(written.data[2]).toBeLessThan(60);
      }
    });
  });

  it('flattens transparency to JPEG and BMP alone, and keeps no metadata', async () => {
    for (const format of ['jpg', 'jpeg', 'bmp']) expect((await pixels(render(sources.png, 'png', format).image, format)).channels).toBe(3);
    for (const format of ['png', 'webp', 'gif']) expect((await pixels(render(sources.png, 'png', format).image, format)).channels).toBe(4);
    const metadata = await sharp(render(sources.jpeg, 'jpeg', 'jpg').image).metadata();
    expect([metadata.orientation, metadata.exif]).toEqual([undefined, undefined]);
  });

  it('honours quality only where the format has one', async () => {
    const noise = await sharp({ create: { width: 64, height: 64, channels: 3, background: 'gray', noise: { type: 'gaussian', mean: 128, sigma: 40 } } }).png().toBuffer();
    const sizes = (format) => [1, 95].map((quality) => render(noise, 'png', format, quality).image);
    for (const format of ['jpg', 'webp']) {
      const [low, high] = sizes(format);
      expect(low.length).toBeLessThan(high.length);
    }
    for (const format of ['png', 'gif', 'bmp']) {
      const [low, high] = sizes(format);
      expect(low.equals(high)).toBe(true);
    }
  });

  it('fails for a source it cannot decode and writes nothing', () => {
    for (const [source, extension] of [
      [Buffer.from('not an image'), 'png'],
      [Buffer.from('not an image'), 'bmp'],
      [Buffer.from('not an image'), 'webp'],
      [sources.gif.subarray(0, 20), 'gif'],
      [Buffer.alloc(0), 'jpg'],
    ]) {
      const { status, stdout, stderr } = render(source, extension, 'png');
      expect([status, stdout.length]).toEqual([1, 0]);
      expect(stderr).toMatch(/^codec-adapter convert_render: /);
    }
  });

  it('refuses a header that is not a Convert, or not the one the worker wrote', () => {
    const header = { sourceExtension: 'png', options: { format: 'webp', quality: 85 } };
    for (const [wrong, reason] of [
      [{ ...header, sourceExtension: 'tiff' }, 'not a supported source image'],
      [{ ...header, sourceExtension: undefined }, 'invalid Convert settings'],
      [{ ...header, options: { format: 'avif', quality: 85 } }, 'Conversion format must be one of'],
      [{ ...header, options: { format: 'webp' } }, 'invalid Convert settings'],
      [{ ...header, options: { format: 'webp', quality: 96 } }, 'Quality must be an integer from 1 to 95'],
      [{ ...header, options: { format: 'webp', quality: 0 } }, 'Quality must be an integer from 1 to 95'],
      [{ ...header, options: { format: 'webp', quality: 85, lossless: true } }, 'invalid Convert settings'],
      [{ ...header, parts: [sources.png.length - 1] }, 'part sizes matching the input'],
    ]) {
      const { status, stdout, stderr } = convertRender(dir, sources.png, wrong);
      expect([status, stdout.length]).toEqual([1, 0]);
      expect(stderr).toContain(reason);
    }
    const { status, stderr } = convertRender(dir, sources.png, header, { expected: 7 });
    expect(status).toBe(1);
    expect(stderr).toContain('is not the expected 7');
  });

  it('dies when it is killed, without a complete image and without a file of its own', async () => {
    const width = 3000;
    const large = Buffer.from(encodeBmp(
      { width, height: width, channels: 3, data: new Uint8Array(width * width * 3) }, { bitsPerPixel: 24, compression: 0 },
    ));
    const { file, headerBytes } = prepareConversion(dir, large, { sourceExtension: 'bmp', options: { format: 'png', quality: 85 } });
    const before = readdirSync(dir).sort();
    const stdin = openSync(file, 'r');
    const child = spawn(process.execPath, [CODEC_ADAPTER, 'convert_render', String(headerBytes)], { stdio: [stdin, 'pipe', 'pipe'] });
    closeSync(stdin);
    let written = 0;
    child.stdout.on('data', (chunk) => { written += chunk.length; });
    setTimeout(() => child.kill('SIGKILL'), 50);
    const [code, signal] = await once(child, 'close');
    expect([code, signal, written]).toEqual([null, 'SIGKILL', 0]);
    expect(readdirSync(dir).sort()).toEqual(before);
  });

  it('takes its source from standard input alone', () => {
    const file = path.join(dir, 'path-argument');
    writeFileSync(file, sources.png);
    expect(convertRender(dir, sources.png, { sourceExtension: 'png', options: { format: 'webp', quality: 85 } }, { expected: file }).status).toBe(2);
  });
});
