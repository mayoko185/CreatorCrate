// ID-07.2a — Release signature creation through the shared idempotent
// creation foundation: real application construction (authentication, CSRF,
// the production signature adapter registered by createApp), the real route
// POST /settings/release-signatures (JSON, as Manage Signatures submits),
// disposable SQLite databases, and the persisted catalogue, identity rows and
// receipts inspected directly (never only the responses).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import { RELEASE_SIGNATURES_KEY } from '../src/services/release-signature-settings-service.js';
import {
  RELEASE_SIGNATURE_CREATE_OPERATION as TYPE,
  RELEASE_SIGNATURE_CREATION_SCOPE as SCOPE,
} from '../src/services/release-signature-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '7'.repeat(64);
const T0 = 1_800_000_000_000;
const SIGNATURES_URL = '/settings/release-signatures';
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

// A test-only seam mounted by createApp after body parsing: it can drop the
// response of one chosen request after the route has run (lost response).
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

describe('ID-07.2a Release signature creation (keyed POST /settings/release-signatures)', () => {
  let tmpDir;
  let db;
  let control;
  let app;
  let agent;
  let csrf;
  let existingId;

  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const catalogue = () => JSON.parse(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(RELEASE_SIGNATURES_KEY));
  const graph = () => ({
    catalogue: catalogue(),
    identities: db.prepare('SELECT id, signature_id, operation_id FROM release_signature_creation_operations ORDER BY id').all(),
  });

  async function issue({ operationType = TYPE, scope = SCOPE } = {}) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const post = (ticket, body = { name: 'Thanks', body: 'Thanks for reading!' }) => {
    let req = agent.post(SIGNATURES_URL).set('X-CSRF-Token', csrf).set('Accept', 'application/json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.send(body);
  };
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-07.2a injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072a-http-'));
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    db = openDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    control = { dropNext: null };
    app = createApp({ appName: 'CreatorCrate', db }, {
      appDataRoot,
      authConfig: AUTH_CONFIG,
      authState: { csrfPepper: PEPPER },
      creationOperationNow: () => T0,
      creationOperationIntegrationRouter: responseDropper(control),
    });
    ({ agent, csrfToken: csrf } = await authenticate(app));
    // An existing signature and a default, so ordering and default are observable.
    const seeded = app.locals.releaseSignatureSettingsService.add({ name: 'Existing', body: 'Old' });
    existingId = seeded.entries[0].id;
    app.locals.releaseSignatureSettingsService.setDefault(existingId);
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues an optional-key operation for the signature catalogue scope only', async () => {
    const op = await issue();
    expect(op).toMatchObject({ operationType: TYPE, scope: SCOPE, keyEnforcement: 'optional' });
    for (const scope of ['release-signature', 'releases', 'release-signatures:1']) {
      const bad = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope });
      expect(bad.status, scope).toBe(400);
    }
  });

  it('first creation appends the signature and commits its identity and receipt; a replay writes nothing', async () => {
    const before = graph();
    const op = await issue();
    const first = await post(op.ticket);
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    expect(first.headers['idempotency-replayed']).toBeUndefined();
    const id = first.body.signature.id;
    expect(id).toMatch(UUID);
    expect(first.body).toMatchObject({
      status: 'ok',
      version: 1,
      defaultId: existingId,
      entries: [{ id: existingId, name: 'Existing', body: 'Old' }, { id, name: 'Thanks', body: 'Thanks for reading!' }],
      signature: { id, name: 'Thanks', body: 'Thanks for reading!' },
      creation: { disposition: 'committed', replayed: false, operationId: op.operationId, result: { state: 'available' } },
    });
    const afterFirst = graph();
    expect(afterFirst.catalogue).toEqual({ ...before.catalogue, entries: [...before.catalogue.entries, { id, name: 'Thanks', body: 'Thanks for reading!' }] });
    expect(afterFirst.identities).toEqual([{ id: expect.any(Number), signature_id: id, operation_id: op.operationId }]);
    const receipt = opRow(op.operationId);
    expect(receipt).toMatchObject({ state: 'committed', operation_type: TYPE, target_scope: SCOPE });
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'release_signature', id: afterFirst.identities[0].id, key: op.operationId }]);

    const replay = await post(op.ticket);
    expect(replay.status).toBe(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body).toMatchObject({
      signature: { id }, entries: afterFirst.catalogue.entries,
      creation: { disposition: 'committed', replayed: true, operationId: op.operationId },
    });
    expect(graph()).toEqual(afterFirst);
    expect(opRow(op.operationId)).toEqual(receipt);
  });

  it('lost response: the same-ticket retry returns the one signature; status confirms it without writing', async () => {
    const op = await issue();
    control.dropNext = (req) => req.path === SIGNATURES_URL;
    await expect(post(op.ticket)).rejects.toThrow();
    const created = graph();
    expect(created.catalogue.entries).toHaveLength(2);
    const checked = await status(op.ticket).expect(200);
    expect(checked.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    const retry = await post(op.ticket).expect(200);
    expect(retry.headers['idempotency-replayed']).toBe('true');
    expect(retry.body.signature.id).toBe(created.catalogue.entries[1].id);
    expect(graph()).toEqual(created);
  });

  it('a changed payload under the original ticket is refused, creating nothing', async () => {
    const op = await issue();
    await post(op.ticket, { name: 'Sig', body: 'Body' }).expect(201);
    const created = graph();
    for (const body of [{ name: 'Other', body: 'Body' }, { name: 'Sig', body: 'Body ' }, { name: ' Sig', body: 'Body' }]) {
      const res = await post(op.ticket, body);
      expect(res.status, JSON.stringify(body)).toBe(409);
      expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    }
    expect(graph()).toEqual(created);

    // Bound by an earlier attempt that rolled back: a changed retry mismatches.
    const fresh = await issue();
    injectFailure('fail_identity', 'BEFORE INSERT ON release_signature_creation_operations');
    await post(fresh.ticket, { name: 'Bound', body: '' }).expect(500);
    removeFailure('fail_identity');
    expect((await post(fresh.ticket, { name: 'Changed', body: '' })).body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    expect(graph()).toEqual(created);
    expect(opRow(fresh.operationId).state).toBe('accepted');
  });

  it('separate intentional submissions with identical content create independent signatures', async () => {
    const a = await issue();
    const b = await issue();
    const first = await post(a.ticket, { name: 'Same', body: 'Same body' }).expect(201);
    const second = await post(b.ticket, { name: 'Same', body: 'Same body' }).expect(201);
    expect(first.body.signature.id).not.toBe(second.body.signature.id);
    const { catalogue: stored, identities } = graph();
    expect(stored.entries.map((entry) => entry.id)).toEqual([existingId, first.body.signature.id, second.body.signature.id]);
    expect(identities.map((row) => row.operation_id)).toEqual([a.operationId, b.operationId]);
  });

  it('catalogue, identity and receipt are atomic: any failing write rolls back everything', async () => {
    const initial = graph();
    for (const [name, on] of [
      ['fail_catalogue', `BEFORE UPDATE ON app_meta WHEN NEW.key = '${RELEASE_SIGNATURES_KEY}'`],
      ['fail_identity', 'BEFORE INSERT ON release_signature_creation_operations'],
      ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
    ]) {
      const current = graph();
      const op = await issue();
      injectFailure(name, on);
      const res = await post(op.ticket, { name: `Retry ${name}`, body: '' });
      expect(res.status, name).toBe(500);
      expect(res.body.code).toBe('CREATION_NOT_COMMITTED');
      expect(graph(), name).toEqual(current);
      expect(opRow(op.operationId).state, name).toBe('accepted');
      removeFailure(name);
      const retried = await post(op.ticket, { name: `Retry ${name}`, body: '' }).expect(201);
      expect(graph().catalogue.entries.at(-1)).toEqual({ id: retried.body.signature.id, name: `Retry ${name}`, body: '' });
    }
    expect(graph().catalogue.entries).toHaveLength(initial.catalogue.entries.length + 3);
    expect(graph().identities).toHaveLength(3);
  });

  it('domain validation is a rejected receipt; malformed input admits nothing', async () => {
    const before = graph();
    const op = await issue();
    const blank = await post(op.ticket, { name: '   ', body: 'x' });
    expect(blank.status).toBe(422);
    expect(blank.body).toMatchObject({
      code: 'CREATION_REJECTED', errors: { name: 'Name must be 1 to 100 characters.' },
      creation: { disposition: 'rejected', outcomeCode: 'SIGNATURE_INVALID' },
    });
    expect(opRow(op.operationId).state).toBe('rejected');
    expect((await post(op.ticket, { name: '   ', body: 'x' })).body.creation).toMatchObject({ disposition: 'rejected', replayed: true });

    for (const body of [{ name: 'A' }, { name: 'A', body: 'B', id: 'forged' }, { name: ['A'], body: 'B' }, { name: 'A', body: 7 }]) {
      const unused = await issue();
      const res = await post(unused.ticket, body);
      expect(res.status, JSON.stringify(body)).toBe(400);
      expect(res.body.code).toBe('CREATION_INPUT_INVALID');
      expect(res.body.errors).toBeTruthy();
      expect(opRow(unused.operationId).state).toBe('issued');
    }
    expect(graph()).toEqual(before);
  });

  it('a deleted signature is reported deleted on replay and is never recreated', async () => {
    const op = await issue();
    const first = await post(op.ticket).expect(201);
    const id = first.body.signature.id;
    await agent.delete(`${SIGNATURES_URL}/${id}`).set('X-CSRF-Token', csrf).expect(200);
    const afterDelete = graph();
    expect(afterDelete.catalogue.entries.map((entry) => entry.id)).toEqual([existingId]);
    const replay = await post(op.ticket).expect(200);
    expect(replay.body).toMatchObject({
      entries: afterDelete.catalogue.entries,
      creation: { disposition: 'committed', replayed: true, result: { state: 'deleted' } },
    });
    expect(replay.body.signature).toBeUndefined();
    expect((await status(op.ticket).expect(200)).body.creation.result).toMatchObject({ state: 'deleted' });
    expect(graph()).toEqual(afterDelete);
  });

  it('an edited signature stays the original result; unkeyed requests keep the existing answer', async () => {
    const op = await issue();
    const id = (await post(op.ticket).expect(201)).body.signature.id;
    await agent.patch(`${SIGNATURES_URL}/${id}`).set('X-CSRF-Token', csrf).send({ name: 'Renamed', body: 'New' }).expect(200);
    const replay = await post(op.ticket).expect(200);
    expect(replay.body.signature).toEqual({ id, name: 'Renamed', body: 'New' });

    const unkeyed = await post(null, { name: 'Plain', body: '' }).expect(200);
    expect(Object.keys(unkeyed.body).sort()).toEqual(['defaultId', 'entries', 'version']);
    expect(unkeyed.body.entries.at(-1)).toMatchObject({ name: 'Plain', body: '' });
    expect(graph().identities).toHaveLength(1);
  });
});
