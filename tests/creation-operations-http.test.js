// ID-02 — shared creation-operation HTTP contract through real application
// construction (authentication, CSRF, maintenance-ordered middleware) with
// disposable test adapters and fixture routes mounted only in this test.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import http from 'node:http';
import crypto from 'node:crypto';
import express from 'express';
import request from 'supertest';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase } from '../src/db.js';
import { createApp } from './helpers/app.js';
import { installationAuthentication, issuingConnection } from './helpers/native-authentication-double.js';
import { createNativeRestoreDouble } from './helpers/native-restore-double.js';
import { runNativeCreationDelivery } from '../src/routes/creation-operations.js';
import { separateCreationTransport } from '../src/middleware/creation-operation-transport.js';
import { authenticate, AUTH_CONFIG, extractCsrfToken, getDisabledModeCsrf, TEST_PASSWORD, TEST_USERNAME } from './helpers/auth.js';
import {
  addShelf, counts, createWidgetAdapter, createWidgetCore, GADGET_TYPE, installFixtureSchema, shelfScope, WIDGET_TYPE,
} from './helpers/creation-fixture-domain.js';
import { openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = 'c'.repeat(64);
const T0 = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;

function fixtureRouter(getApp, core) {
  const router = express.Router();
  const deliver = (operationType) => (req, res) => {
    if (!/^[1-9][0-9]{0,8}$/.test(req.params.shelfId)) return res.status(404).json({ status: 'error' });
    const orchestrator = getApp().locals.creationOperationOrchestrator;
    const native = req.is('application/x-www-form-urlencoded') === 'application/x-www-form-urlencoded';
    return runNativeCreationDelivery({
      orchestrator, req, res, operationType,
      scope: shelfScope(Number(req.params.shelfId)),
      input: separateCreationTransport(req.body),
      native: native ? { fallbackLocation: `/fixture/shelves/${req.params.shelfId}` } : null,
      deliverNatively: core.deliver,
    });
  };
  router.post('/fixture/shelves/:shelfId/widgets', deliver(WIDGET_TYPE));
  router.post('/fixture/shelves/:shelfId/gadgets', deliver(GADGET_TYPE));
  router.get('/fixture/widgets/:id', (_req, res) => res.status(200).send('widget'));
  return router;
}

// A session cookie and its CSRF token through the real login route, for the
// one request that needs a raw Node client (duplicate header lines).
async function rawSessionCookie(app) {
  const page = await request(app).get('/login').expect(200);
  const anon = page.headers['set-cookie'].map((c) => c.split(';')[0]).join('; ');
  const login = await request(app).post('/login').set('Cookie', anon).type('form')
    .send({ username: TEST_USERNAME, password: TEST_PASSWORD, _csrf: extractCsrfToken(page.text) }).expect(302);
  const cookie = login.headers['set-cookie'].map((c) => c.split(';')[0]).filter((c) => !c.endsWith('=')).join('; ');
  const form = await request(app).get('/projects/new').set('Cookie', cookie).expect(200);
  return { cookie, csrfToken: extractCsrfToken(form.text) };
}

describe('creation-operation HTTP contract (ID-02)', () => {
  let tmpDir;
  let appDataRoot;
  let databasePath;
  let db;
  let clock;
  let hooks;
  let app;

  function makeApp({ auth = true, connection = db, adapterHooks = {} } = {}) {
    let built;
    const opts = {
      appDataRoot,
      authentication: installationAuthentication(auth ? PEPPER : appDataRoot),
      creationOperationNow: () => clock,
      creationOperationAdapters: [
        createWidgetAdapter(adapterHooks),
        createWidgetAdapter({ operationType: GADGET_TYPE, keyEnforcement: 'required' }),
      ],
      creationOperationIntegrationRouter: fixtureRouter(() => built, createWidgetCore({ database: () => connection, now: () => clock, hooks })),
    };
    if (auth) opts.authConfig = AUTH_CONFIG;
    built = createApp({
      appName: 'CreatorCrate', db: connection,
      projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview'),
    }, opts);
    built.locals.fixtureDb = connection;
    return built;
  }

  const row = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);

  async function issue(agent, csrf, { operationType = WIDGET_TYPE, scope = shelfScope(1) } = {}) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope });
    return res;
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-http-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(path.join(tmpDir, 'projects'));
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openTestDatabase(databasePath);
    db.pragma('busy_timeout = 50');
    installFixtureSchema(db);
    addShelf(db, 1);
    addShelf(db, 2, { archived: true });
    clock = T0;
    hooks = {};
    app = makeApp();
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues tickets only for authenticated, CSRF-protected requests of registered types and authorized scopes', async () => {
    await request(app).post('/creation-operations').send({ operationType: WIDGET_TYPE, scope: shelfScope(1) }).expect(401);
    await request(app).get('/creation-operations/status').set('Accept', 'application/json').expect(401);
    const { agent, csrfToken } = await authenticate(app);
    await agent.post('/creation-operations').send({ operationType: WIDGET_TYPE, scope: shelfScope(1) }).expect(403);

    const issued = await issue(agent, csrfToken);
    expect(issued.status).toBe(201);
    expect(issued.headers['cache-control']).toBe('no-store');
    expect(issued.body.creation).toMatchObject({ disposition: 'issued', operationType: WIDGET_TYPE, scope: shelfScope(1), keyEnforcement: 'optional' });
    expect(issued.body.creation.ticket).toMatch(/^cco1\./);
    expect(row(issued.body.creation.operationId).state).toBe('issued');
    expect(counts(db).widgets).toBe(0);

    expect((await issue(agent, csrfToken, { operationType: 'note.create' })).body).toMatchObject({ code: 'CREATION_TYPE_UNSUPPORTED' });
    expect((await issue(agent, csrfToken, { scope: 'fixture-shelf:01' })).body).toMatchObject({ code: 'CREATION_SCOPE_INVALID' });
    expect((await issue(agent, csrfToken, { scope: shelfScope(2) })).status).toBe(404);
    expect((await issue(agent, csrfToken, { scope: shelfScope(9) })).status).toBe(404);
    const extra = await agent.post('/creation-operations').set('X-CSRF-Token', csrfToken)
      .send({ operationType: WIDGET_TYPE, scope: shelfScope(1), owner: 'someone-else' });
    expect(extra.status).toBe(400);
  });

  it('header delivery: 201 first creation, 200 replay with Idempotency-Replayed, 409 mismatch, status, Close', async () => {
    const { agent, csrfToken } = await authenticate(app);
    const { ticket, operationId } = (await issue(agent, csrfToken)).body.creation;
    const send = (body) => agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', ticket).send(body);

    const first = await send({ title: 'HTTP', parts: ['a', 'b'] });
    expect(first.status).toBe(201);
    expect(first.headers['idempotency-replayed']).toBeUndefined();
    expect(first.body.creation).toMatchObject({ disposition: 'committed', replayed: false, operationId, result: { state: 'available', result: { title: 'HTTP', partCount: 2 } } });

    const replay = await send({ title: 'HTTP', parts: ['a', 'b'] });
    expect(replay.status).toBe(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.headers['cache-control']).toBe('no-store');
    expect(replay.body.creation.result).toEqual(first.body.creation.result);

    const mismatch = await send({ title: 'HTTP', parts: ['a'] });
    expect(mismatch.status).toBe(409);
    expect(mismatch.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    expect(counts(db)).toEqual({ widgets: 1, parts: 2 });

    const status = await agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
    expect(status.status).toBe(200);
    expect(status.headers['cache-control']).toBe('no-store');
    expect(status.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    expect(JSON.stringify(status.body)).not.toContain(ticket);

    const close = await agent.post('/creation-operations/close').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', ticket);
    expect(close.status).toBe(200);
    expect(close.body.creation).toMatchObject({ disposition: 'committed', replayed: true });
    expect(row(operationId).state).toBe('committed');
  });

  it('a fresh CSRF token on a retry never changes the creation intent', async () => {
    hooks.failures = { remaining: 1 };
    const { agent, csrfToken } = await authenticate(app);
    const { ticket } = (await issue(agent, csrfToken)).body.creation;
    const failed = await agent.post('/fixture/shelves/1/widgets').type('form')
      .send({ _csrf: csrfToken, _creationOperation: ticket, title: 'Retry', parts: 'p' }).set('Accept', 'application/json');
    expect(failed.status).toBe(500);
    const second = await authenticate(app); // a new session: different CSRF token, same operator
    expect(second.csrfToken).not.toBe(csrfToken);
    const retried = await second.agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', second.csrfToken)
      .set('Idempotency-Key', ticket).send({ title: 'Retry', parts: ['p'] });
    expect(retried.status).toBe(201);
    expect(counts(db).widgets).toBe(1);
  });

  it('native hidden-field delivery redirects 303 to the established destination on first creation and replay', async () => {
    const { agent, csrfToken } = await authenticate(app);
    const { ticket } = (await issue(agent, csrfToken)).body.creation;
    const form = { _csrf: csrfToken, _creationOperation: ticket, title: 'Native', parts: 'only' };
    const first = await agent.post('/fixture/shelves/1/widgets').type('form').send(form);
    expect(first.status).toBe(303);
    const widgetId = db.prepare('SELECT id FROM fixture_widgets').pluck().get();
    expect(first.headers.location).toBe(`/fixture/widgets/${widgetId}`);
    const replay = await agent.post('/fixture/shelves/1/widgets').type('form').send(form);
    expect(replay.status).toBe(303);
    expect(replay.headers.location).toBe(`/fixture/widgets/${widgetId}`);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(counts(db).widgets).toBe(1);

    const closeForm = await agent.post('/creation-operations/close').type('form').send({ _csrf: csrfToken, _creationOperation: ticket });
    expect(closeForm.body.creation.disposition).toBe('committed');
  });

  it('refuses conflicting, duplicated, malformed and and missing keys', async () => {
    const { agent, csrfToken } = await authenticate(app);
    const a = (await issue(agent, csrfToken)).body.creation.ticket;
    const b = (await issue(agent, csrfToken)).body.creation.ticket;
    const conflict = await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', a)
      .send({ _creationOperation: b, title: 'X' });
    expect(conflict.status).toBe(400);
    expect(conflict.body.creation).toMatchObject({ disposition: 'ticket-invalid', code: 'CREATION_KEY_CONFLICT' });
    const dupField = await agent.post('/fixture/shelves/1/widgets').type('form').set('Accept', 'application/json')
      .send(`_csrf=${csrfToken}&_creationOperation=${a}&_creationOperation=${a}&title=X`);
    expect(dupField.status).toBe(400);
    const malformed = await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', 'not a ticket').send({ title: 'X' });
    expect(malformed.body.creation.code).toBe('CREATION_KEY_MALFORMED');
    const forged = await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', `${a.slice(0, -2)}AA`).send({ title: 'X' });
    expect(forged.status).toBe(404);
    const wrongScope = await agent.post('/fixture/shelves/3/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', a).send({ title: 'X' });
    expect(wrongScope.body.code).toBe('CREATION_KEY_MISMATCH');
    expect(counts(db).widgets).toBe(0);

    // Duplicated Idempotency-Key header lines, sent raw.
    const server = app.listen(0);
    try {
      const { port } = server.address();
      const cookie = await rawSessionCookie(app);
      const dupHeader = await new Promise((resolve, reject) => {
        const req = http.request({ port, method: 'POST', path: '/fixture/shelves/1/widgets' }, (res) => {
          let text = '';
          res.on('data', (chunk) => { text += chunk; });
          res.on('end', () => resolve({ status: res.statusCode, body: JSON.parse(text) }));
        });
        req.on('error', reject);
        req.setHeader('Content-Type', 'application/json');
        req.setHeader('X-CSRF-Token', cookie.csrfToken);
        req.setHeader('Cookie', cookie.cookie);
        req.setHeader('Idempotency-Key', [a, a]);
        req.end(JSON.stringify({ title: 'X' }));
      });
      expect(dupHeader.status).toBe(400);
      expect(dupHeader.body.creation.code).toBe('CREATION_KEY_DUPLICATED');
    } finally {
      await new Promise((resolve) => server.close(resolve));
    }

    // What a type does without a key is its own route's to decide before this.
    for (const kind of ['widgets', 'gadgets']) {
      // eslint-disable-next-line no-await-in-loop
      const unkeyed = await agent.post(`/fixture/shelves/1/${kind}`).set('X-CSRF-Token', csrfToken).send({ title: 'Unkeyed' });
      expect(unkeyed.status, kind).toBe(428);
      expect(unkeyed.body.code).toBe('CREATION_KEY_REQUIRED');
    }
    expect(counts(db).widgets).toBe(0);
    expect(db.prepare('SELECT COUNT(*) FROM creation_operations WHERE state <> ?').pluck().get('issued')).toBe(0);

    const gadget = (await issue(agent, csrfToken, { operationType: GADGET_TYPE })).body.creation;
    expect(gadget.keyEnforcement).toBe('required');
    const keyed = await agent.post('/fixture/shelves/1/gadgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', gadget.ticket).send({ title: 'Keyed' });
    expect(keyed.status).toBe(201);
  });

  it('definitive refusal: 422 with field feedback first, typed replay later, corrected content via a fresh key', async () => {
    const { agent, csrfToken } = await authenticate(app);
    const { ticket, operationId } = (await issue(agent, csrfToken)).body.creation;
    const send = (t, body) => agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', t).send(body);
    const refused = await send(ticket, { title: 'R', parts: ['fine', 'REFUSE'] });
    expect(refused.status).toBe(422);
    expect(refused.body).toMatchObject({ code: 'CREATION_REJECTED', creation: { disposition: 'rejected', outcomeCode: 'WIDGET_PART_REFUSED', fields: { 'parts[1]': expect.any(String) } } });
    const replay = await send(ticket, { title: 'R', parts: ['fine', 'REFUSE'] });
    expect(replay.status).toBe(422);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body.creation).toMatchObject({ disposition: 'rejected', replayed: true, fields: null, fieldsRetained: false });
    expect(row(operationId)).toMatchObject({ state: 'rejected', outcome_code: 'WIDGET_PART_REFUSED' });
    expect(JSON.stringify(row(operationId))).not.toContain('REFUSE"');
    const fresh = (await issue(agent, csrfToken)).body.creation.ticket;
    expect((await send(fresh, { title: 'R', parts: ['fine'] })).status).toBe(201);
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });

  it('retryable contention returns 503 with Retry-After and the same operation, then the retry commits', async () => {
    const { agent, csrfToken } = await authenticate(app);
    const { ticket, operationId } = (await issue(agent, csrfToken)).body.creation;
    const locker = openDatabase(databasePath);
    locker.exec('BEGIN IMMEDIATE');
    let busy;
    try {
      busy = await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', ticket).send({ title: 'Busy' });
    } finally {
      locker.exec('ROLLBACK');
      closeDatabase(locker);
    }
    expect(busy.status).toBe(503);
    expect(busy.headers['retry-after']).toBe('1');
    expect(busy.body).toMatchObject({ code: 'CREATION_BUSY', creation: { disposition: 'contention', retryable: true, operationId } });
    const retried = await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', ticket).send({ title: 'Busy' });
    expect(retried.status).toBe(201);
    expect(retried.body.creation.operationId).toBe(operationId);
  });

  it('status never mutates; Close fences an unexecuted operation atomically; expired tickets are terminal', async () => {
    const { agent, csrfToken } = await authenticate(app);
    const { ticket, operationId } = (await issue(agent, csrfToken)).body.creation;
    const before = row(operationId);
    const status = await agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
    expect(status.body.creation).toMatchObject({ disposition: 'issued', executable: true });
    expect(row(operationId)).toEqual(before);
    const viaQuery = await agent.get(`/creation-operations/status?ticket=${encodeURIComponent(ticket)}`);
    expect(viaQuery.status).toBe(400);

    await agent.post('/creation-operations/close').set('Idempotency-Key', ticket).expect(403);
    const closed = await agent.post('/creation-operations/close').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', ticket);
    expect(closed.status).toBe(200);
    expect(closed.body.creation).toMatchObject({ disposition: 'closed', replayed: false });
    const again = await agent.post('/creation-operations/close').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', ticket);
    expect(again.body.creation).toMatchObject({ disposition: 'closed', replayed: true });
    const late = await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', ticket).send({ title: 'Late' });
    expect(late.status).toBe(409);
    expect(late.body.code).toBe('CREATION_OPERATION_CLOSED');
    expect(counts(db).widgets).toBe(0);

    const unused = (await issue(agent, csrfToken)).body.creation;
    clock = unused.admissionDeadline + 1;
    const expired = await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', unused.ticket).send({ title: 'Old' });
    expect(expired.status).toBe(410);
    expect(expired.body.code).toBe('CREATION_OPERATION_EXPIRED');
    expect((await agent.get('/creation-operations/status').set('Idempotency-Key', unused.ticket)).body.creation.disposition).toBe('expired');
    expect(row(unused.operationId).state).toBe('issued');
  });

  it('recovery listing is bounded, owner-scoped and free of tickets and fingerprints', async () => {
    const { agent, csrfToken } = await authenticate(app);
    const unused = (await issue(agent, csrfToken)).body.creation;
    const done = (await issue(agent, csrfToken)).body.creation;
    await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', done.ticket).send({ title: 'Listed' });
    const listing = await agent.get(`/creation-operations?operationType=${WIDGET_TYPE}&scope=${shelfScope(1)}&limit=10`);
    expect(listing.status).toBe(200);
    expect(listing.headers['cache-control']).toBe('no-store');
    const ops = listing.body.creation.operations;
    expect(ops.find((op) => op.operationId === unused.operationId).category).toBe('unused');
    expect(ops.find((op) => op.operationId === done.operationId)).toMatchObject({ category: 'committed', result: { state: 'available' } });
    const text = JSON.stringify(listing.body);
    expect(text).not.toContain(unused.ticket);
    expect(text).not.toContain(row(done.operationId).payload_fingerprint);
    expect(text).not.toContain(row(done.operationId).owner_key);
    expect((await agent.get(`/creation-operations?operationType=${WIDGET_TYPE}&scope=${shelfScope(1)}&limit=500`)).status).toBe(400);
    const nowhere = await agent.get(`/creation-operations?operationType=${WIDGET_TYPE}&scope=${shelfScope(9)}`);
    expect([nowhere.status, nowhere.body.creation.operations]).toEqual([200, []]);
    expect((await agent.get(`/creation-operations?operationType=${WIDGET_TYPE}&scope=fixture-shelf:09`)).status).toBe(400);
  });

  it('disabled-mode visitors are isolated: another visitor\'s ticket is concealed', async () => {
    const disabled = makeApp({ auth: false });
    const visitorA = await getDisabledModeCsrf(disabled, appDataRoot);
    const visitorB = await getDisabledModeCsrf(disabled, appDataRoot);
    const issued = await visitorA.agent.post('/creation-operations').set('X-CSRF-Token', visitorA.csrfToken)
      .send({ operationType: WIDGET_TYPE, scope: shelfScope(1) });
    expect(issued.status).toBe(201);
    const { ticket, operationId } = issued.body.creation;
    expect((await visitorB.agent.get('/creation-operations/status').set('Idempotency-Key', ticket)).status).toBe(404);
    const steal = await visitorB.agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', visitorB.csrfToken).set('Idempotency-Key', ticket).send({ title: 'Steal' });
    expect(steal.status).toBe(404);
    expect((await visitorB.agent.post('/creation-operations/close').set('X-CSRF-Token', visitorB.csrfToken).set('Idempotency-Key', ticket)).status).toBe(404);
    expect(row(operationId).state).toBe('issued');
    const own = await visitorA.agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', visitorA.csrfToken).set('Idempotency-Key', ticket).send({ title: 'Mine' });
    expect(own.status).toBe(201);
    // An authentication-enabled operator is a different owner for the same installation key.
    const operatorApp = makeApp();
    const { agent } = await authenticate(operatorApp);
    expect((await agent.get('/creation-operations/status').set('Idempotency-Key', ticket)).status).toBe(404);
  });

  it('without registered adapters nothing can be minted, and without a connection to Core nothing is issued', async () => {
    const bare = createApp({ appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview') }, {
      authConfig: AUTH_CONFIG, authentication: installationAuthentication(PEPPER),
    });
    const { agent, csrfToken } = await authenticate(bare);
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrfToken).send({ operationType: WIDGET_TYPE, scope: shelfScope(1) });
    expect(res.status).toBe(400);
    expect(res.body.code).toBe('CREATION_TYPE_UNSUPPORTED');
    await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).send({}).expect(404);
    const installation = installationAuthentication(PEPPER);
    const nativeConnection = issuingConnection(installation, { database: () => db });
    const unconnected = createApp({ appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview') }, {
      authConfig: AUTH_CONFIG, authentication: installation, nativeConnection, creationOperationAdapters: [createWidgetAdapter()],
    });
    const second = await authenticate(unconnected);
    await nativeConnection.close();
    expect((await second.agent.post('/creation-operations').set('X-CSRF-Token', second.csrfToken).send({ operationType: WIDGET_TYPE, scope: shelfScope(1) })).status).toBe(503);
    expect(db.prepare('SELECT COUNT(*) FROM creation_operations').pluck().get()).toBe(0);
  });

  it('historical status after a managed restore is readable and non-executable', async () => {
    const { agent, csrfToken } = await authenticate(app);
    const committed = (await issue(agent, csrfToken)).body.creation;
    await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', committed.ticket).send({ title: 'Kept' });
    const backupService = createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
    const { filename } = await backupService.createBackup(db);
    const lost = (await issue(agent, csrfToken)).body.creation;
    db = await backupService.restoreInto(filename, db);
    const restored = makeApp({ connection: db });
    const session = await authenticate(restored);
    const historical = await session.agent.get('/creation-operations/status').set('Idempotency-Key', committed.ticket);
    expect(historical.status).toBe(200);
    expect(historical.body.creation).toMatchObject({ disposition: 'historical', state: 'committed', executable: false, result: { state: 'available', result: { title: 'Kept' } } });
    const replay = await session.agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', session.csrfToken).set('Idempotency-Key', committed.ticket).send({ title: 'Kept' });
    // ID-03 correction: an earlier timeline is 410 Gone (approved contract), not 409.
    expect(replay.status).toBe(410);
    expect(replay.body.code).toBe('CREATION_TIMELINE_REPLACED');
    const unknown = await session.agent.get('/creation-operations/status').set('Idempotency-Key', lost.ticket);
    expect(unknown.body.creation).toMatchObject({ disposition: 'replaced-timeline', outcomeKnown: false });
    expect(counts(db).widgets).toBe(1);
  });

  it('diagnostics of a failed execution contain no ticket, fingerprint, owner key or submitted content', async () => {
    hooks.failures = { remaining: 1 };
    const { agent, csrfToken } = await authenticate(app);
    const { ticket, operationId } = (await issue(agent, csrfToken)).body.creation;
    const failed = await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken).set('Idempotency-Key', ticket)
      .send({ title: 'TOP-SECRET-DRAFT', parts: ['SECRET-PART'] });
    expect(failed.status).toBe(500);
    expect(failed.body).toMatchObject({ code: 'CREATION_NOT_COMMITTED', creation: { disposition: 'execution-failed', retryable: true, committed: false } });
    const logs = JSON.stringify(db.prepare('SELECT * FROM application_logs').all());
    const receipt = row(operationId);
    for (const secret of [ticket, receipt.payload_fingerprint, receipt.owner_key, 'TOP-SECRET', 'SECRET-PART']) {
      expect(logs).not.toContain(secret);
      expect(JSON.stringify(failed.body)).not.toContain(secret);
    }
  });

  it('ID-F3: the route context reaches adapters as the narrow, owned authorization snapshot', async () => {
    const received = [];
    const { canonicalize } = createWidgetAdapter();
    const adapterHooks = {
      canonicalize(input, { context }) {
        let mutated;
        try { context.auth.username = 'different-owner'; mutated = true; } catch { mutated = false; }
        received.push({ context, mutated });
        return canonicalize(input);
      },
    };
    app = makeApp({ adapterHooks });
    const { agent, csrfToken } = await authenticate(app);
    const issued = await issue(agent, csrfToken);
    const { ticket, operationId } = issued.body.creation;
    const created = await agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', csrfToken)
      .set('Idempotency-Key', ticket).send({ title: 'Route context' });
    expect(created.status).toBe(201);
    // Once for the fingerprint Core derives and once for the delivery itself.
    expect(received).toHaveLength(2);
    // The operator's identity only: the session's CSRF secret is not captured,
    // and the snapshot cannot be changed by the hook.
    for (const { mutated, context } of received) {
      expect(mutated).toBe(false);
      expect(context).toEqual({ auth: { enabled: true, authenticated: true, username: TEST_USERNAME } });
    }
    const operatorKey = installationAuthentication(PEPPER).creationOwnerKey({ kind: 'operator', identity: TEST_USERNAME });
    expect(row(operationId)).toMatchObject({ state: 'committed', owner_key: operatorKey });
    expect(db.prepare('SELECT title, creation_key FROM fixture_widgets').all()).toEqual([{ title: 'Route context', creation_key: operationId }]);

    // Disabled mode: the visitor's context carries no identity secret.
    const disabled = makeApp({ auth: false, adapterHooks });
    const visitor = await getDisabledModeCsrf(disabled, appDataRoot);
    const visitorIssued = await visitor.agent.post('/creation-operations').set('X-CSRF-Token', visitor.csrfToken)
      .send({ operationType: WIDGET_TYPE, scope: shelfScope(1) });
    const visitorCreated = await visitor.agent.post('/fixture/shelves/1/widgets').set('X-CSRF-Token', visitor.csrfToken)
      .set('Idempotency-Key', visitorIssued.body.creation.ticket).send({ title: 'Visitor context' });
    expect(visitorCreated.status).toBe(201);
    expect(received).toHaveLength(4);
    expect(received[3].context).toEqual({ auth: { enabled: false, authenticated: false } });
    expect(row(visitorIssued.body.creation.operationId).owner_key).not.toBe(operatorKey);
  });
});
