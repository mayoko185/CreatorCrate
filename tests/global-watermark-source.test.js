import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import express from 'express';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import request from 'supertest';
import sharp from 'sharp';
import { closeDatabase } from '../src/db.js';
import { createApp } from './helpers/app.js';
import { createProcessingRouter } from '../src/routes/processing.js';
import { createWatermarkDefaultService } from '../src/services/watermark-default-service.js';
import { openTestDatabase } from './helpers/database.js';
import { processingConfigurationOf, watermarkServiceOf } from './helpers/processing-configuration.js';

const DEFAULT_WATERMARK_META_KEY = 'processing.watermark.default_id';

async function png({ width = 20, height = 10, red = 255 } = {}) {
  return sharp({
    create: {
      width,
      height,
      channels: 4,
      background: { r: red, g: 10, b: 20, alpha: 1 },
    },
  }).png().toBuffer();
}

function canCreateSymlinks() {
  const probe = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-global-watermark-link-'));
  try {
    fs.mkdirSync(path.join(probe, 'target'));
    fs.symlinkSync(path.join(probe, 'target'), path.join(probe, 'link'), 'junction');
    return true;
  } catch {
    return false;
  } finally {
    fs.rmSync(probe, { recursive: true, force: true });
  }
}

const HAS_SYMLINKS = canCreateSymlinks();

describe('global filesystem-backed Watermark source', () => {
  let tmpDir;
  let projectsRoot;
  let watermarkRoot;
  let db;
  const recordOf = (id) => db.prepare('SELECT * FROM watermarks WHERE id = ?').get(id);
  const makeRoot = () => fs.mkdirSync(watermarkRoot, { recursive: true });
  let service;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-global-watermark-'));
    projectsRoot = path.join(tmpDir, 'projects');
    watermarkRoot = path.join(projectsRoot, 'watermarks');
    fs.mkdirSync(projectsRoot, { recursive: true });
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    service = watermarkServiceOf(db, { projectsRoot });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('has Core make the global root, and scans nothing beneath an unsafe one', async () => {
    const unavailable = { name: 'WatermarkScanError', code: 'WATERMARK_STORAGE_UNAVAILABLE', message: 'Global Watermark source storage is unavailable.' };
    expect(fs.existsSync(watermarkRoot)).toBe(false);
    for (let scans = 0; scans < 2; scans += 1) {
      // eslint-disable-next-line no-await-in-loop
      await expect(service.scanWatermarks()).resolves.toEqual({ added: 0, updated: 0, restored: 0, removed: 0, total: 0, failed: 0 });
      expect(fs.lstatSync(watermarkRoot).isDirectory()).toBe(true);
    }

    fs.rmSync(watermarkRoot, { recursive: true, force: true });
    fs.writeFileSync(watermarkRoot, 'not a directory');
    await expect(service.scanWatermarks()).rejects.toMatchObject(unavailable);
    fs.rmSync(watermarkRoot);
    if (!HAS_SYMLINKS) return;
    const target = path.join(projectsRoot, 'real-watermarks');
    fs.mkdirSync(target);
    fs.writeFileSync(path.join(target, 'elsewhere.png'), await png());
    fs.symlinkSync(target, watermarkRoot, 'junction');
    await expect(service.scanWatermarks()).rejects.toMatchObject(unavailable);
    expect(db.prepare('SELECT COUNT(*) FROM watermarks').pluck().get()).toBe(0);
  });

  it('is composed beneath the projects root, and building the application touches nothing there', () => {
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot });

    expect(app.locals.watermarkSourceRoot).toBe(watermarkRoot);
    expect(fs.existsSync(watermarkRoot)).toBe(false);
    expect(app.locals.watermarkRepository).toBeUndefined();
    expect(app.locals.watermarkDiscoveryService).toBeUndefined();
    expect(app.locals.projectWatermarkProvisioner).toBeUndefined();
    expect(app.locals.projectWatermarkProvisioning).toBeUndefined();
    expect(db.prepare('SELECT COUNT(*) FROM projects').pluck().get()).toBe(0);
  });

  it('reconciles valid sources when a malformed candidate fails and reports the safe relative identifier', async () => {
    makeRoot();
    fs.writeFileSync(path.join(watermarkRoot, 'good-a.png'), await png({ width: 7, height: 4 }));
    fs.writeFileSync(path.join(watermarkRoot, 'broken.png'), 'not a PNG');
    fs.writeFileSync(path.join(watermarkRoot, 'good-b.png'), await png({ width: 9, height: 5 }));

    await expect(service.scanWatermarks()).resolves.toEqual({
      added: 2, updated: 0, restored: 0, removed: 0, total: 2,
      failed: 1,
      errors: [{ relativePath: 'broken.png', code: 'INVALID_WATERMARK_PNG' }],
    });
    expect((await service.listWatermarks()).map((watermark) => watermark.relativePath)).toEqual(['good-a.png', 'good-b.png']);
  });

  it('marks a malformed indexed source unavailable, then restores its existing identity after a valid rescan', async () => {
    makeRoot();
    const sourcePath = path.join(watermarkRoot, 'recoverable.png');
    fs.writeFileSync(sourcePath, await png({ width: 13, height: 8 }));
    await service.scanWatermarks();
    const id = (await service.listWatermarks())[0].id;

    fs.writeFileSync(sourcePath, 'not a PNG');
    await expect(service.scanWatermarks()).resolves.toEqual({
      added: 0, updated: 0, restored: 0, removed: 1, total: 0,
      failed: 1,
      errors: [{ relativePath: 'recoverable.png', code: 'INVALID_WATERMARK_PNG' }],
    });
    expect(recordOf(id)).toMatchObject({ source_present: 0 });
    await expect(service.resolveForNativeProcessing(id)).rejects.toThrowError(expect.objectContaining({
      code: 'WATERMARK_NOT_FOUND',
    }));

    fs.writeFileSync(sourcePath, await png({ width: 13, height: 8 }));
    await expect(service.scanWatermarks()).resolves.toEqual({
      added: 0, updated: 0, restored: 1, removed: 0, total: 1, failed: 0,
    });
    expect((await service.resolveForNativeProcessing(id)).watermark).toMatchObject({ id, width: 13, height: 8 });
  });

  // An account that reads everything has no file it cannot read.
  it.skipIf(process.getuid?.() === 0)('preserves an indexed source that cannot be read while reconciling unrelated valid sources', async () => {
    makeRoot();
    const closedPath = path.join(watermarkRoot, 'closed.png');
    fs.writeFileSync(closedPath, await png({ width: 12, height: 6 }));
    await service.scanWatermarks();
    const closedId = (await service.listWatermarks())[0].id;
    fs.writeFileSync(path.join(watermarkRoot, 'fresh.png'), await png({ width: 14, height: 7 }));

    fs.chmodSync(closedPath, 0);
    try {
      await expect(service.scanWatermarks()).resolves.toEqual({
        added: 1, updated: 0, restored: 0, removed: 0, total: 1,
        failed: 1,
        errors: [{ relativePath: 'closed.png', code: 'WATERMARK_SOURCE_UNSAFE' }],
      });
    } finally {
      fs.chmodSync(closedPath, 0o600);
    }

    expect(recordOf(closedId)).toMatchObject({ source_present: 1 });
    expect((await service.listWatermarks()).map((watermark) => watermark.relativePath)).toEqual(['closed.png', 'fresh.png']);
    expect((await service.resolveForNativeProcessing(closedId)).watermark).toMatchObject({ id: closedId });
  });

  it('reconciles additions, nested PNGs, changes, removals, restorations, and renames by path', async () => {
    makeRoot();
    const alphaPath = path.join(watermarkRoot, 'Alpha.png');
    const nestedPath = path.join(watermarkRoot, 'nested', 'zeta.PNG');
    fs.mkdirSync(path.dirname(nestedPath), { recursive: true });
    const alphaBytes = await png({ width: 20, height: 10 });
    const nestedBytes = await png({ width: 11, height: 7, red: 80 });
    fs.writeFileSync(alphaPath, alphaBytes);
    fs.writeFileSync(nestedPath, nestedBytes);
    fs.writeFileSync(path.join(watermarkRoot, 'ignore.txt'), 'ignored');
    fs.writeFileSync(path.join(watermarkRoot, 'ignore.jpg'), alphaBytes);

    await expect(service.scanWatermarks()).resolves.toEqual({
      added: 2, updated: 0, restored: 0, removed: 0, total: 2, failed: 0,
    });
    const first = await service.listWatermarks();
    expect(first).toEqual([
      { id: expect.any(Number), filename: 'Alpha.png', relativePath: 'Alpha.png', width: 20, height: 10 },
      { id: expect.any(Number), filename: 'zeta.PNG', relativePath: 'nested/zeta.PNG', width: 11, height: 7 },
    ]);
    const alphaId = first[0].id;
    const nestedId = first[1].id;
    const projectId = Number(db.prepare(
      "INSERT INTO projects (title, slug, status, project_type) VALUES ('Global Watermark Project', 'global-watermark-project', 'tbd', 'images')"
    ).run().lastInsertRowid);
    const generatedAssetId = Number(db.prepare(
      "INSERT INTO assets (project_id, relative_path, filename, generated_watermark_id) VALUES (?, 'Final/generated.png', 'generated.png', ?)"
    ).run(projectId, nestedId).lastInsertRowid);

    await expect(service.scanWatermarks()).resolves.toEqual({
      added: 0, updated: 0, restored: 0, removed: 0, total: 2, failed: 0,
    });
    expect((await service.listWatermarks()).map(({ id }) => id)).toEqual([alphaId, nestedId]);

    fs.writeFileSync(alphaPath, await png({ width: 31, height: 17, red: 30 }));
    await expect(service.scanWatermarks()).resolves.toEqual({
      added: 0, updated: 1, restored: 0, removed: 0, total: 2, failed: 0,
    });
    expect(await service.getWatermark(alphaId)).toMatchObject({ id: alphaId, width: 31, height: 17 });

    fs.rmSync(nestedPath);
    await expect(service.scanWatermarks()).resolves.toEqual({
      added: 0, updated: 0, restored: 0, removed: 1, total: 1, failed: 0,
    });
    expect((await service.listWatermarks()).map(({ id }) => id)).toEqual([alphaId]);
    expect(recordOf(nestedId)).toMatchObject({ source_present: 0, source_relative_path: 'nested/zeta.PNG' });
    expect(db.prepare('SELECT generated_watermark_id FROM assets WHERE id = ?').get(generatedAssetId))
      .toEqual({ generated_watermark_id: nestedId });

    fs.writeFileSync(nestedPath, nestedBytes);
    await expect(service.scanWatermarks()).resolves.toEqual({
      added: 0, updated: 0, restored: 1, removed: 0, total: 2, failed: 0,
    });
    expect(await service.getWatermark(nestedId)).toMatchObject({ id: nestedId, relativePath: 'nested/zeta.PNG' });

    fs.renameSync(alphaPath, path.join(watermarkRoot, 'renamed.png'));
    const renamed = await service.scanWatermarks();
    expect(renamed).toEqual({ added: 1, updated: 0, restored: 0, removed: 1, total: 2, failed: 0 });
    const renamedCandidate = (await service.listWatermarks()).find(({ relativePath }) => relativePath === 'renamed.png');
    expect(renamedCandidate.id).not.toBe(alphaId);
    expect(recordOf(alphaId)).toMatchObject({ source_present: 0, source_relative_path: 'Alpha.png' });
  });

  it('reads a source as its file is now, and tells what the last scan found of it', async () => {
    makeRoot();
    const sourcePath = path.join(watermarkRoot, 'trusted.png');
    fs.writeFileSync(sourcePath, await png());
    await service.scanWatermarks();
    const id = (await service.listWatermarks())[0].id;

    fs.writeFileSync(sourcePath, await png({ width: 99, height: 4 }));
    expect((await service.readForNativePreview(id)).bytes.equals(fs.readFileSync(sourcePath))).toBe(true);
    expect((await service.resolveForNativeProcessing(id)).relativePath).toBe('trusted.png');
    fs.writeFileSync(sourcePath, 'not a PNG');
    await expect(service.readForNativePreview(id)).rejects.toThrowError(expect.objectContaining({ code: 'WATERMARK_FILE_INVALID' }));
    fs.writeFileSync(sourcePath, await png({ width: 99, height: 4 }));
    await service.scanWatermarks();
    expect((await service.resolveForNativeProcessing(id)).watermark).toMatchObject({ id, width: 99, height: 4 });
  });

  it('resolves a source edited since the last scan for native processing, but never an unavailable one', async () => {
    makeRoot();
    fs.mkdirSync(path.join(watermarkRoot, 'brand'));
    const sourcePath = path.join(watermarkRoot, 'brand', 'logo.png');
    fs.writeFileSync(sourcePath, await png());
    await service.scanWatermarks();
    const id = (await service.listWatermarks())[0].id;
    const digest = recordOf(id).sha256;

    // The worker reads the file as it is now; the digest stays Scan's.
    fs.writeFileSync(sourcePath, await png({ width: 99, height: 4 }));
    expect(await service.resolveForNativeProcessing(id)).toEqual({
      watermark: expect.objectContaining({ id, relativePath: 'brand/logo.png' }),
      relativePath: 'brand/logo.png',
      identity: { id, storageKey: recordOf(id).storage_key },
    });
    expect(recordOf(id).sha256).toBe(digest);
    // A native Preview renders the same current bytes; a file that is not a PNG is refused.
    expect((await service.readForNativePreview(id)).bytes).toEqual(fs.readFileSync(sourcePath));
    fs.writeFileSync(sourcePath, 'GIF89a not a PNG');
    await expect(service.readForNativePreview(id)).rejects.toThrowError(expect.objectContaining({
      code: 'WATERMARK_FILE_INVALID',
    }));
    fs.writeFileSync(sourcePath, await png({ width: 99, height: 4 }));

    fs.rmSync(sourcePath);
    await expect(service.readForNativePreview(id)).rejects.toThrowError(expect.objectContaining({
      code: 'WATERMARK_FILE_INVALID',
    }));
    await service.scanWatermarks();
    await expect(service.resolveForNativeProcessing(id)).rejects.toThrowError(expect.objectContaining({
      code: 'WATERMARK_NOT_FOUND',
    }));
    await expect(service.resolveForNativeProcessing(id + 1000)).rejects.toThrowError(expect.objectContaining({
      code: 'WATERMARK_NOT_FOUND',
    }));
  });

  it('serves trusted global candidates and images while exposing no source mutations', async () => {
    makeRoot();
    const bytes = await png({ width: 9, height: 6 });
    fs.writeFileSync(path.join(watermarkRoot, 'http.png'), bytes);
    const watermarkDefaultService = createWatermarkDefaultService({
      ...processingConfigurationOf(db),
      watermarkService: service,
    });
    const router = createProcessingRouter({
      watermarkService: service,
      watermarkDefaultService,
      watermarkScaleMapService: {
        getScaleMap: () => ({ definition: {} }),
        replaceScaleMap: (definition) => ({ definition }),
      },
      processingPresetService: {
        listPresets: () => [],
      },
    });
    const app = express();
    app.use(express.json());
    app.use(router);

    expect((await request(app).get('/processing/watermarks/default').expect(200)).body).toEqual({ ok: true, watermarkId: null });
    await request(app).post('/processing/watermarks/default').send({ watermarkId: 0 }).expect(400);

    const scan = await request(app).post('/processing/watermarks/scan').expect(200);
    expect(scan.body).toEqual({ ok: true, scan: { added: 1, updated: 0, restored: 0, removed: 0, total: 1, failed: 0 } });
    const candidate = (await request(app).get('/processing/watermarks').expect(200)).body.watermarks[0];
    expect(candidate).toEqual({ id: expect.any(Number), filename: 'http.png', relativePath: 'http.png', width: 9, height: 6 });
    await request(app).post('/processing/watermarks/default').send({ watermarkId: candidate.id }).expect(200);
    expect((await request(app).get('/processing/watermarks/default').expect(200)).body).toEqual({ ok: true, watermarkId: candidate.id });
    await request(app).post('/processing/watermarks/default').send({ watermarkId: candidate.id + 1 }).expect(404);

    fs.rmSync(path.join(watermarkRoot, 'http.png'));
    await request(app).post('/processing/watermarks/scan').expect(200);
    expect(db.prepare('SELECT value FROM app_meta WHERE key = ?').get(DEFAULT_WATERMARK_META_KEY)).toEqual({ value: String(candidate.id) });
    expect((await request(app).get('/processing/watermarks/default').expect(200)).body).toEqual({ ok: true, watermarkId: null });

    fs.writeFileSync(path.join(watermarkRoot, 'http.png'), bytes);
    await request(app).post('/processing/watermarks/scan').expect(200);
    expect((await request(app).get('/processing/watermarks/default').expect(200)).body).toEqual({ ok: true, watermarkId: candidate.id });

    const image = await request(app).get(`/processing/watermarks/${candidate.id}/image`).expect(200);
    expect(image.headers['content-type']).toMatch(/^image\/png/);
    expect(Buffer.from(image.body)).toEqual(bytes);

    await request(app).post('/processing/watermarks').send({}).expect(404);
    await request(app).post(`/processing/watermarks/${candidate.id}/rename`).send({}).expect(404);
    await request(app).post(`/processing/watermarks/${candidate.id}/replace`).send({}).expect(404);
    await request(app).post(`/processing/watermarks/${candidate.id}/delete`).send({}).expect(404);
  });

  it('keeps a default Watermark and serves its thumbnail after a valid PNG replacement without Scan', async () => {
    makeRoot();
    const sourcePath = path.join(watermarkRoot, 'cc-wm-badge.png');
    fs.writeFileSync(sourcePath, await png({ width: 12, height: 4 }));
    const router = createProcessingRouter({
      watermarkService: service,
      watermarkDefaultService: createWatermarkDefaultService({ ...processingConfigurationOf(db), watermarkService: service }),
      watermarkScaleMapService: { getScaleMap: () => ({ definition: {} }), replaceScaleMap: (definition) => ({ definition }) },
      processingPresetService: { listPresets: () => [] },
    });
    const app = express();
    app.use(express.json());
    app.use(router);
    await request(app).post('/processing/watermarks/scan').expect(200);
    const { id } = (await service.listWatermarks())[0];
    await request(app).post('/processing/watermarks/default').send({ watermarkId: id }).expect(200);
    const original = await request(app).get(`/processing/watermarks/${id}/image`).expect(200);
    const digest = recordOf(id).sha256;

    const replacement = await png({ width: 10, height: 5, red: 40 });
    fs.writeFileSync(sourcePath, replacement);
    expect((await request(app).get('/processing/watermarks/default').expect(200)).body).toEqual({ ok: true, watermarkId: id });
    await request(app).post('/processing/watermarks/default').send({ watermarkId: id }).expect(200);
    const current = await request(app).get(`/processing/watermarks/${id}/image`).expect(200);
    expect(Buffer.from(current.body)).toEqual(replacement);
    expect(current.headers['cache-control']).toBe('private, no-cache');
    expect(current.headers.etag).not.toBe(original.headers.etag);
    await request(app).get(`/processing/watermarks/${id}/image`).set('If-None-Match', original.headers.etag).expect(200);
    await request(app).get(`/processing/watermarks/${id}/image`).set('If-None-Match', current.headers.etag).expect(304);
    expect(recordOf(id)).toMatchObject({ sha256: digest, width: 12, height: 4, source_present: 1 });

    for (const unusable of ['GIF89a not a PNG', null]) {
      if (unusable === null) fs.rmSync(sourcePath);
      else fs.writeFileSync(sourcePath, unusable);
      expect((await request(app).get('/processing/watermarks/default').expect(200)).body).toEqual({ ok: true, watermarkId: null });
      expect((await request(app).get(`/processing/watermarks/${id}/image`).expect(400)).body.error.code).toBe('WATERMARK_FILE_INVALID');
      await request(app).post('/processing/watermarks/default').send({ watermarkId: id }).expect(400);
    }
    expect(db.prepare('SELECT value FROM app_meta WHERE key = ?').get(DEFAULT_WATERMARK_META_KEY)).toEqual({ value: String(id) });
    fs.writeFileSync(sourcePath, replacement);
    expect((await request(app).get('/processing/watermarks/default').expect(200)).body).toEqual({ ok: true, watermarkId: id });
  });
});
