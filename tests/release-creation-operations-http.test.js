// ID-06.1 — standard Release creation through the shared idempotent creation
// foundation: real application construction (authentication, CSRF, the
// production Release adapter registered by createApp), the real route
// POST /releases, disposable SQLite databases, and the persisted graph
// inspected directly (never only the responses).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import { RELEASE_CREATE_OPERATION as TYPE, RELEASE_CREATE_SCOPE as SCOPE } from '../src/services/release-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '6'.repeat(64);
const T0 = 1_800_000_000_000;

function insertProject(db, title, { archived = false } = {}) {
  const id = Number(db.prepare(
    `INSERT INTO projects (title, slug, description, notes, status, patreon_url, project_type)
     VALUES (?, ?, '', '', 'tbd', NULL, 'images')`,
  ).run(title, title.toLowerCase().replace(/\s+/g, '-')).lastInsertRowid);
  if (archived) archiveProject(db, id);
  return id;
}

function archiveProject(db, id) {
  db.prepare("UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = ?").run(id);
}

// A test-only seam mounted by createApp before the domain routes: it can drop
// the response of one chosen request after the route has run (lost response).
function responseDropper(control) {
  const router = express.Router();
  router.use((req, res, next) => {
    if (control.dropNext && req.method === 'POST' && control.dropNext(req)) {
      control.dropNext = null;
      const destroy = () => { req.socket.destroy(); return res; };
      res.end = destroy;
      res.json = destroy;
      res.send = destroy;
      res.redirect = destroy;
    }
    next();
  });
  return router;
}

describe('ID-06.1 standard Release creation (keyed POST /releases)', () => {
  let tmpDir;
  let db;
  let control;
  let app;
  let agent;
  let csrf;
  let projectId;

  const count = (table, where = '1 = 1', ...args) => db.prepare(`SELECT COUNT(*) AS n FROM ${table} WHERE ${where}`).get(...args).n;
  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const releaseRow = (id) => db.prepare('SELECT * FROM releases WHERE id = ?').get(id);
  const activityCount = () => count('application_logs', "event = 'release.created'");
  const graph = () => ({
    releases: db.prepare(`SELECT id, project_id, title, description, notes, planned_date, planned_time,
      published_date, patreon_url, archived_at FROM releases ORDER BY id`).all(),
    platforms: db.prepare('SELECT release_id, platform, is_selected FROM release_social_platforms ORDER BY release_id, platform').all(),
    identities: db.prepare('SELECT release_id, operation_id FROM release_creation_operations ORDER BY release_id').all(),
  });

  async function issue({ operationType = TYPE, scope = SCOPE } = {}) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const post = (ticket, body, { json = true, token = csrf } = {}) => {
    let req = agent.post('/releases');
    if (json) req = req.set('Accept', 'application/json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.type('form').send({ _csrf: token, ...body });
  };
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const closeOp = (ticket) => agent.post('/creation-operations/close').set('X-CSRF-Token', csrf).set('Idempotency-Key', ticket).send({});
  const recover = (operationId) => agent.post('/creation-operations/recover')
    .set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope: SCOPE, operationId });
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-06.1 injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  // The New Release dialog's submission (release-form-fields.njk).
  const dialogBody = (overrides = {}) => ({
    returnTo: '/releases',
    projectId: String(projectId),
    title: 'Spring Release',
    description: 'Line one\r\nLine two  ',
    notes: '',
    plannedDate: '2031-04-06',
    plannedTime: '09:30',
    selectedPlatformsPresent: '1',
    selectedPlatforms: ['x', 'patreon'],
    patreonUrl: 'https://example.com/r',
    ...overrides,
  });

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id061-http-'));
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(path.join(tmpDir, 'projects'));
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    db = openDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    control = { dropNext: null };
    app = createApp({
      appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview'),
    }, {
      appDataRoot,
      authConfig: AUTH_CONFIG,
      authState: { csrfPepper: PEPPER },
      creationOperationNow: () => T0,
      creationOperationIntegrationRouter: responseDropper(control),
    });
    ({ agent, csrfToken: csrf } = await authenticate(app));
    app.locals.socialPrepSettingsService.setPlatforms(['patreon', 'x', 'bluesky']);
    projectId = insertProject(db, 'Release Host');
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues a required-key operation for the one standard Release scope', async () => {
    const op = await issue();
    expect(op).toMatchObject({ operationType: TYPE, scope: 'releases', keyEnforcement: 'required' });
    expect(count('releases')).toBe(0);
    const bad = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope: `project:${projectId}` });
    expect(bad.status).toBe(400);
  });

  it('first creation commits the Release graph with its receipt; an identical replay writes nothing', async () => {
    const op = await issue();
    const first = await post(op.ticket, dialogBody());
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    expect(first.headers['cache-control']).toBe('no-store');
    expect(first.headers['idempotency-replayed']).toBeUndefined();
    const id = first.body.release.id;
    expect(first.body).toMatchObject({
      status: 'ok',
      message: 'Release “Spring Release” created.',
      release: { id, projectId, title: 'Spring Release', url: `/releases/${id}` },
      values: { projectId: '', title: '', notes: '', selectedPlatforms: [], patreonUrl: '' },
      creation: {
        disposition: 'committed', replayed: false, operationId: op.operationId,
        result: { state: 'available', location: `/releases/${id}` },
      },
    });
    const afterFirst = graph();
    expect(afterFirst.releases).toEqual([{
      id, project_id: projectId, title: 'Spring Release', description: 'Line one\r\nLine two  ', notes: '',
      planned_date: '2031-04-06', planned_time: '09:30', published_date: null, patreon_url: 'https://example.com/r', archived_at: null,
    }]);
    expect(afterFirst.platforms).toEqual([
      { release_id: id, platform: 'patreon', is_selected: 1 },
      { release_id: id, platform: 'x', is_selected: 1 },
    ]);
    expect(afterFirst.identities).toEqual([{ release_id: id, operation_id: op.operationId }]);
    const receipt = opRow(op.operationId);
    expect(receipt).toMatchObject({ state: 'committed', operation_type: TYPE, target_scope: 'releases' });
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'release', id, key: op.operationId }]);
    expect(activityCount()).toBe(1);

    const replay = await post(op.ticket, dialogBody());
    expect(replay.status).toBe(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body).toMatchObject({
      message: 'Release “Spring Release” was already created.', release: { id },
      creation: { disposition: 'committed', replayed: true, operationId: op.operationId },
    });
    expect(graph()).toEqual(afterFirst);
    expect(opRow(op.operationId)).toEqual(receipt);
    expect(activityCount()).toBe(1);
  });

  it('lost response: the same-ticket retry returns the one Release; status confirms it without writing', async () => {
    const op = await issue();
    control.dropNext = (req) => req.path === '/releases';
    await expect(post(op.ticket, dialogBody())).rejects.toThrow();
    expect(count('releases')).toBe(1);
    const created = graph();
    const checked = await status(op.ticket).expect(200);
    expect(checked.body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    const retry = await post(op.ticket, dialogBody()).expect(200);
    expect(retry.headers['idempotency-replayed']).toBe('true');
    expect(retry.body.release.id).toBe(created.releases[0].id);
    expect(graph()).toEqual(created);
    expect(activityCount()).toBe(1);
  });

  it('a changed payload under the original ticket is refused (before and after commit), creating nothing', async () => {
    // Bound but not committed: the first attempt rolled back.
    const op = await issue();
    injectFailure('fail_release_insert', 'BEFORE INSERT ON releases');
    const failed = await post(op.ticket, dialogBody());
    expect(failed.status).toBe(500);
    expect(failed.body.code).toBe('CREATION_NOT_COMMITTED');
    removeFailure('fail_release_insert');
    expect(opRow(op.operationId).state).toBe('accepted');
    const changedEarly = await post(op.ticket, dialogBody({ title: 'Other title' }));
    expect(changedEarly.status).toBe(409);
    expect(changedEarly.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    expect(count('releases')).toBe(0);

    await post(op.ticket, dialogBody()).expect(201);
    for (const change of [
      { title: 'Spring Release ' }, { projectId: String(insertProject(db, 'Other Host')) }, { plannedTime: '09:31' },
      { selectedPlatforms: ['patreon', 'x'] }, { selectedPlatforms: 'x' }, { selectedPlatformsPresent: undefined },
      { description: 'Line one\nLine two  ' }, { patreonUrl: '' }, { noSetReleaseDate: '1' },
    ]) {
      const res = await post(op.ticket, dialogBody(change));
      expect(res.status, JSON.stringify(change)).toBe(409);
      expect(res.body.creation.disposition).toBe('payload-mismatch');
    }
    expect(count('releases')).toBe(1);
    expect(activityCount()).toBe(1);
  });

  it('documented equivalences replay instead of mismatching; transport and form-state fields are excluded', async () => {
    const op = await issue();
    const first = await post(op.ticket, dialogBody({ noSetReleaseDate: '1', retainedPlannedDate: '2031-04-06', retainedPlannedTime: '09:30' }))
      .expect(201);
    expect(releaseRow(first.body.release.id)).toMatchObject({ planned_date: null, planned_time: null });
    // Stale date/time and retained-schedule values never count while "No set release date" is selected.
    const replay = await post(op.ticket, dialogBody({
      noSetReleaseDate: '1', plannedDate: '', plannedTime: '', retainedPlannedDate: 'x', retainedPlannedTime: 'y', returnTo: '/',
    }));
    expect(replay.status, JSON.stringify(replay.body)).toBe(200);
    expect(replay.body.release.id).toBe(first.body.release.id);
    expect(count('releases')).toBe(1);
  });

  it('a Project archived (or deleted) before execution is a definitive refusal with nothing written', async () => {
    const op = await issue();
    archiveProject(db, projectId);
    const refused = await post(op.ticket, dialogBody());
    expect(refused.status).toBe(422);
    expect(refused.body).toMatchObject({
      status: 'error',
      errors: { projectId: 'Cannot create release for archived project.' },
      creation: { disposition: 'rejected', outcomeCode: 'PROJECT_ARCHIVED', fields: { projectId: 'Cannot create release for archived project.' } },
    });
    expect(graph()).toEqual({ releases: [], platforms: [], identities: [] });
    expect(opRow(op.operationId)).toMatchObject({ state: 'rejected', outcome_code: 'PROJECT_ARCHIVED' });
    // Un-archiving does not re-open the decided operation.
    db.prepare("UPDATE projects SET status = 'tbd', archived_at = NULL WHERE id = ?").run(projectId);
    const replay = await post(op.ticket, dialogBody());
    expect(replay.status).toBe(422);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'PROJECT_ARCHIVED', fields: null, fieldsRetained: false });
    expect(count('releases')).toBe(0);

    const gone = await issue();
    const missing = await post(gone.ticket, dialogBody({ projectId: '987654' }));
    expect(missing.status).toBe(422);
    expect(missing.body.creation.outcomeCode).toBe('PROJECT_NOT_FOUND');
    expect(missing.body.errors).toEqual({ projectId: 'Project not found.' });
    expect(activityCount()).toBe(0);
  });

  it('domain validation is a rejected receipt with the first response field messages; malformed input admits nothing', async () => {
    const op = await issue();
    const refused = await post(op.ticket, dialogBody({ title: '   ', plannedDate: '2031-02-30', selectedPlatforms: ['x', 'mastodon-unknown'] }));
    expect(refused.status).toBe(422);
    expect(refused.body.creation.outcomeCode).toBe('RELEASE_INVALID');
    expect(refused.body.errors).toMatchObject({
      title: 'Title is required.', plannedDate: 'Planned date must be a valid date (YYYY-MM-DD).',
    });
    expect(count('releases')).toBe(0);

    const malformed = await issue();
    const noProject = await post(malformed.ticket, dialogBody({ projectId: '' }));
    expect(noProject.status).toBe(400);
    expect(noProject.body).toMatchObject({ creation: { disposition: 'input-invalid' }, errors: { projectId: 'Project is required.' } });
    const repeated = await post(malformed.ticket, dialogBody({ title: ['a', 'b'] }));
    expect(repeated.status).toBe(400);
    const badPresence = await post(malformed.ticket, dialogBody({ selectedPlatformsPresent: '0' }));
    expect(badPresence.status).toBe(400);
    expect(badPresence.body.errors).toEqual({ selectedPlatforms: 'Invalid platform selection.' });
    // Selected-asset creation is another operation family (ID-06.2): a body
    // of that shape is delivered as that type, which a standard ticket can
    // never verify for.
    const flow = await post(malformed.ticket, dialogBody({ releaseCreateFlow: 'selected-assets', selectedAssetIds: '1' }));
    expect(flow.status).toBe(400);
    expect(flow.body.creation.disposition).toBe('ticket-mismatch');
    expect(opRow(malformed.operationId).state).toBe('issued');
    expect(count('releases')).toBe(0);
  });

  it('preserves scheduling and platform semantics of the existing create path', async () => {
    const create = async (overrides) => {
      const op = await issue();
      const res = await post(op.ticket, dialogBody(overrides));
      expect(res.status, JSON.stringify(res.body)).toBe(201);
      return res.body.release.id;
    };
    // A time without a date is dropped, as validate() always has.
    const timeOnly = await create({ plannedDate: '', plannedTime: '10:15' });
    expect(releaseRow(timeOnly)).toMatchObject({ planned_date: null, planned_time: null });
    const dateOnly = await create({ plannedTime: '' });
    expect(releaseRow(dateOnly)).toMatchObject({ planned_date: '2031-04-06', planned_time: null });
    // A published date is never applied on creation.
    const unpublished = await create({ publishedDate: '2031-04-06' });
    expect(releaseRow(unpublished).published_date).toBeNull();
    // Omitted selection ignores any platform values; explicit empty selects none.
    const omitted = await create({ selectedPlatformsPresent: undefined, selectedPlatforms: ['not-configured'] });
    const empty = await create({ selectedPlatforms: undefined });
    const platformRows = (id) => db.prepare('SELECT platform FROM release_social_platforms WHERE release_id = ? AND is_selected = 1').pluck().all(id);
    expect(platformRows(omitted)).toEqual([]);
    expect(platformRows(empty)).toEqual([]);
    // Omitted and explicitly empty are distinct identities.
    const op = await issue();
    await post(op.ticket, dialogBody({ selectedPlatforms: undefined })).expect(201);
    const asOmitted = await post(op.ticket, dialogBody({ selectedPlatformsPresent: undefined, selectedPlatforms: undefined }));
    expect(asOmitted.status).toBe(409);
    // A duplicate platform is still refused by the domain.
    const dup = await issue();
    const duplicate = await post(dup.ticket, dialogBody({ selectedPlatforms: ['x', 'x'] }));
    expect(duplicate.status).toBe(422);
    expect(duplicate.body.errors).toEqual({ selectedPlatforms: 'Select valid configured platforms.' });
  });

  it('graph and receipt are atomic: a failure at any write rolls back everything and stays retryable', async () => {
    for (const [name, on] of [
      ['fail_platform', 'BEFORE INSERT ON release_social_platforms'],
      ['fail_identity', 'BEFORE INSERT ON release_creation_operations'],
      ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
    ]) {
      const op = await issue();
      injectFailure(name, on);
      const res = await post(op.ticket, dialogBody());
      expect(res.status, name).toBe(500);
      expect(res.body.code).toBe('CREATION_NOT_COMMITTED');
      expect(graph(), name).toEqual({ releases: [], platforms: [], identities: [] });
      expect(opRow(op.operationId).state, name).toBe('accepted');
      removeFailure(name);
      const retried = await post(op.ticket, dialogBody()).expect(201);
      expect(graph().identities).toEqual([{ release_id: retried.body.release.id, operation_id: op.operationId }]);
      db.prepare('DELETE FROM releases').run();
    }
    expect(activityCount()).toBe(3);
  });

  it('Close fences a late delivery; recovery returns only a verification ticket that completes the exact original', async () => {
    const closed = await issue();
    await closeOp(closed.ticket).expect(200);
    const late = await post(closed.ticket, dialogBody());
    expect(late.status).toBe(409);
    expect(late.body.creation.disposition).toBe('closed');
    expect(count('releases')).toBe(0);

    // The form was closed and reopened after a lost answer that never committed.
    const op = await issue();
    injectFailure('fail_release_insert', 'BEFORE INSERT ON releases');
    await post(op.ticket, dialogBody()).expect(500);
    removeFailure('fail_release_insert');
    const listed = await agent.get('/creation-operations').query({ operationType: TYPE, scope: SCOPE }).expect(200);
    expect(listed.body.creation.operations.map((row) => row.operationId)).toContain(op.operationId);
    const recovered = await recover(op.operationId).expect(200);
    expect(recovered.body.creation).toMatchObject({ disposition: 'accepted', bound: true });
    const verifyTicket = recovered.body.creation.recoveryTicket;
    expect(verifyTicket.startsWith('ccr1.')).toBe(true);
    const wrong = await post(verifyTicket, dialogBody({ title: 'Re-entered differently' }));
    expect(wrong.status).toBe(409);
    expect(count('releases')).toBe(0);
    const verified = await post(verifyTicket, dialogBody()).expect(201);
    expect(graph().identities).toEqual([{ release_id: verified.body.release.id, operation_id: op.operationId }]);
    expect(activityCount()).toBe(1);
  });

  it('resolves results through stable identity: deleted and reused ids are never returned', async () => {
    const op = await issue();
    const first = await post(op.ticket, dialogBody()).expect(201);
    const id = first.body.release.id;
    // Archived Release (and Project) results stay viewable by their owner.
    db.prepare("UPDATE releases SET archived_at = datetime('now') WHERE id = ?").run(id);
    archiveProject(db, projectId);
    expect((await status(op.ticket).expect(200)).body.creation.result).toMatchObject({ state: 'available', result: { id } });
    // A Release under the same id that this operation did not create is not its result.
    db.prepare('DELETE FROM releases WHERE id = ?').run(id);
    expect(count('release_creation_operations')).toBe(0);
    db.prepare("INSERT INTO releases (id, project_id, title) VALUES (?, ?, 'Impostor')").run(id, projectId);
    const replay = await post(op.ticket, dialogBody());
    expect(replay.status).toBe(200);
    expect(replay.body).toMatchObject({
      message: 'This release was created, but it has since been deleted.',
      creation: { disposition: 'committed', replayed: true, result: { state: 'deleted' } },
    });
    expect(replay.body.release).toBeUndefined();
    expect(count('releases')).toBe(1);
  });

  it('opts the three standard surfaces into the controller; the selected-assets dialog uses its own type (ID-06.2)', async () => {
    const optIn = 'data-creation-operation="releases.release.create" data-creation-scope="releases" data-creation-session="releases:create" data-creation-discover';
    const createForm = (html, id) => html.match(new RegExp(`<form id="${id}"[^>]*>`))?.[0] ?? '';
    for (const url of ['/', '/releases']) {
      const page = await agent.get(url).expect(200);
      expect(createForm(page.text, 'release-create-form').replace(/\s+/g, ' '), url).toContain(optIn);
    }
    const standalone = await agent.get(`/releases/new?projectId=${projectId}`).expect(200);
    const form = createForm(standalone.text, 'release-form').replace(/\s+/g, ' ');
    expect(form).toContain('data-release-create-standalone');
    expect(form).toContain(optIn);
    expect(standalone.text).toMatch(/<div class="error-summary" role="alert" data-release-create-error-summary data-dialog-error hidden>/);
    const projectAssets = await agent.get(`/projects/${projectId}/assets`).expect(200);
    const selected = createForm(projectAssets.text, 'release-create-form');
    expect(selected).toContain('data-release-create-selection-form');
    expect(selected).not.toContain('data-creation-operation="releases.release.create"');
    expect(selected).toContain('data-creation-operation="releases.selected-assets-release.create"');
    expect(count('creation_operations')).toBe(0);
  });

  it('answers a valid unkeyed request 428 without writes (no key synthesized, no receipt)', async () => {
    const json = await post(null, dialogBody()).expect(428);
    expect(json.body).toMatchObject({ status: 'error', code: 'CREATION_KEY_REQUIRED' });
    expect(json.body.release).toBeUndefined();
    const native = await post(null, dialogBody({ title: 'Native' }), { json: false }).expect(428);
    expect(native.headers.location).toBeUndefined();
    expect(native.headers['content-type']).toMatch(/text\/html/);
    expect(count('releases')).toBe(0);
    expect(count('creation_operations')).toBe(0);
    expect(count('release_creation_operations')).toBe(0);
    expect(activityCount()).toBe(0);
  });

  it('a native keyed submission redirects to the created Release (303) and replays to it', async () => {
    const op = await issue();
    const res = await post(null, { ...dialogBody(), _creationOperation: op.ticket }, { json: false });
    expect(res.status).toBe(303);
    expect(res.headers.location).toMatch(/^\/releases\/\d+$/);
    const again = await post(null, { ...dialogBody(), _creationOperation: op.ticket }, { json: false });
    expect(again.status).toBe(303);
    expect(again.headers.location).toBe(res.headers.location);
    expect(count('releases')).toBe(1);
  });
});
