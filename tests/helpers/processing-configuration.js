/**
 * The processing configuration of a test's database, read and changed by
 * CreatorCrate Core itself (catalogue-core.js, catalogue-changes-core.js).
 */
import { createWatermarkService } from '../../src/services/watermark-service.js';
import { createWatermarkRepository } from '../../src/data/watermark-repository.js';
import { createProcessingPresetService } from '../../src/services/processing-preset-service.js';
import { createWatermarkScaleMapService } from '../../src/services/watermark-scale-map-service.js';
import { catalogueChangesOf } from './catalogue-changes-core.js';
import { catalogueReadsOf } from './catalogue-core.js';

/** What the services of the processing configuration are composed over. */
export const processingConfigurationOf = (db) => ({
  reads: catalogueReadsOf(db).processing,
  changes: catalogueChangesOf(db),
});

/** `{ presets, scaleMaps, watermarks(options) }` over `db`. */
export function processingServicesOf(db) {
  const configuration = processingConfigurationOf(db);
  return {
    presets: createProcessingPresetService(configuration),
    scaleMaps: createWatermarkScaleMapService(configuration),
    watermarks: (options) => createWatermarkService({ repository: createWatermarkRepository(db), ...configuration, ...options }),
  };
}

/** Stores a preset as Core stores one, for a test about what uses it; its id. */
export function storePreset(db, { operationType, displayName, config }) {
  const text = typeof config === 'string' ? config : JSON.stringify(config);
  return Number(db.prepare('INSERT INTO processing_presets (operation_type, display_name, config_json) VALUES (?, ?, ?)')
    .run(operationType, displayName, text).lastInsertRowid);
}
