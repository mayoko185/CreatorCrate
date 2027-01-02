// The Convert renderer. It lives apart from the processing service so the
// native codec adapter can run it without loading the service, which holds
// project filesystem and publication authority the codec must not have. The
// service renders with the same pipelines; its tests compare the two byte for
// byte.
import sharp from 'sharp';
import { decode as decodeBmp, encode as encodeBmp } from '@nktkas/bmp';
import { decodeBmpForSharp } from './archive-image.js';
import { mimeFromExtension } from './asset-metadata.js';
import {
  AssetProcessingError, CONVERSION_FORMATS, CONVERSION_QUALITY_MAX, CONVERSION_QUALITY_MIN, isSupportedConversionSource,
} from './asset-processing-contracts.js';
import { inspectSourceAnimation } from './source-animation.js';

const BMP_CHANNELS = 3;

function sourcePipeline(sourceBuffer, sourceExtension, sharpImplementation) {
  if (sourceExtension === 'bmp') return decodeBmpForSharp(sourceBuffer, sharpImplementation);
  // Only the first frame of an animation is converted.
  if (sourceExtension === 'gif') return sharpImplementation(sourceBuffer, { page: 0 });
  return sharpImplementation(sourceBuffer);
}

async function encode(pipeline, format, quality) {
  if (format === 'bmp') {
    const { data, info } = await pipeline.toColourspace('srgb').removeAlpha().raw().toBuffer({ resolveWithObject: true });
    if (info.channels !== BMP_CHANNELS || data.length !== info.width * info.height * BMP_CHANNELS) {
      throw new Error('Sharp returned invalid raw image data for BMP encoding.');
    }
    return Buffer.from(encodeBmp(
      { width: info.width, height: info.height, channels: BMP_CHANNELS, data: new Uint8Array(data) },
      { bitsPerPixel: 24, compression: 0 },
    ));
  }
  if (format === 'webp') return pipeline.webp({ quality }).toBuffer();
  if (format === 'gif') return pipeline.gif().toBuffer();
  if (format === 'png') return pipeline.png().toBuffer();
  return pipeline.jpeg({ quality }).toBuffer();
}

// The size of the encoded image, read back from its own bytes, which must be
// one image of the requested format.
async function inspectOutput(buffer, format, sharpImplementation) {
  const expected = format === 'jpg' ? 'jpeg' : format;
  const metadata = format === 'bmp'
    ? { ...decodeBmp(new Uint8Array(buffer)), format }
    : await sharpImplementation(buffer).metadata();
  const { width, height, pages = 1 } = metadata;
  if (metadata.format !== expected || pages !== 1
    || !Number.isSafeInteger(width) || width <= 0 || !Number.isSafeInteger(height) || height <= 0) {
    throw new Error('Sharp produced an unexpected output format.');
  }
  return { width, height };
}

/**
 * Renders one source image as Convert does. `sourceAnimated` is the
 * classification a project scan makes of the returned bytes: a boolean for
 * GIF and WebP, and null for every other format, for which a scan records
 * none. A caller that records anything else has its row counted as updated by
 * the next scan.
 */
export async function renderConvertedImage({
  sourceBuffer, sourceExtension, format, quality, sharpImplementation = sharp,
}) {
  if (!isSupportedConversionSource(sourceExtension)) {
    throw new AssetProcessingError('The source is not a supported source image.', { code: 'UNSUPPORTED_SOURCE_TYPE' });
  }
  if (!CONVERSION_FORMATS.includes(format)) {
    throw new AssetProcessingError(`Conversion format must be one of: ${CONVERSION_FORMATS.join(', ')}.`, { code: 'INVALID_FORMAT' });
  }
  if (!Number.isInteger(quality) || quality < CONVERSION_QUALITY_MIN || quality > CONVERSION_QUALITY_MAX) {
    throw new AssetProcessingError(
      `Quality must be an integer from ${CONVERSION_QUALITY_MIN} to ${CONVERSION_QUALITY_MAX}.`,
      { code: 'INVALID_QUALITY' },
    );
  }
  const buffer = await encode(sourcePipeline(sourceBuffer, sourceExtension, sharpImplementation), format, quality);
  const size = await inspectOutput(buffer, format, sharpImplementation);
  const sourceAnimated = inspectSourceAnimation(buffer, format);
  if (sourceAnimated === null && (format === 'gif' || format === 'webp')) {
    throw new Error('The converted image is not one a project scan can classify.');
  }
  return { buffer, ...size, mimeType: mimeFromExtension(format), sourceAnimated };
}
