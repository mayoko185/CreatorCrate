// L3 web integration: the category management routes over stand-in clients that answer the
// worker's retained summaries.
// Response contracts of outcomes a real worker cannot be made to produce on demand (an
// uncertain commit, a busy session, a refused creation with an unremoved folder). The
// connected application path against the real worker is verified separately.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createApp } from './helpers/app.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { CATALOGUE_REQUESTS, WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';
import { installationAuthentication, issuingConnection } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';

describe('category management routes', () => {
  let tmpDir;
  let db;
  let app;
  let agent;
  let csrf;
  let projectId;
  let answers;
  let delivered;
  let lost;
  let readsFail;

  const categories = () => db.prepare('SELECT id, directory_slug AS slug, display_order AS pos, enabled FROM project_asset_categories WHERE project_id = ? ORDER BY display_order, id').all(projectId);
  const next = (kind) => {
    const value = answers[kind].shift();
    if (value instanceof Error) throw value;
    return value;
  };

  const directory = (kind, operation, project, target) => {
    delivered.push([operation, project.id, target]);
    if (!lost) return next(kind);
    lost = false;
    readsFail = true;
    throw new CatalogueChangeError('uncertain');
  };

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-native-category-routes-'));
    const appDataRoot = path.join(tmpDir, 'app');
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(projectsRoot);
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    db = openTestDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    answers = { catalogue: [], create: [], remove: [] };
    delivered = [];
    lost = false;
    readsFail = false;
    const authentication = installationAuthentication('9'.repeat(64));
    const nativeConnection = issuingConnection(authentication, { database: () => db, projectsRoot });
    const send = nativeConnection.jobRequest;
    nativeConnection.jobRequest = async (type, ...rest) => {
      if (readsFail && CATALOGUE_REQUESTS.has(type)) throw new Error('the session ended');
      return send(type, ...rest);
    };
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot, previewRoot: path.join(tmpDir, 'preview') }, {
      appDataRoot, authConfig: AUTH_CONFIG, authentication, nativeConnection,
      categoryCatalogueClient: {
        async decide(...request) {
          delivered.push(['catalogue', ...request]);
          if (!lost) return next('catalogue');
          lost = false;
          readsFail = true;
          throw new CatalogueChangeError('uncertain');
        },
        async createDisabled() { throw new Error('not used here'); },
      },
      categoryDirectoryClient: {
        add: async (project, target) => directory('create', 'add', project, target),
        enable: async (project, target) => directory('create', 'enable', project, target),
        remove: async (project, target) => directory('remove', 'remove', project, target),
      },
    });
    ({ agent, csrfToken: csrf } = await authenticate(app));
    const created = await agent.post('/projects').type('form').send({ title: 'Native Host', status: 'tbd', priority: 'normal', _csrf: csrf }).expect(302);
    projectId = Number(created.headers.location.replace('/projects/', ''));
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const form = (url, body, { enhanced = false } = {}) => {
    let req = agent.post(url).set('X-CSRF-Token', csrf).type('form');
    if (enhanced) req = req.set('Accept', 'application/json');
    return req.send({ _csrf: csrf, ...body });
  };
  const noticeOf = (res) => new URL(res.headers.location, 'http://x').searchParams.get('notice');

  it('an uncertain adjacent move is reported unknown, delivered once, never rebuilt from a snapshot', async () => {
    const [first] = categories();
    const before = categories();
    answers.catalogue.push({ operation: 'move', outcome: 'uncertain', refusal: null, fields: null, changed: null });
    const res = await form(`/projects/${projectId}/asset-categories/${first.id}/move-down`, {});
    expect(res.status).toBe(302);
    expect(noticeOf(res)).toBe('category_outcome_unknown');
    expect(delivered).toEqual([['catalogue', projectId, 'move', { category: first.id, direction: 'down' }]]);
    expect(categories()).toEqual(before);
  });

  it('a busy session answers that nothing changed (ordinary and enhanced)', async () => {
    const [first] = categories();
    answers.catalogue.push(new CatalogueChangeError('not_performed', { busy: true }), new CatalogueChangeError('not_performed', { busy: true }));
    const page = await form(`/projects/${projectId}/asset-categories/${first.id}/name`, { displayName: 'X' });
    expect(page.status).toBe(503);
    expect(page.text).toContain('CreatorCrate is busy. Nothing was changed; try again shortly.');
    const json = await form(`/projects/${projectId}/asset-categories/${first.id}/name`, { displayName: 'X' }, { enhanced: true });
    expect(json.status).toBe(503);
    expect(json.body).toMatchObject({ status: 'error', message: 'CreatorCrate is busy. Nothing was changed; try again shortly.' });
  });

  it('an unknown outcome is told as such even where the page that would show it cannot be read', async () => {
    const [first] = categories();
    const at = `/projects/${projectId}/asset-categories`;
    const requests = [
      [`${at}/${first.id}/name`, { displayName: 'X' }], [`${at}/default`, { defaultCategory: 'all' }],
      [`${at}/${first.id}/enabled`, { enabled: '0' }], [`${at}/${first.id}/move-down`, {}], [`${at}/reorder`, { orderedCategoryIds: String(first.id) }],
      [at, { displayName: 'X', directorySlug: 'x' }], [`${at}/${first.id}/enabled`, { enabled: '1' }], [`${at}/${first.id}/delete`, {}],
    ];
    for (const [url, body] of requests) {
      for (const enhanced of [false, true]) {
        lost = true;
        // eslint-disable-next-line no-await-in-loop
        const res = await form(url, body, { enhanced });
        expect([res.status, enhanced ? res.body.status : 'error'], url).toEqual([500, 'error']);
        expect(enhanced ? res.body.message : res.text, url).toMatch(/could not be confirmed/i);
        if (enhanced) expect(res.body.native, url).toEqual({ outcome: 'unknown' });
        readsFail = false;
      }
    }
  });

  it('a refusal of the request\'s authority is answered 403 on every change, with nothing changed', async () => {
    const [first] = categories();
    const before = categories();
    const at = `/projects/${projectId}/asset-categories`;
    for (const [url, body] of [
      [`${at}/${first.id}/name`, { displayName: 'X' }], [`${at}/${first.id}/enabled`, { enabled: '0' }], [`${at}/${first.id}/move-down`, {}],
      [`${at}/reorder`, { orderedCategoryIds: before.map(({ id }) => id).reverse().join(',') }], [`${at}/default`, { defaultCategory: 'all' }],
    ]) {
      for (const enhanced of [false, true]) {
        answers.catalogue.push(new WorkerErrorResponse({ code: 'authority_stale', message: 'revoked', id: null }));
        // eslint-disable-next-line no-await-in-loop
        const res = await form(url, body, { enhanced });
        expect(res.status, url).toBe(403);
        expect(enhanced ? res.body.message : res.text, url).toContain('no longer authorized');
      }
    }
    for (const [url, body, kind] of [
      [at, { displayName: 'X', directorySlug: 'x' }, 'create'], [`${at}/${first.id}/enabled`, { enabled: '1' }, 'create'], [`${at}/${first.id}/delete`, {}, 'remove'],
    ]) {
      for (const enhanced of [false, true]) {
        answers[kind].push(new WorkerErrorResponse({ code: 'authority_stale', message: 'revoked', id: null }));
        // eslint-disable-next-line no-await-in-loop
        const res = await form(url, body, { enhanced });
        expect(res.status, url).toBe(403);
        expect(enhanced ? res.body.message : res.text, url).toContain('no longer authorized');
      }
    }
    expect(delivered).toHaveLength(16);
    expect(categories()).toEqual(before);
  });

  it('an unsettled deletion is unconfirmed, with its native standing, and points to Recovery Details', async () => {
    const [first] = categories();
    const unsettled = () => ({
      category_id: first.id, operation_id: 'd'.repeat(32), outcome: 'unregistered', directory: 'captured', refusal: null, phase: 'registering', failure: 'x',
    });
    answers.remove.push(unsettled(), unsettled());
    const json = await form(`/projects/${projectId}/asset-categories/${first.id}/delete`, {}, { enhanced: true });
    expect([json.status, json.body.status, json.body.categoryId]).toEqual([500, 'error', first.id]);
    expect(json.body.message).toMatch(/Whether this category was deleted could not be confirmed.*Recovery Details/);
    expect(json.body.native).toMatchObject({ outcome: 'unregistered', operationId: 'd'.repeat(32), directory: 'captured', phase: 'registering' });
    expect(json.body.html).toContain(`data-category-id="${first.id}"`);
    const page = await form(`/projects/${projectId}/asset-categories/${first.id}/delete`, {});
    expect(noticeOf(page)).toBe('category_delete_unconfirmed');
    expect((await agent.get(page.headers.location)).text).toContain('Whether this category was deleted could not be confirmed.');
  });

  it('an unregistered Add is unfinished: not a success, its native standing apart', async () => {
    answers.create.push({
      mode: 'add', category_id: null, operation_id: 'b'.repeat(32), outcome: 'unregistered', directory: 'created',
      compensation: null, changed: null, refusal: null, fields: [], phase: 'registering', transition: 'uncertain',
    });
    const res = await form(`/projects/${projectId}/asset-categories`, { displayName: 'Faulty', directorySlug: 'faulty', enabled: '1' }, { enhanced: true });
    expect(res.status).toBe(500);
    expect(res.body.status).toBe('error');
    expect(res.body.message).toMatch(/recording the change has not finished/);
    expect(res.body.native).toEqual({
      outcome: 'unregistered', operationId: 'b'.repeat(32), directory: 'created', compensation: null,
      phase: 'registering', transition: 'uncertain', refusal: null,
    });
    expect(delivered).toEqual([['add', projectId, { displayName: 'Faulty', slug: 'faulty' }]]);
  });

  it('a refused enablement whose folder removal is certainly not recorded points to recovery', async () => {
    const [first] = categories();
    answers.create.push({
      mode: 'enable', category_id: first.id, operation_id: 'c'.repeat(32), outcome: 'refused', directory: 'compensated',
      compensation: 'unrecorded', changed: null, refusal: 'not_registered', fields: [], phase: 'cleanup', transition: 'unrecorded',
    });
    const res = await form(`/projects/${projectId}/asset-categories/${first.id}/enabled`, { enabled: '1' });
    expect(noticeOf(res)).toBe('category_create_removal_unrecorded');
  });

  // Removal and settlement standings a real worker cannot be made to produce on demand.
  const refusedAdd = (over) => ({
    mode: 'add', category_id: null, operation_id: 'e'.repeat(32), outcome: 'refused', directory: 'compensated',
    compensation: 'unrecorded', changed: null, refusal: 'not_registered', fields: [], phase: 'cleanup', transition: 'uncertain', ...over,
  });
  const addForm = (enhanced) => form(`/projects/${projectId}/asset-categories`, { displayName: 'Gone', directorySlug: 'gone', enabled: '1' }, { enhanced });

  it('a removal whose recording may have committed claims neither protection nor a recording failure', async () => {
    answers.create.push(refusedAdd(), refusedAdd());
    const json = await addForm(true);
    expect(json.status).toBe(500);
    expect(json.body.message).toMatch(/was removed, but whether that was recorded and settled could not be confirmed/);
    expect(json.body.message).not.toMatch(/stays protected|not recorded yet/);
    expect(json.body.native).toMatchObject({ directory: 'compensated', compensation: 'unrecorded', transition: 'uncertain' });
    expect(json.body.values).toMatchObject({ displayName: 'Gone', directorySlug: 'gone' });
    const page = await addForm(false);
    expect(page.status).toBe(500);
    expect(page.text).toContain('whether that was recorded and settled could not be confirmed');
    expect(page.text).toContain('value="Gone"');
  });

  it('a recorded removal with unfinished settlement and an issued uncertain removal keep their notices', async () => {
    answers.create.push(refusedAdd({ compensation: 'recorded', transition: null, refusal: 'slug_taken' }),
      refusedAdd({ directory: 'uncertain', compensation: 'unanswered', transition: null }));
    const removed = await addForm(true);
    expect(removed.status).toBe(409);
    expect(removed.body.message).toMatch(/was removed, but the change has not finished settling/);
    const uncertain = await addForm(true);
    expect(uncertain.status).toBe(500);
    expect(uncertain.body.message).toMatch(/whether the folder it created was removed could not be confirmed/);
  });

  it('a settled operation with no removal issued is presented without a removal or Check again', async () => {
    answers.create.push(refusedAdd({ directory: 'uncertain', compensation: null, phase: 'settled', transition: null }),
      refusedAdd({ directory: 'uncertain', compensation: null, phase: 'settled', transition: null }));
    const json = await addForm(true);
    expect(json.status).toBe(500);
    expect(json.body.message).toMatch(/Its operation has settled, but what became of the folder it created could not be established/);
    expect(json.body.message).not.toMatch(/Check again|remov|not finished/);
    expect(json.body.native).toMatchObject({ directory: 'uncertain', compensation: null, phase: 'settled', transition: null });
    const page = await addForm(false);
    expect(page.status).toBe(500);
    expect(page.text).toContain('what became of the folder it created could not be established');
  });

  // DBF-L3-QUAL-01 D-1: the summary reproduced during an actual SMB outage (nothing created, the
  // durable item not_applied, private cleanup pending). Response contract only; the outage itself
  // is re-qualified separately.
  const d1 = (over = {}) => ({
    mode: 'add', category_id: null, operation_id: '6a250be77c0b74fb14377f5059bbe548', outcome: 'refused', directory: null,
    compensation: null, changed: null, refusal: null, fields: [], reason: null, detail: null, phase: 'cleanup', transition: null,
    failure: null, ...over,
  });
  const UNFINISHED = 'The change was not saved, and it has not finished settling. Open Recovery Details for this project and use Check again before trying again.';

  it('D-1: an enhanced Add with no established folder and no named refusal is unfinished, not a conflict', async () => {
    const before = categories();
    answers.create.push(d1());
    const res = await form(`/projects/${projectId}/asset-categories`, { displayName: 'Outage', directorySlug: 'outage', enabled: '1' }, { enhanced: true });
    expect(res.status).toBe(500);
    expect(res.body.status).toBe('error');
    expect(res.body.message).toBe(UNFINISHED);
    expect(res.body.message).not.toMatch(/folder/);
    expect(res.body.values).toMatchObject({ displayName: 'Outage', directorySlug: 'outage' });
    expect(res.body.focus).toBe('add-displayName');
    expect(res.body.native).toEqual({
      outcome: 'refused', operationId: '6a250be77c0b74fb14377f5059bbe548', directory: null, compensation: null,
      phase: 'cleanup', transition: null, refusal: null,
    });
    expect(categories()).toEqual(before);
    expect(delivered).toHaveLength(1);
  });

  it('D-1: the ordinary Add page and the enablement redirect present the same truthful notice', async () => {
    answers.create.push(d1());
    const page = await form(`/projects/${projectId}/asset-categories`, { displayName: 'Outage', directorySlug: 'outage', enabled: '1' });
    expect(page.status).toBe(500);
    expect(page.text).toContain(UNFINISHED);
    expect(page.text).not.toContain('a folder it created has not been cleaned up yet');
    expect(page.text).toContain('value="Outage"');
    const [first] = categories();
    answers.create.push(d1({ mode: 'enable', category_id: first.id }));
    const res = await form(`/projects/${projectId}/asset-categories/${first.id}/enabled`, { enabled: '1' });
    expect(res.status).toBe(302);
    expect(noticeOf(res)).toBe('category_create_unfinished');
    const shown = await agent.get(res.headers.location);
    expect(shown.text).toContain(UNFINISHED);
  });

  it('D-1: a named refusal with unfinished settlement stays a conflict; a created folder left behind is still named', async () => {
    answers.create.push(d1({ refusal: 'exists' }),
      d1({ refusal: 'archived', directory: 'kept', compensation: 'not_applied', phase: 'attention' }));
    const add = () => form(`/projects/${projectId}/asset-categories`, { displayName: 'Held', directorySlug: 'held', enabled: '1' }, { enhanced: true });
    const named = await add();
    expect(named.status).toBe(409);
    expect(named.body.message).toBe(UNFINISHED);
    expect(named.body.native.refusal).toBe('exists');
    const kept = await add();
    expect(kept.status).toBe(409);
    expect(kept.body.message).toMatch(/a folder it created has not been cleaned up yet/);
    expect(kept.body.native).toMatchObject({ refusal: 'archived', directory: 'kept', compensation: 'not_applied' });
  });

  it('D-1: non-conflict, missing-resource and unknown refusals with unfinished settlement are not conflicts', async () => {
    const refusals = ['not_registered', 'changed', 'project_missing', 'some_future_code'];
    answers.create.push(...refusals.map((refusal) => d1({ refusal })));
    for (const refusal of refusals) {
      const res = await form(`/projects/${projectId}/asset-categories`, { displayName: 'Held', directorySlug: 'held', enabled: '1' }, { enhanced: true });
      expect(res.status, refusal).toBe(500);
      expect(res.body.message).toBe(UNFINISHED);
      expect(res.body.native.refusal).toBe(refusal);
    }
  });

  it('a stopped reorder answers the existing failure and the preference keeps the stored value on failure', async () => {
    const ids = categories().map((c) => c.id);
    answers.catalogue.push({ operation: 'reorder', outcome: 'stopped', refusal: null, fields: null, changed: null },
      { operation: 'preference', outcome: 'failed', refusal: null, fields: null, changed: null, failure: 'x' });
    const reorder = await form(`/projects/${projectId}/asset-categories/reorder`, { orderedCategoryIds: ids.reverse().join(',') });
    expect(noticeOf(reorder)).toBe('category_reorder_failed');
    const pref = await form(`/projects/${projectId}/asset-categories/default`, { defaultCategory: 'all' }, { enhanced: true });
    expect(pref.status).toBe(500);
    expect(pref.body.message).toBe('Could not save the project asset browser default. The previous setting was kept.');
  });
});
