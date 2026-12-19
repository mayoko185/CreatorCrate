import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { EventEmitter } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import request from 'supertest';
import { makeZip } from './helpers/zip-fixture.js';

// A07/A20 and L4-R4: admitted request work outlives HTTP delivery. Retirement
// closes admission, awaits what was admitted before (including handler
// continuations whose client has gone) and the scheduler's issued cycle, and
// only then retires the database.

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const deferred = () => {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
};
const response = () => new EventEmitter();

let tmp;
let m;

beforeEach(async () => {
  // Shutdown closes the process-wide upload and maintenance admission
  // (managed-upload-tracker.js); a fresh module graph gives each case its own.
  vi.resetModules();
  m = {
    work: await import('../src/services/admitted-request-work.js'),
    server: await import('../src/server.js'),
    db: await import('../src/db.js'),
    context: await import('../src/app-context.js'),
    app: await import('../src/app.js'),
    authState: await import('../src/auth/auth-state.js'),
    csrf: await import('../src/middleware/csrf.js'),
    assets: await import('../src/data/asset-repository.js'),
    scheduler: await import('../src/services/automatic-project-scan-scheduler.js'),
  };
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-admitted-'));
});

afterEach(() => {
  fs.rmSync(tmp, { recursive: true, force: true });
});

describe('admitted request work', () => {
  it('holds a request until its response closes and every retained promise settles', async () => {
    const work = m.work.createAdmittedRequestWork();
    const req = {};
    const res = response();
    expect(work.admit(req, res)).toBe(true);
    expect(work.outstanding).toBe(1);

    const handler = deferred();
    expect(m.work.retainAdmittedWork(req, handler.promise)).toBe(handler.promise);
    expect(work.outstanding).toBe(2);

    // The client goes away: delivery ends, the handler's work does not.
    res.emit('close');
    expect(work.outstanding).toBe(1);
    let idle = false;
    const waiting = work.waitForIdle().then(() => { idle = true; });
    await Promise.resolve();
    expect(idle).toBe(false);

    handler.resolve();
    await waiting;
    expect(work.outstanding).toBe(0);
  });

  it('closes admission without releasing work admitted before', async () => {
    const work = m.work.createAdmittedRequestWork();
    const before = { req: {}, res: response() };
    work.admit(before.req, before.res);
    const handler = deferred();
    m.work.retainAdmittedWork(before.req, handler.promise.catch(() => {}));

    work.close();
    expect(work.closed).toBe(true);
    const later = { req: {}, res: response() };
    expect(work.admit(later.req, later.res)).toBe(false);
    expect(m.work.retainAdmittedWork(later.req, deferred().promise)).toBeInstanceOf(Promise);
    expect(work.outstanding).toBe(2);

    // Work admitted before the fence may still extend its own lifetime.
    const continuation = deferred();
    m.work.retainAdmittedWork(before.req, continuation.promise);
    before.res.emit('close');
    handler.reject(new Error('handled by its caller'));
    await handler.promise.catch(() => {});
    expect(work.outstanding).toBe(1);
    continuation.resolve();
    await work.waitForIdle();
    expect(work.outstanding).toBe(0);
  });

  it('wraps every handler of the real application graph, keeping error-handler arity', () => {
    const db = m.db.openDatabase(path.join(tmp, 'app.db'));
    m.db.runMigrations(db, MIGRATIONS_DIR);
    const projectsRoot = path.join(tmp, 'projects');
    const previewRoot = path.join(tmp, 'previews');
    fs.mkdirSync(projectsRoot);
    fs.mkdirSync(previewRoot);
    const { csrfPepper } = m.authState.ensureAuthEnablement(tmp);
    try {
      const context = m.context.createApplicationContext({
        appName: 'CreatorCrate', projectsRoot, previewRoot,
        appOpts: { appDataRoot: tmp, authState: { csrfPepper } },
      }, db);
      const handlers = [];
      const visit = (layer) => {
        if (layer.route) { layer.route.stack.forEach(visit); return; }
        if (Array.isArray(layer.handle.stack)) { layer.handle.stack.forEach(visit); return; }
        handlers.push(layer);
      };
      context.app._router.stack.forEach(visit);
      expect(handlers.length).toBeGreaterThan(100);
      const untracked = handlers.filter(({ handle }) => !['trackedHandler', 'trackedErrorHandler'].includes(handle.name));
      expect(untracked.map(({ name }) => name)).toEqual([]);
      const errorHandlers = handlers.filter(({ handle }) => handle.name === 'trackedErrorHandler');
      expect(errorHandlers.length).toBeGreaterThan(0);
      expect(errorHandlers.every(({ handle }) => handle.length === 4)).toBe(true);
      // Tracking an already tracked graph changes nothing.
      const before = handlers.map(({ handle }) => handle);
      m.work.trackAdmittedHandlers(context.app);
      const again = [];
      const collect = (layer) => {
        if (layer.route) { layer.route.stack.forEach(collect); return; }
        if (Array.isArray(layer.handle.stack)) { layer.handle.stack.forEach(collect); return; }
        again.push(layer.handle);
      };
      context.app._router.stack.forEach(collect);
      expect(again).toEqual(before);
    } finally {
      m.db.closeDatabase(db);
    }
  });
});

describe('automatic scan scheduler retirement', () => {
  it('waits for the cycle it issued, which stopping the timer does not end', async () => {
    const reading = deferred();
    const writes = [];
    let tick = null;
    const scheduler = m.scheduler.createAutomaticProjectScanScheduler({
      intervalMinutes: 1,
      setIntervalFn: (callback) => { tick = callback; return 1; },
      clearIntervalFn: () => {},
      logger: { log() {}, error() {} },
      getScanDependencies: () => ({
        appMetaRepository: { setValue: (key) => writes.push(key) },
        watermarkService: { scanWatermarks: () => reading.promise },
        projectService: { listScanEligibleProjects: () => [] },
        assetScanner: { scanProjectAssets() {} },
      }),
    });
    scheduler.start();
    writes.length = 0;
    tick();
    scheduler.stop();

    let idle = false;
    const waiting = scheduler.waitForIdle().then(() => { idle = true; });
    await new Promise((resolve) => { setImmediate(resolve); });
    // The issued cycle is still reading its sources after stop().
    expect(idle).toBe(false);

    reading.resolve({ failed: 0 });
    await waiting;
    // It finished, writing the database, before waitForIdle settled.
    expect(writes).toEqual([m.scheduler.AUTO_SCAN_LAST_COMPLETED_AT_KEY, m.scheduler.AUTO_SCAN_NEXT_SCHEDULED_AT_KEY]);
    await expect(scheduler.waitForIdle()).resolves.toBeUndefined();
  });
});

describe('retirement of a detached primary-image continuation', () => {
  async function connectedApplication() {
    const projectsRoot = path.join(tmp, 'projects');
    const previewRoot = path.join(tmp, 'previews');
    fs.mkdirSync(projectsRoot);
    fs.mkdirSync(previewRoot);
    const db = m.db.openDatabase(path.join(tmp, 'app.db'));
    m.db.runMigrations(db, MIGRATIONS_DIR);
    const { csrfPepper } = m.authState.ensureAuthEnablement(tmp);
    const context = m.context.createApplicationContext({
      appName: 'CreatorCrate', projectsRoot, previewRoot,
      appOpts: { appDataRoot: tmp, authState: { csrfPepper } },
    }, db);
    const server = http.createServer((req, res) => context.handleRequest(req, res));
    await new Promise((resolve) => { server.listen(0, '127.0.0.1', resolve); });
    const base = `http://127.0.0.1:${server.address().port}`;

    const health = await fetch(`${base}/health`);
    const cookie = health.headers.getSetCookie().find((c) => c.startsWith('cc_csrf_anon=')).split(';')[0];
    const csrfToken = m.csrf.deriveDisabledModeCsrfToken(csrfPepper, decodeURIComponent(cookie.split('=')[1]));
    const form = (fields) => new URLSearchParams({ ...fields, _csrf: csrfToken }).toString();
    const headers = { Cookie: cookie, 'Content-Type': 'application/x-www-form-urlencoded' };

    const created = await fetch(`${base}/projects`, {
      method: 'POST', headers, redirect: 'manual',
      body: form({ title: 'Detached Primary', status: 'tbd', priority: 'normal' }),
    });
    const projectId = Number(created.headers.get('location').replace('/projects/', ''));
    const projectDir = path.join(projectsRoot, fs.readdirSync(projectsRoot).find((name) => name.endsWith('-detached-primary')));
    const archive = makeZip([{ name: 'mergedimage.png', data: Buffer.from('merged-preview'), compression: 'deflate' }]);
    fs.writeFileSync(path.join(projectDir, 'source.kra'), archive);
    const asset = m.assets.createAssetRepository(db).upsert(projectId, 'source.kra', {
      filename: 'source.kra', extension: 'kra', mimeType: 'application/x-krita',
      sizeBytes: archive.length, modifiedAt: '2026-12-19 10:00:00',
    });
    return { db, context, server, base, headers, form, projectId, assetId: asset.id };
  }

  const selectedAsset = (db, projectId) => db
    .prepare('SELECT asset_id FROM project_primary_images WHERE project_id = ?')
    .pluck()
    .get(projectId) ?? null;

  it('keeps the continuation admitted after the client disconnects and retires the database only after it settles', async () => {
    const app = await connectedApplication();
    const { db, context, server, projectId, assetId } = app;
    const previewService = context.app.locals.previewService;

    // The selection's Krita inspection queues behind this per-asset lock, so
    // the actual continuation is held at a known point.
    const lock = deferred();
    const holding = previewService.withPublicationLock(projectId, assetId, () => lock.promise);
    const selections = context.app.locals.projectPrimaryImageService;
    const select = selections.setPrimaryImage;
    const entered = deferred();
    let selection = null;
    selections.setPrimaryImage = (...args) => {
      selection = select(...args);
      entered.resolve();
      return selection;
    };
    const delivered = deferred();
    server.once('request', (_req, res) => { res.once('close', delivered.resolve); });

    const sent = http.request(`${app.base}/projects/${projectId}/assets/${assetId}/primary-image`, {
      method: 'POST', headers: app.headers,
    });
    sent.on('error', () => {});
    sent.end(app.form({}));
    await entered.promise;

    // HTTP delivery ends; the admitted handler continuation does not.
    sent.destroy();
    await delivered.promise;

    const events = [];
    const atRetirement = [];
    let lockReleased = false;
    const observed = Object.create(context, {
      waitForAdmittedWork: {
        value: () => { events.push('admitted-work'); return context.waitForAdmittedWork(); },
      },
    });
    const retireDatabase = vi.fn((connection) => {
      atRetirement.push({ lockReleased, selected: selectedAsset(connection, projectId) });
      events.push('database');
      m.db.closeDatabase(connection);
    });
    const exit = vi.fn(() => events.push('exit'));
    const shutdown = m.server.createShutdownHandler({
      appContext: observed,
      server,
      viteServer: null,
      automaticProjectScanScheduler: m.scheduler.createAutomaticProjectScanScheduler({
        intervalMinutes: null, getScanDependencies: () => ({}),
      }),
      applicationLogger: { info() {}, warn() {}, error() {} },
      retireDatabase,
      exit,
    });
    const stopping = shutdown();

    // Retirement reaches the admitted-work wait (or, without it, retires).
    await vi.waitFor(() => expect(events.length).toBeGreaterThan(0));
    expect(retireDatabase).not.toHaveBeenCalled();
    expect(db.open).toBe(true);
    expect(selectedAsset(db, projectId)).toBeNull();
    // Delivery ended; the handler's continuation is still owned.
    expect(context.admittedWorkOutstanding).toBe(1);

    // New admission is refused after the fence.
    const refused = await request((req, res) => context.handleRequest(req, res)).get('/health').expect(503);
    expect(refused.text).toBe('CreatorCrate is stopping.\n');

    lockReleased = true;
    lock.resolve();
    await holding;
    await selection.catch(() => {});
    await stopping;

    expect(atRetirement).toEqual([{ lockReleased: true, selected: assetId }]);
    expect(events).toEqual(['admitted-work', 'database', 'exit']);
    expect(exit).toHaveBeenCalledWith(0);
    expect(context.admittedWorkOutstanding).toBe(0);
  });

  it('does not stall unrelated requests while an admitted continuation is held', async () => {
    const app = await connectedApplication();
    const { db, context, server, projectId, assetId } = app;
    try {
      const lock = deferred();
      const holding = app.context.app.locals.previewService
        .withPublicationLock(projectId, assetId, () => lock.promise);
      const held = fetch(`${app.base}/projects/${projectId}/assets/${assetId}/primary-image`, {
        method: 'POST', headers: app.headers, body: app.form({}), redirect: 'manual',
      });
      await vi.waitFor(() => expect(context.admittedWorkOutstanding).toBe(2));

      const health = await fetch(`${app.base}/health`);
      expect(health.status).toBe(200);
      const projects = await fetch(`${app.base}/projects/${projectId}`);
      expect(projects.status).toBe(200);
      expect(context.admittedWorkOutstanding).toBe(2);

      lock.resolve();
      await holding;
      expect((await held).status).toBe(302);
      await vi.waitFor(() => expect(context.admittedWorkOutstanding).toBe(0));
      expect(selectedAsset(db, projectId)).toBe(assetId);
    } finally {
      await new Promise((resolve) => { server.close(resolve); server.closeAllConnections(); });
      m.db.closeDatabase(db);
    }
  });
});
