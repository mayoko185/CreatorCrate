// ID-06.3 — Release creation from a Project asset category through the shared
// idempotent creation foundation: real application construction
// (authentication, CSRF, the production adapters registered by createApp),
// the real route (POST /projects/:projectId/asset-categories/:categoryId/
// create-release), disposable SQLite databases, and the persisted graph
// inspected directly.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import { createAssetRepository } from '../src/data/asset-repository.js';
import {
  RELEASE_CATEGORY_CREATE_OPERATION as TYPE,
  RELEASE_SELECTED_ASSETS_CREATE_OPERATION,
} from '../src/services/release-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '7'.repeat(64);
const T0 = 1_800_000_000_000;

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

describe('ID-06.3 category Release creation (keyed create-release)', () => {
  let tmpDir;
  let db;
  let control;
  let app;
  let agent;
  let csrf;
  let projectId;
  let category;
  let otherCategory;
  let assets;

  const scope = (p = projectId, c = category.id) => `project:${p}:category:${c}`;
  const routePath = (p = projectId, c = category.id) => `/projects/${p}/asset-categories/${c}/create-release`;
  const count = (table, where = '1 = 1', ...args) => db.prepare(`SELECT COUNT(*) AS n FROM ${table} WHERE ${where}`).get(...args).n;
  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const activity = () => db.prepare("SELECT context_json FROM application_logs WHERE event = 'release.created' ORDER BY id").all()
    .map((row) => JSON.parse(row.context_json));
  const graph = () => ({
    releases: db.prepare('SELECT id, project_id, title, planned_date, planned_time FROM releases ORDER BY id').all(),
    attachments: db.prepare('SELECT release_id, asset_id, role, sort_order FROM release_assets ORDER BY release_id, sort_order').all(),
    identities: db.prepare('SELECT release_id, operation_id FROM release_creation_operations ORDER BY release_id').all(),
  });
  const emptyGraph = { releases: [], attachments: [], identities: [] };

  async function issue({ operationType = TYPE, creationScope = scope() } = {}) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope: creationScope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const post = (ticket, { json = false, body = {}, p, c } = {}) => {
    let req = agent.post(routePath(p, c));
    if (json) req = req.set('Accept', 'application/json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.type('form').send({ _csrf: csrf, ...body });
  };
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-06.3 injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);
  const releaseIdOf = (res) => Number(res.headers.location.match(/^\/releases\/(\d+)\/assets$/)?.[1]);

  function addAsset(name, categoryId = category.id, { present = true } = {}) {
    const asset = createAssetRepository(db).upsert(projectId, `${name}.txt`, {
      filename: `${name}.txt`, extension: 'txt', mimeType: 'text/plain', sizeBytes: 1, modifiedAt: null, categoryId,
    });
    if (!present) db.prepare('UPDATE assets SET is_present = 0 WHERE id = ?').run(asset.id);
    return asset.id;
  }

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id063-http-'));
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
    const created = await agent.post('/projects').type('form')
      .send({ title: 'Category Host', status: 'tbd', priority: 'normal', _csrf: csrf }).expect(302);
    projectId = Number(created.headers.location.replace('/projects/', ''));
    [category, otherCategory] = db.prepare(
      'SELECT * FROM project_asset_categories WHERE project_id = ? ORDER BY display_order, id',
    ).all(projectId);
    expect(otherCategory).toBeTruthy();
    // Browser order is filename ascending; insertion order differs on purpose.
    assets = {
      charlie: addAsset('charlie'),
      alpha: addAsset('alpha'),
      missing: addAsset('bravo', category.id, { present: false }),
      foreign: addAsset('delta', otherCategory.id),
    };
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues required-key operations only for a category of that Project', async () => {
    const issued = await issue();
    expect(issued.keyEnforcement).toBe('required');
    const foreign = await agent.post('/creation-operations').set('X-CSRF-Token', csrf)
      .send({ operationType: TYPE, scope: `project:${projectId}:category:999999` });
    expect(foreign.status).toBeGreaterThanOrEqual(400);
    const malformed = await agent.post('/creation-operations').set('X-CSRF-Token', csrf)
      .send({ operationType: TYPE, scope: `project:${projectId}` });
    expect(malformed.status).toBeGreaterThanOrEqual(400);
  });

  it('creates the Release with present category assets in browser order, identity and receipt once; a same-ticket retry replays', async () => {
    const { ticket, operationId } = await issue();
    const first = await post(ticket).expect(303);
    const releaseId = releaseIdOf(first);
    expect(first.headers.location).toBe(`/releases/${releaseId}/assets`);

    const created = graph();
    expect(created.releases).toEqual([expect.objectContaining({ id: releaseId, project_id: projectId, title: category.display_name })]);
    expect(created.releases[0].planned_date).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    expect(created.releases[0].planned_time).toMatch(/^\d{2}:\d{2}$/);
    expect(created.attachments).toEqual([
      { release_id: releaseId, asset_id: assets.alpha, role: 'attachment', sort_order: 0 },
      { release_id: releaseId, asset_id: assets.charlie, role: 'attachment', sort_order: 1 },
    ]);
    expect(created.identities).toEqual([{ release_id: releaseId, operation_id: operationId }]);
    expect(opRow(operationId).state).toBe('committed');
    expect(activity()).toEqual([expect.objectContaining({ assetCount: 2 })]);

    const replay = await post(ticket).expect(303);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.headers.location).toBe(`/releases/${releaseId}/assets`);
    const json = await post(ticket, { json: true }).expect(200);
    expect(json.body.creation.disposition).toBe('committed');
    expect(json.body.creation.replayed).toBe(true);
    expect(json.body.creation.result.result).toMatchObject({ id: releaseId, manageAssetsUrl: `/releases/${releaseId}/assets`, assetCount: 2 });

    expect(graph()).toEqual(created);
    expect(activity()).toHaveLength(1);
    const manage = await agent.get(first.headers.location).expect(200);
    expect(manage.text).toContain('alpha.txt');
    expect(manage.text).toContain('charlie.txt');
  });

  it('replays the original Release after the category membership changed', async () => {
    const { ticket } = await issue();
    const first = await post(ticket).expect(303);
    const releaseId = releaseIdOf(first);
    const created = graph();

    // Move one asset out, bring a missing one back, add a new one.
    db.prepare('UPDATE assets SET category_id = ? WHERE id = ?').run(otherCategory.id, assets.alpha);
    db.prepare('UPDATE assets SET is_present = 1 WHERE id = ?').run(assets.missing);
    addAsset('echo');

    const replay = await post(ticket).expect(303);
    expect(replay.headers.location).toBe(`/releases/${releaseId}/assets`);
    expect(graph()).toEqual(created);
    expect(activity()).toHaveLength(1);

    // A new ticket sees the current membership.
    const next = await post((await issue()).ticket).expect(303);
    const nextId = releaseIdOf(next);
    expect(nextId).not.toBe(releaseId);
    expect(graph().attachments.filter((row) => row.release_id === nextId).map((row) => row.asset_id))
      .toEqual([assets.missing, assets.charlie, db.prepare("SELECT id FROM assets WHERE filename = 'echo.txt'").get().id]);
  });

  it('lost response: status confirms the one Release; the retry returns it without duplicates', async () => {
    const { ticket } = await issue();
    control.dropNext = (req) => req.path.endsWith('/create-release');
    await expect(post(ticket)).rejects.toThrow();
    const confirmed = await status(ticket).expect(200);
    expect(confirmed.body.creation.disposition).toBe('committed');
    const retry = await post(ticket).expect(303);
    expect(retry.headers.location).toBe(`/releases/${confirmed.body.creation.result.result.id}/assets`);
    expect(count('releases')).toBe(1);
    expect(count('release_assets')).toBe(2);
    expect(activity()).toHaveLength(1);
  });

  it('graph and receipt are atomic: a failure at any write rolls back everything and stays retryable', async () => {
    const { ticket, operationId } = await issue();
    for (const [name, on] of [
      ['fail_release', 'BEFORE INSERT ON releases'],
      ['fail_attachment', 'BEFORE INSERT ON release_assets'],
      ['fail_identity', 'BEFORE INSERT ON release_creation_operations'],
    ]) {
      injectFailure(name, on);
      const failed = await post(ticket, { json: true });
      expect(failed.status).toBe(500);
      expect(JSON.stringify(failed.body)).not.toContain('injected failure');
      expect(graph()).toEqual(emptyGraph);
      expect(opRow(operationId).state).not.toBe('committed');
      removeFailure(name);
    }
    expect(activity()).toEqual([]);
    const retried = await post(ticket).expect(303);
    expect(count('releases')).toBe(1);
    expect(graph().identities).toEqual([{ release_id: releaseIdOf(retried), operation_id: operationId }]);
    expect(activity()).toHaveLength(1);
  });

  it('decides eligibility at execution: archived 409, removed category 404, both definitive with nothing written', async () => {
    const archivedTicket = (await issue()).ticket;
    const removedOp = await issue({ creationScope: scope(projectId, otherCategory.id) });
    db.prepare('UPDATE assets SET category_id = NULL WHERE category_id = ?').run(otherCategory.id);
    db.prepare('DELETE FROM project_asset_categories WHERE id = ?').run(otherCategory.id);
    await post(removedOp.ticket, { c: otherCategory.id }).expect(404);
    expect(opRow(removedOp.operationId).state).toBe('rejected');

    await agent.post(`/projects/${projectId}/archive`).type('form').send({ _csrf: csrf }).expect(302);
    const archived = await post(archivedTicket).expect(409);
    expect(archived.text).toMatch(/archived/i);
    const archivedJson = await post(archivedTicket, { json: true }).expect(422);
    expect(archivedJson.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'PROJECT_ARCHIVED', replayed: true });
    expect(graph()).toEqual(emptyGraph);
    expect(activity()).toEqual([]);
  });

  it('a ticket of another scope or type cannot verify; nothing is written', async () => {
    const other = await issue({ creationScope: scope(projectId, otherCategory.id) });
    const mismatch = await post(other.ticket, { json: true });
    expect(mismatch.status).toBeGreaterThanOrEqual(400);
    const foreignType = await issue({ operationType: RELEASE_SELECTED_ASSETS_CREATE_OPERATION, creationScope: `project:${projectId}` });
    const wrongType = await post(foreignType.ticket, { json: true });
    expect(wrongType.status).toBeGreaterThanOrEqual(400);
    expect(graph()).toEqual(emptyGraph);
  });

  it('keeps the route compatibility contract: validation first, then 428 for an unkeyed request', async () => {
    await post(null, { p: 'nope' }).expect(404);
    await post(null, { c: 'nope' }).expect(404);
    await post(null, { p: 999999 }).expect(404);
    await post(null, { c: 999999 }).expect(404);
    await post(null).expect(428);
    await agent.get(routePath()).expect(404);
    await agent.post(routePath()).type('form').send({}).expect(403);
    expect(graph()).toEqual(emptyGraph);
  });
});
