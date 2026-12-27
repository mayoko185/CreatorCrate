import fs from 'node:fs';

import { HelperRefusal } from '../native/helper-client.js';
import { closeAssetFile, openAssetFile } from '../storage/asset-file.js';
import { sanitizeDispositionFilename } from './media-service.js';

export class SocialPrepMediaError extends Error {
  constructor(code, status, message) {
    super(message);
    this.name = 'SocialPrepMediaError';
    this.code = code;
    this.status = status;
  }
}

function safeMimeType(value) {
  return typeof value === 'string' && /^[!#$%&'*+.^_`|~0-9A-Za-z-]+\/[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(value)
    ? value
    : 'application/octet-stream';
}

function downloadDisposition(filename) {
  const { ascii, utf8 } = sanitizeDispositionFilename(filename);
  return `attachment; filename="${ascii}"; filename*=${utf8}`;
}

const notPrepared = () => new SocialPrepMediaError('asset_not_in_preparation', 404, 'The asset is not in this preparation.');
const unavailable = () => new SocialPrepMediaError('asset_unavailable', 404, 'The asset is unavailable.');

/**
 * Delivers the files of an attempt's assets. Whether the capability presented
 * may have an asset, and which file that is now, is CreatorCrate Core's answer
 * (`socialPrepService.findAsset`); the file is opened here, contained in the
 * projects root like every other file delivery.
 */
export function createSocialPrepMediaService({ projectsRoot, socialPrepService } = {}) {
  if (!projectsRoot || !socialPrepService) {
    throw new Error('createSocialPrepMediaService requires projectsRoot and socialPrepService.');
  }

  async function prepareDownload({ authorization, sessionId, assetId }) {
    let file;
    try {
      file = await socialPrepService.findAsset({ authorization, sessionId, assetId });
    } catch (err) {
      if (err instanceof HelperRefusal && err.code === 'asset_not_in_preparation') throw notPrepared();
      if (err instanceof HelperRefusal && err.code === 'asset_unavailable') throw unavailable();
      throw err;
    }

    let opened;
    try {
      opened = openAssetFile(projectsRoot, file.projectDir, file.relativePath);
      const stream = fs.createReadStream('', { fd: opened.handle, autoClose: true });
      const cleanup = () => {
        if (!stream.destroyed) stream.destroy();
      };
      return {
        stream,
        cleanup,
        headers: {
          'Content-Type': safeMimeType(file.mimeType),
          'Content-Length': String(opened.stat.size),
          'Content-Disposition': downloadDisposition(file.filename),
          'X-Content-Type-Options': 'nosniff',
          'Cache-Control': 'no-store',
        },
      };
    } catch {
      closeAssetFile(opened);
      throw unavailable();
    }
  }

  return Object.freeze({ prepareDownload });
}
