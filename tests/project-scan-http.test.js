// The two scan routes over CreatorCrate Core's own project scans: what they
// answer a browser and a script, what of the project's catalogue the scan
// changes, and that a scan and the application's other work of a project
// never refuse each other.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import request from 'supertest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import sharp from 'sharp';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from '../src/data/asset-repository.js';
import { NativeJobError } from '../src/native/job-delivery.js';
import { ProjectScanError } from '../src/native/scan-client.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { createApp, logsOf } from './helpers/app.js';
import { archiveProjectRecord } from './helpers/catalogue-records.js';
import { openTestDatabase } from './helpers/database.js';

describe('project scans over HTTP', () => {
  let tmpDir;
  let db;
  let app;
  let project;
  let dir;
  let assets;
  let coordinator;
  let image;
  let projectsRoot;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-project-scan-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    coordinator = createProjectOperationCoordinator();
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot: tmpDir, startGeneratedImageRebuild: false, projectOperationCoordinator: coordinator,
    });
    project = app.locals.projectService.create({ title: 'Scanned', status: 'tbd', projectType: 'images' });
    dir = path.join(projectsRoot, project.project_dir);
    assets = createAssetRepository(db);
    image ??= await sharp({ create: { width: 4, height: 4, channels: 3, background: '#4a7bd0' } }).png().toBuffer();
  });

  afterEach(() => {
    vi.restoreAllMocks();
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const json = (route = 'scan', body = {}) => request(app).post(`/projects/${project.id}/${route}`)
    .set('Accept', 'application/json').send(body);
  const form = (route = 'scan/manual', fields = {}) => request(app).post(`/projects/${project.id}/${route}`)
    .type('form').send(fields);
  const row = (relativePath) => assets.findByProjectIdAndPath(project.id, relativePath);
  const redirected = (response) => new URL(response.headers.location, 'http://localhost');

  it('adds, updates and marks missing what Core finds, and logs each scan once', async () => {
    fs.writeFileSync(path.join(dir, 'a.png'), image);
    fs.writeFileSync(path.join(dir, 'b.png'), image);
    logsOf(app).clear();
    const first = await json('scan', { trigger: 'processing_apply_refresh' }).expect(200);
    expect(first.body).toEqual({ ok: true, scan: { added: 2, updated: 0, missing: 0, total: 2 } });

    fs.writeFileSync(path.join(dir, 'a.png'), Buffer.concat([image, Buffer.from('more')]));
    fs.rmSync(path.join(dir, 'b.png'));
    const second = redirected(await form('scan/manual', { search: 'a', view: 'list', sort: 'size', order: 'desc' }).expect(302));
    expect(second.pathname).toBe(`/projects/${project.id}/assets`);
    expect(Object.fromEntries(second.searchParams)).toMatchObject({
      search: 'a', view: 'list', sort: 'size', order: 'desc', scan_result: 'ok', added: '0', updated: '1', missing: '1', total: '2',
    });
    expect(row('a.png')).toMatchObject({ is_present: 1, source_generation: 1 });
    expect(row('b.png')).toMatchObject({ is_present: 0 });

    const logged = logsOf(app).findPage({}).filter(({ event }) => event === 'project.scan.completed');
    expect(logged.map(({ kind, context_json: context }) => [kind, JSON.parse(context)])).toEqual([
      ['activity', { discoveredCount: 2, addedCount: 0, updatedCount: 1, missingCount: 1 }],
      ['activity', { discoveredCount: 2, addedCount: 2, updatedCount: 0, missingCount: 0 }],
    ]);
  });

  it('scans while other work of the project is under way, and is itself no obstacle to an action', async () => {
    fs.writeFileSync(path.join(dir, 'a.png'), image);
    let release;
    const processing = coordinator.runAsync(project.id, () => new Promise((resolve) => { release = resolve; }));
    await json().expect(200);
    release();
    await processing;

    const asset = row('a.png');
    const { scan } = app.locals.scanClient;
    const actions = [];
    vi.spyOn(app.locals.scanClient, 'scan').mockImplementation((...args) => {
      const scanning = scan(...args);
      // The project is being scanned: an action goes ahead all the same.
      actions.push(app.locals.assetActionClient.renameAsset(project.id, asset.id, 'c.png'));
      return scanning;
    });
    const scanned = await json().expect(200);
    expect(await actions[0]).toMatchObject({ relative_path: 'c.png' });
    expect(scanned.body.scan).toMatchObject({ missing: 0, total: 1 });
    expect(row('c.png')).toMatchObject({ id: asset.id, is_present: 1 });
  });

  it('is carried out once, also where actions of the project took place meanwhile, which leave no other row', async () => {
    for (const name of ['a.png', 'b.png', 'c.png']) fs.writeFileSync(path.join(dir, name), image);
    await json().expect(200);
    const [renamed, copied, deleted] = ['a.png', 'b.png', 'c.png'].map((name) => row(name).id);
    const category = db.prepare('SELECT id, directory_slug FROM project_asset_categories WHERE project_id = ? AND enabled = 1 ORDER BY display_order').get(project.id);
    logsOf(app).clear();
    const { scan } = app.locals.scanClient;
    const { assetActionClient } = app.locals;
    let actions;
    vi.spyOn(app.locals.scanClient, 'scan').mockImplementation((...args) => {
      const scanning = scan(...args);
      actions = Promise.all([
        assetActionClient.renameAsset(project.id, renamed, 'renamed.png'),
        assetActionClient.copyAssets(project.id, [copied], category.id),
        assetActionClient.deleteAssets(project.id, [deleted]),
      ]);
      return scanning;
    });
    await json().expect(200);
    await actions;
    expect(logsOf(app).findPage({}).filter(({ event }) => event === 'project.scan.completed')).toHaveLength(1);
    const listed = () => db.prepare('SELECT relative_path, is_present FROM assets WHERE project_id = ? ORDER BY relative_path').raw().all(project.id);
    const expected = [['b.png', 1], [`${category.directory_slug}/b.png`, 1], ['renamed.png', 1]].sort(([a], [b]) => (a < b ? -1 : 1));
    expect(listed()).toEqual(expected);
    expect(row('renamed.png').id).toBe(renamed);
    vi.restoreAllMocks();
    expect((await json().expect(200)).body.scan).toEqual({ added: 0, updated: 0, missing: 0, total: 3 });
    expect(listed()).toEqual(expected);
  });

  it('finds the project\'s folder where Core renamed it, and Core deletes it with the project', async () => {
    const folders = () => fs.readdirSync(projectsRoot).filter((name) => /^\d{6}-/.test(name));
    const renamed = await request(app).post(`/projects/${project.id}`).set('Accept', 'application/json').type('form')
      .send({ title: 'Renamed by Core', status: 'tbd' }).expect(200);
    expect(renamed.body.project.title).toBe('Renamed by Core');
    expect(folders()).toEqual([expect.stringMatching(/-renamed-by-core$/)]);
    await json().expect(200);
    await request(app).post(`/projects/${project.id}/delete`).set('Accept', 'application/json').send({}).expect(200);
    expect(folders()).toEqual([]);
  });

  it('refuses a request without its own CSRF evidence before anything is scanned', async () => {
    const scan = vi.spyOn(app.locals.scanClient, 'scan');
    for (const token of ['', 'f'.repeat(64)]) {
      await request(app).post(`/projects/${project.id}/scan/manual`).set('Cookie', 'cc_csrf_anon=someone').set('X-CSRF-Token', token)
        .set('Accept', 'application/json').send({}).expect(403);
    }
    expect(scan).not.toHaveBeenCalled();
  });

  it('answers a missing and an archived project without scanning', async () => {
    const scan = vi.spyOn(app.locals.scanClient, 'scan');
    const missing = await request(app).post('/projects/999/scan').set('Accept', 'application/json').send({}).expect(404);
    expect(missing.body.error.code).toBe('PROJECT_NOT_FOUND');
    await request(app).post('/projects/999/scan/manual').type('form').send({}).expect(404);
    archiveProjectRecord(db, project.id);
    expect((await json().expect(409)).body.error.code).toBe('PROJECT_ARCHIVED');
    expect(redirected(await form().expect(302)).searchParams.get('scan_error')).toBe('archived');
    expect(scan).not.toHaveBeenCalled();
  });

  it('takes Core\'s word where the project was archived or its folder replaced after the page was asked for', async () => {
    fs.writeFileSync(path.join(dir, 'a.png'), image);
    await json().expect(200);
    const { scan } = app.locals.scanClient;
    const before = vi.spyOn(app.locals.scanClient, 'scan');
    before.mockImplementationOnce((...args) => { archiveProjectRecord(db, project.id); return scan(...args); });
    expect((await json().expect(409)).body.error).toEqual({ code: 'PROJECT_ARCHIVED', message: 'This project is archived and read-only.' });
    db.prepare("UPDATE projects SET status = 'tbd', archived_at = NULL WHERE id = ?").run(project.id);
    fs.rmSync(dir, { recursive: true });
    expect((await json().expect(409)).body.error).toEqual({ code: 'PROJECT_OWNERSHIP_UNAVAILABLE', message: expect.any(String) });
    expect(redirected(await form().expect(302)).searchParams.get('scan_error')).toBe('filesystem');
    expect(row('a.png')).toMatchObject({ is_present: 1 });
  });

  it('tells every way a scan can fail in its own words, never in Core\'s', async () => {
    const internal = 'internal detail /srv/projects';
    const core = (code) => new ProjectScanError(code, { detail: internal });
    const delivery = (code) => new NativeJobError(code, internal);
    const refused = (code) => new WorkerErrorResponse({ code, message: internal, id: null });
    const seen = new Set();
    const interrupted = Object.assign(new Error(internal), { code: 'SCAN_INTERRUPTED' });
    for (const [error, status, code, notice] of [
      [core('SCAN_CAPACITY_EXCEEDED'), 503, 'SCAN_CAPACITY_EXCEEDED', 'capacity'],
      [delivery('native_busy'), 503, 'SCAN_BUSY', 'busy'],
      [core('SCAN_UNREADABLE'), 500, 'SCAN_UNREADABLE', 'filesystem'],
      [core('IDENTITY_CHANGED'), 409, 'PROJECT_OWNERSHIP_UNAVAILABLE', 'filesystem'],
      [core('UNBOUND'), 409, 'PROJECT_OWNERSHIP_UNAVAILABLE', 'filesystem'],
      [core('SCAN_OUTCOME_UNKNOWN'), 503, 'SCAN_OUTCOME_UNKNOWN', 'unknown'],
      [delivery('interrupted'), 503, 'SCAN_OUTCOME_UNKNOWN', 'unknown'],
      [core('SCAN_DATABASE_FAILED'), 503, 'SCAN_UNAVAILABLE', 'unavailable'],
      [core('SCAN_STOPPED'), 503, 'SCAN_UNAVAILABLE', 'unavailable'],
      [delivery('native_unavailable'), 503, 'SCAN_UNAVAILABLE', 'unavailable'],
      [interrupted, 503, 'SCAN_UNAVAILABLE', 'unavailable'],
      [refused('csrf_invalid'), 403, 'SCAN_NOT_AUTHORIZED', null],
      [core('PROJECT_NOT_FOUND'), 404, 'PROJECT_NOT_FOUND', null],
      [refused('unsupported_job'), 500, 'SCAN_FAILED', 'filesystem'],
    ]) {
      vi.spyOn(app.locals.scanClient, 'scan').mockRejectedValue(error);
      const answered = await json();
      expect([answered.status, answered.body.error.code]).toEqual([status, code]);
      expect(answered.headers['retry-after']).toBe(code === 'SCAN_BUSY' ? '1' : undefined);
      expect(answered.text).not.toContain(internal);
      const page = await form();
      if (notice === null) {
        expect(page.status).toBe(status);
        expect(page.text).not.toContain(internal);
        continue;
      }
      expect(page.status).toBe(302);
      expect(redirected(page).searchParams.get('scan_error')).toBe(notice);
      if (seen.has(notice)) continue;
      seen.add(notice);
      const shown = (await request(app).get(page.headers.location).expect(200)).text;
      expect(shown).not.toContain('Scan complete');
      expect(shown).toMatch({
        capacity: /needs more memory than is available, so nothing was changed/, busy: /CreatorCrate is busy, so the project was not scanned/,
        filesystem: /Scan failed\. The project directory may be missing or inaccessible\./, unknown: /what it changed is unknown/,
        unavailable: /could not be completed right now/,
      }[notice]);
    }
    // Only a notice this application gives is shown.
    const spoofed = await request(app).get(`/projects/${project.id}/assets?scan_error=constructor`).expect(200);
    expect(spoofed.text).not.toContain('native code');
  });
});
