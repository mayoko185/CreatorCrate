// ID-07.2c — disabled Project category creation from Manage Categories
// through the shared idempotent creation foundation: real application
// construction (authentication, CSRF, the production adapters registered by
// createApp), the real route (POST /projects/:projectId/asset-categories),
// disposable SQLite databases and Project storage, and the persisted graph
// inspected directly.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import { PROJECT_DISABLED_CATEGORY_CREATE_OPERATION as TYPE } from '../src/services/project-asset-category-creation-operations.js';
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

function form(entries) {
  return entries.map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(v)}`).join('&');
}

describe('ID-07.2c disabled Project category creation (keyed Manage Categories Add)', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let control;
  let app;
  let agent;
  let csrf;
  let projectId;

  const scope = (p = projectId) => `project:${p}:asset-categories`;
  const routePath = (p = projectId) => `/projects/${p}/asset-categories`;
  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const graph = (p = projectId) => ({
    categories: db.prepare(`SELECT id, display_name, directory_slug, display_order, enabled
      FROM project_asset_categories WHERE project_id = ? ORDER BY display_order, id`).all(p),
    identities: db.prepare('SELECT category_id, operation_id FROM project_asset_category_creation_operations ORDER BY category_id').all(),
  });
  const activity = () => db.prepare("SELECT context_json FROM application_logs WHERE event = 'asset_category.created' ORDER BY id").all()
    .map((row) => JSON.parse(row.context_json));
  const projectDir = (p = projectId) => path.join(projectsRoot, db.prepare('SELECT project_dir FROM projects WHERE id = ?').pluck().get(p));
  const disabled = (displayName = 'Sketches', directorySlug = 'sketches', extra = []) => [
    ['displayName', displayName], ['directorySlug', directorySlug], ['enabled', '0'],
    ['returnTo', `/projects/${projectId}/assets`], ...extra,
  ];

  async function issue(creationScope = scope()) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope: creationScope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const post = (ticket, entries = disabled(), { p } = {}) => {
    let req = agent.post(routePath(p)).set('X-CSRF-Token', csrf).set('Accept', 'application/json').type('form');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.send(form(entries));
  };
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-07.2c injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072c-http-'));
    const appDataRoot = path.join(tmpDir, 'app');
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(projectsRoot);
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    db = openDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    control = { dropNext: null };
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot, previewRoot: path.join(tmpDir, 'preview') }, {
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
    expect(graph().categories.length).toBeGreaterThan(0);
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues required-key operations for an existing Project only; the dialog form opts in', async () => {
    expect(await issue()).toMatchObject({ operationType: TYPE, scope: scope(), keyEnforcement: 'required' });
    for (const bad of [`project:${projectId}`, 'project:999999:asset-categories', `project:${projectId}:asset-categories:1`, 'asset-categories']) {
      const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope: bad });
      expect(res.status, bad).toBeGreaterThanOrEqual(400);
    }
    const page = await agent.get(`/projects/${projectId}/assets?manage_categories=1`).expect(200);
    expect(page.text).toContain(`data-disabled-category-creation-operation="${TYPE}"`);
    expect(page.text).toContain(`data-disabled-category-creation-scope="${scope()}"`);
  });

  it('first creation appends the disabled category with its identity and receipt, logs once; a replay writes nothing', async () => {
    const before = graph();
    const op = await issue();
    const first = await post(op.ticket);
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    expect(first.body).toMatchObject({
      status: 'ok',
      message: 'Category added.',
      created: { id: expect.any(Number), projectId, displayName: 'Sketches', directorySlug: 'sketches', enabled: false },
      focus: 'add-displayName',
      creation: { disposition: 'committed', replayed: false },
    });
    const id = first.body.created.id;
    expect(first.body.categoryId).toBe(id);
    expect(first.body.html).toContain('project-asset-category-management-dialog-body');
    expect(first.body.html).toContain('Sketches');
    const created = graph();
    const maxOrder = Math.max(...before.categories.map((c) => c.display_order));
    expect(created.categories).toEqual([...before.categories, {
      id, display_name: 'Sketches', directory_slug: 'sketches', display_order: maxOrder + 1, enabled: 0,
    }]);
    expect(created.identities).toEqual([{ category_id: id, operation_id: op.operationId }]);
    expect(JSON.parse(opRow(op.operationId).result_refs)).toEqual([{ kind: 'project_asset_category', id, key: op.operationId }]);
    // Database-only: no category directory was created.
    expect(fs.existsSync(path.join(projectDir(), 'sketches'))).toBe(false);
    expect(activity()).toEqual([expect.objectContaining({ categoryId: id, enabled: false })]);

    const replay = await post(op.ticket).expect(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body.created.id).toBe(id);
    expect(replay.body.html).toContain('Sketches');
    expect(graph()).toEqual(created);
    expect(activity()).toHaveLength(1);
  });

  it('lost response: status confirms the category and the same-ticket retry replays it, not a slug conflict', async () => {
    const op = await issue();
    control.dropNext = (req) => req.path === routePath();
    await expect(post(op.ticket)).rejects.toThrow();
    const created = graph();
    expect(created.identities).toHaveLength(1);
    expect((await status(op.ticket).expect(200)).body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    const retry = await post(op.ticket).expect(200);
    expect(retry.body.created.id).toBe(created.identities[0].category_id);
    expect(retry.body.errors).toBeUndefined();
    expect(graph()).toEqual(created);
    expect(activity()).toHaveLength(1);
  });

  it('a genuine slug conflict (also against an enabled category) and invalid values are definitive refusals', async () => {
    const existing = graph().categories[0];
    expect(existing.enabled).toBe(1);
    const before = graph();
    const op = await issue();
    const conflict = await post(op.ticket, disabled('Other', existing.directory_slug));
    expect(conflict.status).toBe(422);
    expect(conflict.body).toMatchObject({
      errors: { directorySlug: 'A category with this directory slug already exists in this project.' },
      values: { displayName: 'Other', directorySlug: existing.directory_slug, enabled: false },
      focus: 'add-directorySlug',
      creation: { disposition: 'rejected', outcomeCode: 'CATEGORY_SLUG_TAKEN' },
    });
    expect(conflict.body.html).toContain('A category with this directory slug already exists in this project.');
    expect(conflict.body.html).toContain('value="Other"');
    expect(opRow(op.operationId).state).toBe('rejected');
    // The rejected receipt replays as the same refusal.
    expect((await post(op.ticket, disabled('Other', existing.directory_slug))).body.creation)
      .toMatchObject({ disposition: 'rejected', outcomeCode: 'CATEGORY_SLUG_TAKEN', replayed: true });

    const invalid = await issue();
    const bad = await post(invalid.ticket, disabled('', 'Bad Slug!'));
    expect(bad.status).toBe(422);
    expect(bad.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'CATEGORY_INVALID' });
    expect(Object.keys(bad.body.errors)).toEqual(expect.arrayContaining(['displayName']));
    expect(graph()).toEqual(before);
    expect(activity()).toEqual([]);
  });

  it('a changed payload under the original ticket is refused, creating nothing', async () => {
    const op = await issue();
    await post(op.ticket).expect(201);
    const created = graph();
    for (const entries of [disabled('Sketches ', 'sketches'), disabled('Sketches', 'sketch')]) {
      const res = await post(op.ticket, entries);
      expect(res.status, JSON.stringify(entries)).toBe(409);
      expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    }
    // returnTo is where the dialog answers, not what is created.
    expect((await post(op.ticket, disabled('Sketches', 'sketches').map(([k, v]) => (k === 'returnTo' ? [k, `${v}?view=list`] : [k, v])))).status).toBe(200);
    expect(graph()).toEqual(created);
  });

  it('category, identity and receipt are atomic: any failing write rolls back everything', async () => {
    let n = 0;
    for (const [name, on] of [
      ['fail_category', 'BEFORE INSERT ON project_asset_categories'],
      ['fail_identity', 'BEFORE INSERT ON project_asset_category_creation_operations'],
      ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
    ]) {
      n += 1;
      const current = graph();
      const op = await issue();
      const entries = disabled(`Retry ${n}`, `retry-${n}`);
      injectFailure(name, on);
      const res = await post(op.ticket, entries);
      expect(res.status, name).toBe(500);
      expect(res.body.code).toBe('CREATION_NOT_COMMITTED');
      expect(res.body.html, name).toBeUndefined();
      expect(graph(), name).toEqual(current);
      expect(opRow(op.operationId).state, name).toBe('accepted');
      removeFailure(name);
      const retried = await post(op.ticket, entries).expect(201);
      expect(retried.body.created).toMatchObject({ directorySlug: `retry-${n}`, enabled: false });
    }
    expect(graph().identities).toHaveLength(3);
    expect(activity()).toHaveLength(3);
  });

  it('replay after deletion and slug reuse reports the original deleted, never the new category', async () => {
    const op = await issue();
    const id = (await post(op.ticket).expect(201)).body.created.id;
    const deleted = await agent.post(`${routePath()}/${id}/delete`).set('X-CSRF-Token', csrf)
      .set('Accept', 'application/json').type('form').send(form([['returnTo', `/projects/${projectId}/assets`]]));
    expect(deleted.status, JSON.stringify(deleted.body)).toBe(200);
    expect(graph().identities).toEqual([]);
    const reuse = await issue();
    const replacement = (await post(reuse.ticket).expect(201)).body.created.id;
    expect(replacement).not.toBe(id);
    // A category that merely occupies the original id (a restored or rebuilt
    // timeline) is not the original either.
    db.prepare(`INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
      VALUES (?, ?, 'Impostor', 'impostor', 99, 0)`).run(id, projectId);
    const afterReuse = graph();

    const replay = await post(op.ticket).expect(200);
    expect(replay.body).toMatchObject({ creation: { disposition: 'committed', replayed: true, result: { state: 'deleted' } } });
    expect(replay.body.created).toBeUndefined();
    expect(replay.body.html).toBeUndefined();
    expect(replay.body.errors).toBeUndefined();
    expect(graph()).toEqual(afterReuse);
  });

  it('works while the Project storage is unavailable, where an enabled category cannot be added', async () => {
    fs.rmSync(projectDir(), { recursive: true, force: true });
    const before = graph();
    const enabled = await agent.post(routePath()).set('X-CSRF-Token', csrf).set('Accept', 'application/json').type('form')
      .send(form([['displayName', 'On'], ['directorySlug', 'on'], ['enabled', '0'], ['enabled', '1']]));
    expect(enabled.status).toBeGreaterThanOrEqual(400);
    expect(graph()).toEqual(before);

    const op = await issue();
    const first = await post(op.ticket).expect(201);
    expect(first.body.created).toMatchObject({ directorySlug: 'sketches', enabled: false });
    expect(graph().identities).toEqual([{ category_id: first.body.created.id, operation_id: op.operationId }]);
    expect((await post(op.ticket).expect(200)).body.created.id).toBe(first.body.created.id);
    expect(fs.existsSync(projectDir())).toBe(false);
  });

  it('an archived Project is a definitive refusal decided at execution', async () => {
    const op = await issue();
    db.prepare("UPDATE projects SET archived_at = datetime('now') WHERE id = ?").run(projectId);
    const before = graph();
    const res = await post(op.ticket);
    expect(res.status).toBe(422);
    expect(res.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'PROJECT_ARCHIVED' });
    expect(graph()).toEqual(before);
  });

  it('enabled creation is unchanged: unkeyed, directory-backed, no identity; a keyed enabled or malformed submission admits nothing', async () => {
    const before = graph();
    for (const entries of [
      [['displayName', 'On'], ['directorySlug', 'on'], ['enabled', '0'], ['enabled', '1']],
      [['displayName', 'On'], ['directorySlug', 'on']],
      [['displayName', 'A']],
      [['displayName', 'A'], ['displayName', 'B'], ['directorySlug', 'a'], ['enabled', '0']],
      [['displayName', 'A'], ['directorySlug', 'a'], ['enabled', 'maybe']],
      [['displayName', 'A'], ['directorySlug', 'a'], ['enabled', '0'], ['projectId', '1']],
    ]) {
      const unused = await issue();
      const res = await post(unused.ticket, entries);
      expect(res.status, JSON.stringify(entries)).toBe(400);
      expect(res.body.code).toBe('CREATION_INPUT_INVALID');
      expect(opRow(unused.operationId).state).toBe('issued');
    }
    expect(graph()).toEqual(before);

    const enhanced = await agent.post(routePath()).set('X-CSRF-Token', csrf).set('Accept', 'application/json').type('form')
      .send(form([['displayName', 'On'], ['directorySlug', 'on'], ['enabled', '0'], ['enabled', '1']])).expect(200);
    expect(enhanced.body).toMatchObject({ status: 'success', message: 'Category added.', focus: 'add-displayName' });
    expect(enhanced.body.creation).toBeUndefined();
    expect(fs.statSync(path.join(projectDir(), 'on')).isDirectory()).toBe(true);
    // An omitted Enabled value keeps its existing default (enabled).
    const omitted = await agent.post(routePath()).set('X-CSRF-Token', csrf).type('form')
      .send(form([['displayName', 'Default'], ['directorySlug', 'default']])).expect(302);
    expect(omitted.headers.location).toContain('notice=category_added');
    expect(fs.statSync(path.join(projectDir(), 'default')).isDirectory()).toBe(true);
    const after = graph();
    expect(after.categories.slice(-2)).toEqual([
      expect.objectContaining({ directory_slug: 'on', enabled: 1 }),
      expect.objectContaining({ directory_slug: 'default', enabled: 1 }),
    ]);
    expect(after.identities).toEqual([]);
  });

  it('an unkeyed disabled Add is answered 428 and writes nothing; malformed Enabled values keep their validation', async () => {
    const before = graph();
    const entries = [['displayName', 'Off'], ['directorySlug', 'off'], ['enabled', '0']];
    const enhanced = await agent.post(routePath()).set('X-CSRF-Token', csrf).set('Accept', 'application/json').type('form')
      .send(form(entries)).expect(428);
    expect(enhanced.body).toMatchObject({ status: 'error', code: 'CREATION_KEY_REQUIRED' });
    await agent.post(routePath()).set('X-CSRF-Token', csrf).type('form').send(form(entries)).expect(428);
    for (const value of ['off', 'false']) {
      await agent.post(routePath()).set('X-CSRF-Token', csrf).type('form')
        .send(form([['displayName', 'Off'], ['directorySlug', 'off'], ['enabled', value]])).expect(428);
    }
    const malformed = await agent.post(routePath()).set('X-CSRF-Token', csrf).set('Accept', 'application/json').type('form')
      .send(form([['displayName', 'Odd'], ['directorySlug', 'odd'], ['enabled', 'maybe']])).expect(422);
    expect(malformed.body.errors).toHaveProperty('enabled');
    expect(graph()).toEqual(before);
    expect(fs.existsSync(path.join(projectDir(), 'off'))).toBe(false);
    expect(db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n).toBe(0);
  });

  it('an invalid or mismatched ticket never falls through to the unkeyed Add', async () => {
    const before = graph();
    for (const entries of [disabled('Bad', 'bad'), [['displayName', 'Bad on'], ['directorySlug', 'bad-on'], ['enabled', '1']]]) {
      const res = await post('not-a-creation-key', entries);
      expect(res.status).toBe(400);
      expect(res.body.code).toBe('CREATION_KEY_INVALID');
    }
    const foreign = await agent.post('/creation-operations').set('X-CSRF-Token', csrf)
      .send({ operationType: 'settings.tag.create', scope: 'tags' }).expect(201);
    const mismatched = await post(foreign.body.creation.ticket, disabled('Foreign', 'foreign'));
    expect(mismatched.status).toBeGreaterThanOrEqual(400);
    expect(graph()).toEqual(before);
    expect(fs.existsSync(path.join(projectDir(), 'bad-on'))).toBe(false);
  });
});
