// ID-06.2 — Release creation from selected Project Assets through the shared
// idempotent creation foundation: real application construction
// (authentication, CSRF, the production adapters registered by createApp),
// the real routes (the 307 preparation and POST /releases), disposable SQLite
// databases, and the persisted graph inspected directly.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import {
  RELEASE_CREATE_OPERATION,
  RELEASE_SELECTED_ASSETS_CREATE_OPERATION as TYPE,
} from '../src/services/release-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '7'.repeat(64);
const T0 = 1_800_000_000_000;

function insertProject(db, title) {
  return Number(db.prepare(
    `INSERT INTO projects (title, slug, description, notes, status, patreon_url, project_type)
     VALUES (?, ?, '', '', 'tbd', NULL, 'images')`,
  ).run(title, title.toLowerCase().replace(/\s+/g, '-')).lastInsertRowid);
}

function insertAsset(db, projectId, name, { present = true } = {}) {
  return Number(db.prepare(`
    INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes, is_present, last_seen_at)
    VALUES (?, ?, ?, 'png', 'image/png', 1, ?, datetime('now'))
  `).run(projectId, `${name}.png`, `${name}.png`, present ? 1 : 0).lastInsertRowid);
}

// Test-only seam (createApp mounts it after body parsing): drops the response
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
      res.redirect = destroy;
    }
    next();
  });
  return router;
}

describe('ID-06.2 selected-asset Release creation (keyed POST /releases)', () => {
  let tmpDir;
  let db;
  let control;
  let app;
  let agent;
  let csrf;
  let projectId;
  let otherProjectId;
  let a1;
  let a2;
  let a3;

  const scope = () => `project:${projectId}`;
  const count = (table, where = '1 = 1', ...args) => db.prepare(`SELECT COUNT(*) AS n FROM ${table} WHERE ${where}`).get(...args).n;
  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const activity = () => db.prepare("SELECT context_json FROM application_logs WHERE event = 'release.created' ORDER BY id").all()
    .map((row) => JSON.parse(row.context_json));
  const graph = () => ({
    releases: db.prepare(`SELECT id, project_id, title, description, notes, planned_date, planned_time,
      published_date, patreon_url FROM releases ORDER BY id`).all(),
    attachments: db.prepare('SELECT release_id, asset_id, role, sort_order FROM release_assets ORDER BY release_id, sort_order').all(),
    platforms: db.prepare('SELECT release_id, platform, is_selected FROM release_social_platforms ORDER BY release_id, platform').all(),
    identities: db.prepare('SELECT release_id, operation_id FROM release_creation_operations ORDER BY release_id').all(),
  });
  const emptyGraph = { releases: [], attachments: [], platforms: [], identities: [] };

  async function issue({ operationType = TYPE, creationScope = scope() } = {}) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope: creationScope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const post = (ticket, body, { json = true } = {}) => {
    let req = agent.post('/releases');
    if (json) req = req.set('Accept', 'application/json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.type('form').send({ _csrf: csrf, ...body });
  };
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-06.2 injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  // The selected-assets New Release dialog's submission.
  const dialogBody = (overrides = {}) => ({
    returnTo: `/projects/${projectId}/assets`,
    releaseCreateFlow: 'selected-assets',
    selectedAssetIds: [String(a2), String(a1), String(a3)],
    projectId: String(projectId),
    title: 'Selected Release',
    description: 'Signature',
    notes: '',
    plannedDate: '2031-05-01',
    plannedTime: '08:15',
    selectedPlatformsPresent: '1',
    selectedPlatforms: ['x'],
    patreonUrl: '',
    ...overrides,
  });

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id062-http-'));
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
    app.locals.socialPrepSettingsService.setPlatforms(['patreon', 'x']);
    projectId = insertProject(db, 'Asset Host');
    otherProjectId = insertProject(db, 'Other Host');
    a1 = insertAsset(db, projectId, 'one');
    a2 = insertAsset(db, projectId, 'two');
    a3 = insertAsset(db, projectId, 'three');
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues optional-key operations for an existing Project scope only', async () => {
    const op = await issue();
    expect(op).toMatchObject({ operationType: TYPE, scope: `project:${projectId}`, keyEnforcement: 'optional' });
    for (const bad of ['releases', 'project:0', 'project:01', 'project:987654', `book:${projectId}`]) {
      const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope: bad });
      expect(res.status, bad).not.toBe(201);
    }
    expect(count('releases')).toBe(0);
  });

  it('creates the Release, ordered attachments, platforms, identity and receipt once; a same-ticket retry replays', async () => {
    const op = await issue();
    const first = await post(op.ticket, dialogBody({ selectedAssetIds: [String(a2), String(a1), String(a2), String(a3)] }));
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    const id = first.body.release.id;
    expect(first.body).toMatchObject({
      status: 'ok',
      message: 'Release “Selected Release” created with 3 assets.',
      release: { id, projectId, title: 'Selected Release', url: `/releases/${id}`, manageAssetsUrl: `/releases/${id}/assets` },
      values: { projectId: String(projectId), title: 'Asset Host', notes: '', selectedPlatforms: [], patreonUrl: '' },
      creation: {
        disposition: 'committed', replayed: false, operationId: op.operationId,
        result: { state: 'available', location: `/releases/${id}/assets` },
      },
    });
    const created = graph();
    expect(created.releases).toEqual([{
      id, project_id: projectId, title: 'Selected Release', description: 'Signature', notes: '',
      planned_date: '2031-05-01', planned_time: '08:15', published_date: null, patreon_url: null,
    }]);
    // First-occurrence order; the repeated id is attached once, at its first position.
    expect(created.attachments).toEqual([
      { release_id: id, asset_id: a2, role: 'attachment', sort_order: 0 },
      { release_id: id, asset_id: a1, role: 'attachment', sort_order: 1 },
      { release_id: id, asset_id: a3, role: 'attachment', sort_order: 2 },
    ]);
    expect(created.platforms).toEqual([{ release_id: id, platform: 'x', is_selected: 1 }]);
    expect(created.identities).toEqual([{ release_id: id, operation_id: op.operationId }]);
    const receipt = opRow(op.operationId);
    expect(receipt).toMatchObject({ state: 'committed', operation_type: TYPE, target_scope: `project:${projectId}` });
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'release', id, key: op.operationId }]);
    expect(activity()).toEqual([expect.objectContaining({ releaseId: id, assetCount: 3 })]);

    // The duplicate-free equivalent of the same ordered payload replays.
    for (const ids of [[a2, a1, a2, a3], [a2, a1, a3]]) {
      const replay = await post(op.ticket, dialogBody({ selectedAssetIds: ids.map(String) }));
      expect(replay.status, JSON.stringify(replay.body)).toBe(200);
      expect(replay.headers['idempotency-replayed']).toBe('true');
      expect(replay.body).toMatchObject({
        message: 'Release “Selected Release” was already created.',
        release: { id, manageAssetsUrl: `/releases/${id}/assets` },
        creation: { disposition: 'committed', replayed: true },
      });
    }
    expect(graph()).toEqual(created);
    expect(opRow(op.operationId)).toEqual(receipt);
    expect(activity()).toHaveLength(1);
  });

  it('lost response: status confirms the one Release; the retry returns it without duplicate attachments', async () => {
    const op = await issue();
    control.dropNext = (req) => req.path === '/releases';
    await expect(post(op.ticket, dialogBody())).rejects.toThrow();
    const created = graph();
    expect(created.releases).toHaveLength(1);
    expect(created.attachments).toHaveLength(3);
    const checked = await status(op.ticket).expect(200);
    expect(checked.body.creation.result).toMatchObject({
      state: 'available', result: { id: created.releases[0].id, manageAssetsUrl: `/releases/${created.releases[0].id}/assets`, assetCount: 3 },
    });
    const retry = await post(op.ticket, dialogBody()).expect(200);
    expect(retry.body.release.id).toBe(created.releases[0].id);
    expect(graph()).toEqual(created);
    expect(activity()).toHaveLength(1);
  });

  it('refuses a reordered or changed attachment payload under the original ticket, before and after commit', async () => {
    const op = await issue();
    injectFailure('fail_attach', 'BEFORE INSERT ON release_assets');
    const failed = await post(op.ticket, dialogBody());
    expect(failed.status).toBe(500);
    expect(failed.body.code).toBe('CREATION_NOT_COMMITTED');
    removeFailure('fail_attach');
    const reorderedEarly = await post(op.ticket, dialogBody({ selectedAssetIds: [String(a1), String(a2), String(a3)] }));
    expect(reorderedEarly.status).toBe(409);
    expect(reorderedEarly.body.creation.disposition).toBe('payload-mismatch');
    expect(graph()).toEqual(emptyGraph);

    await post(op.ticket, dialogBody()).expect(201);
    const created = graph();
    for (const ids of [
      [a1, a2, a3], [a2, a3, a1], [a2, a1], [a2, a1, a3, insertAsset(db, projectId, 'four')], [a2],
    ]) {
      const res = await post(op.ticket, dialogBody({ selectedAssetIds: ids.map(String) }));
      expect(res.status, JSON.stringify(ids)).toBe(409);
      expect(res.body.creation.disposition).toBe('payload-mismatch');
    }
    const changedTitle = await post(op.ticket, dialogBody({ title: 'Other' }));
    expect(changedTitle.status).toBe(409);
    expect(graph()).toEqual(created);
    expect(activity()).toHaveLength(1);
  });

  it('missing, absent and cross-Project assets are definitive refusals with nothing written', async () => {
    const foreign = insertAsset(db, otherProjectId, 'foreign');
    const absent = insertAsset(db, projectId, 'absent', { present: false });
    const cases = [
      [[a1, foreign], 'ASSET_SELECTION_INVALID', { assets: `Asset ${foreign} does not belong to the specified project.` }],
      [[a1, absent], 'ASSET_SELECTION_INVALID', { assets: `Asset ${absent} is currently missing and cannot be selected.` }],
      [[a1, 987654], 'ASSET_SELECTION_INVALID', { assets: 'Asset 987654 not found' }],
    ];
    for (const [ids, code, fields] of cases) {
      const op = await issue();
      const res = await post(op.ticket, dialogBody({ selectedAssetIds: ids.map(String) }));
      expect(res.status, JSON.stringify(res.body)).toBe(422);
      expect(res.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: code });
      expect(res.body.errors).toMatchObject(fields);
      expect(res.body.message).toBe(`${Object.values(fields)[0]} Update the selection on Project Assets and try again.`);
      expect(opRow(op.operationId)).toMatchObject({ state: 'rejected', outcome_code: code });
    }
    // An asset that disappears after the dialog opened is decided at execution.
    const op = await issue();
    db.prepare('UPDATE assets SET is_present = 0 WHERE id = ?').run(a3);
    const vanished = await post(op.ticket, dialogBody());
    expect(vanished.status).toBe(422);
    expect(vanished.body.creation.outcomeCode).toBe('ASSET_SELECTION_INVALID');
    // An empty selection is refused by the domain too.
    const empty = await issue();
    const none = await post(empty.ticket, dialogBody({ selectedAssetIds: undefined }));
    expect(none.status).toBe(422);
    expect(none.body.errors).toEqual({ assetIds: 'At least one asset must be selected.' });
    expect(graph()).toEqual(emptyGraph);
    expect(activity()).toHaveLength(0);
  });

  it('a submitted Project other than the ticket scope cannot verify; malformed attachment payloads admit nothing', async () => {
    const op = await issue();
    const other = await post(op.ticket, dialogBody({ projectId: String(otherProjectId) }));
    expect(other.status).toBe(400);
    expect(other.body.creation.disposition).toBe('ticket-mismatch');
    // The other Project's own scope: the domain decides the foreign selection.
    const otherOp = await issue({ creationScope: `project:${otherProjectId}` });
    const crossed = await post(otherOp.ticket, dialogBody({ projectId: String(otherProjectId) }));
    expect(crossed.status).toBe(422);
    expect(crossed.body.errors).toEqual({ assets: `Asset ${a2} does not belong to the specified project.` });

    const malformed = await issue();
    for (const [change, errors] of [
      [{ selectedAssetIds: ['1x'] }, { assetIds: 'Asset IDs must be positive integers.' }],
      [{ selectedAssetIds: ['0'] }, { assetIds: 'Asset IDs must be positive integers.' }],
      [{ selectedAssetIds: { a: '1' } }, { assetIds: 'Invalid asset selection format.' }],
      [{ releaseCreateFlow: 'category' }, { general: 'Invalid release creation flow.' }],
      [{ releaseCreateFlow: undefined }, { general: 'Invalid release creation flow.' }],
    ]) {
      const res = await post(malformed.ticket, dialogBody(change));
      expect(res.status, JSON.stringify(change)).toBe(400);
      expect(res.body.creation.disposition).toBe('input-invalid');
      expect(res.body.errors).toEqual(errors);
    }
    expect(opRow(malformed.operationId).state).toBe('issued');
    // A standard Release ticket never runs the selected-asset family.
    const standard = await issue({ operationType: RELEASE_CREATE_OPERATION, creationScope: 'releases' });
    const wrongType = await post(standard.ticket, dialogBody());
    expect(wrongType.status).toBe(400);
    expect(graph()).toEqual(emptyGraph);
  });

  it('graph and receipt are atomic: a failure at any write rolls back everything and stays retryable', async () => {
    for (const [name, on] of [
      ['fail_release', 'BEFORE INSERT ON releases'],
      ['fail_second_attachment', 'BEFORE INSERT ON release_assets WHEN NEW.sort_order = 1'],
      ['fail_platform', 'BEFORE INSERT ON release_social_platforms'],
      ['fail_identity', 'BEFORE INSERT ON release_creation_operations'],
      ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
    ]) {
      const op = await issue();
      injectFailure(name, on);
      const res = await post(op.ticket, dialogBody());
      expect(res.status, name).toBe(500);
      expect(res.body.code, name).toBe('CREATION_NOT_COMMITTED');
      expect(graph(), name).toEqual(emptyGraph);
      expect(opRow(op.operationId).state, name).toBe('accepted');
      removeFailure(name);
      const retried = await post(op.ticket, dialogBody()).expect(201);
      expect(graph().attachments.map((row) => row.asset_id), name).toEqual([a2, a1, a3]);
      expect(graph().identities).toEqual([{ release_id: retried.body.release.id, operation_id: op.operationId }]);
      db.prepare('DELETE FROM releases').run();
    }
    expect(activity().map((context) => context.assetCount)).toEqual([3, 3, 3, 3, 3]);
  });

  it('the 307 preparation writes nothing and renders the keyed handoff; Project Assets opts its dialog in', async () => {
    const before = graph();
    const prepared = await agent.post(`/projects/${projectId}/assets/create-release`).type('form')
      .send({ _csrf: csrf, selectedAssetIds: [String(a2), String(a1)], returnTo: `/projects/${projectId}/assets` });
    expect(prepared.status).toBe(307);
    expect(prepared.headers.location).toBe(`/releases?new=assets&projectId=${projectId}`);
    const handoff = await agent.post(prepared.headers.location).type('form')
      .send({ _csrf: csrf, selectedAssetIds: [String(a2), String(a1)], returnTo: `/projects/${projectId}/assets` });
    expect(handoff.status).toBe(200);
    const form = (html) => (html.match(/<form id="release-create-form"[^>]*>/)?.[0] ?? '').replace(/\s+/g, ' ');
    const optIn = `data-creation-operation="releases.selected-assets-release.create" data-creation-scope="project:${projectId}" data-creation-session="releases:selected-assets:project:${projectId}" data-creation-discover`;
    expect(form(handoff.text)).toContain(optIn);
    expect(form(handoff.text)).toContain('data-release-create-handoff');
    expect(form(handoff.text)).toContain('data-dialog-async="false"');
    expect(handoff.text).toMatch(/<div class="error-summary" role="alert" data-release-create-error-summary data-dialog-error hidden>/);
    expect(handoff.text.match(/name="selectedAssetIds" value="(\d+)"/g)).toEqual([
      `name="selectedAssetIds" value="${a2}"`, `name="selectedAssetIds" value="${a1}"`,
    ]);
    expect(graph()).toEqual(before);
    expect(count('creation_operations')).toBe(0);

    const assetsPage = await agent.get(`/projects/${projectId}/assets`).expect(200);
    const dialogForm = form(assetsPage.text);
    expect(dialogForm).toContain(optIn);
    expect(dialogForm).toContain('data-release-create-selection-form');
    expect(dialogForm).not.toContain('data-release-create-handoff');
    expect(dialogForm).not.toContain('releases.release.create"');

    // An unusable selection renders no Create, so nothing is opted in.
    const invalid = await agent.post(`/releases?new=assets&projectId=${projectId}`).type('form')
      .send({ _csrf: csrf, selectedAssetIds: ['987654'] });
    expect(invalid.status).toBe(422);
    expect(form(invalid.text)).not.toContain('data-creation-operation');
    expect(count('creation_operations')).toBe(0);
  });

  it('keeps the unkeyed selected-asset path unchanged (JSON and native redirect to Manage Release Assets)', async () => {
    const json = await post(null, dialogBody()).expect(201);
    expect(json.body).toMatchObject({
      status: 'success', message: 'Release “Selected Release” created with 3 assets.',
      release: { manageAssetsUrl: `/releases/${json.body.release.id}/assets` },
    });
    expect(json.body.creation).toBeUndefined();
    const native = await post(null, dialogBody({ title: 'Native' }), { json: false }).expect(302);
    expect(native.headers.location).toMatch(/^\/releases\/\d+\/assets$/);
    expect(count('creation_operations')).toBe(0);
    expect(count('release_creation_operations')).toBe(0);
    expect(activity().map((context) => context.assetCount)).toEqual([3, 3]);
  });
});
