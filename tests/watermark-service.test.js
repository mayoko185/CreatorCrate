import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import sharp from 'sharp';
import { closeDatabase } from '../src/db.js';
import { createWatermarkService } from '../src/services/watermark-service.js';
import { openTestDatabase } from './helpers/database.js';
import { storeManagedWatermark, watermarkServiceOf } from './helpers/processing-configuration.js';

const png = ({ width = 20, height = 10 } = {}) => sharp({
  create: { width, height, channels: 4, background: { r: 255, g: 255, b: 255, alpha: 1 } },
}).png().toBuffer();

// Earlier versions stored Watermarks of their own beside those found by their
// path. None is made any more, and those there are stay usable.
describe('managed Watermarks of earlier versions', () => {
  let tmpDir;
  let db;
  let service;
  let storageRoot;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-managed-watermark-'));
    storageRoot = path.join(tmpDir, 'watermarks');
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    service = watermarkServiceOf(db, { storageRoot });
  });

  afterEach(() => {
    if (db) closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('are told by their public metadata alone, and are no global candidates', async () => {
    const pngBytes = await png({ width: 31, height: 17 });
    const { id, storageKey } = storeManagedWatermark(db, storageRoot, { displayName: 'Oliver Mark', pngBytes, width: 31, height: 17 });
    const watermark = await service.getWatermark(id);
    expect(watermark).toEqual({ id, displayName: 'Oliver Mark', width: 31, height: 17, createdAt: expect.any(String), updatedAt: expect.any(String) });
    expect(await service.listWatermarks()).toEqual([]);
    expect(await service.resolveForNativeProcessing(id)).toEqual({ watermark, relativePath: storageKey, identity: { id, storageKey } });
    expect((await service.readCurrent(id)).bytes).toEqual(pngBytes);
  });

  it('are refused where their file is no PNG any more, or is gone', async () => {
    const { id, storageKey } = storeManagedWatermark(db, storageRoot, { displayName: 'Trusted', pngBytes: await png() });
    for (const change of [() => fs.writeFileSync(path.join(storageRoot, storageKey), 'no PNG'), () => fs.rmSync(path.join(storageRoot, storageKey))]) {
      change();
      // eslint-disable-next-line no-await-in-loop
      await expect(service.readForNativePreview(id)).rejects.toMatchObject({ name: 'WatermarkServiceError', code: 'WATERMARK_FILE_INVALID' });
    }
  });

  it('are found by a valid id that is known', async () => {
    for (const read of ['getWatermark', 'resolveForNativeProcessing', 'readForNativePreview', 'readCurrent']) {
      // eslint-disable-next-line no-await-in-loop
      await expect(service[read](99)).rejects.toMatchObject({ name: 'WatermarkServiceError', code: 'WATERMARK_NOT_FOUND' });
      // eslint-disable-next-line no-await-in-loop
      await expect(service[read]('1')).rejects.toMatchObject({ code: 'INVALID_WATERMARK_ID' });
    }
  });

  it('cannot be made, changed or deleted here: the service only reads and has Core scan', () => {
    expect(Object.keys(service).sort()).toEqual([
      'getWatermark', 'listWatermarks', 'readCurrent', 'readForNativePreview', 'resolveForNativeProcessing', 'scanWatermarks',
    ]);
    expect(() => createWatermarkService({ storageRoot, scans: { scan() {} } })).toThrow(/Core processing reads/);
    expect(() => createWatermarkService({ storageRoot, reads: { watermark() {}, watermarks() {} } })).toThrow(/Core scan/);
  });
});
