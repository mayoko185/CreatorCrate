/**
 * The processing configuration of a test's database, read and changed by
 * CreatorCrate Core itself (catalogue-core.js, catalogue-changes-core.js).
 */
import { createHash, randomUUID } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { createWatermarkService } from '../../src/services/watermark-service.js';
import { createProcessingPresetService } from '../../src/services/processing-preset-service.js';
import { createWatermarkScaleMapService } from '../../src/services/watermark-scale-map-service.js';
import { catalogueChangesOf, watermarkScansOf } from './catalogue-changes-core.js';
import { catalogueReadsOf } from './catalogue-core.js';

/** What the services of the processing configuration are composed over. */
export const processingConfigurationOf = (db) => ({
  reads: catalogueReadsOf(db).processing,
  changes: catalogueChangesOf(db),
});

/** The Watermarks beneath `projectsRoot`, or in `storageRoot`, scanned and read by Core. */
export const watermarkServiceOf = (db, { projectsRoot, storageRoot }) => createWatermarkService({
  projectsRoot,
  storageRoot,
  reads: catalogueReadsOf(db).processing,
  scans: watermarkScansOf(db, projectsRoot ?? path.dirname(storageRoot)),
});

/**
 * A Watermark as earlier versions of the application stored one themselves: a
 * file of its own name, known by no path. Installations still have them; its id.
 */
export function storeManagedWatermark(db, storageRoot, { displayName, pngBytes, width = 1, height = 1 }) {
  const storageKey = `wm-${randomUUID()}.png`;
  fs.mkdirSync(storageRoot, { recursive: true });
  fs.writeFileSync(path.join(storageRoot, storageKey), pngBytes);
  const { lastInsertRowid } = db.prepare('INSERT INTO watermarks (display_name, storage_key, sha256, width, height) VALUES (?, ?, ?, ?, ?)')
    .run(displayName, storageKey, createHash('sha256').update(pngBytes).digest('hex'), width, height);
  return { id: Number(lastInsertRowid), storageKey };
}

/** `{ presets, scaleMaps, watermarks(options) }` over `db`. */
export function processingServicesOf(db) {
  const configuration = processingConfigurationOf(db);
  return {
    presets: createProcessingPresetService(configuration),
    scaleMaps: createWatermarkScaleMapService(configuration),
    watermarks: (options) => watermarkServiceOf(db, options),
  };
}

/** Stores a preset as Core stores one, for a test about what uses it; its id. */
export function storePreset(db, { operationType, displayName, config }) {
  const text = typeof config === 'string' ? config : JSON.stringify(config);
  return Number(db.prepare('INSERT INTO processing_presets (operation_type, display_name, config_json) VALUES (?, ?, ?)')
    .run(operationType, displayName, text).lastInsertRowid);
}
