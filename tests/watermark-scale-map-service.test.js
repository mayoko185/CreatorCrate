// The canonical scale map over CreatorCrate Core itself. Its validation and
// order are Core's own tests (native/creatorcrate-native/src/presets/tests.rs).
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { CatalogueReadError } from '../src/native/catalogue-client.js';
import { createWatermarkScaleMapService, WatermarkScaleMapServiceError } from '../src/services/watermark-scale-map-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';
import { processingServicesOf } from './helpers/processing-configuration.js';

const CANONICAL = 'reference-watermark-scale-map';

describe('managed Watermark scale-map service', () => {
  let tmpDir;
  let db;
  let service;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-scale-map-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    service = processingServicesOf(db).scaleMaps;
  });

  afterEach(() => {
    if (db) closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const canonical = () => db.prepare('SELECT definition_json, updated_at FROM watermark_scale_maps WHERE system_key = ?').get(CANONICAL);
  const define = (text) => db.prepare("UPDATE watermark_scale_maps SET definition_json = ?, updated_at = 'before' WHERE system_key = ?").run(text, CANONICAL);

  it('reads and replaces only the canonical singleton definition', async () => {
    define('{"default":0.10, "100x60":0.35}');
    db.prepare(`INSERT INTO watermark_scale_maps (display_name, definition_json) VALUES ('Historical map', '{"100x60":0.9}')`).run();
    expect(JSON.stringify(await service.getScaleMap())).toBe('{"definition":{"100x60":0.35,"default":0.1}}');
    // The same definition, however it is written, is not written again.
    expect(await service.replaceScaleMap({ default: 0.1, '100x60': 0.35 })).toMatchObject({ changed: false, entryCount: 2 });
    expect(canonical().updated_at).toBe('before');
    expect(await service.replaceScaleMap({ default: 0.2, '1365x768': 0.5 })).toEqual({
      scaleMap: { definition: { '1365x768': 0.5, default: 0.2 } }, entryCount: 2, changed: true,
    });
    expect(canonical().definition_json).toBe('{"1365x768":0.5,"default":0.2}');
    expect(db.prepare("SELECT definition_json FROM watermark_scale_maps WHERE display_name = 'Historical map'").pluck().get()).toBe('{"100x60":0.9}');
  });

  it('allows an empty map as the manual-scale fallback and rejects invalid definitions', async () => {
    expect((await service.replaceScaleMap({})).scaleMap).toEqual({ definition: {} });
    for (const definition of [{ '1365X768': 0.35 }, { '1365x768': 0 }, { '1365x768': '0.35' }, { DEFAULT: 0.1 }, [], null, undefined, 5]) {
      const refused = await service.replaceScaleMap(definition).catch((error) => error);
      expect(refused, JSON.stringify(definition)).toBeInstanceOf(WatermarkScaleMapServiceError);
      expect(refused).toMatchObject({ code: 'INVALID_SCALE_MAP', message: 'The watermark window scale map is invalid.' });
    }
    expect(canonical().definition_json).toBe('{}');
  });

  it('resolves processing strictly through the system-keyed canonical singleton', async () => {
    define('{"100x60":0.35}');
    expect(await service.resolveForProcessing()).toMatchObject({ definition: { '100x60': 0.35 } });
    define('{bad');
    await expect(service.resolveForProcessing()).rejects.toMatchObject({ code: 'SCALE_MAP_INVALID' });
    await expect(service.replaceScaleMap({})).rejects.toMatchObject({ code: 'SCALE_MAP_INVALID' });
    db.prepare('DELETE FROM watermark_scale_maps').run();
    await expect(service.getScaleMap()).rejects.toMatchObject({ code: 'SCALE_MAP_NOT_FOUND' });
    await expect(service.replaceScaleMap({})).rejects.toMatchObject({ code: 'SCALE_MAP_NOT_FOUND' });
  });

  it('tells a committed definition although it cannot be read afterwards', async () => {
    const interrupted = createWatermarkScaleMapService({
      reads: { scaleMaps: vi.fn(async () => { throw new CatalogueReadError(503, 'native_busy', 'busy'); }) },
      changes: { replaceScaleMap: vi.fn(async () => ({ scale_map: { id: 1, entries: 1 }, changed: true })) },
    });
    expect(await interrupted.replaceScaleMap({ default: 1 })).toEqual({ scaleMap: { definition: { default: 1 } }, entryCount: 1, changed: true });
    await expect(interrupted.getScaleMap()).rejects.toBeInstanceOf(CatalogueReadError);
  });

  it('adds, names, lists and deletes other maps, never the canonical one', async () => {
    const changes = catalogueChangesOf(db);
    const { scale_map: { id } } = await changes.addScaleMap('Prints', { '10x10': 1 });
    await changes.renameScaleMap(id, 'Posters');
    await changes.replaceScaleMap({ '20x20': 2 }, id);
    const { processing } = catalogueReadsOf(db);
    const maps = await processing.scaleMaps();
    expect(maps.map((map) => [map.display_name, map.system_key])).toEqual([['Posters', null], ['Reference Watermark Scale Map', CANONICAL]]);
    expect(maps[0].definition).toEqual({ '20x20': 2 });
    await expect(changes.deleteScaleMap(maps[1].id)).rejects.toMatchObject({ code: 'SCALE_MAP_IN_USE' });
    await changes.deleteScaleMap(id);
    expect(await processing.scaleMaps()).toHaveLength(1);
  });
});
