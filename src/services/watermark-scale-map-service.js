/**
 * The canonical Watermark scale map: the one definition every Watermark run
 * uses, read and changed by CreatorCrate Core, which alone validates and
 * orders it (native/creatorcrate-native/src/persistence/watermarks.rs). An
 * empty map is valid: it leaves every image to the manual scale.
 */
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { CatalogueReadError } from '../native/catalogue-client.js';

export class WatermarkScaleMapServiceError extends Error {
  constructor(message, { code, cause } = {}) {
    super(message, { cause });
    this.name = 'WatermarkScaleMapServiceError';
    this.code = code;
  }
}

/**
 * @param {object} deps
 * @param {object} deps.reads - Core's processing reads (catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 */
export function createWatermarkScaleMapService({ reads, changes } = {}) {
  if (typeof reads?.scaleMaps !== 'function' || typeof changes?.replaceScaleMap !== 'function') {
    throw new TypeError('createWatermarkScaleMapService requires the Core processing reads and changes.');
  }

  async function getScaleMap() {
    const [canonical] = await reads.scaleMaps({ canonical: true });
    if (!canonical) throw new WatermarkScaleMapServiceError('Canonical scale map not found.', { code: 'SCALE_MAP_NOT_FOUND' });
    if (canonical.definition === null) {
      throw new WatermarkScaleMapServiceError('Stored scale map definition is invalid.', { code: 'SCALE_MAP_INVALID' });
    }
    return { definition: canonical.definition };
  }

  return {
    getScaleMap,
    /** `{ scaleMap, entryCount, changed }`: whether the definition means anything else than before. */
    async replaceScaleMap(definition) {
      let outcome;
      try {
        outcome = await changes.replaceScaleMap(definition);
      } catch (cause) {
        if (!(cause instanceof CatalogueChangeRefusal)) throw cause;
        const [message = 'The scale map was not changed.'] = Object.values(cause.fields ?? {});
        throw new WatermarkScaleMapServiceError(message, { code: cause.code, cause });
      }
      const { scale_map: { entries }, changed } = outcome;
      try {
        return { scaleMap: await getScaleMap(), entryCount: entries, changed };
      } catch (error) {
        // The change stands; what was submitted is its definition.
        if (!(error instanceof CatalogueReadError || error instanceof WatermarkScaleMapServiceError)) throw error;
        return { scaleMap: { definition }, entryCount: entries, changed };
      }
    },
    /** The definition one planned operation runs with, from its plan to its execution. */
    async resolveForProcessing() {
      const scaleMap = await getScaleMap();
      return { scaleMap, definition: scaleMap.definition };
    },
  };
}
