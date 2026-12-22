// ID-F2 — F1: recovery can no longer replace the original intent after the
// browser lost it. Real application construction (authentication, CSRF,
// middleware order), real SQLite and the disposable ID-02 widget domain. The
// original request is *genuinely held* inside the server (an async barrier in
// the domain route, before admission), never simulated by a late copy.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import request from 'supertest';
import { closeDatabase } from '../src/db.js';
import { createApp } from './helpers/app.js';
import { prepareNativeCreationForm, runCreationDelivery } from '../src/routes/creation-operations.js';
import { separateCreationTransport } from '../src/middleware/creation-operation-transport.js';
import { authenticate, AUTH_CONFIG, extractCsrfToken } from './helpers/auth.js';
import { addShelf, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE } from './helpers/creation-fixture-domain.js';
import { graphCreation, installationAuthentication } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';

const PEPPER = 'f'.repeat(64);
const T0 = 1_800_000_000_000;
const A = { title: 'Original A', parts: ['part A', ''] };
const B = { title: 'Changed B', parts: ['part B', ''] };

function fixtureRouter(getApp, barrier) {
  const router = express.Router();
  router.post('/fixture/shelves/1/widgets', async (req, res) => {
    // The barrier holds a chosen request *before* admission, inside the server.
    await barrier.before?.(req);
    const native = req.is('application/x-www-form-urlencoded') === 'application/x-www-form-urlencoded' && !req.get('Idempotency-Key');
    return runCreationDelivery({
      orchestrator: getApp().locals.creationOperationOrchestrator, req, res, operationType: WIDGET_TYPE, scope: shelfScope(1),
      input: separateCreationTransport(req.body),
      native: native ? { fallbackLocation: '/fixture/shelves/1' } : null,
      legacy: () => res.status(400).json({ status: 'error', legacy: true }),
    });
  });
  // Core issues a prepared form's ticket only to a CSRF-verified request, so a
  // fresh form is prepared by POST and an earlier one resumed by GET.
  router.all('/fixture/shelves/1/widgets/new', async (req, res) => {
    const prepared = await prepareNativeCreationForm({
      orchestrator: getApp().locals.creationOperationOrchestrator, req, res, operationType: WIDGET_TYPE, scope: shelfScope(1),
      resumeOperationId: typeof req.query.resumeOperation === 'string' ? req.query.resumeOperation : null,
    });
    if (!prepared.ok) {
      return res.status(409).type('html').send(`<p data-outcome="${prepared.disposition.disposition}" data-unverifiable="${prepared.unverifiable === true}">Not resumable</p>`);
    }
    return res.type('html').send(`<form method="post" action="/fixture/shelves/1/widgets">
      <input type="hidden" name="_csrf" value="${res.locals._csrf}">
      <input type="hidden" name="_creationOperation" value="${prepared.ticket}" data-resumed="${prepared.resumed}" data-verification="${prepared.verification}" data-operation="${prepared.operationId}">
      <input name="title"></form>`);
  });
  return router;
}

describe('ID-F2 F1 — recovery intent by payload availability', () => {
  let tmpDir;
  let db;
  let app;
  let barrier;
  let failures;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id-f2-intent-'));
    fs.mkdirSync(path.join(tmpDir, 'app'));
    fs.mkdirSync(path.join(tmpDir, 'projects'));
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    db = openTestDatabase(path.join(tmpDir, 'app', 'creatorcrate.db'));
    installFixtureSchema(db);
    addShelf(db, 1);
    barrier = {};
    failures = { remaining: 0 };
    let built;
    const adapter = createWidgetAdapter({ failures }, {
      label: 'Fixture widget',
      nativeFormLocation: ({ operationId }) => `/fixture/shelves/1/widgets/new?resumeOperation=${operationId}`,
    });
    built = createApp({ appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview') }, {
      appDataRoot: path.join(tmpDir, 'app'),
      authConfig: AUTH_CONFIG,
      authentication: installationAuthentication(PEPPER),
      creationOperationNow: () => T0,
      creationOperationAdapters: [adapter],
      creationOperationIntegrationRouter: fixtureRouter(() => built, barrier),
    });
    app = built;
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const rows = () => db.prepare('SELECT operation_id, state, payload_fingerprint, outcome_code, result_refs FROM creation_operations ORDER BY issued_at, operation_id').all();
  const widgets = () => db.prepare('SELECT id, title, creation_key FROM fixture_widgets ORDER BY id').all();
  const parts = () => db.prepare('SELECT widget_id, position, label FROM fixture_widget_parts ORDER BY widget_id, position').all();
  const issue = async (s) => (await s.agent.post('/creation-operations').set('X-CSRF-Token', s.csrfToken)
    .send({ operationType: WIDGET_TYPE, scope: shelfScope(1) })).body.creation;
  const recover = async (s, operationId) => (await s.agent.post('/creation-operations/recover').set('X-CSRF-Token', s.csrfToken)
    .send({ operationType: WIDGET_TYPE, scope: shelfScope(1), operationId })).body.creation;
  const deliver = (s, ticket, body) => s.agent.post('/fixture/shelves/1/widgets')
    .set('X-CSRF-Token', s.csrfToken).set('Idempotency-Key', ticket).set('Accept', 'application/json').send(body);
  const close = (s, ticket) => s.agent.post('/creation-operations/close').set('X-CSRF-Token', s.csrfToken).set('Idempotency-Key', ticket);
  const status = (s, ticket) => s.agent.get('/creation-operations/status').set('Idempotency-Key', ticket);

  // Holds the first delivery whose title is `title` until released.
  function holdOriginal(title) {
    let arrive;
    let release;
    const arrived = new Promise((resolve) => { arrive = resolve; });
    const released = new Promise((resolve) => { release = resolve; });
    barrier.before = async (req) => {
      if (req.body?.title !== title || barrier.held) return;
      barrier.held = true;
      arrive();
      await released;
    };
    return { arrived, release };
  }

  it('B first (case C): a verification-only ticket cannot claim an unbound operation; the held original A still commits', async () => {
    const s = await authenticate(app);
    const k = await issue(s);
    const hold = holdOriginal(A.title);
    const pendingA = deliver(s, k.ticket, A).then((r) => r);
    await hold.arrived;
    // "Reload": the browser lost A and the ticket; it recovers K from the server.
    const recovered = await recover(s, k.operationId);
    expect(recovered).toMatchObject({ disposition: 'issued', bound: false, operationId: k.operationId });
    expect(recovered.recoveryTicket).toMatch(/^ccr1\./);
    // The formerly unsafe action: send the current draft B under K.
    const b = await deliver(s, recovered.recoveryTicket, B);
    expect(b.status).toBe(409);
    expect(b.body).toMatchObject({ code: 'CREATION_ORIGINAL_UNVERIFIED', creation: { disposition: 'unverified', operationId: k.operationId, bound: false } });
    expect(rows()).toEqual([expect.objectContaining({ operation_id: k.operationId, state: 'issued', payload_fingerprint: null })]);
    expect(widgets()).toEqual([]);
    // Native resume of an unbound operation is refused (no claimable form).
    const nativeResume = await s.agent.get(`/fixture/shelves/1/widgets/new?resumeOperation=${k.operationId}`);
    expect(nativeResume.status).toBe(409);
    expect(nativeResume.text).toContain('data-outcome="issued" data-unverifiable="true"');
    expect(nativeResume.text).not.toMatch(/cc[or]1\./);
    // Release the genuine original: it binds and commits under K.
    hold.release();
    const a = await pendingA;
    expect(a.status).toBe(201);
    expect(a.body.creation).toMatchObject({ disposition: 'committed', operationId: k.operationId, replayed: false });
    const [widget] = widgets();
    expect(widgets()).toEqual([{ id: widget.id, title: A.title, creation_key: k.operationId }]);
    expect(parts()).toEqual([{ widget_id: widget.id, position: 0, label: 'part A' }, { widget_id: widget.id, position: 1, label: '' }]);
    const [receipt] = rows();
    expect(rows()).toHaveLength(1);
    expect(receipt).toMatchObject({ operation_id: k.operationId, state: 'committed' });
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'fixture_widget', id: widget.id, key: k.operationId }]);
    // The bound fingerprint is A's: re-entered B is refused, re-entered A replays.
    expect((await deliver(s, recovered.recoveryTicket, B)).body.creation.disposition).toBe('payload-mismatch');
    const replay = await deliver(s, recovered.recoveryTicket, A);
    expect(replay.status).toBe(200);
    expect(replay.body.creation).toMatchObject({ disposition: 'committed', replayed: true });
    expect(widgets()).toHaveLength(1);
    expect(rows()[0].payload_fingerprint).toBe(receipt.payload_fingerprint);
  });

  it('A first: the released original binds first; re-entered B is then refused as a mismatch without any change', async () => {
    const s = await authenticate(app);
    const k = await issue(s);
    const hold = holdOriginal(A.title);
    const pendingA = deliver(s, k.ticket, A).then((r) => r);
    await hold.arrived;
    const recovered = await recover(s, k.operationId);
    hold.release();
    expect((await pendingA).status).toBe(201);
    const snapshot = rows();
    const b = await deliver(s, recovered.recoveryTicket, B);
    expect(b.status).toBe(409);
    expect(b.body.creation.disposition).toBe('payload-mismatch');
    expect(rows()).toEqual(snapshot);
    expect(widgets().map((w) => w.title)).toEqual([A.title]);
  });

  it('Close wins before the delayed original arrives (K); then a fresh intentional creation uses B under a new key', async () => {
    const s = await authenticate(app);
    const k = await issue(s);
    const hold = holdOriginal(A.title);
    const pendingA = deliver(s, k.ticket, A).then((r) => r);
    await hold.arrived;
    const recovered = await recover(s, k.operationId);
    const closed = await close(s, recovered.recoveryTicket);
    expect(closed.status).toBe(200);
    expect(closed.body.creation).toMatchObject({ disposition: 'closed', operationId: k.operationId });
    hold.release();
    const late = await pendingA;
    expect(late.status).toBe(409);
    expect(late.body.creation.disposition).toBe('closed');
    expect(widgets()).toEqual([]);
    const fresh = await issue(s);
    expect(fresh.operationId).not.toBe(k.operationId);
    expect((await deliver(s, fresh.ticket, B)).status).toBe(201);
    expect(widgets().map((w) => [w.title, w.creation_key])).toEqual([[B.title, fresh.operationId]]);
    const byId = Object.fromEntries(rows().map((r) => [r.operation_id, r]));
    expect(Object.keys(byId).sort()).toEqual([k.operationId, fresh.operationId].sort());
    expect(byId[k.operationId]).toMatchObject({ state: 'closed', payload_fingerprint: null });
    expect(byId[fresh.operationId]).toMatchObject({ state: 'committed' });
  });

  it('A commits before Close (L): Close reports the existing result and cancels nothing', async () => {
    const s = await authenticate(app);
    const k = await issue(s);
    const recovered = await recover(s, k.operationId);
    expect((await deliver(s, k.ticket, A)).status).toBe(201);
    const closed = await close(s, recovered.recoveryTicket);
    expect(closed.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    expect(rows()[0].state).toBe('committed');
    expect(widgets().map((w) => w.title)).toEqual([A.title]);
  });

  it('A durably admitted (H/I/J): re-entered B is refused, re-entered identical A completes the original exactly once', async () => {
    failures.remaining = 1;
    const s = await authenticate(app);
    const k = await issue(s);
    expect((await deliver(s, k.ticket, A)).status).toBe(500);
    const [accepted] = rows();
    expect(accepted).toMatchObject({ state: 'accepted', payload_fingerprint: expect.stringMatching(/^[0-9a-f]{64}$/) });
    const recovered = await recover(s, k.operationId);
    expect(recovered).toMatchObject({ disposition: 'accepted', bound: true });
    const b = await deliver(s, recovered.recoveryTicket, B);
    expect(b.status).toBe(409);
    expect(b.body.creation.disposition).toBe('payload-mismatch');
    expect(rows()).toEqual([accepted]);
    expect(widgets()).toEqual([]);
    const a = await deliver(s, recovered.recoveryTicket, A);
    expect(a.status).toBe(201);
    expect(a.body.creation).toMatchObject({ disposition: 'committed', operationId: k.operationId });
    expect(widgets().map((w) => [w.title, w.creation_key])).toEqual([[A.title, k.operationId]]);
    expect(rows()[0]).toMatchObject({ state: 'committed', payload_fingerprint: accepted.payload_fingerprint });
    // The original (deliver-capable) ticket replays; nothing new.
    expect((await deliver(s, k.ticket, A)).status).toBe(200);
    expect(widgets()).toHaveLength(1);
  });

  it('the admitted fingerprint stays immutable under the execution transaction while a verification races it', () => {
    const { orchestrator, service } = graphCreation(app, { database: db, installation: PEPPER, now: () => T0 });
    const ownerKey = orchestrator.resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'race-owner' } });
    const k = orchestrator.issue({ ownerKey, operationType: WIDGET_TYPE, scope: shelfScope(1) });
    const admitted = orchestrator.admit({ ticket: k.ticket, ownerKey, operationType: WIDGET_TYPE, scope: shelfScope(1), input: A });
    expect(admitted.disposition).toBe('admitted');
    const bound = rows()[0].payload_fingerprint;
    const row = db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(k.operationId);
    const recoveryTicket = service.recoveryTicket({
      operationId: row.operation_id, generation: row.generation, ownerKey: row.owner_key,
      operationType: row.operation_type, targetScope: row.target_scope, admissionDeadline: row.admission_deadline,
    });
    // Between A's admission and its completion, a verification of B arrives.
    expect(orchestrator.deliver({ ticket: recoveryTicket, ownerKey, operationType: WIDGET_TYPE, scope: shelfScope(1), input: B }).disposition)
      .toBe('payload-mismatch');
    expect(rows()[0]).toMatchObject({ state: 'accepted', payload_fingerprint: bound });
    expect(orchestrator.complete(admitted.admission)).toMatchObject({ disposition: 'committed', replayed: false });
    expect(widgets().map((w) => w.title)).toEqual([A.title]);
    // A direct rebind attempt is refused by the ledger itself.
    expect(() => db.prepare("UPDATE creation_operations SET payload_fingerprint = ? WHERE operation_id = ?").run('0'.repeat(64), k.operationId)).toThrow();
  });

  it('case A/N: the original deliver-capable ticket still binds while unbound; the recovery ticket never interferes', async () => {
    const s = await authenticate(app);
    const k = await issue(s);
    const recovered = await recover(s, k.operationId);
    // Status and Close accept the recovery ticket; status changes nothing.
    expect((await status(s, recovered.recoveryTicket)).body.creation.disposition).toBe('issued');
    expect((await deliver(s, recovered.recoveryTicket, A)).body.creation.disposition).toBe('unverified');
    expect(rows()[0]).toMatchObject({ state: 'issued', payload_fingerprint: null });
    expect((await deliver(s, k.ticket, A)).status).toBe(201);
    expect(widgets().map((w) => w.title)).toEqual([A.title]);
  });

  it('a verification-only ticket cannot be escalated or used for first admission', () => {
    const { orchestrator, service } = graphCreation(app, { database: db, installation: PEPPER, now: () => T0 });
    const ownerKey = orchestrator.resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'escalation' } });
    const k = orchestrator.issue({ ownerKey, operationType: WIDGET_TYPE, scope: shelfScope(1) });
    const row = db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(k.operationId);
    const identity = {
      operationId: row.operation_id, generation: row.generation, ownerKey: row.owner_key,
      operationType: row.operation_type, targetScope: row.target_scope, admissionDeadline: row.admission_deadline,
    };
    const recoveryTicket = service.recoveryTicket(identity);
    const claims = { ownerKey, operationType: WIDGET_TYPE, targetScope: shelfScope(1) };
    expect(service.verifyTicket(recoveryTicket, { ...claims, purpose: 'recover' })).toMatchObject({ ok: true, claims: { capability: 'verify' } });
    expect(service.verifyTicket(k.ticket, { ...claims, purpose: 'recover' })).toMatchObject({ ok: true, claims: { capability: 'deliver' } });
    expect(service.verifyTicket(recoveryTicket, { ...claims, purpose: 'admit' })).toEqual({ ok: false, code: 'TICKET_VERIFY_ONLY' });
    // Relabelling either form keeps the other form's MAC: refused as a forgery.
    expect(service.verifyTicket(`cco1.${recoveryTicket.slice(5)}`, { ...claims, purpose: 'recover' })).toEqual({ ok: false, code: 'TICKET_INVALID' });
    expect(service.verifyTicket(`ccr1.${k.ticket.slice(5)}`, { ...claims, purpose: 'recover' })).toEqual({ ok: false, code: 'TICKET_INVALID' });
    expect(service.reconstructTicket(identity)).toBe(k.ticket);
    expect(orchestrator.deliver({ ticket: `cco1.${recoveryTicket.slice(5)}`, ownerKey, operationType: WIDGET_TYPE, scope: shelfScope(1), input: A }).disposition)
      .toBe('not-found');
    expect(rows()[0]).toMatchObject({ state: 'issued', payload_fingerprint: null });
  });

  it('native (G): fresh forms still bind on first submission; resume only verifies an admitted original', async () => {
    const s = await authenticate(app);
    // Fresh issuance: deliver-capable, binds and commits normally.
    const fresh = await s.agent.post('/fixture/shelves/1/widgets/new').set('X-CSRF-Token', s.csrfToken);
    const [, freshTicket] = fresh.text.match(/name="_creationOperation" value="([^"]+)"/);
    expect(freshTicket).toMatch(/^cco1\./);
    expect(fresh.text).toContain('data-resumed="false" data-verification="false"');
    const csrf = extractCsrfToken(fresh.text);
    const first = await s.agent.post('/fixture/shelves/1/widgets').type('form').send({ _csrf: csrf, _creationOperation: freshTicket, title: 'Fresh native', parts: 'n' });
    expect(first.status).toBe(303);

    // An admitted, rolled-back original, then native resume after "metadata loss".
    failures.remaining = 1;
    const k = await issue(s);
    expect((await deliver(s, k.ticket, { title: 'Native original', parts: ['p'] })).status).toBe(500);
    const resumed = await s.agent.get(`/fixture/shelves/1/widgets/new?resumeOperation=${k.operationId}`);
    expect(resumed.text).toContain('data-resumed="true" data-verification="true"');
    const [, resumeTicket] = resumed.text.match(/name="_creationOperation" value="([^"]+)"/);
    expect(resumeTicket).toMatch(/^ccr1\./);
    const before = rows();
    const wrong = await s.agent.post('/fixture/shelves/1/widgets').type('form').send({ _csrf: csrf, _creationOperation: resumeTicket, title: 'Native B', parts: 'q' });
    expect(wrong.status).toBe(409);
    expect(wrong.text).toContain('already submitted with different content');
    expect(rows()).toEqual(before);
    const right = await s.agent.post('/fixture/shelves/1/widgets').type('form').send({ _csrf: csrf, _creationOperation: resumeTicket, title: 'Native original', parts: 'p' });
    expect(right.status).toBe(303);
    expect(widgets().map((w) => w.title)).toEqual(['Fresh native', 'Native original']);

    // A crafted native form for an unbound operation cannot claim it either.
    const unbound = await issue(s);
    const unboundTicket = (await recover(s, unbound.operationId)).recoveryTicket;
    const forged = await s.agent.post('/fixture/shelves/1/widgets').type('form').send({ _csrf: csrf, _creationOperation: unboundTicket, title: 'Native B', parts: 'q' });
    expect(forged.status).toBe(409);
    expect(forged.text).toContain('has not been received yet');
    expect(rows().find((r) => r.operation_id === unbound.operationId)).toMatchObject({ state: 'issued', payload_fingerprint: null });
    expect(widgets()).toHaveLength(2);

    // The recovery page offers Re-enter and verify only for the admitted one.
    failures.remaining = 1;
    const stuck = await issue(s);
    await deliver(s, stuck.ticket, { title: 'Stuck', parts: ['p'] });
    const page = await s.agent.get(`/creation-operations/recovery?operationType=${WIDGET_TYPE}&scope=${shelfScope(1)}`);
    const rowOf = (id) => page.text.slice(page.text.indexOf(`data-creation-recovery-operation="${id}"`)).split('</li>')[0];
    expect(rowOf(stuck.operationId)).toContain('Re-enter and verify');
    expect(rowOf(unbound.operationId)).not.toContain('resumeOperation');
    expect(rowOf(unbound.operationId)).toContain('The original may still complete');
    expect(rowOf(unbound.operationId)).toContain('Cancel this submission');
    expect(page.text).not.toMatch(/cc[or]1\./);
  });

  it('an unauthenticated or foreign request learns nothing from a recovery ticket', async () => {
    const s = await authenticate(app);
    const k = await issue(s);
    const { recoveryTicket } = await recover(s, k.operationId);
    const anon = await request(app).get('/creation-operations/status').set('Idempotency-Key', recoveryTicket);
    expect(anon.status).toBeLessThan(500);
    expect(JSON.stringify(anon.body ?? {})).not.toContain(k.operationId);
    expect(rows()[0]).toMatchObject({ state: 'issued', payload_fingerprint: null });
  });
});
