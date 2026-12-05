// The Archive member renderer. It lives apart from the processing service so
// the native codec adapter can run it without loading the service, which holds
// project filesystem and publication authority the codec must not have.
import sharp from 'sharp';
import { decode as decodeBmp } from '@nktkas/bmp';
import { ArchiveProcessingError } from './archive-processing.js';

export function decodeBmpForSharp(sourceBuffer, sharpImplementation) {
  const decoded = decodeBmp(new Uint8Array(sourceBuffer));
  const { width, height, channels, data } = decoded || {};
  if (!Number.isSafeInteger(width) || width <= 0
    || !Number.isSafeInteger(height) || height <= 0
    || ![1, 3, 4].includes(channels)
    || !(data instanceof Uint8Array)) {
    throw new Error('BMP decoder returned invalid image data.');
  }

  const expectedLength = width * height * channels;
  if (!Number.isSafeInteger(expectedLength) || data.length !== expectedLength) {
    throw new Error('BMP decoder returned an invalid pixel buffer length.');
  }

  return sharpImplementation(Buffer.from(data), {
    raw: { width, height, channels },
  });
}

export async function renderArchiveImage({
  sourceBuffer, sourceExtension, imageFormat, quality, lossless = false,
  sharpImplementation = sharp,
}) {
  if (!['jpeg', 'webp', 'png'].includes(imageFormat)) {
    throw new ArchiveProcessingError('Archive imageFormat must be jpeg, webp, or png.', {
      code: 'INVALID_ARCHIVE_IMAGE_FORMAT',
    });
  }
  const pipeline = (sourceExtension === 'bmp'
    ? decodeBmpForSharp(sourceBuffer, sharpImplementation)
    : sharpImplementation(sourceBuffer, { animated: false })).rotate();
  if (imageFormat === 'png') return pipeline.png().toBuffer();
  if (imageFormat === 'webp') {
    // Lossless output must not inherit the lossy quality setting from a plan.
    return (lossless ? pipeline.webp({ lossless: true })
      : pipeline.webp({ quality, lossless: false })).toBuffer();
  }
  return pipeline.jpeg({ quality }).toBuffer();
}
