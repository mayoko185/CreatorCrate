// ID-03 — server-backed recovery without browser storage, the native recovery
// page and the native create-form hook, through real application
// construction (authentication, CSRF, maintenance-ordered middleware) with
// the disposable ID-02 fixture domain registered only in this test.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import request from 'supertest';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { createApp } from './helpers/app.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { createNativeRestoreDouble } from './helpers/native-restore-double.js';
import { prepareNativeCreationForm, runNativeCreationDelivery } from '../src/routes/creation-operations.js';
import { separateCreationTransport } from '../src/middleware/creation-operation-transport.js';
import { authenticate, AUTH_CONFIG, extractCsrfToken, getDisabledModeCsrf } from './helpers/auth.js';
import { addShelf, counts, createWidgetAdapter, createWidgetCore, installFixtureSchema, shelfScope, WIDGET_TYPE } from './helpers/creation-fixture-domain.js';
import { openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = 'd'.repeat(64);
const T0 = 1_800_000_000_000;

function fixtureRouter(getApp, core) {
  const router = express.Router();
  router.post('/fixture/shelves/:shelfId/widgets', (req, res) => {
    const orchestrator = getApp().locals.creationOperationOrchestrator;
    const native = req.is('application/x-www-form-urlencoded') === 'application/x-www-form-urlencoded' && !req.get('Idempotency-Key');
    return runNativeCreationDelivery({
      orchestrator, req, res, operationType: WIDGET_TYPE, scope: shelfScope(Number(req.params.shelfId)),
      input: separateCreationTransport(req.body),
      native: native ? { fallbackLocation: `/fixture/shelves/${req.params.shelfId}` } : null,
      deliverNatively: core.deliver,
    });
  });
  // Native create form: the ticket is issued (or the original recovered)
  // while the page renders, before anything can be dispatched. Core issues only
  // to a CSRF-verified request, so a fresh form is prepared by POST.
  router.all('/fixture/shelves/:shelfId/widgets/new', async (req, res) => {
    const resume = typeof req.query.resumeOperation === 'string' ? req.query.resumeOperation : null;
    const prepared = await prepareNativeCreationForm({
      orchestrator: getApp().locals.creationOperationOrchestrator, req, res,
      operationType: WIDGET_TYPE, scope: shelfScope(Number(req.params.shelfId)), resumeOperationId: resume,
    });
    if (!prepared.ok) return res.status(409).type('html').send(`<p data-outcome="${prepared.disposition.disposition}">Not resumable</p>`);
    return res.type('html').send(`<form method="post" action="/fixture/shelves/${req.params.shelfId}/widgets">
      <input type="hidden" name="_csrf" value="${res.locals._csrf}">
      <input type="hidden" name="_creationOperation" value="${prepared.ticket}" data-resumed="${prepared.resumed}" data-operation="${prepared.operationId}">
      <input name="title"></form>`);
  });
  router.get('/fixture/widgets/:id', (_req, res) => res.status(200).send('widget'));
  return router;
}

describe('creation-operation recovery (ID-03)', () => {
  let tmpDir;
  let appDataRoot;
  let databasePath;
  let db;
  let clock;
  let app;

  function makeApp({ auth = true, connection = db, hooks = {} } = {}) {
    let built;
    const adapter = createWidgetAdapter({
      label: 'Fixture widget',
      describeScope: ({ scope }) => `Shelf ${scope.split(':')[1]}`,
      nativeFormLocation: ({ scope, operationId }) => `/fixture/shelves/${scope.split(':')[1]}/widgets/new?resumeOperation=${operationId}`,
    });
    const opts = {
      appDataRoot,
      authentication: installationAuthentication(auth ? PEPPER : appDataRoot),
      creationOperationNow: () => clock,
      creationOperationAdapters: [adapter],
      creationOperationIntegrationRouter: fixtureRouter(() => built, createWidgetCore({ database: () => connection, now: () => clock, hooks })),
    };
    if (auth) {
      opts.authConfig = AUTH_CONFIG;
    }
    built = createApp({ appName: 'CreatorCrate', db: connection, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview') }, opts);
    return built;
  }

  const row = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const issue = async (session, scope = shelfScope(1)) => (await session.agent.post('/creation-operations')
    .set('X-CSRF-Token', session.csrfToken).send({ operationType: WIDGET_TYPE, scope })).body.creation;
  const recover = (session, operationId, extra = {}) => session.agent.post('/creation-operations/recover')
    .set('X-CSRF-Token', session.csrfToken).send({ operationType: WIDGET_TYPE, scope: shelfScope(1), operationId, ...extra });
  const deliver = (session, ticket, body) => session.agent.post('/fixture/shelves/1/widgets')
    .set('X-CSRF-Token', session.csrfToken).set('Idempotency-Key', ticket).send(body);

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-recovery-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(path.join(tmpDir, 'projects'));
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openTestDatabase(databasePath);
    installFixtureSchema(db);
    addShelf(db, 1);
    addShelf(db, 2, { archived: true });
    clock = T0;
    app = makeApp();
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // ID-F2 supersession: ID-03 returned the exact *original* (deliver-capable)
  // ticket here, which let a recovered browser's newer draft bind an operation
  // whose original request was still in flight (ID-R1 F1). Recovery now
  // returns a verification-only ticket for the same operation identity; the
  // original-ticket equality assertions below were replaced accordingly. All
  // other intent of this test (only unused/admitted operations get one, no
  // state change, completes exactly once, terminal/expired get none) is kept.
  it('returns a verification-only recovery ticket for an unused or admitted operation, and only for those', async () => {
    const session = await authenticate(app);
    const unused = await issue(session);
    const before = row(unused.operationId);
    const recovered = await recover(session, unused.operationId);
    expect(recovered.status).toBe(200);
    expect(recovered.headers['cache-control']).toBe('no-store');
    expect(recovered.body.creation).toMatchObject({ disposition: 'issued', operationId: unused.operationId, bound: false });
    expect(recovered.body.creation.recoveryTicket).toMatch(/^ccr1\./);
    expect(recovered.body.creation.recoveryTicket).not.toBe(unused.ticket);
    // Same claims as the original, different capability (MAC label).
    expect(recovered.body.creation.recoveryTicket.split('.')[1]).toBe(unused.ticket.split('.')[1]);
    expect(row(unused.operationId)).toEqual(before);
    expect(db.prepare('SELECT COUNT(*) FROM creation_operations').pluck().get()).toBe(1);

    // An admitted, rolled-back (still accepted) operation.
    const failing = makeApp({ hooks: { failures: { remaining: 1 } } });
    const s2 = await authenticate(failing);
    const accepted = await issue(s2);
    expect((await deliver(s2, accepted.ticket, { title: 'Kept', parts: ['p'] })).status).toBe(500);
    const answer = await recover(s2, accepted.operationId);
    expect(answer.body.creation).toMatchObject({ disposition: 'accepted', bound: true, recoveryTicket: expect.stringMatching(/^ccr1\./) });
    // The recovery ticket completes the original exactly once (its content
    // matches the bound fingerprint).
    expect((await deliver(s2, answer.body.creation.recoveryTicket, { title: 'Kept', parts: ['p'] })).status).toBe(201);
    expect((await deliver(s2, answer.body.creation.recoveryTicket, { title: 'Kept', parts: ['p'] })).status).toBe(200);
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
    // Terminal: status only, never a ticket.
    const terminal = await recover(s2, accepted.operationId);
    expect(terminal.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available', location: expect.stringMatching(/^\/fixture\/widgets\/\d+$/) } });
    expect(terminal.body.creation.recoveryTicket).toBeUndefined();
    // Expired unused: never executable again, no ticket.
    clock = unused.admissionDeadline + 1;
    const expired = await recover(s2, unused.operationId);
    expect(expired.body.creation).toMatchObject({ disposition: 'expired', executable: false });
    expect(expired.body.creation.recoveryTicket).toBeUndefined();
    expect(row(unused.operationId).state).toBe('issued');
  });

  it('recovers the same operator\'s operation after signing in again (no browser storage), never another owner\'s', async () => {
    const first = await authenticate(app);
    const op = await issue(first);
    const again = await authenticate(app); // new session, new CSRF token, same operator
    expect(again.csrfToken).not.toBe(first.csrfToken);
    const listing = await again.agent.get(`/creation-operations?operationType=${WIDGET_TYPE}&scope=${shelfScope(1)}`);
    expect(listing.body.creation.operations.map((o) => o.operationId)).toContain(op.operationId);
    // ID-F2 supersession: the same operation's verification-only ticket (was: the original ticket).
    const recoveredAgain = (await recover(again, op.operationId)).body.creation.recoveryTicket;
    expect(recoveredAgain).toMatch(/^ccr1\./);
    expect(recoveredAgain.split('.')[1]).toBe(op.ticket.split('.')[1]);

    // Disabled-mode visitors (browser-bound owners) are isolated.
    const disabled = makeApp({ auth: false });
    const visitorA = await getDisabledModeCsrf(disabled, appDataRoot);
    const visitorB = await getDisabledModeCsrf(disabled, appDataRoot);
    const mine = (await visitorA.agent.post('/creation-operations').set('X-CSRF-Token', visitorA.csrfToken)
      .send({ operationType: WIDGET_TYPE, scope: shelfScope(1) })).body.creation;
    const stolen = await recover(visitorB, mine.operationId);
    expect(stolen.status).toBe(404);
    expect(JSON.stringify(stolen.body)).not.toContain(mine.ticket);
    expect((await visitorB.agent.post('/creation-operations/recovery/close').type('form')
      .send({ _csrf: visitorB.csrfToken, operationType: WIDGET_TYPE, scope: shelfScope(1), operationId: mine.operationId })).headers.location)
      .toContain('outcome=not-found');
    expect(row(mine.operationId).state).toBe('issued');
    // The operator owner is different from a visitor owner of the same installation.
    expect((await recover(again, mine.operationId)).status).toBe(404);
  });

  it('requires CSRF, a closed schema and an operation id in the body only; wrong type or scope is concealed', async () => {
    const session = await authenticate(app);
    const op = await issue(session);
    await session.agent.post('/creation-operations/recover').send({ operationType: WIDGET_TYPE, scope: shelfScope(1), operationId: op.operationId }).expect(403);
    expect((await recover(session, op.operationId, { ticket: op.ticket })).status).toBe(400);
    expect((await recover(session, 'not-an-id')).status).toBe(400);
    expect((await recover(session, op.operationId, { scope: shelfScope(9) })).status).toBe(404);
    // The archived shelf stays recoverable (purpose 'recover'), but this id belongs to shelf 1.
    expect((await recover(session, op.operationId, { scope: shelfScope(2) })).status).toBe(404);
    expect((await session.agent.get(`/creation-operations/recover?operationId=${op.operationId}`)).status).toBe(404);
  });

  it('an earlier-generation operation is evidence only after a restore: no ticket, 410 on delivery', async () => {
    const session = await authenticate(app);
    const committed = await issue(session);
    await deliver(session, committed.ticket, { title: 'Before' });
    const backupService = createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
    const { filename } = await backupService.createBackup(db);
    const pendingInBackup = await issue(session);
    db = await backupService.restoreInto(filename, db);
    const restored = makeApp({ connection: db });
    const s = await authenticate(restored);
    const historical = await recover(s, committed.operationId);
    expect(historical.body.creation).toMatchObject({ disposition: 'historical', state: 'committed', executable: false, result: { state: 'available' } });
    expect(historical.body.creation.recoveryTicket).toBeUndefined();
    // The unused ticket issued after the backup does not exist in the restored timeline.
    expect((await recover(s, pendingInBackup.operationId)).status).toBe(404);
    const replay = await deliver(s, committed.ticket, { title: 'Before' });
    expect(replay.status).toBe(410);
    expect(replay.body.code).toBe('CREATION_TIMELINE_REPLACED');
  });

  it('listing keeps admitted unresolved operations discoverable beyond many newer unused tickets and receipts', async () => {
    const failing = makeApp({ hooks: { failures: { remaining: 1 } } });
    const session = await authenticate(failing);
    const unresolved = await issue(session);
    expect((await deliver(session, unresolved.ticket, { title: 'Stuck', parts: ['p'] })).status).toBe(500);
    for (let i = 0; i < 30; i += 1) {
      clock += 1;
      await issue(session);
    }
    const listing = await session.agent.get(`/creation-operations?operationType=${WIDGET_TYPE}&scope=${shelfScope(1)}&limit=5`);
    const ops = listing.body.creation.operations;
    expect(ops[0]).toMatchObject({ operationId: unresolved.operationId, category: 'submitted-unresolved', closable: true });
    expect(ops).toHaveLength(5);
    expect(listing.body.creation.unresolvedCount).toBe(1);
  });

  it('native recovery page: read-only, no tickets, authoritative categories, CSRF Close and result links', async () => {
    const failing = makeApp({ hooks: { failures: { remaining: 1 } } });
    const session = await authenticate(failing);
    const unresolved = await issue(session);
    await deliver(session, unresolved.ticket, { title: 'Stuck', parts: ['p'] });
    const done = await issue(session);
    await deliver(session, done.ticket, { title: 'Done' });
    const unused = await issue(session);
    const snapshot = db.prepare('SELECT * FROM creation_operations ORDER BY operation_id').all();

    const page = await session.agent.get(`/creation-operations/recovery?operationType=${WIDGET_TYPE}&scope=${shelfScope(1)}`);
    expect(page.status).toBe(200);
    expect(page.headers['cache-control']).toBe('no-store');
    expect(db.prepare('SELECT * FROM creation_operations ORDER BY operation_id').all()).toEqual(snapshot);
    for (const ticket of [unresolved.ticket, done.ticket, unused.ticket]) expect(page.text).not.toContain(ticket);
    expect(page.text).toContain('Fixture widget — Shelf 1');
    expect(page.text).toMatch(new RegExp(`data-creation-recovery-operation="${unresolved.operationId}" data-creation-recovery-category="submitted-unresolved"`));
    expect(page.text).toMatch(new RegExp(`data-creation-recovery-operation="${unused.operationId}" data-creation-recovery-category="unused"`));
    expect(page.text).toMatch(new RegExp(`data-creation-recovery-operation="${done.operationId}" data-creation-recovery-category="committed"`));
    expect(page.text).toMatch(/href="\/fixture\/widgets\/\d+" data-creation-recovery-view>View result/);
    expect(page.text).toContain(`/fixture/shelves/1/widgets/new?resumeOperation=${unresolved.operationId}`);
    const csrf = extractCsrfToken(page.text);

    // Close without CSRF is refused; with it, the unresolved operation is fenced (303 PRG).
    await session.agent.post('/creation-operations/recovery/close').type('form')
      .send({ operationType: WIDGET_TYPE, scope: shelfScope(1), operationId: unresolved.operationId }).expect(403);
    const closed = await session.agent.post('/creation-operations/recovery/close').type('form')
      .send({ _csrf: csrf, operationType: WIDGET_TYPE, scope: shelfScope(1), operationId: unresolved.operationId });
    expect(closed.status).toBe(303);
    expect(closed.headers.location).toBe(`/creation-operations/recovery?operationType=${encodeURIComponent(WIDGET_TYPE)}&scope=${encodeURIComponent(shelfScope(1))}&outcome=closed&operation=${unresolved.operationId}`);
    expect(row(unresolved.operationId).state).toBe('closed');
    // Committed wins over Close.
    const wins = await session.agent.post('/creation-operations/recovery/close').type('form')
      .send({ _csrf: csrf, operationType: WIDGET_TYPE, scope: shelfScope(1), operationId: done.operationId });
    expect(wins.headers.location).toContain('outcome=committed');
    expect(row(done.operationId).state).toBe('committed');
    const after = await session.agent.get(closed.headers.location);
    expect(after.text).toContain('The submission was cancelled.');
    expect(after.text).toMatch(new RegExp(`data-creation-recovery-operation="${unresolved.operationId}" data-creation-recovery-category="closed"`));
    // A late delivery of the closed original can never create.
    expect((await deliver(session, unresolved.ticket, { title: 'Stuck', parts: ['p'] })).status).toBe(409);
    expect(counts(db).widgets).toBe(1);
    const nowhere = await session.agent.get(`/creation-operations/recovery?operationType=${WIDGET_TYPE}&scope=${shelfScope(9)}`);
    expect(nowhere.status).toBe(200);
    expect(nowhere.text).not.toContain('data-creation-recovery-operation=');
    expect((await session.agent.get('/creation-operations/recovery?operationType=note.create&scope=book:1')).status).toBe(400);
  });

  it('native create form hook: issues before dispatch, resumes the original by id, refuses resuming a terminal one', async () => {
    const failing = makeApp({ hooks: { failures: { remaining: 1 } } });
    const session = await authenticate(failing);
    const form = await session.agent.post('/fixture/shelves/1/widgets/new').set('X-CSRF-Token', session.csrfToken);
    expect(form.headers['cache-control']).toBe('no-store');
    const [, ticket] = form.text.match(/name="_creationOperation" value="([^"]+)"/);
    const [, operationId] = form.text.match(/data-operation="([0-9a-f]{32})"/);
    expect(row(operationId).state).toBe('issued');
    const csrf = extractCsrfToken(form.text);
    const failed = await session.agent.post('/fixture/shelves/1/widgets').type('form').send({ _csrf: csrf, _creationOperation: ticket, title: 'Native', parts: 'p' });
    expect(failed.status).toBe(500);
    // Resume (e.g. after native navigation): same operation, now under its
    // verification-only ticket (ID-F2 supersession: was the original ticket).
    const resumed = await session.agent.get(`/fixture/shelves/1/widgets/new?resumeOperation=${operationId}`);
    expect(resumed.text).toMatch(new RegExp(`value="ccr1\\.[^"]+" data-resumed="true" data-operation="${operationId}"`));
    expect(resumed.text).not.toContain(ticket);
    const ok = await session.agent.post('/fixture/shelves/1/widgets').type('form').send({ _csrf: csrf, _creationOperation: ticket, title: 'Native', parts: 'p' });
    expect(ok.status).toBe(303);
    expect(ok.headers.location).toMatch(/^\/fixture\/widgets\/\d+$/);
    const terminal = await session.agent.get(`/fixture/shelves/1/widgets/new?resumeOperation=${operationId}`);
    expect(terminal.status).toBe(409);
    expect(terminal.text).toContain('data-outcome="committed"');
    expect(counts(db).widgets).toBe(1);
  });
});
