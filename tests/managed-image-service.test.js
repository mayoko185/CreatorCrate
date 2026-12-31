import { describe, expect, it, vi } from 'vitest';
import crypto from 'node:crypto';
import { crc32 } from 'node:zlib';
import sharp from 'sharp';
import { MANAGED_IMAGE_LIMITS, revalidateCommittedManagedImageBuffer, validateManagedImageBuffer } from '../src/services/managed-image-service.js';
import { buildDerivativePipeline } from '../src/services/preview-service.js';
import { makeAnimatedWebp, makeSolidAnimatedWebp, rebuildWebp, setWebpCanvas,
  webpChunks as inspectWebpChunks } from './helpers/animated-webp.js';

const image = (format = 'png', width = 8, height = 6) => sharp({ create: {
  width, height, channels: 3, background: '#123456',
} }).toFormat(format).toBuffer();

describe('managed image validation', () => {
  async function invalid(bytes) {
    await expect(validateManagedImageBuffer(bytes)).rejects.toMatchObject({
      name: 'ManagedImageError', code: 'INVALID_IMAGE',
      message: 'A valid PNG, JPEG or WebP image, including bounded animated WebP, within the managed image limits is required.',
    });
  }
  // What is told of an accepted image, whose bytes stay as they were submitted.
  async function accepted(bytes) {
    const submitted = Buffer.from(bytes);
    const told = await validateManagedImageBuffer(bytes);
    expect(bytes.equals(submitted)).toBe(true);
    expect(told).toMatchObject({ sizeBytes: bytes.length, sha256: crypto.createHash('sha256').update(bytes).digest('hex') });
    return told;
  }

  function chunk(type, payload) {
    const result = Buffer.alloc(8 + payload.length + payload.length % 2);
    result.write(type); result.writeUInt32LE(payload.length, 4); payload.copy(result, 8);
    return result;
  }
  function appendWebp(bytes, tail) {
    const result = Buffer.concat([bytes, tail]);
    result.writeUInt32LE(result.length - 8, 4);
    return result;
  }
  function webpChunkTypes(bytes) {
    const types = [];
    for (let offset = 12; offset < bytes.length;) {
      types.push(bytes.toString('latin1', offset, offset + 4));
      const length = bytes.readUInt32LE(offset + 4);
      offset += 8 + length + length % 2;
    }
    return types;
  }
  function webpChunks(bytes) {
    const chunks = [];
    for (let offset = 12; offset < bytes.length;) {
      const length = bytes.readUInt32LE(offset + 4);
      const next = offset + 8 + length + length % 2;
      chunks.push(bytes.subarray(offset, next));
      offset = next;
    }
    return chunks;
  }
  function extendedWebp(bytes, flags, before = [], after = []) {
    const header = Buffer.alloc(10);
    header[0] = flags;
    header.writeUIntLE(7, 4, 3);
    header.writeUIntLE(5, 7, 3);
    return appendWebp(bytes.subarray(0, 12), Buffer.concat([
      chunk('VP8X', header), ...before, bytes.subarray(12), ...after,
    ]));
  }
  it.each([false, true])('checks extended VP8L actual transparency independently of both alpha hints (%s)', async (alpha) => {
    const bytes = await sharp({ create: { width: 8, height: 6, channels: 4,
      background: { r: 10, g: 20, b: 30, alpha: alpha ? 0.5 : 1 } } })
      .webp({ lossless: true }).toBuffer();
    expect(webpChunkTypes(bytes)).toEqual(['VP8L']);
    for (const hint of [false, true]) {
      const payload = Buffer.from(bytes);
      payload[24] = (payload[24] & ~0x10) | (hint ? 0x10 : 0);
      await invalid(extendedWebp(payload, alpha ? 0 : 0x10));
      const valid = extendedWebp(payload, alpha ? 0x10 : 0);
      expect(webpChunkTypes(valid)).toEqual(['VP8X', 'VP8L']);
      await accepted(valid);
    }
  });
  it.each([['ICCP', 0x20], ['EXIF', 0x08], ['XMP ', 0x04]])(
    'checks %s feature presence in both directions and preserves valid metadata', async (type, flag) => {
      const bytes = await image('webp');
      const metadata = await sharp(await image()).withMetadata().webp().toBuffer();
      const ancillary = type === 'XMP ' ? chunk(type, Buffer.from('<x:xmpmeta/>'))
        : webpChunks(metadata).find((part) => part.toString('latin1', 0, 4) === type);
      expect(ancillary).toBeInstanceOf(Buffer);
      const withChunk = (flags) => extendedWebp(bytes, flags,
        type === 'ICCP' ? [ancillary] : [], type === 'ICCP' ? [] : [ancillary]);
      await invalid(withChunk(0));
      await invalid(extendedWebp(bytes, flag));
      const valid = withChunk(flag);
      await accepted(valid);
    },
  );
  it('preserves valid unknown ancillary chunks', async () => {
    const bytes = extendedWebp(await image('webp'), 0, [], [chunk('test', Buffer.from('unknown'))]);
    await accepted(bytes);
  });
  it('rejects lossy WebP declaring alpha without ALPH even when Sharp decodes it', async () => {
    const bytes = await image('webp');
    expect(webpChunkTypes(bytes)).toEqual(['VP8 ']);
    const header = Buffer.alloc(10);
    header[0] = 0x10;
    header.writeUIntLE(7, 4, 3);
    header.writeUIntLE(5, 7, 3);
    const malformed = appendWebp(bytes.subarray(0, 12), Buffer.concat([
      chunk('VP8X', header), bytes.subarray(12),
    ]));
    expect(webpChunkTypes(malformed)).toEqual(['VP8X', 'VP8 ']);
    await expect(sharp(malformed).raw().toBuffer()).resolves.toBeInstanceOf(Buffer);
    await invalid(malformed);
  });
  it.each([false, true])('accepts ordinary lossless VP8L without ALPH (alpha=%s)', async (alpha) => {
    const bytes = await sharp({ create: { width: 8, height: 6, channels: alpha ? 4 : 3,
      background: { r: 10, g: 20, b: 30, alpha: alpha ? 0.5 : 1 } } })
      .webp({ lossless: true }).toBuffer();
    expect(webpChunkTypes(bytes)).toEqual(['VP8L']);
    expect((await sharp(bytes).metadata()).hasAlpha).toBe(alpha);
    await accepted(bytes);
  });
  it('rejects appended image chunks and nested complete WebP despite adjusted RIFF size', async () => {
    const bytes = await image('webp');
    await invalid(appendWebp(bytes, bytes.subarray(12)));
    await invalid(appendWebp(bytes, bytes));
    const lossless = await sharp(await image()).webp({ lossless: true }).toBuffer();
    await invalid(appendWebp(bytes, lossless.subarray(12)));
    await invalid(appendWebp(bytes, chunk('ALPH', Buffer.from([0]))));
    await invalid(appendWebp(bytes, chunk('ANMF', Buffer.alloc(16))));
  });
  it('rejects malformed WebP lengths, incomplete headers and missing/nonzero padding', async () => {
    const bytes = await image('webp');
    const oversized = chunk('XMP ', Buffer.from('x'));
    oversized.writeUInt32LE(0xffffffff, 4);
    await invalid(appendWebp(bytes, oversized));
    await invalid(appendWebp(bytes, Buffer.alloc(4)));
    const odd = chunk('XMP ', Buffer.from('x'));
    await invalid(appendWebp(bytes, odd.subarray(0, -1)));
    odd[odd.length - 1] = 1;
    await invalid(appendWebp(bytes, odd));
  });
  it.each([false, true])('preserves still WebP transparency and metadata (lossless=%s)', async (lossless) => {
    const bytes = await sharp({ create: { width: 8, height: 6, channels: 4,
      background: { r: 10, g: 20, b: 30, alpha: 0.5 } } })
      .withMetadata().webp({ lossless }).toBuffer();
    const extended = appendWebp(bytes, chunk('XMP ', Buffer.from('<x:xmpmeta/>')));
    extended[20] |= 0x04;
    const types = webpChunkTypes(extended);
    expect(types).toEqual(expect.arrayContaining(['VP8X', 'ICCP', 'EXIF', 'XMP ', lossless ? 'VP8L' : 'VP8 ']));
    expect(types.includes('ALPH')).toBe(!lossless);
    expect(extended[20] & 0x10).toBe(0x10);
    await accepted(extended);
  });

  it.each([['png', 'png', 'image/png'], ['jpeg', 'jpg', 'image/jpeg'], ['webp', 'webp', 'image/webp']])(
    'tells of a verified %s everything Core is told', async (format, extension, mimeType) => {
      expect(await accepted(await image(format))).toMatchObject({ extension, mimeType, width: 8, height: 6, animated: false, frameCount: 1 });
    });

  it.each(['png', 'jpeg', 'webp'])('rejects truncated %s pixel data', async (format) => {
    const bytes = await image(format, 100, 100);
    await invalid(bytes.subarray(0, Math.floor(bytes.length * 0.75)));
  });
  it('rejects garbage, SVG despite MIME spoofing, GIF and TIFF', async () => {
    await invalid(Buffer.from('not an image'));
    const svg = Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>');
    await invalid(svg);
    await invalid(await image('gif'));
    await invalid(await image('tiff'));
  });
  it('rejects APNG animation control even if the decoder would show only its default frame', async () => {
    const bytes = await image();
    const chunk = Buffer.alloc(20);
    chunk.writeUInt32BE(8); chunk.write('acTL', 4); chunk.writeUInt32BE(2, 8);
    chunk.writeUInt32BE(crc32(chunk.subarray(4, 16)), 16);
    await invalid(Buffer.concat([bytes.subarray(0, 33), chunk, bytes.subarray(33)]));
  });
  it('rejects missing JPEG EOI, concatenated images and MPO metadata', async () => {
    for (const format of ['png', 'jpeg', 'webp']) {
      const bytes = await image(format);
      await invalid(Buffer.concat([bytes, bytes]));
      if (format === 'jpeg') {
        await invalid(bytes.subarray(0, bytes.length - 2));
        const mpf = Buffer.from([0xff, 0xe2, 0, 6, 77, 80, 70, 0]);
        await invalid(Buffer.concat([bytes.subarray(0, 2), mpf, bytes.subarray(2)]));
      }
    }
  });
  it('accepts progressive JPEG without mistaking scan data for metadata', async () => {
    const bytes = await sharp(await image()).jpeg({ progressive: true }).toBuffer();
    expect((await accepted(bytes)).mimeType).toBe('image/jpeg');
  });
  it('accepts animated WebP but continues rejecting multi-page TIFF', async () => {
    const raw = Buffer.alloc(4 * 8 * 3, 100);
    raw.fill(200, 4 * 4 * 3);
    for (const format of ['tiff', 'webp']) {
      const bytes = await sharp(raw, { raw: { width: 4, height: 8, channels: 3, pageHeight: 4 } })
        .toFormat(format).toBuffer();
      expect((await sharp(bytes).metadata()).pages).toBe(2);
      if (format === 'webp') {
        expect(await accepted(bytes)).toMatchObject({ width: 4, height: 4, mimeType: 'image/webp', frameCount: 2 });
      } else await invalid(bytes);
    }
  });
  it('rejects encoded overflow and what is no image', async () => {
    await invalid(null);
    await invalid(Buffer.alloc(MANAGED_IMAGE_LIMITS.bytes + 1));
    await invalid(Buffer.alloc(0));
    await invalid([await image(), await image()]);
  });
  it('rejects excessive axes and pixels', async () => {
    await invalid(await image('png', 16_385, 1));
    await invalid(await image('png', 1, 16_385));
    await invalid(await image('png', 6400, 6400));
  });
  it('accepts the inclusive encoded-size and axis limits', async () => {
    const bytes = await image('png', 16_384, 1);
    const extra = Buffer.alloc(MANAGED_IMAGE_LIMITS.bytes - bytes.length);
    extra.writeUInt32BE(extra.length - 12);
    extra.write('raNd', 4); // Unknown ancillary chunk: valid PNG padding.
    extra.writeUInt32BE(crc32(extra.subarray(4, extra.length - 4)), extra.length - 4);
    const padded = Buffer.concat([bytes.subarray(0, -12), extra, bytes.subarray(-12)]);
    expect(await accepted(padded)).toMatchObject({ sizeBytes: MANAGED_IMAGE_LIMITS.bytes, width: 16_384 });
  });
  it('rejects inconsistent PNG dimensions even with a valid header checksum', async () => {
    const bytes = await image();
    bytes.writeUInt32BE(100, 16);
    bytes.writeUInt32BE(crc32(bytes.subarray(12, 29)), 29);
    await invalid(bytes);
  });
});

describe('managed animated WebP validation', () => {
  async function expectInvalid(bytes) {
    await expect(validateManagedImageBuffer(bytes)).rejects.toMatchObject({
      name: 'ManagedImageError', code: 'INVALID_IMAGE',
    });
  }

  it('preserves a real two-frame animation and reports canvas metadata', async () => {
    const bytes = await makeAnimatedWebp(2, { width: 5, height: 3, delay: [100, 65000], loop: 7 });
    const original = Buffer.from(bytes);
    const result = await validateManagedImageBuffer(bytes);
    expect(result).toMatchObject({ width: 5, height: 3, mimeType: 'image/webp',
      extension: 'webp', animated: true, frameCount: 2 });
    expect(bytes).toEqual(original);
    const metadata = await sharp(bytes, { animated: true }).metadata();
    expect(metadata).toMatchObject({ width: 5, height: 6, pageHeight: 3, pages: 2,
      delay: [100, 65000], loop: 7 });
  });

  it('accepts the full WebP delay and loop fields without timing normalization', async () => {
    const bytes = Buffer.from(await makeAnimatedWebp(3));
    const chunks = inspectWebpChunks(bytes);
    const anim = chunks.find((entry) => entry.type === 'ANIM');
    const frames = chunks.filter((entry) => entry.type === 'ANMF');
    bytes.writeUInt16LE(0xffff, anim.start + 4);
    for (const [index, duration] of [0, 1, 0xffffff].entries()) {
      bytes.writeUIntLE(duration, frames[index].start + 12, 3);
    }
    await expect(validateManagedImageBuffer(bytes)).resolves.toMatchObject({ animated: true, frameCount: 3 });
    expect(await sharp(bytes).metadata()).toMatchObject({ loop: 0xffff, delay: [0, 1, 0xffffff] });
  });

  it('cross-checks animated VP8L transparency against the VP8X alpha feature', async () => {
    const transparent = Buffer.from(await makeAnimatedWebp(2));
    const transparentVp8x = inspectWebpChunks(transparent).find((entry) => entry.type === 'VP8X');
    transparent[transparentVp8x.start] &= ~0x10;
    await expectInvalid(transparent);

    const opaque = Buffer.from(await makeAnimatedWebp(2, { transparent: false }));
    const opaqueVp8x = inspectWebpChunks(opaque).find((entry) => entry.type === 'VP8X');
    opaque[opaqueVp8x.start] |= 0x10;
    await expectInvalid(opaque);
  });

  it('accepts the animation-preserving Project preview generated from a real GIF', async () => {
    const sourceFrames = [];
    for (const background of ['#123456', '#654321', '#336699']) {
      sourceFrames.push(await sharp({ create: { width: 6, height: 4, channels: 3, background } }).png().toBuffer());
    }
    const gif = await sharp(sourceFrames, { join: { animated: true } }).gif({ delay: [100, 200, 300], loop: 5 }).toBuffer();
    const preview = await (await buildDerivativePipeline(gif, {
      width: 1600, height: 1600, quality: 85, animated: true,
    })).toBuffer();
    expect(await sharp(preview).metadata()).toMatchObject({ format: 'webp', pages: 3 });
    await expect(validateManagedImageBuffer(preview)).resolves.toMatchObject({
      mimeType: 'image/webp', width: 6, height: 4, animated: true, frameCount: 3,
    });
  });

  it('keeps one-frame WebP on still semantics', async () => {
    const result = await validateManagedImageBuffer(await image('webp', 3, 2));
    expect(result).toMatchObject({ width: 3, height: 2, animated: false, frameCount: 1 });
  });

  it('accepts a structurally animated one-frame WebP as animated', async () => {
    const bytes = await makeAnimatedWebp(2);
    const chunks = inspectWebpChunks(bytes);
    const frames = chunks.filter((entry) => entry.type === 'ANMF');
    const oneFrame = rebuildWebp(chunks.filter((entry) => entry.type !== 'ANMF').concat(frames.at(-1)));
    await expect(validateManagedImageBuffer(oneFrame)).resolves.toMatchObject({
      width: 2, height: 2, animated: true, frameCount: 1,
    });
  });

  it.each([2, 119, 120])('accepts %s bounded tiny frames', async (frameCount) => {
    const result = await validateManagedImageBuffer(await makeAnimatedWebp(frameCount, { width: 1, height: 1 }));
    expect(result).toMatchObject({ width: 1, height: 1, animated: true, frameCount });
  });

  it('rejects 121 frames before decode', async () => {
    await expectInvalid(await makeAnimatedWebp(121, { width: 1, height: 1 }));
  });

  it('keeps the canvas limit at 40M while allowing 100M cumulative animated pixels', () => {
    expect(MANAGED_IMAGE_LIMITS).toMatchObject({
      pixels: 40_000_000,
      cumulativePixels: 100_000_000,
      frames: 120,
    });
  });

  it('fully validates a real animation above 40M and below 100M cumulative pixels', async () => {
    const frameCount = 41;
    const width = 988;
    const height = 988;
    expect(width * height * frameCount).toBeGreaterThan(40_000_000);
    expect(width * height * frameCount).toBeLessThan(MANAGED_IMAGE_LIMITS.cumulativePixels);
    await expect(validateManagedImageBuffer(await makeSolidAnimatedWebp(frameCount, { width, height })))
      .resolves.toMatchObject({ width, height, frameCount, animated: true });
  });

  it('accepts exactly 100M cumulative pixels in preflight and rejects one over', async () => {
    const frames = await makeAnimatedWebp(100, { width: 1, height: 1, transparent: false });
    const exact = setWebpCanvas(frames, 1000, 1000);
    const mockSharp = vi.fn((_bytes, options = {}) => {
      const fullAnimation = options.animated === true;
      let raw = false;
      const pipeline = {
        metadata: async () => fullAnimation
          ? { format: 'webp', width: 1000, height: 100_000, pageHeight: 1000, pages: 100 }
          : { format: 'webp', width: 1, height: 1, pages: 1 },
        ensureAlpha() { return pipeline; },
        raw() { raw = true; return pipeline; },
        async toBuffer() {
          if (!raw) return Buffer.alloc(0);
          return fullAnimation
            ? { data: Buffer.alloc(0), info: { width: 1000, height: 100_000, pageHeight: 1000, pages: 100 } }
            : { data: Buffer.from([0, 0, 0, 255]), info: { width: 1, height: 1, channels: 4, pages: 1 } };
        },
      };
      return pipeline;
    });
    mockSharp.concurrency = vi.fn();
    mockSharp.cache = vi.fn();
    vi.resetModules();
    vi.doMock('sharp', () => ({ default: mockSharp }));
    try {
      const { validateManagedImageBuffer: validateWithMock } = await import('../src/services/managed-image-service.js');
      await expect(validateWithMock(exact)).resolves.toMatchObject({
        width: 1000, height: 1000, frameCount: 100, animated: true,
      });
    } finally {
      vi.doUnmock('sharp');
      vi.resetModules();
    }
    await expectInvalid(setWebpCanvas(frames, 1000, 1001));
  });

  it('rejects a canvas above 40M even when cumulative work is below 100M', async () => {
    const frames = await makeAnimatedWebp(2, { width: 1, height: 1 });
    await expectInvalid(setWebpCanvas(frames, 6325, 6325));
  });

  it('rejects hostile maximum-width canvas metadata without unsafe arithmetic', async () => {
    const frames = await makeAnimatedWebp(2, { width: 1, height: 1 });
    await expectInvalid(setWebpCanvas(frames, 0x1000000, 1));
  });

  it.each([
    ['frame outside canvas', (bytes) => {
      const result = Buffer.from(bytes);
      const frame = inspectWebpChunks(result).find((entry) => entry.type === 'ANMF');
      result.writeUIntLE(2, frame.start, 3);
      return result;
    }],
    ['invalid frame dimensions', (bytes) => {
      const result = Buffer.from(bytes);
      const frame = inspectWebpChunks(result).find((entry) => entry.type === 'ANMF');
      result.writeUIntLE(2, frame.start + 6, 3);
      return result;
    }],
    ['reserved frame bits', (bytes) => {
      const result = Buffer.from(bytes);
      const frame = inspectWebpChunks(result).find((entry) => entry.type === 'ANMF');
      result[frame.start + 15] |= 0x80;
      return result;
    }],
    ['malformed nested length', (bytes) => {
      const result = Buffer.from(bytes);
      const frame = inspectWebpChunks(result).find((entry) => entry.type === 'ANMF');
      result.writeUInt32LE(0xffffffff, frame.start + 20);
      return result;
    }],
    ['invalid nested padding', (bytes) => {
      const result = Buffer.from(bytes);
      const frame = inspectWebpChunks(result).find((entry) => entry.type === 'ANMF');
      const nestedOffset = frame.start + 16;
      const length = result.readUInt32LE(nestedOffset + 4);
      result.writeUInt32LE(length - 1, nestedOffset + 4);
      result[nestedOffset + 8 + length - 1] = 1;
      return result;
    }],
    ['nested RIFF', (bytes) => {
      const result = Buffer.from(bytes);
      const frame = inspectWebpChunks(result).find((entry) => entry.type === 'ANMF');
      result.write('RIFF', frame.start + 16);
      return result;
    }],
  ])('rejects malformed animation structure: %s', async (_name, mutate) => {
    await expectInvalid(mutate(await makeAnimatedWebp(2)));
  });

  it('rejects missing or misplaced ANIM and conflicting top-level image data', async () => {
    const bytes = await makeAnimatedWebp(2);
    const chunks = inspectWebpChunks(bytes);
    const vp8x = chunks.find((entry) => entry.type === 'VP8X');
    const anim = chunks.find((entry) => entry.type === 'ANIM');
    const frames = chunks.filter((entry) => entry.type === 'ANMF');
    await expectInvalid(rebuildWebp([vp8x, ...frames]));
    await expectInvalid(rebuildWebp([vp8x, frames[0], anim, ...frames.slice(1)]));
    const still = await sharp({ create: { width: 2, height: 2, channels: 3, background: '#123456' } }).webp().toBuffer();
    const stillImage = inspectWebpChunks(still).find((entry) => entry.type === 'VP8 ' || entry.type === 'VP8L');
    await expectInvalid(rebuildWebp([...chunks, stillImage]));
  });

  it('rejects a structurally framed animation whose compressed payload cannot decode', async () => {
    const bytes = await makeAnimatedWebp(2, { lossless: false, transparent: false });
    const result = Buffer.from(bytes);
    const frame = inspectWebpChunks(result).filter((entry) => entry.type === 'ANMF').at(-1);
    const payloadStart = frame.start + 16 + 8;
    result.fill(0xff, payloadStart + 5, frame.end);
    await expectInvalid(result);
  });
});

describe('committed managed image revalidation', () => {
  it('rediscovers trusted animation metadata without weakening the full validator', async () => {
    const bytes = await makeAnimatedWebp(3, { width: 5, height: 3,
      delay: [80, 120, 160], loop: 4 });
    const admitted = await validateManagedImageBuffer(bytes);
    await expect(revalidateCommittedManagedImageBuffer(bytes, admitted)).resolves.toMatchObject({
      width: 5,
      height: 3,
      mimeType: 'image/webp',
      animated: true,
      frameCount: 3,
      delay: [80, 120, 160],
      loop: 4,
    });
  });

  it.each([
    ['size', (authority) => ({ ...authority, sizeBytes: authority.sizeBytes + 1 })],
    ['hash', (authority) => ({ ...authority, sha256: '0'.repeat(64) })],
    ['MIME', (authority) => ({ ...authority, mimeType: 'image/png' })],
    ['width', (authority) => ({ ...authority, width: authority.width + 1 })],
    ['height', (authority) => ({ ...authority, height: authority.height + 1 })],
  ])('rejects committed authority with mismatched %s', async (_label, change) => {
    const bytes = await image('webp', 8, 6);
    const admitted = await validateManagedImageBuffer(bytes);
    await expect(revalidateCommittedManagedImageBuffer(bytes, change(admitted)))
      .rejects.toMatchObject({ name: 'ManagedImageError', code: 'INVALID_IMAGE' });
  });

  it('still rejects malformed container framing after the bytes match authority', async () => {
    const valid = await image('png', 8, 6);
    const bytes = Buffer.concat([valid, Buffer.from('tail')]);
    const authority = { sizeBytes: bytes.length,
      sha256: crypto.createHash('sha256').update(bytes).digest('hex'),
      mimeType: 'image/png', width: 8, height: 6 };
    await expect(revalidateCommittedManagedImageBuffer(bytes, authority))
      .rejects.toMatchObject({ name: 'ManagedImageError', code: 'INVALID_IMAGE' });
  });

  it('uses metadata only and never enters a raw pixel pipeline', async () => {
    const bytes = await makeAnimatedWebp(3, { width: 5, height: 3,
      delay: [80, 120, 160], loop: 4 });
    const authority = { sizeBytes: bytes.length,
      sha256: crypto.createHash('sha256').update(bytes).digest('hex'),
      mimeType: 'image/webp', width: 5, height: 3 };
    const metadata = vi.fn(async () => ({ format: 'webp', width: 5, height: 9,
      pageHeight: 3, pages: 3, delay: [80, 120, 160], loop: 4 }));
    const mockSharp = vi.fn(() => ({ metadata }));
    mockSharp.concurrency = vi.fn();
    mockSharp.cache = vi.fn();
    vi.resetModules();
    vi.doMock('sharp', () => ({ default: mockSharp }));
    try {
      const { revalidateCommittedManagedImageBuffer: revalidate } = await import('../src/services/managed-image-service.js');
      await expect(revalidate(bytes, authority)).resolves.toMatchObject({ animated: true, frameCount: 3 });
      expect(metadata).toHaveBeenCalledOnce();
      expect(mockSharp).toHaveBeenCalledOnce();
    } finally {
      vi.doUnmock('sharp');
      vi.resetModules();
    }
  });

  it('propagates unexpected metadata runtime failures', async () => {
    const bytes = await image('png', 8, 6);
    const authority = { sizeBytes: bytes.length,
      sha256: crypto.createHash('sha256').update(bytes).digest('hex'),
      mimeType: 'image/png', width: 8, height: 6 };
    const failure = new TypeError('synthetic metadata runtime failure');
    const mockSharp = vi.fn(() => ({ metadata: async () => { throw failure; } }));
    mockSharp.concurrency = vi.fn();
    mockSharp.cache = vi.fn();
    vi.resetModules();
    vi.doMock('sharp', () => ({ default: mockSharp }));
    try {
      const { revalidateCommittedManagedImageBuffer: revalidate } = await import('../src/services/managed-image-service.js');
      await expect(revalidate(bytes, authority)).rejects.toBe(failure);
    } finally {
      vi.doUnmock('sharp');
      vi.resetModules();
    }
  });
});
