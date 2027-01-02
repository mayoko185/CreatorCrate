import fs from 'node:fs';
import path from 'node:path';
import { resolveContainedAssetPath } from '../storage/asset-file.js';

const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const CONTROL_CHARACTERS = /[\x00-\x1f\x7f]/u;

export class WatermarkServiceError extends Error {
  constructor(message, { code, cause } = {}) {
    super(message, { cause });
    this.name = 'WatermarkServiceError';
    this.code = code;
  }
}

function isPositiveId(value) {
  return Number.isSafeInteger(value) && value > 0;
}

function publicRecord(record) {
  return {
    id: record.id,
    displayName: record.display_name,
    width: record.width,
    height: record.height,
    createdAt: record.created_at,
    updatedAt: record.updated_at,
  };
}

function sourcePublicRecord(record) {
  const relativePath = record.source_relative_path;
  return {
    id: record.id,
    filename: path.posix.basename(relativePath),
    relativePath,
    width: record.width,
    height: record.height,
  };
}

/**
 * The global Watermarks beneath PROJECTS_ROOT/watermarks, as the application
 * shows and uses them. CreatorCrate Core alone scans their files and keeps
 * their records: `reads` are its processing reads and `scans` its scan
 * (native/watermark-scan-client.js). Here a Watermark's record is read through
 * them, under the calling request's authority, and its bytes from its file for
 * an image or a preview.
 */
export function createWatermarkService({
  projectsRoot,
  storageRoot,
  reads,
  scans,
} = {}) {
  if (typeof reads?.watermark !== 'function' || typeof reads.watermarks !== 'function') {
    throw new TypeError('createWatermarkService requires the Core processing reads.');
  }
  if (typeof scans?.scan !== 'function') {
    throw new TypeError('createWatermarkService requires the Core scan of the Watermarks.');
  }
  if ((projectsRoot === undefined || projectsRoot === null)
    && (typeof storageRoot !== 'string' || storageRoot.length === 0)) {
    throw new Error('createWatermarkService requires PROJECTS_ROOT or a transitional storageRoot.');
  }
  const projectRoot = projectsRoot === undefined || projectsRoot === null
    ? null
    : path.resolve(projectsRoot);
  const root = path.resolve(storageRoot || path.join(projectRoot, 'watermarks'));
  if (projectRoot) {
    const directChild = path.relative(projectRoot, root);
    if (directChild !== 'watermarks') {
      throw new Error('createWatermarkService requires the global Watermark root to be PROJECTS_ROOT/watermarks.');
    }
  }

  function resolveStoragePath(storageKey) {
    if (typeof storageKey !== 'string' || !/^wm-[0-9a-f-]{36}\.png$/i.test(storageKey)) {
      throw new WatermarkServiceError('Watermark storage metadata is invalid.', { code: 'WATERMARK_RESOURCE_TAMPERED' });
    }
    try {
      return resolveContainedAssetPath(root, storageKey, { checkFinalSymlink: false });
    } catch (cause) {
      throw new WatermarkServiceError('Watermark storage path is unsafe.', {
        code: 'WATERMARK_RESOURCE_TAMPERED',
        cause,
      });
    }
  }

  function normalizeSourceRelativePath(value) {
    if (typeof value !== 'string' || value.length === 0) {
      throw new WatermarkServiceError('Watermark source path is invalid.', { code: 'WATERMARK_SOURCE_UNSAFE' });
    }
    const normalized = value.replace(/\\/g, '/');
    if (normalized.startsWith('/') || /^[A-Za-z]:/.test(normalized)
      || CONTROL_CHARACTERS.test(normalized)) {
      throw new WatermarkServiceError('Watermark source path is invalid.', { code: 'WATERMARK_SOURCE_UNSAFE' });
    }
    const segments = normalized.split('/');
    if (segments.some((segment) => segment.length === 0 || segment === '.' || segment === '..')) {
      throw new WatermarkServiceError('Watermark source path is invalid.', { code: 'WATERMARK_SOURCE_UNSAFE' });
    }
    const resolved = path.resolve(root, ...segments);
    const relativeToRoot = path.relative(root, resolved);
    if (relativeToRoot === '' || relativeToRoot.startsWith('..') || path.isAbsolute(relativeToRoot)) {
      throw new WatermarkServiceError('Watermark source path escapes the global root.', { code: 'WATERMARK_SOURCE_UNSAFE' });
    }
    return segments.join('/');
  }

  function resolveSourcePath(relativePath) {
    const normalized = normalizeSourceRelativePath(relativePath);
    try {
      return resolveContainedAssetPath(root, normalized, { checkFinalSymlink: false });
    } catch (cause) {
      throw new WatermarkServiceError('Watermark source path is unsafe.', {
        code: 'WATERMARK_SOURCE_UNSAFE',
        cause,
      });
    }
  }

  function resolveNative(record) {
    if (record.source_relative_path) {
      if (record.source_present !== 1) {
        throw new WatermarkServiceError('Watermark source is not currently available.', {
          code: 'WATERMARK_NOT_FOUND',
        });
      }
      const relativePath = normalizeSourceRelativePath(record.source_relative_path);
      return { watermark: publicSourceRecord(record), relativePath, locate: () => resolveSourcePath(relativePath) };
    }
    const filePath = resolveStoragePath(record.storage_key);
    return { watermark: publicRecord(record), relativePath: record.storage_key, locate: () => filePath };
  }

  function requireId(id) {
    if (!isPositiveId(id)) {
      throw new WatermarkServiceError('watermarkId must be a positive integer.', { code: 'INVALID_WATERMARK_ID' });
    }
  }

  async function catalogued(id) {
    requireId(id);
    const record = await reads.watermark(id);
    if (!record) throw new WatermarkServiceError('Watermark not found.', { code: 'WATERMARK_NOT_FOUND' });
    return record;
  }

  function publicSourceRecord(record) {
    normalizeSourceRelativePath(record.source_relative_path);
    return sourcePublicRecord(record);
  }

  return {
    /** Has Core scan everything: what it found and changed (`scan` of its client). */
    scanWatermarks: () => scans.scan(),

    async listWatermarks() {
      return (await reads.watermarks()).map(publicSourceRecord);
    },

    async getWatermark(id) {
      const record = await catalogued(id);
      if (record.source_relative_path) {
        if (record.source_present !== 1) {
          throw new WatermarkServiceError('Watermark not found.', { code: 'WATERMARK_NOT_FOUND' });
        }
        return publicSourceRecord(record);
      }
      return publicRecord(record);
    },

    /**
     * The selected Watermark for native processing: its record and its path
     * relative to the managed Watermark root, from which the worker reads the
     * file as it currently is. A valid PNG edited or replaced since the last
     * Scan stays usable, so its recorded digest, which Scan keeps for
     * reconciliation, is not compared. Reads no file: the worker refuses a
     * missing, non-regular or linked file and the renderer an invalid image.
     */
    async resolveForNativeProcessing(id) {
      const record = await catalogued(id);
      const { watermark, relativePath } = resolveNative(record);
      // The original identity a native operation's admission and registration rely on: the
      // storage key is unique and never reassigned, so a deletion followed by the reuse of the
      // numeric ID is told apart (WP3-D4).
      return { watermark, relativePath, identity: { id, storageKey: record.storage_key } };
    },

    /**
     * A discovered Watermark read as its file is now: a contained, regular PNG
     * file reached without a final link. Its recorded digest, which Scan keeps
     * for reconciliation, is not compared, so a valid PNG replaced between
     * operations keeps its identity for the configured default and thumbnail
     * as it does for native processing.
     */
    readCurrent,

    /**
     * The Watermark `resolveForNativeProcessing` names, read as it is now for a
     * native Preview, so Preview renders what the worker will.
     */
    readForNativePreview(id) {
      return readCurrent(id);
    },
  };

  async function readCurrent(id) {
    const { watermark, locate } = resolveNative(await catalogued(id));
    const filePath = locate();
    try {
      const stats = fs.lstatSync(filePath);
      if (stats.isSymbolicLink() || !stats.isFile()) throw new Error('Not a regular file.');
      const bytes = fs.readFileSync(filePath);
      if (!bytes.subarray(0, PNG_SIGNATURE.length).equals(PNG_SIGNATURE)) throw new Error('Not a PNG.');
      return { watermark, bytes };
    } catch (cause) {
      throw new WatermarkServiceError('Watermark file is missing or is not a PNG image.', {
        code: 'WATERMARK_FILE_INVALID',
        cause,
      });
    }
  }
}
