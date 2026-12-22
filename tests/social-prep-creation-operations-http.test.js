// ID-11b.1 — Social Preparation activation and reissue through the shared
// idempotent creation foundation: real application construction
// (authentication, CSRF, the production adapters registered by createApp), the
// real routes, disposable SQLite databases, and persisted sessions, identity
// rows and receipts inspected directly (never only the responses).
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import request from 'supertest';
import { createApp } from './helpers/app.js';
import { closeDatabase } from '../src/db.js';
import { digestToken } from '../src/services/social-prep-tokens.js';
import { formatSocialPrepTimestamp } from '../src/data/social-prep-repository.js';
import {
  SOCIAL_PREP_ACTIVATE_OPERATION as ACTIVATE,
  SOCIAL_PREP_REISSUE_OPERATION as REISSUE,
} from '../src/services/social-prep-creation-operations.js';
import { AUTH_CONFIG, TEST_USERNAME, authenticate } from './helpers/auth.js';
import { graphCreation, installationAuthentication } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';

const PEPPER = '9'.repeat(64);
const T0 = 1_800_000_000_000;
const AUTH = { enabled: true, authenticated: true, username: TEST_USERNAME };

// Test-only seam mounted by createApp after body parsing: drops the response
// of one chosen request after the route has run (lost response).
function responseDropper(control) {
  const router = express.Router();
  router.use((req, res, next) => {
    if (control.dropNext && req.method === 'POST' && control.dropNext(req)) {
      control.dropNext = null;
      const destroy = () => { req.socket.destroy(); return res; };
      res.end = destroy;
      res.json = destroy;
      res.send = destroy;
    }
    next();
  });
  return router;
}

const intentOf = (uri) => new URL(uri).searchParams.get('intent');

describe('ID-11b.1 keyed Social Preparation activation and reissue', () => {
  let tmpDir;
  let db;
  let app;
  let agent;
  let csrf;
  let control;
  let releaseId;
  let scope;

  const sessions = () => db.prepare('SELECT id, kind, state, intent_hash FROM social_prep_sessions ORDER BY created_at, rowid').all();
  const identities = () => db.prepare('SELECT id, session_id, operation_id, platforms FROM social_prep_creation_operations ORDER BY id').all();
  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const platformRows = () => db.prepare('SELECT platform, session_id, status, attempts FROM release_social_platforms WHERE release_id = ? ORDER BY platform').all(releaseId);
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-11b.1 injected failure'); END`);

  async function issue(operationType = ACTIVATE, targetScope = scope) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope: targetScope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const post = (action, ticket, body) => {
    let req = agent.post(`/releases/${releaseId}/social-prep/${action}`).set('X-CSRF-Token', csrf);
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.send(body);
  };
  const activate = (ticket, body = { platforms: ['x'] }) => post('activate', ticket, body);
  const reissue = (ticket, sessionId) => post('reissue', ticket, { sessionId });
  const redeem = (intent) => request(app).post('/social-prep/redeem').send({ intent });

  // Every durable copy of the attempt, receipt and identity, as text.
  function durableText() {
    return JSON.stringify([
      db.prepare('SELECT * FROM creation_operations').all(),
      db.prepare('SELECT * FROM social_prep_creation_operations').all(),
      db.prepare('SELECT * FROM application_logs').all(),
    ]);
  }

  const direct = () => graphCreation(app, { database: db, installation: PEPPER, now: () => T0 }).orchestrator;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id11b1-http-'));
    const appDataRoot = path.join(tmpDir, 'app');
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    const projectId = Number(db.prepare(
      "INSERT INTO projects (title, slug, description, notes, status, project_type, patreon_url) VALUES ('Project', 'project', '', '', 'tbd', 'images', NULL)",
    ).run().lastInsertRowid);
    releaseId = Number(db.prepare(
      "INSERT INTO releases (project_id, title, description, notes, planned_date, published_date) VALUES (?, 'Release title', 'Release body', '', '2026-07-15', '2026-08-01')",
    ).run(projectId).lastInsertRowid);
    scope = `releases/${releaseId}/social-prep`;
    control = { dropNext: null };
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot,
      authConfig: AUTH_CONFIG,
      authentication: installationAuthentication(PEPPER),
      creationOperationNow: () => T0,
      creationOperationIntegrationRouter: responseDropper(control),
    });
    app.locals.socialPrepSettingsService.setEnabled(true);
    app.locals.socialPrepSettingsService.setPlatforms(['x', 'bluesky']);
    app.locals.socialPrepRepository.ensurePlatforms(releaseId, ['x', 'bluesky']);
    ({ agent, csrfToken: csrf } = await authenticate(app));
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('requires a ticket for activation and reissue and writes nothing on refusal', async () => {
    const op = await issue();
    const first = await activate(op.ticket).expect(201);
    const before = { sessions: sessions(), platforms: platformRows(), receipts: db.prepare('SELECT * FROM creation_operations').all() };
    for (const refused of [await activate(null), await activate(null, {}), await reissue(null, first.body.sessionId), await reissue(null, 'malformed')]) {
      expect(refused.status).toBe(428);
      expect(refused.body).toMatchObject({ status: 'error', code: 'CREATION_KEY_REQUIRED' });
      expect(JSON.stringify(refused.body)).not.toContain('creatorcrate-social://');
    }
    expect(sessions()).toEqual(before.sessions);
    expect(platformRows()).toEqual(before.platforms);
    expect(db.prepare('SELECT * FROM creation_operations').all()).toEqual(before.receipts);
    expect(identities()).toHaveLength(1);
  });

  it('activates once: session, identity and receipt commit together and only the first response carries the launch URI', async () => {
    const op = await issue();
    const res = await activate(op.ticket).expect(201);
    expect(res.body).toMatchObject({
      status: 'ok', ok: true, platforms: ['x'],
      creation: { disposition: 'committed', replayed: false, operationId: op.operationId, scope },
      attempt: { kind: 'initial', state: 'issued' },
    });
    expect(res.body.launchWithheld).toBeUndefined();
    const intent = intentOf(res.body.uri);
    expect(intent).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect([...new URL(res.body.uri).searchParams.keys()].sort()).toEqual(['intent', 'server', 'v']);
    const [session] = sessions();
    expect(session).toMatchObject({ id: res.body.sessionId, kind: 'initial', state: 'issued', intent_hash: digestToken(intent) });
    expect(identities()).toEqual([{ id: expect.any(Number), session_id: session.id, operation_id: op.operationId, platforms: 'x' }]);
    const receipt = opRow(op.operationId);
    expect(receipt.state).toBe('committed');
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'social_prep_attempt', id: identities()[0].id, key: op.operationId }]);
    expect(platformRows().find((row) => row.platform === 'x')).toMatchObject({ session_id: session.id, status: 'pending', attempts: 1 });
    // Neither the raw intent nor its digest is held by any receipt or identity.
    expect(durableText()).not.toContain(intent);
    expect(durableText()).not.toContain(session.intent_hash);
    await redeem(intent).expect(200);
  });

  it('replays a lost response under the same ticket without a successor or another capability', async () => {
    const op = await issue();
    control.dropNext = (req) => req.path.endsWith('/social-prep/activate');
    await expect(activate(op.ticket)).rejects.toThrow();
    expect(sessions()).toHaveLength(1);
    const [original] = sessions();

    const replay = await activate(op.ticket).expect(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body).toMatchObject({
      ok: true, sessionId: original.id, platforms: ['x'], launchWithheld: true,
      creation: { disposition: 'committed', replayed: true },
      attempt: { sessionId: original.id, kind: 'initial', state: 'issued' },
    });
    expect(replay.body.uri).toBeUndefined();
    // Canonical intent: duplicates and order of the platform set do not change it.
    const again = await activate(op.ticket, { platforms: ['x', 'x'], reprepare: false }).expect(200);
    expect(again.body).toMatchObject({ sessionId: original.id, launchWithheld: true });
    expect(sessions()).toEqual([original]);
    expect(identities()).toHaveLength(1);
    expect(JSON.stringify([replay.body, again.body])).not.toContain(original.intent_hash);
  });

  it('serializes concurrent deliveries of one ticket: one execution, its own launch only', async () => {
    const orchestrator = direct();
    const ownerKey = orchestrator.resolveOwnerKey({ auth: AUTH });
    const op = await issue();
    const launch = (hash) => ({ intentHash: hash, expiresAt: formatSocialPrepTimestamp(new Date(Date.now() + 15 * 60_000)) });
    const admit = (hash) => orchestrator.admit({
      ticket: op.ticket, ownerKey, operationType: ACTIVATE, scope,
      input: { request: { platforms: ['x'] }, launch: launch(hash) }, context: { auth: AUTH },
    });
    const first = admit('a'.repeat(64));
    const second = admit('b'.repeat(64));
    expect([first.disposition, second.disposition]).toEqual(['admitted', 'admitted']);
    expect(orchestrator.complete(second.admission)).toMatchObject({ disposition: 'committed', replayed: false });
    expect(orchestrator.complete(first.admission)).toMatchObject({ disposition: 'committed', replayed: true });
    expect(sessions()).toEqual([expect.objectContaining({ intent_hash: 'b'.repeat(64) })]);

    // The same through HTTP: one first commit with a URI, every other a replay.
    const op2 = await issue(ACTIVATE);
    db.prepare("UPDATE social_prep_sessions SET expires_at = '2000-01-01 00:00:00'").run();
    const answers = await Promise.all([activate(op2.ticket), activate(op2.ticket), activate(op2.ticket)]);
    const launched = answers.filter((answer) => answer.status === 201);
    expect(launched).toHaveLength(1);
    expect(answers.filter((answer) => answer.status === 200 && answer.body.launchWithheld === true)).toHaveLength(2);
    expect(sessions()).toHaveLength(2);
    expect(sessions()[1].intent_hash).toBe(digestToken(intentOf(launched[0].body.uri)));
  });

  it('refuses a changed payload under the same ticket and writes nothing', async () => {
    const op = await issue();
    await activate(op.ticket).expect(201);
    for (const body of [{ platforms: ['bluesky'] }, { platforms: ['x'], reprepare: true }, {}]) {
      const res = await activate(op.ticket, body).expect(409);
      expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
      expect(res.body.uri).toBeUndefined();
    }
    expect(sessions()).toHaveLength(1);

    const [{ id: sessionId }] = sessions();
    const re = await issue(REISSUE);
    await reissue(re.ticket, sessionId).expect(201);
    expect((await reissue(re.ticket, 'other-session').expect(409)).body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    // A reissue ticket cannot deliver an activation.
    expect((await activate(re.ticket).expect(400)).body.code).toBe('CREATION_KEY_MISMATCH');
    expect(sessions()).toHaveLength(2);
  });

  it('reissues the exact original session under its own ticket and replays it without a third attempt', async () => {
    const original = await activate((await issue()).ticket).expect(201);
    const oldIntent = intentOf(original.body.uri);
    const op = await issue(REISSUE);
    control.dropNext = (req) => req.path.endsWith('/social-prep/reissue');
    await expect(reissue(op.ticket, original.body.sessionId)).rejects.toThrow();
    const [, successor] = sessions();
    expect(sessions().map((row) => [row.id, row.kind, row.state])).toEqual([
      [original.body.sessionId, 'initial', 'expired'], [successor.id, 'retry', 'issued'],
    ]);
    expect(identities().filter((row) => row.operation_id === op.operationId))
      .toEqual([expect.objectContaining({ session_id: successor.id, platforms: 'x' })]);

    const replay = await reissue(op.ticket, original.body.sessionId).expect(200);
    expect(replay.body).toMatchObject({ sessionId: successor.id, launchWithheld: true, attempt: { kind: 'retry', state: 'issued' } });
    expect(replay.body.uri).toBeUndefined();
    expect(sessions()).toHaveLength(2);
    await redeem(oldIntent).expect(401);

    // The lost launch is recovered only by another explicit reissue, its own ticket.
    const next = await issue(REISSUE);
    const fresh = await reissue(next.ticket, successor.id).expect(201);
    expect(sessions()).toHaveLength(3);
    await redeem(intentOf(fresh.body.uri)).expect(200);
  });

  it('orders redemption against a keyed reissue: whichever commits first wins, nothing is minted twice', async () => {
    // Redemption first: the admitted reissue becomes a definitive refusal.
    const orchestrator = direct();
    const ownerKey = orchestrator.resolveOwnerKey({ auth: AUTH });
    const original = await activate((await issue()).ticket).expect(201);
    const op = await issue(REISSUE);
    const admitted = orchestrator.admit({
      ticket: op.ticket, ownerKey, operationType: REISSUE, scope,
      input: { request: { sessionId: original.body.sessionId }, launch: { intentHash: 'c'.repeat(64), expiresAt: '2099-01-01 00:00:00' } },
      context: { auth: AUTH },
    });
    expect(admitted.disposition).toBe('admitted');
    await redeem(intentOf(original.body.uri)).expect(200);
    expect(orchestrator.complete(admitted.admission)).toMatchObject({ disposition: 'rejected', outcomeCode: 'ATTEMPT_NOT_REISSUABLE' });
    const replay = await reissue(op.ticket, original.body.sessionId).expect(422);
    expect(replay.body).toMatchObject({ ok: false, code: 'CREATION_REJECTED', error: { code: 'attempt_not_reissuable' } });
    expect(sessions().map((row) => row.state)).toEqual(['redeemed']);
    expect(identities().filter((row) => row.operation_id === op.operationId)).toEqual([]);

    // Reissue first: the replaced intent can no longer be redeemed.
    db.prepare("UPDATE social_prep_sessions SET attempt_deadline_at = '2000-01-01 00:00:00'").run();
    const second = await activate((await issue()).ticket).expect(201);
    const op2 = await issue(REISSUE);
    const reissued = await reissue(op2.ticket, second.body.sessionId).expect(201);
    await redeem(intentOf(second.body.uri)).expect(401);
    await redeem(intentOf(reissued.body.uri)).expect(200);
  });

  it('replays expired, redeemed and superseded attempts as themselves without a successor', async () => {
    const op = await issue();
    const first = await activate(op.ticket).expect(201);
    const replayState = async () => {
      const res = await activate(op.ticket).expect(200);
      expect(res.body.sessionId).toBe(first.body.sessionId);
      expect(res.body.uri).toBeUndefined();
      return res.body.attempt.state;
    };

    db.prepare("UPDATE social_prep_sessions SET expires_at = '2000-01-01 00:00:00' WHERE id = ?").run(first.body.sessionId);
    expect(await replayState()).toBe('expired');
    await redeem(intentOf(first.body.uri)).expect(401);
    db.prepare("UPDATE social_prep_sessions SET expires_at = '2099-01-01 00:00:00' WHERE id = ?").run(first.body.sessionId);

    await redeem(intentOf(first.body.uri)).expect(200);
    expect(await replayState()).toBe('redeemed');
    // Single use: a redeemed intent is never redeemable again, replay or not.
    await redeem(intentOf(first.body.uri)).expect(401);

    db.prepare("UPDATE social_prep_sessions SET attempt_deadline_at = '2000-01-01 00:00:00' WHERE id = ?").run(first.body.sessionId);
    await activate((await issue()).ticket).expect(201);
    expect(await replayState()).toBe('superseded');
    expect(sessions()).toHaveLength(2);
    expect(identities()).toHaveLength(2);
  });

  it('starts an intentional new attempt only under a new ticket', async () => {
    const op = await issue();
    const first = await activate(op.ticket).expect(201);
    // While the first is live, a new ticket is a definitive refusal.
    const busy = await issue();
    const refused = await activate(busy.ticket).expect(422);
    expect(refused.body).toMatchObject({ error: { code: 'attempt_in_progress' }, creation: { outcomeCode: 'ATTEMPT_IN_PROGRESS' } });

    db.prepare("UPDATE social_prep_sessions SET expires_at = '2000-01-01 00:00:00' WHERE id = ?").run(first.body.sessionId);
    const next = await issue();
    const second = await activate(next.ticket).expect(201);
    expect(second.body.sessionId).not.toBe(first.body.sessionId);
    expect(second.body.attempt).toMatchObject({ kind: 'retry', state: 'issued' });
    expect(intentOf(second.body.uri)).not.toBe(intentOf(first.body.uri));
    expect(identities().map((row) => row.operation_id)).toEqual([op.operationId, next.operationId]);
  });

  it('rolls an execution failure back completely and completes the same ticket on retry', async () => {
    const op = await issue();
    const before = platformRows();
    injectFailure('fail_identity', 'BEFORE INSERT ON social_prep_creation_operations');
    const failed = await activate(op.ticket).expect(500);
    expect(failed.body).toMatchObject({ code: 'CREATION_NOT_COMMITTED' });
    expect(failed.body.uri).toBeUndefined();
    expect(sessions()).toEqual([]);
    expect(db.prepare('SELECT COUNT(*) FROM social_prep_session_assets').pluck().get()).toBe(0);
    expect(platformRows()).toEqual(before);
    expect(opRow(op.operationId).state).toBe('accepted');
    db.exec('DROP TRIGGER temp.fail_identity');

    const retried = await activate(op.ticket).expect(201);
    expect(retried.body.uri).toBeDefined();
    expect(sessions()).toHaveLength(1);
    expect(opRow(op.operationId).state).toBe('committed');
  });

  it('records domain refusals definitively and refuses malformed input before admission', async () => {
    const malformed = await issue();
    const invalid = await activate(malformed.ticket, { platforms: 'x' }).expect(400);
    expect(invalid.body).toMatchObject({ code: 'CREATION_INPUT_INVALID', error: { code: 'validation_failed', issues: [{ code: 'invalid_platforms', severity: 'blocking' }] } });
    expect(opRow(malformed.operationId).state).toBe('issued');

    db.prepare('UPDATE releases SET published_date = NULL WHERE id = ?').run(releaseId);
    const unpublished = await activate(malformed.ticket).expect(422);
    expect(unpublished.body).toMatchObject({
      creation: { outcomeCode: 'VALIDATION_FAILED' },
      error: { code: 'validation_failed', issues: [{ code: 'release_not_published', severity: 'blocking' }] },
    });
    expect(unpublished.body.error.message).toBe('Social Preparation validation failed');
    const replayed = await activate(malformed.ticket).expect(422);
    expect(replayed.headers['idempotency-replayed']).toBe('true');
    expect(replayed.body.error.code).toBe('validation_failed');
    expect(sessions()).toEqual([]);

    db.prepare("UPDATE releases SET published_date = '2026-08-01' WHERE id = ?").run(releaseId);
    app.locals.socialPrepSettingsService.setEnabled(false);
    const disabled = await issue();
    // The route keeps the service's own refusal wording.
    expect((await activate(disabled.ticket).expect(422)).body.error)
      .toEqual({ code: 'social_prep_disabled', message: 'Social Preparation social prep disabled' });
    expect(sessions()).toEqual([]);
    expect(identities()).toEqual([]);
  });

  it('never exposes launch secrets through status, recovery or listing', async () => {
    const op = await issue();
    const res = await activate(op.ticket).expect(201);
    const intent = intentOf(res.body.uri);
    const [session] = sessions();
    await redeem(intent).expect(200);
    const mediaHash = db.prepare('SELECT media_token_hash FROM social_prep_sessions WHERE id = ?').pluck().get(session.id);

    const status = await agent.get('/creation-operations/status').set('Idempotency-Key', op.ticket).expect(200);
    expect(status.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available', result: { sessionId: session.id, state: 'redeemed' } } });
    const recovered = await agent.post('/creation-operations/recover').set('X-CSRF-Token', csrf)
      .send({ operationType: ACTIVATE, scope, operationId: op.operationId }).expect(200);
    expect(recovered.body.creation.recoveryTicket).toBeUndefined();
    const listed = await agent.get('/creation-operations').query({ operationType: ACTIVATE, scope }).expect(200);
    expect(listed.body.creation.operations).toHaveLength(1);
    const page = await agent.get('/creation-operations/recovery').query({ operationType: ACTIVATE, scope }).expect(200);

    for (const text of [JSON.stringify(status.body), JSON.stringify(recovered.body), JSON.stringify(listed.body), page.text, durableText()]) {
      expect(text).not.toContain(intent);
      expect(text).not.toContain(session.intent_hash);
      expect(text).not.toContain(mediaHash);
      expect(text).not.toContain('creatorcrate-social://');
    }
  });
});
