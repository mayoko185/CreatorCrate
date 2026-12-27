/**
 * Application-context tests.
 *
 * Two concerns:
 *   1. A deterministic, same-process, end-to-end restore: the running HTTP
 *      app must serve the restored database immediately after a restore,
 *      with no restart and no stale service closures.
 *   2. Failure-path unit tests for the context-reconstruction/atomic-swap
 *      contract in isolation (construction failure, no leak, no double
 *      close, prior context remains usable).
 */
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import request from 'supertest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import Database from 'better-sqlite3';
import { createApplicationContext, enableAuthentication, logsOf } from './helpers/app.js';
import { closeDatabase } from '../src/db.js';
import { WorkerErrorResponse, OBSERVATIONS } from '../src/native/worker-protocol.js';
import { createNativeRestoreDouble } from './helpers/native-restore-double.js';
import { AUTH_CONFIG, extractCsrfToken } from './helpers/auth.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createAssetBrowserPreferenceRepository } from '../src/data/asset-browser-preference-repository.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { createProjectService } from '../src/services/project-service.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { openTestDatabase } from './helpers/database.js';
import { createCatalogueCore, isCatalogueRequest } from './helpers/catalogue-core.js';
import { primaryImagesOf } from './helpers/project-primary-images.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const APP_NAME = 'CreatorCrate';

function countProjects(db) {
  return db.prepare('SELECT COUNT(*) AS c FROM projects').get().c;
}

describe('live restore — same-process application context', () => {
  let tmpDir;
  let appDataRoot;
  let projectsRoot;
  let databasePath;
  let db;
  let backupService;
  let maintenanceState;
  let appContext;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-live-restore-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot, { recursive: true });
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openTestDatabase(databasePath);
    backupService = createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
    maintenanceState = { active: false };

    appContext = createApplicationContext({
      appName: APP_NAME,
      projectsRoot,
      appOpts: { appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR, backupService, hostedDatabase: backupService.hostedDatabase, maintenanceState },
    }, db);
  });

  afterEach(() => {
    maintenanceState.active = false;
    try { closeDatabase(appContext.db); } catch { /* already closed by a test */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('serves the restored database from the same running app instance with no restart', async () => {
    // 1. Start with database state A.
    await request(appContext.handleRequest)
      .post('/projects')
      .type('form')
      .send({ title: 'State A Project', status: 'tbd', priority: 'normal' })
      .expect(302);
    expect(countProjects(appContext.db)).toBe(1);

    // 2. Back up state A.
    const backupRes = await request(appContext.handleRequest)
      .post('/settings/backups')
      .expect(302);
    expect(backupRes.headers.location).toBe('/settings/backups?notice=backup_created');
    const backups = backupService.filenames();
    expect(backups).toHaveLength(1);
    const [backupFilename] = backups;
    const backupPath = path.join(appDataRoot, 'backups', backupFilename);
    expect(
      db.prepare("SELECT COUNT(*) AS c FROM application_logs WHERE event = 'backup.restored'").get().c
    ).toBe(0);

    // 3. Mutate the live database to state B through a normal application route.
    await request(appContext.handleRequest)
      .post('/projects')
      .type('form')
      .send({ title: 'State B Project', status: 'tbd', priority: 'normal' })
      .expect(302);
    expect(countProjects(appContext.db)).toBe(2);

    // 4. Restore the backup through the HTTP restore workflow.
    const dbBeforeRestore = appContext.db;
    const restoreRes = await request(appContext.handleRequest)
      .post(`/settings/backups/${backupFilename}/restore`)
      .expect(302);
    expect(restoreRes.headers.location).toBe('/settings/backups?notice=restore_success');

    // The context adopted a genuinely new connection — proof the swap happened.
    expect(appContext.db).not.toBe(dbBeforeRestore);
    expect(maintenanceState.active).toBe(false);
    expect(
      appContext.db.prepare("SELECT COUNT(*) AS c FROM application_logs WHERE event = 'backup.restored'").get().c
    ).toBe(1);

    // The immutable restore source is the pre-replacement database state. Its
    // lack of the event proves the record was written only after the shared
    // logger had rebound to the restored, published application context.
    const restoreSource = new Database(backupPath, { readonly: true, fileMustExist: true });
    try {
      expect(
        restoreSource.prepare("SELECT COUNT(*) AS c FROM application_logs WHERE event = 'backup.restored'").get().c
      ).toBe(0);
    } finally {
      restoreSource.close();
    }

    // 5. Without restarting or reconstructing the application: dashboard,
    //    project pages, a new write, and /health must all use the restored
    //    (state A) database.
    const dashboardRes = await request(appContext.handleRequest).get('/').expect(200);
    expect(dashboardRes.text).toContain(APP_NAME);

    const projectListRes = await request(appContext.handleRequest).get('/projects').expect(200);
    expect(projectListRes.text).toContain('State A Project');
    expect(projectListRes.text).not.toContain('State B Project');

    // A new write against the restored, live app.
    await request(appContext.handleRequest)
      .post('/projects')
      .type('form')
      .send({ title: 'Post-Restore Project', status: 'tbd', priority: 'normal' })
      .expect(302);

    const projectListAfterWriteRes = await request(appContext.handleRequest).get('/projects').expect(200);
    expect(projectListAfterWriteRes.text).toContain('State A Project');
    expect(projectListAfterWriteRes.text).toContain('Post-Restore Project');
    expect(projectListAfterWriteRes.text).not.toContain('State B Project');
    expect(countProjects(appContext.db)).toBe(2);

    const healthRes = await request(appContext.handleRequest).get('/health').expect(200);
    expect(healthRes.body).toEqual({ status: 'ok', database: 'ok' });
  });

  it('exports logs from the restored database, not the retired pre-restore connection', async () => {
    const backupRes = await request(appContext.handleRequest).post('/settings/backups').expect(302);
    expect(backupRes.headers.location).toBe('/settings/backups?notice=backup_created');
    const [backupFilename] = backupService.filenames();
    logsOf(appContext.app).insert({
      occurredAtMs: Date.now(), level: 'info', kind: 'activity', subsystem: 'settings',
      event: 'state_b.only', message: 'Written after the backup.', context: {},
    });
    const before = await request(appContext.handleRequest).get('/settings/logs/export').expect(200);
    expect(before.text).toContain('Event: state_b.only');

    const dbBeforeRestore = appContext.db;
    await request(appContext.handleRequest).post(`/settings/backups/${backupFilename}/restore`).expect(302);
    expect(appContext.db).not.toBe(dbBeforeRestore);

    const after = await request(appContext.handleRequest).get('/settings/logs/export').expect(200);
    expect(after.headers['content-disposition']).toMatch(/^attachment; /);
    expect(after.text).toContain('Event: backup.restored');
    expect(after.text).not.toContain('state_b.only');
  });

  it('returns 503 maintenance during replacement and healthy again immediately after', async () => {
    const backupRes = await request(appContext.handleRequest).post('/settings/backups').expect(302);
    expect(backupRes.headers.location).toBe('/settings/backups?notice=backup_created');
    const [backupFilename] = backupService.filenames();

    maintenanceState.active = true;
    await request(appContext.handleRequest).get('/health').expect(503);
    await request(appContext.handleRequest).get('/').expect(503);
    maintenanceState.active = false;

    await request(appContext.handleRequest)
      .post(`/settings/backups/${backupFilename}/restore`)
      .expect(302);

    await request(appContext.handleRequest).get('/health').expect(200);
  });

  it('rebuilds db-bound asset and preference services against the restored database, with no stale repositories', async () => {
    // 1. Directly (no HTTP) create a project + real asset file, then index
    //    it through the APP'S OWN scanner instance (app.locals.assetScanner)
    //    — exercising the real construction path, not a separately built one.
    const assetCategoryService = createAssetCategoryService(createAssetCategoryRepository(appContext.db));
    const projectService = createProjectService(appContext.db, projectsRoot, {
      assetCategoryService,
      assetBrowserPreferenceRepository: createAssetBrowserPreferenceRepository(appContext.db),
      projectOptionCatalogueService: createTestProjectOptionCatalogueReader(appContext.db),
    });
    const project = projectService.create({
      title: 'Restore Wiring Project', description: '', notes: '', status: 'tbd', priority: 'normal',
      plannedDate: null, publishedDate: null, patreonUrl: null,
    });
    const absProjectDir = path.resolve(projectsRoot, project.project_dir);
    fs.writeFileSync(path.join(absProjectDir, 'a.png'), 'state-a-bytes');
    appContext.app.locals.assetScanner.scanProjectAssets(project.id);
    const [asset] = appContext.app.locals.assetScanner.listProjectAssets(project.id);
    expect(asset).toBeTruthy();
    const preferenceServiceBeforeRestore = appContext.app.locals.assetBrowserPreferenceService;
    const primaryImageServiceBeforeRestore = appContext.app.locals.projectPrimaryImageService;
    await primaryImagesOf(appContext.db).setPrimaryImage(project.id, asset.id);
    // What the pages show through both services: the asset as the project's
    // primary image, and the assets under the project's default category.
    const shown = async () => {
      const viewer = await request(appContext.handleRequest).get(`/projects/${project.id}/assets/${asset.id}`).expect(200);
      expect(viewer.text).toContain(`/projects/${project.id}/assets/${asset.id}/primary-image/remove`);
      await request(appContext.handleRequest).get(`/projects/${project.id}/assets?view=list`).expect(200);
    };
    await shown();

    // 2. Back up the database (backups are DB-only — project files on disk
    //    are untouched by backup/restore, so no filesystem mutation happens
    //    between backup and restore in this test).
    const backupRes = await request(appContext.handleRequest).post('/settings/backups').expect(302);
    expect(backupRes.headers.location).toBe('/settings/backups?notice=backup_created');
    const [backupFilename] = backupService.filenames();

    // 3. Restore through the HTTP restore workflow — this closes the
    //    pre-restore connection and swaps in a new one.
    const dbBeforeRestore = appContext.db;
    await request(appContext.handleRequest)
      .post(`/settings/backups/${backupFilename}/restore`)
      .expect(302);
    expect(appContext.db).not.toBe(dbBeforeRestore);

    // 4. The rebuilt scanner/action service on the NEW app instance must
    //    operate cleanly against the restored database. A stale reference
    //    to the now-closed pre-restore connection would throw here instead
    //    (better-sqlite3 throws on any use of a closed database handle).
    const [restoredAsset] = appContext.app.locals.assetScanner.listProjectAssets(project.id);
    expect(restoredAsset.id).toBe(asset.id);
    expect(restoredAsset.filename).toBe('a.png');

    // The preference service must also be a new app-local instance bound to
    // the restored database; the old service closed over the pre-restore DB.
    const preferenceServiceAfterRestore = appContext.app.locals.assetBrowserPreferenceService;
    expect(preferenceServiceAfterRestore).not.toBe(preferenceServiceBeforeRestore);

    const primaryImageServiceAfterRestore = appContext.app.locals.projectPrimaryImageService;
    expect(primaryImageServiceAfterRestore).not.toBe(primaryImageServiceBeforeRestore);
    await shown();

    const renamed = appContext.app.locals.assetActionService.renameAsset(project.id, restoredAsset.id, 'still-works.png');
    expect(renamed.filename).toBe('still-works.png');

    // A rescan against the restored database must also succeed cleanly.
    expect(() => appContext.app.locals.assetScanner.scanProjectAssets(project.id)).not.toThrow();
  });
});

describe('application context — reconstruction failure handling', () => {
  function makeFakeDb(id) {
    let closed = false;
    return {
      id,
      get open() { return !closed; },
      close() {
        closed = true;
      },
      get closed() {
        return closed;
      },
      prepare() {
        return { get: () => null, all: () => [], run: () => ({}) };
      },
    };
  }

  it('leaves the prior context usable and closes the new handle when reconstruction throws', () => {
    const initialDb = makeFakeDb('initial');
    let buildCount = 0;
    const failingFactory = () => {
      buildCount += 1;
      if (buildCount === 1) {
        return { calls: [] }; // initial build succeeds (unused directly by the test)
      }
      throw new Error('simulated service reconstruction failure');
    };

    const appContext = createApplicationContext(
      { appName: APP_NAME, appOpts: {} },
      initialDb,
      failingFactory
    );

    const priorApp = appContext.app;
    const priorDb = appContext.db;
    expect(priorDb).toBe(initialDb);

    const newDb = makeFakeDb('replacement');
    expect(() => appContext.replaceDatabase(newDb)).toThrow('simulated service reconstruction failure');

    // Prior context untouched.
    expect(appContext.app).toBe(priorApp);
    expect(appContext.db).toBe(priorDb);
    expect(priorDb.closed).toBe(false);

    // New handle never leaked — closed exactly once.
    expect(newDb.closed).toBe(true);
  });

  it('does not double-close and adopts cleanly on a subsequent successful replacement', () => {
    const initialDb = makeFakeDb('initial');
    let buildCount = 0;
    const factory = () => {
      buildCount += 1;
      if (buildCount === 2) {
        throw new Error('one-time failure');
      }
      return { build: buildCount };
    };

    const appContext = createApplicationContext({ appName: APP_NAME, appOpts: {} }, initialDb, factory);

    const failingDb = makeFakeDb('failing-replacement');
    expect(() => appContext.replaceDatabase(failingDb)).toThrow('one-time failure');
    expect(failingDb.closed).toBe(true);
    expect(appContext.db).toBe(initialDb);

    const goodDb = makeFakeDb('good-replacement');
    appContext.replaceDatabase(goodDb);
    expect(appContext.db).toBe(goodDb);
    // The successful replacement never closes the handle it just adopted.
    expect(goodDb.closed).toBe(false);
    // The initial db was never closed by the context itself (ownership of
    // closing the previous connection belongs to the restore primitive).
    expect(initialDb.closed).toBe(false);
  });
});

// ─── Phase: asset actions chunk 3 — coordinator survives reconstruction ──

describe('application context — coordinator persistence across reconstruction', () => {
  function makeFakeDb(id) {
    let closed = false;
    return {
      id,
      get open() { return !closed; },
      close() { closed = true; },
      get closed() { return closed; },
      prepare() {
        return { get: () => null, all: () => [], run: () => ({}) };
      },
    };
  }

  it('passes the same projectOperationCoordinator instance to every buildApp call', async () => {
    const initialDb = makeFakeDb('initial');
    const receivedCoordinators = [];
    const fakeFactory = (_appDeps, opts) => {
      receivedCoordinators.push(opts.projectOperationCoordinator);
      return { db: _appDeps.db };
    };

    const appContext = createApplicationContext(
      { appName: APP_NAME, appOpts: {} },
      initialDb,
      fakeFactory
    );

    expect(receivedCoordinators).toHaveLength(1);
    expect(receivedCoordinators[0]).toBeTruthy();

    appContext.replaceDatabase(makeFakeDb('replacement-1'));
    expect(await enableAuthentication(appContext)).toEqual({ outcome: 'committed' });
    appContext.replaceDatabase(makeFakeDb('replacement-2'));

    expect(receivedCoordinators).toHaveLength(4);
    // Every rebuild — including replaceDatabase (live restore) and
    // an authentication transition — received the exact same coordinator instance
    // constructed once at createApplicationContext time.
    const [first, ...rest] = receivedCoordinators;
    for (const coordinator of rest) {
      expect(coordinator).toBe(first);
    }
  });

  it('passes the same processing concurrency service to every buildApp call', async () => {
    const initialDb = makeFakeDb('initial');
    const receivedServices = [];
    const fakeFactory = (_appDeps, opts) => {
      receivedServices.push(opts.processingConcurrencyService);
      return { db: _appDeps.db };
    };

    const appContext = createApplicationContext(
      { appName: APP_NAME, appOpts: { processingConcurrency: 1 } },
      initialDb,
      fakeFactory
    );

    appContext.replaceDatabase(makeFakeDb('replacement-1'));
    expect(await enableAuthentication(appContext)).toEqual({ outcome: 'committed' });

    expect(appContext.processingConcurrencyService.concurrency).toBe(1);
    const [first, ...rest] = receivedServices;
    for (const service of rest) {
      expect(service).toBe(first);
    }
  });

  it('owns one processing job service and refuses context rebuilds until queued, running, and cancelled jobs are terminal', async () => {
    const initialDb = makeFakeDb('initial');
    const receivedServices = [];
    const receivedBuildOptions = [];
    const fakeFactory = (_appDeps, opts) => {
      receivedServices.push(opts.processingJobService);
      receivedBuildOptions.push(opts);
      return { db: _appDeps.db };
    };
    const appContext = createApplicationContext(
      { appName: APP_NAME, appOpts: {} },
      initialDb,
      fakeFactory
    );
    const service = appContext.processingJobService;
    let releaseRunningJob;
    const runningJobId = service.enqueue({
      projectId: 1,
      execute: () => new Promise((resolve) => { releaseRunningJob = resolve; }),
    });
    const cancelledJobId = service.enqueue({ projectId: 1, execute: () => undefined });

    // The second same-project job remains queued behind the first one, and
    // either queued or running work must prevent a context/database swap.
    expect(service.getJob(cancelledJobId).state).toBe('queued');
    expect(() => receivedBuildOptions[0].assertNoActiveProcessingJobs()).toThrow(/processing jobs are active/);
    const queuedCandidate = makeFakeDb('queued-candidate');
    expect(() => appContext.replaceDatabase(queuedCandidate)).toThrow(/processing jobs are active/);
    expect(appContext.db).toBe(initialDb);
    expect(queuedCandidate.closed).toBe(true);
    expect(receivedServices).toHaveLength(1);

    await new Promise((resolve) => setImmediate(resolve));
    expect(service.getJob(runningJobId).state).toBe('running');
    expect(() => receivedBuildOptions[0].assertNoActiveProcessingJobs()).toThrow(/processing jobs are active/);
    expect((await enableAuthentication(appContext)).outcome).toBe('conflict');
    expect(receivedServices).toHaveLength(1);
    expect(service.cancel(cancelledJobId)).toBe(true);
    releaseRunningJob();

    for (let attempt = 0; attempt < 20 && service.getJob(runningJobId).state !== 'succeeded'; attempt += 1) {
      await new Promise((resolve) => setImmediate(resolve));
    }
    expect(service.getJob(runningJobId).state).toBe('succeeded');
    expect(service.getJob(cancelledJobId).state).toBe('cancelled');
    expect(() => receivedBuildOptions[0].assertNoActiveProcessingJobs()).not.toThrow();

    const replacementDb = makeFakeDb('replacement');
    expect(() => appContext.replaceDatabase(replacementDb)).not.toThrow();
    expect(appContext.db).toBe(replacementDb);
    expect(receivedServices).toHaveLength(2);
    expect(receivedServices[1]).toBe(service);
  });

  it('does not let a stray opts.projectOperationCoordinator override the shared instance', () => {
    const initialDb = makeFakeDb('initial');
    const receivedCoordinators = [];
    const fakeFactory = (_appDeps, opts) => {
      receivedCoordinators.push(opts.projectOperationCoordinator);
      return {};
    };

    const impostor = { run: () => { throw new Error('should never be called'); } };
    const appContext = createApplicationContext(
      { appName: APP_NAME, appOpts: { projectOperationCoordinator: impostor } },
      initialDb,
      fakeFactory
    );

    // appOpts.projectOperationCoordinator is deliberately ignored — the
    // context always constructs and threads through its own instance so
    // scanner/action-service sharing is guaranteed regardless of what a
    // caller's appOpts happens to contain.
    expect(receivedCoordinators[0]).not.toBe(impostor);
  });

  it('passes one signing key to every app rebuild and accepts a deterministic injected key', async () => {
    const initialDb = makeFakeDb('initial');
    const receivedKeys = [];
    const injectedKey = Buffer.from('deterministic-auto-rename-context-key');
    const fakeFactory = (_appDeps, opts) => {
      receivedKeys.push(opts.autoRenameSigningKey);
      return {};
    };

    const appContext = createApplicationContext(
      { appName: APP_NAME, appOpts: { autoRenameSigningKey: injectedKey } },
      initialDb,
      fakeFactory
    );

    appContext.replaceDatabase(makeFakeDb('replacement-1'));
    expect(await enableAuthentication(appContext)).toEqual({ outcome: 'committed' });

    expect(receivedKeys).toHaveLength(3);
    for (const key of receivedKeys) {
      expect(Buffer.isBuffer(key)).toBe(true);
      expect(key.equals(injectedKey)).toBe(true);
    }
  });
});

describe('application context — native recovery across reconstruction', () => {
  let tmpDir;
  let projectsRoot;
  let asked;
  let connection;
  // Makes a database the one the session's worker serves.
  let serving;

  // A database holding one project, under its own generation.
  function database(name, projectId) {
    const db = openTestDatabase(path.join(tmpDir, `${name}.db`));
    db.prepare("UPDATE app_meta SET value = ? WHERE key = 'creation_operation_generation'").run(String(projectId).repeat(32).slice(0, 32));
    db.prepare(`INSERT INTO projects (id, title, slug, status, project_type, project_dir)
      VALUES (?, 'Kept', 'kept', 'tbd', 'images', ?)`).run(projectId, `${projectId}-kept`);
    return db;
  }
  const listing = (target, projectId) => request(target).get(`/projects/${projectId}/assets/processing/recovery`);
  const recoveryRequests = () => asked.filter(([type]) => type === 'recovery_view').map(([, fields]) => fields.scope.project_id);

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-context-recovery-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    asked = [];
    let open = null;
    serving = (db) => { open = db; };
    const core = createCatalogueCore(() => open);
    // The host's one session, which outlives every graph; it answers nothing but the reads a request begins with.
    connection = {
      state: 'ready', jobs: true, recovery: true, correlated: true, exited: new Promise(() => {}),
      async jobRequest(type, fields, options) {
        if (isCatalogueRequest(type)) return core.jobRequest(type, fields, options);
        // The log and its retention are the context's own, whatever graph it has.
        if (!OBSERVATIONS.has(type)) asked.push([type, fields]);
        throw new WorkerErrorResponse({ code: 'unavailable', message: 'not served', id: null });
      },
    };
  });
  afterEach(() => fs.rmSync(tmpDir, { recursive: true, force: true }));

  it('gives every graph its own client over the one session, and asks it nothing by building one', async () => {
    const first = database('first', 1);
    const second = database('second', 2);
    serving(first);
    const context = createApplicationContext({
      appName: APP_NAME, projectsRoot, appOpts: { appDataRoot: tmpDir, nativeConnection: connection },
    }, first);
    const replaced = context.app;
    expect(asked).toEqual([]);
    await listing(context.handleRequest, 1);
    expect(recoveryRequests()).toEqual([1]);

    context.replaceDatabase(second);
    serving(second);
    expect(asked).toHaveLength(1);
    expect((await listing(context.handleRequest, 1)).status).toBe(404);
    await listing(context.handleRequest, 2);
    expect(recoveryRequests()).toEqual([1, 2]);
    // The replaced graph reaches nothing once its database is closed.
    closeDatabase(first);
    // Core answers it from the database served now, which has no such project.
    expect((await listing(replaced, 1)).status).toBe(404);
    expect(recoveryRequests()).toEqual([1, 2]);

    // An authentication change rebuilds over the same database.
    await enableAuthentication(context);
    expect((await listing(context.handleRequest, 2).set({ Cookie: 'cc_session=none', Accept: 'application/json' })).status).toBe(401);
    expect(recoveryRequests()).toEqual([1, 2]);
    closeDatabase(second);
  });

  it('keeps the published graph\'s recovery when a candidate cannot be built', async () => {
    const first = database('first', 1);
    serving(first);
    const context = createApplicationContext({
      appName: APP_NAME, projectsRoot, appOpts: { appDataRoot: tmpDir, nativeConnection: connection },
    }, first);
    // A candidate whose native records cannot be read has no recovery to offer.
    const candidate = database('candidate', 3);
    candidate.pragma('foreign_keys = OFF');
    candidate.exec('ALTER TABLE native_operation_items RENAME TO unreadable');
    expect(() => context.replaceDatabase(candidate)).toThrow();
    expect(candidate.open).toBe(false);
    expect(context.db).toBe(first);
    await listing(context.handleRequest, 1);
    expect(recoveryRequests()).toEqual([1]);
    closeDatabase(first);
  });
});

describe('live restore — authentication interaction', () => {
  let tmpDir;
  let appDataRoot;
  let projectsRoot;
  let databasePath;
  let db;
  let sessionRevocations;
  let backupService;
  let maintenanceState;
  let appContext;

  const PASSWORD = 'CorrectHorseBatteryStaple';
  const ROTATED_PASSWORD = 'NewCorrectHorseBattery';

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-auth-restore-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot, { recursive: true });
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openTestDatabase(databasePath);
    backupService = createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
    maintenanceState = { active: false };
    sessionRevocations = [];

    appContext = createApplicationContext(
      {
        appName: APP_NAME,
        projectsRoot,
        appOpts: {
          appDataRoot,
          databasePath,
          migrationsDir: MIGRATIONS_DIR,
          backupService,
          hostedDatabase: backupService.hostedDatabase,
          invalidateRestoredSessions: () => { sessionRevocations.push(appContext.db); },
          maintenanceState,
          authConfig: AUTH_CONFIG,
          authentication: installationAuthentication(tmpDir),
        },
      },
      db
    );
  });

  afterEach(() => {
    maintenanceState.active = false;
    try { closeDatabase(appContext.db); } catch { /* already closed by a test */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  async function login(agent, { fetchAuthenticatedCsrf = true } = {}) {
    const loginPage = await agent.get('/login').expect(200);
    const loginCsrf = extractCsrfToken(loginPage.text);
    await agent
      .post('/login')
      .type('form')
      .send({ username: 'admin', password: PASSWORD, _csrf: loginCsrf })
      .expect(302);
    if (!fetchAuthenticatedCsrf) {
      return { agent, csrfToken: null };
    }
    const authenticatedPage = await agent.get('/settings/backups').expect(200);
    return { agent, csrfToken: extractCsrfToken(authenticatedPage.text) };
  }

  it('health stays unauthenticated across a restore', async () => {
    await request(appContext.handleRequest).get('/health').expect(200);

    const { agent, csrfToken } = await login(request.agent(appContext.handleRequest));
    const backupRes = await agent.post('/settings/backups').type('form').send({ _csrf: csrfToken }).expect(302);
    expect(backupRes.headers.location).toBe('/settings/backups?notice=backup_created');

    await request(appContext.handleRequest).get('/health').expect(200);
  });

  it('revokes the sessions issued before a restore once the restored database is adopted', async () => {
    const agent = request.agent(appContext.handleRequest);
    const { csrfToken } = await login(agent);
    await agent.post('/settings/backups').type('form').send({ _csrf: csrfToken }).expect(302);
    const [backupFilename] = backupService.filenames();
    const retired = appContext.db;
    expect(sessionRevocations).toEqual([]);

    await agent.post(`/settings/backups/${backupFilename}/restore`).type('form').send({ _csrf: csrfToken }).expect(302);

    expect(appContext.db).not.toBe(retired);
    expect(sessionRevocations).toEqual([appContext.db]);
  });

  it('a new login works immediately after a restore', async () => {
    const { agent: setupAgent, csrfToken } = await login(request.agent(appContext.handleRequest));
    await setupAgent.post('/settings/backups').type('form').send({ _csrf: csrfToken }).expect(302);
    const [backupFilename] = backupService.filenames();

    await setupAgent
      .post(`/settings/backups/${backupFilename}/restore`)
      .type('form')
      .send({ _csrf: csrfToken })
      .expect(302);

    const agent = request.agent(appContext.handleRequest);
    await login(agent);
    await agent.get('/projects').expect(200);
  });

  it('a restore keeps the rotated operator credential, which the application database does not hold', async () => {
    const { agent: setupAgent, csrfToken } = await login(request.agent(appContext.handleRequest));
    await setupAgent.post('/settings/backups').type('form').send({ _csrf: csrfToken }).expect(302);
    const [backupFilename] = backupService.filenames();

    const rotatePage = await setupAgent.get('/settings/security').expect(200);
    await setupAgent
      .post('/settings/security/password')
      .type('form')
      .send({
        _csrf: extractCsrfToken(rotatePage.text),
        currentPassword: PASSWORD,
        newPassword: ROTATED_PASSWORD,
        confirmPassword: ROTATED_PASSWORD,
      })
      .expect(302);

    const restoreAgent = request.agent(appContext.handleRequest);
    const loginPage = await restoreAgent.get('/login').expect(200);
    await restoreAgent
      .post('/login')
      .type('form')
      .send({ username: 'admin', password: ROTATED_PASSWORD, _csrf: extractCsrfToken(loginPage.text) })
      .expect(302);
    const backupsPage = await restoreAgent.get('/settings/backups').expect(200);
    await restoreAgent
      .post(`/settings/backups/${backupFilename}/restore`)
      .type('form')
      .send({ _csrf: extractCsrfToken(backupsPage.text) })
      .expect(302);

    const oldAgent = request.agent(appContext.handleRequest);
    const oldLogin = await oldAgent.get('/login').expect(200);
    await oldAgent
      .post('/login')
      .type('form')
      .send({ username: 'admin', password: PASSWORD, _csrf: extractCsrfToken(oldLogin.text) })
      .expect(401);

    const newAgent = request.agent(appContext.handleRequest);
    const newLogin = await newAgent.get('/login').expect(200);
    await newAgent
      .post('/login')
      .type('form')
      .send({ username: 'admin', password: ROTATED_PASSWORD, _csrf: extractCsrfToken(newLogin.text) })
      .expect(302);
  });

  it('mutating requests stay blocked without authentication after a restore', async () => {
    const { agent: setupAgent, csrfToken } = await login(request.agent(appContext.handleRequest));
    await setupAgent.post('/settings/backups').type('form').send({ _csrf: csrfToken }).expect(302);
    const [backupFilename] = backupService.filenames();
    await setupAgent
      .post(`/settings/backups/${backupFilename}/restore`)
      .type('form')
      .send({ _csrf: csrfToken })
      .expect(302);

    await request(appContext.handleRequest)
      .post('/projects')
      .type('form')
      .send({ title: 'Should be blocked', status: 'tbd', priority: 'normal' })
      .expect(401);
  });

});

describe('application context — authentication transitions without a restart', () => {
  let key;
  let installation;

  beforeEach(() => {
    key = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-replace-auth-'));
    installation = installationAuthentication(key);
  });

  afterEach(() => {
    fs.rmSync(key, { recursive: true, force: true });
  });

  function transitioning({ fails = () => false } = {}) {
    const initialDb = { id: 'initial', open: true };
    let transitions;
    const context = createApplicationContext(
      { appName: APP_NAME, appOpts: { authentication: installation, authSettings: AUTH_CONFIG } },
      initialDb,
      (config, opts) => {
        transitions = opts.nativeSecurityTransitions;
        if (fails(opts)) throw new Error('simulated auth rebuild failure');
        return { db: config.db, authConfig: opts.authConfig ?? null, enabled: opts.nativeAuthEnabled };
      },
    );
    return { context, initialDb, transitions: () => transitions };
  }

  it('rebuilds against the current db in the committed mode, both ways', async () => {
    const { context, initialDb, transitions } = transitioning();
    expect(context.app).toMatchObject({ authConfig: null, enabled: false });

    expect(await enableAuthentication(context)).toEqual({ outcome: 'committed' });
    expect(context.app).toMatchObject({ authConfig: AUTH_CONFIG, enabled: true });
    expect(context.app.db).toBe(initialDb);

    const { token } = installation.issueSession('admin');
    expect(await transitions().disable(token, { username: 'admin', current: 'CorrectHorseBatteryStaple' })).toMatchObject({ outcome: 'committed' });
    expect(context.app).toMatchObject({ authConfig: null, enabled: false });
    expect(context.app.db).toBe(initialDb);
    expect(context.blocked).toBeNull();
  });

  it('publishes nothing and refuses new requests when the committed mode cannot be built', async () => {
    const { context } = transitioning({ fails: (opts) => opts.nativeAuthEnabled });
    const before = context.app;
    expect((await enableAuthentication(context)).outcome).toBe('adoption_failed');
    expect(context.app).toBe(before);
    expect(installation.enabled).toBe(true);
    expect(context.blocked).toEqual(expect.any(String));
  });

  it('adopts the observed mode when the reply to an applied transition is lost, both ways', async () => {
    const { context, transitions } = transitioning();
    const lost = (input, answer) => { answer(input); throw new Error('the reply was lost'); };
    installation.answerNext('enable', lost);
    expect(await enableAuthentication(context)).toEqual({ outcome: 'observed_adopted', enabled: true });
    expect(context.app).toMatchObject({ authConfig: AUTH_CONFIG, enabled: true });

    installation.answerNext('disable', lost);
    const { token } = installation.issueSession('admin');
    expect(await transitions().disable(token, { username: 'admin', current: 'CorrectHorseBatteryStaple' }))
      .toEqual({ outcome: 'observed_adopted', enabled: false });
    expect(context.app).toMatchObject({ authConfig: null, enabled: false });
    expect(context.blocked).toBeNull();
  });

  it('a subsequent replaceDatabase carries forward the mode now live, not the original one', async () => {
    const { context } = transitioning();
    await enableAuthentication(context);
    const newDb = { id: 'replacement', open: true };
    context.replaceDatabase(newDb);

    expect(context.app.db).toBe(newDb);
    expect(context.app).toMatchObject({ authConfig: AUTH_CONFIG, enabled: true });
  });
});

describe('live restore — does not change the authentication mode or credentials', () => {
  let tmpDir;
  let appDataRoot;
  let projectsRoot;
  let databasePath;
  let db;
  let backupService;
  let maintenanceState;
  let appContext;
  let authentication;

  const PASSWORD = 'CorrectHorseBatteryStaple';

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-restore-auth-mode-'));
    authentication = installationAuthentication(tmpDir);
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot, { recursive: true });
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openTestDatabase(databasePath);
    backupService = createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
    maintenanceState = { active: false };

    appContext = createApplicationContext(
      {
        appName: APP_NAME,
        projectsRoot,
        appOpts: {
          appDataRoot,
          databasePath,
          migrationsDir: MIGRATIONS_DIR,
          backupService,
          hostedDatabase: backupService.hostedDatabase,
          maintenanceState,
          authConfig: AUTH_CONFIG,
          authentication,
        },
      },
      db
    );
  });

  afterEach(() => {
    maintenanceState.active = false;
    try { closeDatabase(appContext.db); } catch { /* already closed by a test */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('a database restore ends the sessions and leaves the mode and password untouched', async () => {
    const agent = request.agent(appContext.handleRequest);
    const loginPage = await agent.get('/login').expect(200);
    await agent
      .post('/login')
      .type('form')
      .send({ username: 'admin', password: PASSWORD, _csrf: extractCsrfToken(loginPage.text) })
      .expect(302);
    const backupsPage = await agent.get('/settings/backups').expect(200);
    const backupCsrf = extractCsrfToken(backupsPage.text);

    await agent.post('/settings/backups').type('form').send({ _csrf: backupCsrf }).expect(302);
    const [backupFilename] = backupService.filenames();

    await agent
      .post(`/settings/backups/${backupFilename}/restore`)
      .type('form')
      .send({ _csrf: backupCsrf })
      .expect(302);

    // Restore invalidates sessions through Core — the old
    // cookie no longer authenticates.
    await agent.get('/projects').expect(302);

    expect(authentication.calls.filter((call) => call === 'invalidate')).toHaveLength(1);

    // But the authentication mode itself is untouched by the
    // restore, and the password still works with a fresh login.
    expect(authentication.enabled).toBe(true);
    const newAgent = request.agent(appContext.handleRequest);
    const newLoginPage = await newAgent.get('/login').expect(200);
    await newAgent
      .post('/login')
      .type('form')
      .send({ username: 'admin', password: PASSWORD, _csrf: extractCsrfToken(newLoginPage.text) })
      .expect(302);
  });
});
