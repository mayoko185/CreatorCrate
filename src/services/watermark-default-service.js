/**
 * The default Watermark: a chosen id CreatorCrate Core stores, offered only
 * while its file, which this process examines, is currently a contained PNG,
 * as processing reads it. A valid replacement since the last Scan stays the
 * default, and the choice is kept while the file is unavailable, so it
 * returns with the file.
 */
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { WatermarkServiceError } from './watermark-service.js';

function requireWatermarkId(value) {
  if (!Number.isSafeInteger(value) || value <= 0) {
    throw new WatermarkServiceError('watermarkId must be a positive integer.', { code: 'INVALID_WATERMARK_ID' });
  }
}

/**
 * @param {object} deps
 * @param {object} deps.reads - Core's processing reads (catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 * @param {{ readCurrent: (id: number) => object }} deps.watermarkService
 */
export function createWatermarkDefaultService({ reads, changes, watermarkService } = {}) {
  if (typeof reads?.defaultWatermark !== 'function' || typeof changes?.chooseWatermark !== 'function') {
    throw new TypeError('createWatermarkDefaultService requires the Core processing reads and changes.');
  }
  if (typeof watermarkService?.readCurrent !== 'function') {
    throw new TypeError('createWatermarkDefaultService requires a watermark service.');
  }

  return {
    async getDefaultWatermarkId() {
      const id = await reads.defaultWatermark();
      if (id === null) return null;
      try {
        watermarkService.readCurrent(id);
        return id;
      } catch {
        return null;
      }
    },
    /** `{ watermarkId, changed }`: whether that is another choice than before. */
    async setDefaultWatermarkId(watermarkId) {
      requireWatermarkId(watermarkId);
      watermarkService.readCurrent(watermarkId);
      try {
        return { watermarkId, changed: await changes.chooseWatermark(watermarkId) };
      } catch (cause) {
        if (!(cause instanceof CatalogueChangeRefusal)) throw cause;
        throw new WatermarkServiceError('Watermark not found.', { code: cause.code, cause });
      }
    },
    /** Whether there was a choice to clear. */
    clearDefaultWatermarkId: () => changes.chooseWatermark(null),
  };
}
