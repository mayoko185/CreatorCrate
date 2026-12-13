// L3 web integration: the existing category management routes in the native composition,
// over a stand-in native processing client that answers the worker's retained summaries.
// Response contracts of outcomes a real worker cannot be made to produce on demand (an
// uncertain commit, a busy session, a refused creation with an unremoved folder), and the
// absence of any fallback to the outgoing service. The connected application path against the
// real worker is verified separately (DBF-L3-WP3 connected verification).
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import { createNativePendingPaths } from '../src/native/pending-paths.js';
import { NativeProcessingError } from '../src/native/processing-client.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const CANDIDATE = fileURLToPath(new URL('../native/creatorcrate-native/schema/effects.sql', import.meta.url));

describe('category management routes in the native composition', () => {
  let tmpDir;
  let db;
  let app;
  let agent;
  let csrf;
  let projectId;
  let answers;
  let delivered;

  const categories = () => db.prepare('SELECT id, directory_slug AS slug, display_order AS pos, enabled FROM project_asset_categories WHERE project_id = ? ORDER BY display_order, id').all(projectId);
  const next = (kind) => {
    const value = answers[kind].shift();
    if (value instanceof Error) throw value;
    return value;
  };

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-native-category-routes-'));
    const appDataRoot = path.join(tmpDir, 'app');
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(projectsRoot);
    fs.mkdirSync(path.join(tmpDir, 'preview'));
    db = openDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    db.exec(fs.readFileSync(CANDIDATE, 'utf8'));
    answers = { catalogue: [], create: [] };
    delivered = [];
    const processing = {
      async manageCategoryCatalogue(request) { delivered.push(['catalogue', request]); return next('catalogue'); },
      async createCategoryDirectory(request) { delivered.push(['create', request]); return next('create'); },
      async deleteCategory() { throw new Error('not used here'); },
    };
    // The processing routes' own surface of the client, unused here.
    for (const name of ['submit', 'submitLegacyBody', 'getJob', 'cancel', 'reserveSubmission']) {
      processing[name] = () => { throw new Error(`${name} is not used here`); };
    }
    const composition = {
      pendingPaths: createNativePendingPaths(db, { rootLabel: 'projects' }),
      createRecovery: () => ({ view: async () => ({ entries: [], next: null }) }),
      createProcessing: () => processing,
    };
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot, previewRoot: path.join(tmpDir, 'preview') }, {
      appDataRoot, authConfig: AUTH_CONFIG, authState: { csrfPepper: '9'.repeat(64) }, nativeRecoveryComposition: composition,
    });
    ({ agent, csrfToken: csrf } = await authenticate(app));
    const created = await agent.post('/projects').type('form').send({ title: 'Native Host', status: 'tbd', priority: 'normal', _csrf: csrf }).expect(302);
    projectId = Number(created.headers.location.replace('/projects/', ''));
    for (const name of ['add', 'editDisplayName', 'setEnabled', 'reorder']) {
      app.locals.projectAssetCategoryService[name] = vi.fn(() => { throw new Error(`outgoing ${name} reached`); });
    }
    app.locals.assetBrowserPreferenceService.setProjectPreference = vi.fn(() => { throw new Error('outgoing preference reached'); });
  });

  afterEach(() => {
    for (const name of ['add', 'editDisplayName', 'setEnabled', 'reorder']) {
      expect(app.locals.projectAssetCategoryService[name]).not.toHaveBeenCalled();
    }
    expect(app.locals.assetBrowserPreferenceService.setProjectPreference).not.toHaveBeenCalled();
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
    expect(delivered).toEqual([['catalogue', { projectId, specification: { project: projectId, operation: 'move', category: first.id, direction: 'down' } }]]);
    expect(categories()).toEqual(before);
  });

  it('a busy session answers that nothing changed (ordinary and enhanced)', async () => {
    const [first] = categories();
    answers.catalogue.push(new NativeProcessingError('native_busy', 'busy'), new NativeProcessingError('native_busy', 'busy'));
    const page = await form(`/projects/${projectId}/asset-categories/${first.id}/name`, { displayName: 'X' });
    expect(page.status).toBe(503);
    expect(page.text).toContain('CreatorCrate is busy. Nothing was changed; try again shortly.');
    const json = await form(`/projects/${projectId}/asset-categories/${first.id}/name`, { displayName: 'X' }, { enhanced: true });
    expect(json.status).toBe(503);
    expect(json.body).toMatchObject({ status: 'error', message: 'CreatorCrate is busy. Nothing was changed; try again shortly.' });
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
    expect(delivered[0][1]).toEqual({ projectId, target: { mode: 'add', displayName: 'Faulty', slug: 'faulty' } });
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
