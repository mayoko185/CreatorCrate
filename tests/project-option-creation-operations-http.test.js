// ID-07.2d — Project Status and Project Type option creation through the
// shared idempotent creation foundation: real application construction
// (authentication, CSRF, the production adapter registered by createApp), the
// real route POST /settings/defaults/project-options/:catalogue/add (form
// encoded, as the scripted Add row submits), disposable SQLite databases,
// and the persisted catalogues, identity rows and receipts inspected directly
// (never only the responses).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import {
  PROJECT_STATUS_CATALOGUE_KEY,
  PROJECT_TYPE_CATALOGUE_KEY,
} from '../src/services/project-option-catalogue-service.js';
import {
  PROJECT_OPTION_CREATE_OPERATION as TYPE,
  projectOptionCreationScope,
} from '../src/services/project-option-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '7'.repeat(64);
const T0 = 1_800_000_000_000;

const CATALOGUES = [
  ['status', 'status', PROJECT_STATUS_CATALOGUE_KEY],
  ['project-type', 'projectType', PROJECT_TYPE_CATALOGUE_KEY],
];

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

describe('ID-07.2d Project option creation (keyed POST /settings/defaults/project-options/:catalogue/add)', () => {
  let tmpDir;
  let db;
  let control;
  let app;
  let agent;
  let csrf;

  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const catalogue = (key) => JSON.parse(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(key));
  const graph = () => ({
    status: catalogue(PROJECT_STATUS_CATALOGUE_KEY),
    projectType: catalogue(PROJECT_TYPE_CATALOGUE_KEY),
    identities: db.prepare('SELECT id, catalogue, option_value, operation_id FROM project_option_creation_operations ORDER BY id').all(),
  });
  const addedLogs = () => db.prepare("SELECT COUNT(*) FROM application_logs WHERE event = 'settings.project_option.added'").pluck().get();

  async function issue(scope) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const addUrl = (routeId) => `/settings/defaults/project-options/${routeId}/add`;
  const post = (routeId, ticket, body = { name: 'Client Work', color: '#12ab34' }) => {
    let req = agent.post(addUrl(routeId)).set('Accept', 'application/json').type('form');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.send({ ...body, _csrf: csrf });
  };
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-07.2d injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072d-http-'));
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
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues a required-key operation for the two catalogue scopes only', async () => {
    for (const [routeId] of CATALOGUES) {
      const op = await issue(projectOptionCreationScope(routeId));
      expect(op).toMatchObject({ operationType: TYPE, scope: `project-options:${routeId}`, keyEnforcement: 'required' });
    }
    for (const scope of ['project-options', 'project-options:projectType', 'project-options:', 'status', 'project-options:status:1']) {
      const bad = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope });
      expect(bad.status, scope).toBe(400);
    }
  });

  it.each(CATALOGUES)('%s: first creation appends the option, identity and receipt; a replay writes nothing', async (routeId, kind, key) => {
    const before = graph();
    const op = await issue(projectOptionCreationScope(routeId));
    const first = await post(routeId, op.ticket);
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    expect(first.headers['idempotency-replayed']).toBeUndefined();
    const option = { value: 'client-work', label: 'Client Work', color: '#12AB34' };
    expect(first.body).toMatchObject({
      status: 'ok',
      created: option,
      creation: { disposition: 'committed', replayed: false, operationId: op.operationId, result: { state: 'available', result: option } },
    });
    // The refreshed editor region, as the native success renders it.
    expect(first.body.html).toContain(`data-settings-project-option-editor="${routeId}"`);
    expect(first.body.html).toContain('data-project-option-feedback-code="SUCCESS"');
    expect(first.body.html).toContain('data-project-option-value="client-work"');
    expect(first.body.html).toContain(`data-project-option-creation-scope="project-options:${routeId}"`);

    const afterFirst = graph();
    expect(afterFirst[kind]).toEqual({ ...before[kind], entries: [...before[kind].entries, option] });
    const other = kind === 'status' ? 'projectType' : 'status';
    expect(afterFirst[other]).toEqual(before[other]);
    expect(afterFirst.identities).toEqual([{ id: expect.any(Number), catalogue: kind, option_value: 'client-work', operation_id: op.operationId }]);
    const receipt = opRow(op.operationId);
    expect(receipt).toMatchObject({ state: 'committed', operation_type: TYPE, target_scope: `project-options:${routeId}` });
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'project_option', id: afterFirst.identities[0].id, key: op.operationId }]);
    expect(addedLogs()).toBe(1);
    expect(catalogue(key).entries.at(-1)).toEqual(option);

    const replay = await post(routeId, op.ticket);
    expect(replay.status).toBe(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body).toMatchObject({
      created: option,
      creation: { disposition: 'committed', replayed: true, operationId: op.operationId },
    });
    expect(replay.body.html).toContain('data-project-option-feedback-code="SUCCESS"');
    expect(graph()).toEqual(afterFirst);
    expect(opRow(op.operationId)).toEqual(receipt);
    expect(addedLogs()).toBe(1);
  });

  // ID-07-F1a (F3): a valid name whose transliterated value is long (60 x
  // 'Щ' gives a 239-character value; the longest name, 100 x 'Щ', gives 399)
  // is added with a key exactly as without one.
  it.each(CATALOGUES)('%s: a valid name with a long transliterated value is created and replayed', async (routeId, kind) => {
    for (const name of ['Щ'.repeat(60), 'Щ'.repeat(100)]) {
      const op = await issue(projectOptionCreationScope(routeId));
      const first = await post(routeId, op.ticket, { name, color: '#12ab34' });
      expect(first.status, JSON.stringify(first.body)).toBe(201);
      const value = first.body.created.value;
      expect(value.length).toBe(name.length === 60 ? 239 : 399);
      expect(first.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available', result: { value } } });
      expect(graph()[kind].entries.at(-1)).toMatchObject({ value, label: name });
      expect(graph().identities.at(-1)).toMatchObject({ catalogue: kind, option_value: value, operation_id: op.operationId });
      const replay = await post(routeId, op.ticket, { name, color: '#12ab34' }).expect(200);
      expect(replay.body.creation).toMatchObject({ disposition: 'committed', replayed: true, result: { state: 'available', result: { value } } });
    }
  });

  it.each(CATALOGUES)('%s: lost response — status confirms it and the same-ticket retry returns the one option', async (routeId, kind) => {
    const op = await issue(projectOptionCreationScope(routeId));
    control.dropNext = (req) => req.path === addUrl(routeId);
    await expect(post(routeId, op.ticket)).rejects.toThrow();
    const created = graph();
    expect(created[kind].entries.at(-1).value).toBe('client-work');
    const checked = await status(op.ticket).expect(200);
    expect(checked.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available', result: { value: 'client-work' } } });
    const retry = await post(routeId, op.ticket).expect(200);
    expect(retry.headers['idempotency-replayed']).toBe('true');
    // A replay is never the duplicate-name conflict the name now meets.
    expect(retry.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    expect(retry.body.errors).toBeUndefined();
    expect(graph()).toEqual(created);
    expect(addedLogs()).toBe(1);
  });

  it('a changed payload under the original ticket is refused, creating nothing', async () => {
    const op = await issue(projectOptionCreationScope('status'));
    await post('status', op.ticket, { name: 'Sig', color: '#abcdef' }).expect(201);
    const created = graph();
    for (const body of [
      { name: 'Other', color: '#abcdef' },
      { name: 'Sig', color: '#abcdee' },
      { name: 'Sig ', color: '#abcdef' },
      // Equal after the catalogue's color normalization, but not the same submission.
      { name: 'Sig', color: '#ABCDEF' },
    ]) {
      const res = await post('status', op.ticket, body);
      expect(res.status, JSON.stringify(body)).toBe(409);
      expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    }
    // The other catalogue's route with the original ticket is refused too.
    expect((await post('project-type', op.ticket, { name: 'Sig', color: '#abcdef' })).status).not.toBe(201);
    expect(graph()).toEqual(created);

    // Bound by an earlier attempt that rolled back: a changed retry mismatches.
    const fresh = await issue(projectOptionCreationScope('status'));
    injectFailure('fail_identity', 'BEFORE INSERT ON project_option_creation_operations');
    await post('status', fresh.ticket, { name: 'Bound', color: '#123456' }).expect(500);
    removeFailure('fail_identity');
    expect((await post('status', fresh.ticket, { name: 'Changed', color: '#123456' })).body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    expect(graph()).toEqual(created);
    expect(opRow(fresh.operationId).state).toBe('accepted');
  });

  it('malformed input is refused before admission and writes nothing', async () => {
    const before = graph();
    for (const body of [{ name: 'X' }, { name: 'X', color: '#123456', value: 'forged' }, { name: ['A', 'B'], color: '#123456' }]) {
      const op = await issue(projectOptionCreationScope('status'));
      const res = await post('status', op.ticket, body);
      expect(res.status, JSON.stringify(body)).toBe(400);
      expect(res.body.creation.disposition).toBe('input-invalid');
    }
    expect(graph()).toEqual(before);
  });

  it.each(CATALOGUES)('%s: a genuine duplicate name is a definitive rejected receipt with the existing field message', async (routeId, kind) => {
    const existing = await issue(projectOptionCreationScope(routeId));
    await post(routeId, existing.ticket, { name: 'Needs Review', color: '#123456' }).expect(201);
    const before = graph();
    for (const [name, message] of [
      ['Needs Review', 'An option with value "needs-review" already exists.'],
      [' needs  review ', 'An option with value "needs-review" already exists.'],
    ]) {
      const op = await issue(projectOptionCreationScope(routeId));
      const conflict = await post(routeId, op.ticket, { name, color: '#654321' });
      expect(conflict.status).toBe(422);
      expect(conflict.body).toMatchObject({
        code: 'CREATION_REJECTED',
        errors: { name: message },
        creation: { disposition: 'rejected', outcomeCode: 'OPTION_NAME_TAKEN' },
      });
      // The existing validation region, with the draft name kept.
      expect(conflict.body.html).toContain('data-project-option-feedback-code="VALIDATION_ERROR"');
      expect(conflict.body.html).toContain(message.replaceAll('"', '&quot;'));
      expect(conflict.body.html).toContain(`value="${name}"`);
      expect(opRow(op.operationId).state).toBe('rejected');
      const again = await post(routeId, op.ticket, { name, color: '#654321' });
      expect(again.body.creation).toMatchObject({ disposition: 'rejected', replayed: true, outcomeCode: 'OPTION_NAME_TAKEN' });
    }
    const reserved = await issue(projectOptionCreationScope(routeId));
    const invalid = await post(routeId, reserved.ticket, { name: 'all', color: '#123456' });
    expect(invalid.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'OPTION_INVALID' });
    expect(graph()).toEqual(before);
    expect(graph()[kind].entries.filter((entry) => entry.value === 'needs-review')).toHaveLength(1);
  });

  it('catalogue, identity and receipt are atomic: any failing write rolls back everything; the same ticket then commits once', async () => {
    for (const [name, on] of [
      ['fail_catalogue', `BEFORE UPDATE ON app_meta WHEN NEW.key = '${PROJECT_STATUS_CATALOGUE_KEY}'`],
      ['fail_identity', 'BEFORE INSERT ON project_option_creation_operations'],
      ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
    ]) {
      const current = graph();
      const op = await issue(projectOptionCreationScope('status'));
      injectFailure(name, on);
      const body = { name: `Retry ${name.replace('_', ' ')}`, color: '#123456' };
      const res = await post('status', op.ticket, body);
      expect(res.status, name).toBe(500);
      expect(graph(), name).toEqual(current);
      expect(opRow(op.operationId).state, name).toBe('accepted');
      removeFailure(name);
      const retry = await post('status', op.ticket, body);
      expect(retry.status, name).toBe(201);
      const after = graph();
      expect(after.status.entries).toHaveLength(current.status.entries.length + 1);
      expect(after.identities).toHaveLength(current.identities.length + 1);
      expect(opRow(op.operationId).state).toBe('committed');
    }
  });

  it.each(CATALOGUES)('%s: replay after deletion and name reuse reports the original deleted, never the new option', async (routeId) => {
    const op = await issue(projectOptionCreationScope(routeId));
    await post(routeId, op.ticket, { name: 'Reused', color: '#123456' }).expect(201);

    const deleted = await agent.post(`/settings/defaults/project-options/${routeId}/reused/delete`)
      .type('form').send({ _csrf: csrf });
    expect(deleted.status).toBe(302);
    const afterDelete = graph();
    expect(afterDelete.identities).toEqual([]);

    const replay = await post(routeId, op.ticket, { name: 'Reused', color: '#123456' });
    expect(replay.status).toBe(200);
    expect(replay.body).toMatchObject({ creation: { disposition: 'committed', replayed: true, result: { state: 'deleted' } } });
    expect(replay.body.created).toBeUndefined();
    expect(replay.body.html).toBeUndefined();
    expect(graph()).toEqual(afterDelete);
    expect((await status(op.ticket).expect(200)).body.creation.result).toMatchObject({ state: 'deleted' });

    // The same name re-added under another operation: still never the original.
    const reuse = await issue(projectOptionCreationScope(routeId));
    await post(routeId, reuse.ticket, { name: 'Reused', color: '#123456' }).expect(201);
    expect((await post(routeId, op.ticket, { name: 'Reused', color: '#123456' }).expect(200)).body.creation.result)
      .toMatchObject({ state: 'deleted' });

    // Deleted again and re-added with a new key: the new operation owns it.
    await agent.post(`/settings/defaults/project-options/${routeId}/reused/delete`).type('form').send({ _csrf: csrf }).expect(302);
    const second = await issue(projectOptionCreationScope(routeId));
    const reAdded = await post(routeId, second.ticket, { name: 'Reused', color: '#654321' }).expect(201);
    expect(reAdded.body.created).toEqual({ value: 'reused', label: 'Reused', color: '#654321' });
    expect((await post(routeId, op.ticket, { name: 'Reused', color: '#123456' }).expect(200)).body.creation.result)
      .toMatchObject({ state: 'deleted' });
    expect((await status(second.ticket).expect(200)).body.creation.result).toMatchObject({ state: 'available' });
  });

  it('a replaced option (deleted with Project reassignment) resolves as deleted; color and order edits keep it', async () => {
    const op = await issue(projectOptionCreationScope('status'));
    await post('status', op.ticket, { name: 'Replaced', color: '#123456' }).expect(201);
    await agent.post('/settings/defaults/project-options/status/replaced/color')
      .type('form').send({ color: '#abcdef', _csrf: csrf }).expect(302);
    const values = catalogue(PROJECT_STATUS_CATALOGUE_KEY).entries.map((entry) => entry.value);
    await agent.post('/settings/defaults/project-options/status/reorder')
      .type('form').send({ orderedValues: [...values].reverse(), _csrf: csrf }).expect(302);
    expect((await status(op.ticket).expect(200)).body.creation.result)
      .toMatchObject({ state: 'available', result: { value: 'replaced', color: '#ABCDEF' } });

    db.prepare("INSERT INTO projects (title, slug, status, project_type) VALUES ('P', 'p', 'replaced', 'images')").run();
    const replacement = values.find((value) => value !== 'replaced' && value !== 'archived');
    await agent.post('/settings/defaults/project-options/status/replaced/delete')
      .type('form').send({ replacement, _csrf: csrf }).expect(302);
    expect(db.prepare("SELECT status FROM projects WHERE slug = 'p'").pluck().get()).toBe(replacement);
    expect((await post('status', op.ticket, { name: 'Replaced', color: '#123456' }).expect(200)).body.creation.result)
      .toMatchObject({ state: 'deleted' });
  });

  it.each(CATALOGUES)('%s: an unkeyed Add is answered 428 and writes nothing', async (routeId) => {
    const before = graph();
    const operationsBefore = db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n;
    for (const accept of ['text/html', 'application/json']) {
      const res = await agent.post(addUrl(routeId)).set('Accept', accept).type('form')
        .send({ name: 'Plain', color: '#123456', _csrf: csrf });
      expect(res.status, accept).toBe(428);
      expect(res.body).toMatchObject({ code: 'CREATION_KEY_REQUIRED', creation: { disposition: 'key-required' } });
      expect(res.body.html).toBeUndefined();
    }
    expect(graph()).toEqual(before);
    expect(db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n).toBe(operationsBefore);
    expect(addedLogs()).toBe(0);
  });
});
