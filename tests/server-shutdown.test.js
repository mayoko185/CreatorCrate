import { bookRecords } from './helpers/book-records.js';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { EventEmitter } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import request from 'supertest';
import sharp from 'sharp';

vi.mock('../src/services/book-cover-multipart.js', async (original) => {
  const actual = await original();
  return { ...actual, parseBookCoverMultipart: vi.fn(actual.parseBookCoverMultipart) };
});
const deferred = () => {
  let resolve;
  const promise = new Promise((r) => { resolve = r; });
  return { promise, resolve };
};
let tmp, db, app, tracker, jobs, createShutdownHandler, closeDatabase, lifetime, bytes;
beforeEach(async () => {
  // Permanent closure is reset only by loading a fresh process module graph.
  vi.resetModules();
  ({ createShutdownHandler } = await import('../src/server.js'));
  const database = await import('../src/db.js');
  closeDatabase = database.closeDatabase;
  const { openTestDatabase } = await import('./helpers/database.js');
  db = openTestDatabase();
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-shutdown-'));
  const { createApp } = await import('./helpers/app.js');
  const { processingClientDouble } = await import('./helpers/processing-client-double.js');
  jobs = processingClientDouble();
  app = createApp({ appName: 'CreatorCrate', db, previewRoot: path.join(tmp, 'previews') },
    { appDataRoot: tmp, processingJobs: jobs });
  tracker = app.locals.managedUploadTracker;
  lifetime = await import('../src/middleware/book-upload-lifetime.js');
  bytes = await sharp({ create: { width: 20, height: 10, channels: 3, background: 'red' } }).png().toBuffer();
});
afterEach(() => {
  expect(tracker.activeCount).toBe(0);
  vi.restoreAllMocks();
  if (db.open) closeDatabase(db);
  fs.rmSync(tmp, { recursive: true, force: true });
});
function shutdownHarness(processingJobs = jobs) {
  const events = [];
  const vite = deferred();
  const httpClosing = deferred();
  let finishHttp;
  const retireDatabase = vi.fn((connection) => { events.push('database'); closeDatabase(connection); });
  const exit = vi.fn(() => events.push('exit'));
  const shutdown = createShutdownHandler({
    appContext: { get db() { return db; }, processingJobs },
    applicationLogger: { info: ({ event }) => events.push(event) },
    automaticProjectScanScheduler: { stop: () => events.push('scheduler') },
    viteServer: { close: () => { events.push('vite'); return vite.promise; } },
    server: { close: (callback) => { events.push('http'); finishHttp = callback; httpClosing.resolve(); } },
    retireDatabase, exit,
  });
  return { events, shutdown, retireDatabase, exit, async finishNetwork() {
    vite.resolve();
    await httpClosing.promise;
    finishHttp();
    await Promise.resolve();
  } };
}
function expectProcessingKeepsDatabaseOpen(h) {
  expect(h.retireDatabase).not.toHaveBeenCalled();
  expect(h.exit).not.toHaveBeenCalled();
  expect(db.open).toBe(true);
}
function admitted(handler) {
  const req = Object.assign(new EventEmitter(), { body: { title: 'Saved', expectedCoverKind: 'none' } });
  const res = new EventEmitter();
  lifetime.admitBookUpload(req, res, tracker);
  const result = lifetime.withBookUploadLifetime(handler)(req, res, (err) => {
    req.bookUploadLifetime.terminal();
    throw err;
  });
  return { req, res, result };
}
it('closes admission synchronously, preserves network ordering, and drains before database/exit', async () => {
  const gate = deferred();
  const work = admitted(async () => { await gate.promise; expect(db.open).toBe(true); });
  const h = shutdownHarness();
  const stopping = h.shutdown();
  expect(tracker.begin()).toBeNull();
  expect(work.req.bookUploadLifetime.operation.signal.aborted).toBe(false);
  expect(h.events.slice(-2)).toEqual(['scheduler', 'vite']);
  await h.shutdown(); // Repeated signal does not start a second shutdown.
  await h.finishNetwork();
  expect(h.retireDatabase).not.toHaveBeenCalled();
  expect(db.open).toBe(true);
  gate.resolve();
  await work.result;
  await stopping;
  expect(h.events.slice(-4)).toEqual(['http', 'runtime.shutdown.completed', 'database', 'exit']);
  expect(h.exit).toHaveBeenCalledWith(0);
});
it('ends its session with Core in order, once everything has settled and before the process exits', async () => {
  const session = deferred();
  const events = [];
  const shutdown = createShutdownHandler({
    appContext: { get db() { return db; }, processingJobs: jobs },
    applicationLogger: { info: ({ event }) => events.push(event) },
    automaticProjectScanScheduler: { stop() {} },
    server: { close: (callback) => callback() },
    retireDatabase: (connection) => { events.push('database'); closeDatabase(connection); },
    endSession: () => { events.push('session'); return session.promise; },
    exit: (code) => events.push(`exit ${code}`),
  });
  const stopping = shutdown();
  await vi.waitFor(() => expect(events.at(-1)).toBe('session'));
  await new Promise((resolve) => { setImmediate(resolve); });
  expect(events).toEqual(['runtime.shutdown.requested', 'runtime.shutdown.completed', 'database', 'session']);
  session.resolve();
  await stopping;
  expect(events.at(-1)).toBe('exit 0');
});
it('holds database retirement and exit for a running processing job', async () => {
  const gate = deferred();
  const jobId = await jobs.submit({ projectId: 1, operation: 'convert', assetCount: 1, plan: async () => null, run: () => gate.promise });
  await vi.waitFor(() => expect(jobs.peek(jobId).state).toBe('running'));

  const h = shutdownHarness();
  const stopping = h.shutdown();
  await h.finishNetwork();
  expectProcessingKeepsDatabaseOpen(h);

  gate.resolve();
  await stopping;
  expect(jobs.peek(jobId).state).toBe('succeeded');
  expect(h.retireDatabase).toHaveBeenCalledTimes(1);
  expect(h.exit).toHaveBeenCalledWith(0);
});
it('holds retirement while accepted processing remains queued after an earlier job finishes', async () => {
  const firstGate = deferred();
  const secondGate = deferred();
  const secondStarted = deferred();
  const firstId = await jobs.submit({ projectId: 1, operation: 'convert', assetCount: 1, plan: async () => null, run: () => firstGate.promise });
  const secondId = await jobs.submit({ projectId: 1, operation: 'convert', assetCount: 1, plan: async () => null, run: () => {
    secondStarted.resolve();
    return secondGate.promise;
  } });
  await vi.waitFor(() => expect(jobs.peek(firstId).state).toBe('running'));
  expect(jobs.peek(secondId).state).toBe('queued');

  const h = shutdownHarness();
  const stopping = h.shutdown();
  await h.finishNetwork();
  expectProcessingKeepsDatabaseOpen(h);

  firstGate.resolve();
  await secondStarted.promise;
  expect(jobs.peek(firstId).state).toBe('succeeded');
  await vi.waitFor(() => expect(jobs.peek(secondId).state).toBe('running'));
  expectProcessingKeepsDatabaseOpen(h);

  secondGate.resolve();
  await stopping;
  expect(h.retireDatabase).toHaveBeenCalledTimes(1);
  expect(h.exit).toHaveBeenCalledWith(0);
});
it('holds retirement through a planning reservation and its queued-job transfer', async () => {
  const { processingClientDouble } = await import('./helpers/processing-client-double.js');
  const queueGate = deferred();
  const submissionJobs = processingClientDouble();
  const reservation = submissionJobs.reserveSubmission(1);
  const executionGate = deferred();
  const h = shutdownHarness(submissionJobs);
  const stopping = h.shutdown();
  await h.finishNetwork();
  expectProcessingKeepsDatabaseOpen(h);

  const jobId = await submissionJobs.submit({ projectId: 1, operation: 'convert', assetCount: 1, reservation, plan: () => queueGate.promise, run: () => executionGate.promise });
  expect(reservation.release()).toBe(false);
  expect(submissionJobs.peek(jobId).state).toBe('queued');
  await Promise.resolve();
  expectProcessingKeepsDatabaseOpen(h);

  queueGate.resolve();
  await Promise.resolve();
  await vi.waitFor(() => expect(submissionJobs.peek(jobId).state).toBe('running'));
  expectProcessingKeepsDatabaseOpen(h);

  executionGate.resolve();
  await stopping;
  expect(h.retireDatabase).toHaveBeenCalledTimes(1);
  expect(h.exit).toHaveBeenCalledWith(0);
});
it('finishes shutdown when failed planning releases its reservation', async () => {
  const reservation = jobs.reserveSubmission(1);
  const planningGate = deferred();
  const planning = (async () => {
    try {
      await planningGate.promise;
      throw new Error('planning failed');
    } finally {
      reservation.release();
    }
  })();
  const h = shutdownHarness();
  const stopping = h.shutdown();
  await h.finishNetwork();
  expectProcessingKeepsDatabaseOpen(h);

  planningGate.resolve();
  await expect(planning).rejects.toThrow('planning failed');
  await stopping;
  expect(h.retireDatabase).toHaveBeenCalledTimes(1);
  expect(h.exit).toHaveBeenCalledWith(0);
});
it('finishes shutdown after processing execution fails and ignores repeated signals', async () => {
  const gate = deferred();
  const jobId = await jobs.submit({ projectId: 1, operation: 'convert', assetCount: 1, plan: async () => null, run: async () => {
    await gate.promise;
    throw new Error('execution failed');
  } });
  const h = shutdownHarness();
  const stopping = h.shutdown();
  await h.shutdown();
  await h.finishNetwork();
  expectProcessingKeepsDatabaseOpen(h);

  gate.resolve();
  await stopping;
  expect(jobs.peek(jobId).state).toBe('failed');
  expect(h.events.filter((event) => event === 'scheduler')).toHaveLength(1);
  expect(h.events.filter((event) => event === 'http')).toHaveLength(1);
  expect(h.retireDatabase).toHaveBeenCalledTimes(1);
  expect(h.exit).toHaveBeenCalledTimes(1);
});
it.each(['/notes/books', '/notes/books/1'])('refuses shutdown-first %s before multipart and graph work', async (route) => {
  const { parseBookCoverMultipart } = await import('../src/services/book-cover-multipart.js');
  parseBookCoverMultipart.mockClear();
  const validateNew = vi.spyOn(app.locals.bookService, 'validateCreateBook');
  const validateEdit = vi.spyOn(app.locals.bookService, 'validateUpdateBook');
  const json = app.response.json;
  vi.spyOn(app.response, 'json').mockImplementation(function (...args) {
    expect(this.locals.auth).toBeUndefined();
    expect(this.locals._csrf).toBeUndefined();
    expect(this.req.bookUploadLifetime).toBeUndefined();
    return json.apply(this, args);
  });
  const owner = tracker.tryBeginMaintenance();
  tracker.beginShutdown();
  owner.release();
  app.locals.maintenanceState.active = false;
  const res = await request(app).post(route).set('Accept', 'application/json')
    .field('_csrf', 'invalid').attach('cover', bytes, 'cover.png').expect(503);
  expect(res.body).toEqual({ status: 'error', message: 'Service temporarily unavailable for maintenance.' });
  expect(parseBookCoverMultipart).not.toHaveBeenCalled();
  expect(app.locals.managedCovers.core.asked).toEqual([]);
  expect(validateNew).not.toHaveBeenCalled();
  expect(validateEdit).not.toHaveBeenCalled();
  expect(tracker.activeCount).toBe(0);
});
it.each(['new', 'edit'])('retains real %s durable Book/cover commit through suspended terminal handling', async (mode) => {
  const gate = deferred();
  const committed = deferred();
  const id = mode === 'edit' ? bookRecords(db).createBook({ title: 'Before' }).id : null;
  const { createBookWithUploadedCover } = await import('../src/middleware/book-create-multipart.js');
  const { updateBookWithUploadedCover } = await import('../src/middleware/book-edit-multipart.js');
  const work = admitted(async (req, res) => {
    // Asked outside a request, which alone has the authority to read the Book.
    const deps = { managedCovers: app.locals.managedCovers, bookService: { ...app.locals.bookService, validateUpdateBook: async () => {} } };
    const result = mode === 'new' ? await createBookWithUploadedCover(req, res, deps, bytes)
      : await updateBookWithUploadedCover(req, res, deps, id, bytes);
    committed.resolve(result);
    await gate.promise;
  });
  await committed.promise;
  const snapshot = db.prepare('SELECT * FROM book_primary_images').all();
  expect(snapshot).toHaveLength(1);
  const h = shutdownHarness();
  const stopping = h.shutdown();
  await h.finishNetwork();
  expect(db.open).toBe(true);
  expect(tracker.activeCount).toBe(1);
  expect(db.prepare('SELECT * FROM book_primary_images').all()).toEqual(snapshot);
  gate.resolve();
  await work.result;
  await stopping;
  expect(app.locals.managedCovers.core.asked).toEqual(['stage', mode === 'new' ? 'create_book' : 'update_book']);
});
it.each([false, true])('waits until what a disconnected request staged is given up (failing=%s)', async (failing) => {
  const gate = deferred();
  const cleaning = deferred();
  const { core } = app.locals.managedCovers;
  core.before = async (operation) => {
    if (operation !== 'discard') return;
    cleaning.resolve();
    await gate.promise;
    expect(db.open).toBe(true);
    if (failing) throw new Error('not given up');
  };
  core.after = (operation) => { if (operation === 'stage') work.res.emit('close'); };
  const { createBookWithUploadedCover } = await import('../src/middleware/book-create-multipart.js');
  const work = admitted((req, res) => createBookWithUploadedCover(req, res, app.locals, bytes));
  const outcome = work.result.catch((err) => err);
  await cleaning.promise;
  const files = () => fs.readdirSync(path.join(tmp, 'assets'), { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile()).map((entry) => path.join(entry.parentPath, entry.name));
  const retained = files();
  expect(retained.length).toBeGreaterThan(0);
  const h = shutdownHarness();
  const stopping = h.shutdown();
  await h.finishNetwork();
  expect(db.open).toBe(true);
  expect(tracker.activeCount).toBe(1);
  gate.resolve();
  const result = await outcome;
  // Core gives it up by itself where that was not told.
  expect(result).toBeNull();
  await stopping;
  expect(files()).toEqual(failing ? retained : []);
  expect(h.exit).toHaveBeenCalledWith(0);
});
it('stops release notification admission and drains an in-flight send before database retirement', async () => {
  const { createReleaseNotificationRuntime } = await import('../src/services/release-notification-runtime.js');
  const { createReleaseNotificationScheduler } = await import('../src/services/release-notification-scheduler.js');
  const { createNtfySender } = await import('../src/services/release-notification-transports/ntfy.js');
  const { createNotificationClientDouble } = await import('./helpers/notification-client-double.js');
  const core = createNotificationClientDouble();
  const gate = deferred();
  const sends = [];
  const runtime = createReleaseNotificationRuntime({
    transportConfig: { ntfy: { server: 'https://ntfy.example.test', topic: 'releases' } },
    client: core.client,
    senderFactories: {
      email: () => ({ getReadiness: () => ({ ready: false, reason: 'missing_host' }), send: async () => ({ outcome: 'accepted' }) }),
      gotify: () => ({ getReadiness: () => ({ ready: false, reason: 'missing_server' }), send: async () => ({ outcome: 'accepted' }) }),
      webhook: () => ({ getReadiness: () => ({ ready: false, reason: 'missing_endpoint' }), send: async () => ({ outcome: 'accepted' }) }),
      ntfy: (config) => ({
        getReadiness: () => createNtfySender(config).getReadiness(),
        send: () => { sends.push('ntfy'); return gate.promise; },
      }),
    },
  });
  const scheduler = createReleaseNotificationScheduler({
    runCycle: () => runtime.runCycle(),
    setTimeoutFn: () => null, clearTimeoutFn: () => {}, setIntervalFn: () => null, clearIntervalFn: () => {},
  });
  core.queue('ntfy');
  core.queue('ntfy');
  await runtime.runCycle();
  await vi.waitFor(() => expect(sends).toEqual(['ntfy']));
  const settling = core.hold('complete');
  const returning = core.hold('relinquish');

  const events = [];
  const retireDatabase = vi.fn((connection) => { events.push('database'); closeDatabase(connection); });
  const exit = vi.fn(() => events.push('exit'));
  const shutdown = createShutdownHandler({
    appContext: { get db() { return db; }, processingJobs: jobs, releaseNotificationRuntime: runtime },
    applicationLogger: { info: ({ event }) => events.push(event) },
    automaticProjectScanScheduler: { stop: () => events.push('scheduler') },
    releaseNotificationScheduler: scheduler,
    viteServer: null,
    server: { close: (callback) => { events.push('http'); callback(); } },
    retireDatabase, exit,
  });
  const stopping = shutdown();

  await expect(runtime.settings.sendTest('ntfy')).resolves.toMatchObject({ outcome: 'transient_failure', sent: false });
  await expect(scheduler.runCycle()).resolves.toEqual({ skipped: true, reason: 'stopped' });
  await expect(runtime.runCycle()).resolves.toEqual({ skipped: true, reason: 'paused' });
  // The send, its settlement and the return of the claim nothing was sent for
  // each keep the database until they have ended.
  for (const release of [() => gate.resolve({ outcome: 'accepted' }), settling.release, returning.release]) {
    for (let turn = 0; turn < 20; turn += 1) await new Promise((resolve) => setImmediate(resolve));
    expect(retireDatabase).not.toHaveBeenCalled();
    expect(db.open).toBe(true);
    release();
  }
  await stopping;
  expect(core.states()).toEqual(['accepted', 'pending']);
  expect(sends).toEqual(['ntfy']);
  expect(events.slice(-3)).toEqual(['runtime.shutdown.completed', 'database', 'exit']);
  expect(exit).toHaveBeenCalledWith(0);
});
