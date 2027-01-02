/**
 * Recovery Details over HTTP: which requests reach the native recovery client,
 * under what authority and for which database, how its answers are presented,
 * and what a listing says about earlier records recovery has not taken over.
 * The client is a recording stand-in; the real worker answers in
 * tests/native-qualification.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import request from 'supertest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp } from './helpers/app.js';
import { closeDatabase } from '../src/db.js';
import { activeEvidence, requireRecovery } from './helpers/processing-recovery-evidence.js';
import { bindTestProjectOwnership } from './helpers/project-ownership.js';
import { AUTH_CONFIG, authenticate } from './helpers/auth.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';
import { processingClientDouble } from './helpers/processing-client-double.js';

const url = (id, action = '') => `/projects/${id}/assets/processing/recovery${action ? `/${action}` : ''}`;
const OP = 'ab'.repeat(16);
const DIGEST = 'cd'.repeat(16);
const DATABASE = 'ef'.repeat(16);
const REPLACED = '01'.repeat(16);
const UNADOPTED_NONE = { groups: 0, files: 0, gated: false };
const ACTIONS = ['check', 'acknowledge', 'keep', 'dispose', 'reconcile', 'accept-current-situation'];
const job = (result) => ({ jobId: 9, state: 'succeeded', refused: false, result, failure: null });

async function captureFsCalls(action) {
  const calls = [];
  const spies = [];
  for (const [target, prefix] of [[fs, 'fs'], [fs.promises, 'fs.promises']]) {
    for (const name of Object.keys(target)) {
      if (typeof target[name] !== 'function' || /^[A-Z]/.test(name)) continue;
      const original = target[name];
      spies.push(vi.spyOn(target, name).mockImplementation(function (...args) {
        calls.push(`${prefix}.${name}`);
        return original.apply(this, args);
      }));
    }
  }
  try {
    return { response: await action(), calls };
  } finally {
    spies.forEach((spy) => spy.mockRestore());
  }
}

describe('Recovery Details HTTP API', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let projectA;
  let projectB;

  function insertProject(slug) {
    const id = Number(db.prepare(`INSERT INTO projects (title, slug, status, project_type)
      VALUES (?, ?, 'tbd', 'images')`).run(slug, slug).lastInsertRowid);
    const relative = `${String(id).padStart(6, '0')}-${slug}`;
    db.prepare('UPDATE projects SET project_dir = ? WHERE id = ?').run(relative, id);
    const dir = path.join(projectsRoot, relative);
    fs.mkdirSync(dir, { recursive: true });
    bindTestProjectOwnership(db, id, dir);
    return { id, dir };
  }

  const legacyRows = () => ({
    groups: db.prepare('SELECT * FROM processing_recovery_mutation_groups ORDER BY group_id').all(),
    evidence: db.prepare('SELECT * FROM processing_recovery_evidence ORDER BY evidence_id').all(),
    gate: db.prepare("SELECT * FROM app_meta WHERE key GLOB 'processing.recovery_required.*' ORDER BY key").all(),
  });

  // The application with a recording stand-in for the native recovery client.
  function nativeApp({ client = {}, processing = processingClientDouble(), composition = {}, ...options } = {}) {
    const calls = [];
    const record = (name, value) => (...args) => { calls.push([name, ...args]); return Promise.resolve(value); };
    const recovery = {
      database: DATABASE,
      processingRestricted: async () => false,
      view: record('view', { processing_restricted: true, unadopted_legacy: UNADOPTED_NONE, entries: [{ operation_id: OP, standing: 'active' }], next: null }),
      obligations: record('obligations', { digest: DIGEST, obligations: [['uncertain', 0, 'a.png']] }),
      checkAgain: record('checkAgain', job({ status: 'checked' })),
      keep: record('keep', job({ status: 'kept' })),
      acknowledge: record('acknowledge', job({ status: 'acknowledged' })),
      dispose: record('dispose', job({ status: 'disposal', conditions: [] })),
      reconcile: record('reconcile', {
        request: job({ status: 'reconciliation' }),
        scan: { project: 'complete', coverage: 'rh' },
        settlement: job({ status: 'settled', released: 1, requested: 2, outcome: null }),
      }),
      acceptCurrentSituation: record('acceptCurrentSituation', { request: job({ status: 'refused' }), scan: null, settlement: null }),
      ...client,
    };
    const built = [];
    const instance = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot: tmpDir,
      ...options,
      nativeRecoveryComposition: {
        createRecovery: (collaborators) => { built.push(collaborators); return recovery; },
        createProcessing: (collaborators) => { built.push(collaborators); return processing; },
        ...composition,
      },
    });
    return { instance, calls, built };
  }

  const act = (instance, action, body = {}, project = projectA) => request(instance)
    .post(url(project.id, action)).send({ database: DATABASE, ...body });

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-recovery-http-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase();
    projectA = insertProject('project-a');
    projectB = insertProject('project-b');
  });

  afterEach(() => {
    vi.restoreAllMocks();
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('composition', () => {
    it('gives every application graph recovery over its own database', async () => {
      const instance = createApp({ appName: 'CreatorCrate', db, projectsRoot }, { appDataRoot: tmpDir });
      // The test connection serves no recovery, so the mounted route reports it unavailable.
      const listing = await request(instance).get(url(projectA.id)).expect(502);
      expect(listing.body.error.code).toBe('RECOVERY_FAILED');
      for (const action of ACTIONS) await request(instance).post(url(projectA.id, action)).send({}).expect(400);
      // The outgoing evidence actions are gone.
      for (const action of ['refresh', 'cleanup']) await request(instance).post(url(projectA.id, action)).send({}).expect(404);
      expect(instance.locals).not.toHaveProperty('processingRecoveryEvidenceService');
    });

    it('builds one recovery client and one processing client per graph, over the graph\'s own collaborators', async () => {
      const accepted = { id: 'native-job', projectId: projectA.id, state: 'queued', progress: null, result: null, error: null };
      const processing = {
        submit: vi.fn(), reserveSubmission: vi.fn(), cancel: vi.fn(async () => false), getJobReport: vi.fn(async () => null),
        getJob: vi.fn(async (id) => (id === accepted.id ? accepted : null)),
      };
      const { instance, built } = nativeApp({ processing });
      expect(built).toHaveLength(2);
      const [recovery, made] = built;
      expect(recovery.scanClient).toBe(instance.locals.scanClient);
      expect(made).toMatchObject({ projectsRoot, jobs: { hasActiveJobs: expect.any(Function) } });
      expect(instance.locals.processingClient).toBe(processing);
      // Core registers what it publishes itself, so no registration is given
      // to either, nor the database.
      for (const given of built) expect(Object.keys(given)).not.toEqual(expect.arrayContaining(['db']));
      for (const given of built) expect(given.register).toBeUndefined();
      const polled = await request(instance).get('/processing/jobs/native-job').expect(200);
      expect(polled.body.job).toEqual({ id: 'native-job', state: 'queued', progress: null, result: null, error: null });
    });
  });

  describe('requests', () => {
    it('names the project only by the route and passes validated decisions through unchanged', async () => {
      const { instance, calls } = nativeApp();
      const after = { section: 'history', key: 5, operation_id: OP, item: null };
      const view = await request(instance)
        .get(`${url(projectA.id)}?database=${DATABASE}&reports=12&after=${encodeURIComponent(JSON.stringify(after))}`).expect(200);
      expect(view.body).toEqual({
        ok: true, database: DATABASE, processingRestricted: true, unadoptedLegacy: null,
        entries: [{ operation_id: OP, standing: 'active' }], next: null,
      });
      await request(instance).get(`${url(projectA.id, 'obligations')}?database=${DATABASE}&operation=${OP}&decision=accept`).expect(200);
      await request(instance).get(url(projectA.id)).expect(200);
      await act(instance, 'keep', { operationId: OP, obligations: DIGEST }).expect(200);
      await act(instance, 'dispose', { operationId: OP, ordinal: 2, path: 'a.png', stage: 'x.0.output' }).expect(200);
      await act(instance, 'acknowledge', { operationId: OP }).expect(200);
      const rescan = await act(instance, 'reconcile', { operationId: OP }).expect(200);
      expect(rescan.body.scan).toEqual({ project: 'complete', paths: 2, counts: { reconciled: 1, held: 1 } });
      expect(rescan.body.settlement.result).toEqual({ status: 'settled', released: 1, requested: 2, outcome: null });
      expect(calls).toEqual([
        ['view', projectA.id, { after, reportsOf: 12 }],
        ['obligations', projectA.id, OP, 'accept'],
        ['view', projectA.id, { after: null, reportsOf: null }],
        ['keep', projectA.id, OP, { obligations: DIGEST }],
        ['dispose', projectA.id, OP, { ordinal: 2, path: 'a.png', stage: 'x.0.output' }],
        ['acknowledge', projectA.id, OP],
        ['reconcile', projectA.id, OP, { acceptCurrentFiles: false, signal: expect.any(AbortSignal) }],
      ]);
    });

    it('refuses caller-supplied authority and malformed decisions before recovery is asked', async () => {
      const { instance, calls } = nativeApp();
      const refused = [
        ['keep', { operationId: OP, projectId: projectB.id }],
        ['acknowledge', { operationId: OP, directory: '../other' }],
        ['dispose', { operationId: OP, ordinal: 0, archived: false, mode: 'file' }],
        ['dispose', { operationId: OP, ordinal: 0, mode: 'file', path: 'a.png' }],
        ['dispose', { operationId: OP, ordinal: -1, mode: 'file' }],
        ['keep', { operationId: 'AB'.repeat(16) }],
        ['accept-current-situation', { operationId: OP }],
        ['accept-current-situation', { operationId: OP, obligations: 'stale' }],
        ['reconcile', { operationId: OP, acceptCurrentFiles: 'yes' }],
        ['check', { projectId: projectA.id }],
        ['check', { database: undefined }],
        ['check', { database: 'current' }],
      ];
      for (const [action, body] of refused) {
        const response = await act(instance, action, body);
        expect([action, response.status]).toEqual([action, 400]);
      }
      // Unexpected or missing query keys are refused, never silently ignored.
      for (const target of [
        `${url(projectA.id)}?database=${DATABASE}&after=${encodeURIComponent('{"section":"active"}')}`,
        `${url(projectA.id)}?reports=12`,
        `${url(projectA.id)}?archived=false`,
        `${url(projectA.id)}?database=${DATABASE}&reports=12&projectId=${projectB.id}`,
        `${url(projectA.id, 'obligations')}?operation=${OP}&decision=keep`,
        `${url(projectA.id, 'obligations')}?database=${DATABASE}&operation=${OP}&decision=delete`,
        `${url(projectA.id, 'obligations')}?database=${DATABASE}&operation=${OP}&decision=keep&directory=..%2Fother`,
      ]) {
        const response = await request(instance).get(target).expect(400);
        expect(response.body.error.code).toBe('INVALID_REQUEST');
      }
      await act(instance, 'acknowledge', { operationId: OP }, { id: 999999 }).expect(404);
      expect(calls).toEqual([]);
    });

    it('refuses whatever continues or decides on a listing of a database that was replaced since', async () => {
      const { instance, calls } = nativeApp();
      const bodies = {
        check: {}, acknowledge: { operationId: OP }, keep: { operationId: OP, obligations: DIGEST },
        dispose: { operationId: OP, ordinal: 0, mode: 'file' }, reconcile: { operationId: OP },
        'accept-current-situation': { operationId: OP, obligations: DIGEST },
      };
      expect(Object.keys(bodies).sort()).toEqual([...ACTIONS].sort());
      for (const [action, body] of Object.entries(bodies)) {
        const response = await act(instance, action, { ...body, database: REPLACED });
        expect([action, response.status, response.body.error.code]).toEqual([action, 409, 'RECOVERY_DATABASE_CHANGED']);
      }
      for (const target of [
        `${url(projectA.id)}?database=${REPLACED}&reports=12`,
        `${url(projectA.id, 'obligations')}?database=${REPLACED}&operation=${OP}&decision=keep`,
      ]) {
        expect((await request(instance).get(target).expect(409)).body.error.code).toBe('RECOVERY_DATABASE_CHANGED');
      }
      expect(calls).toEqual([]);
    });

    it('requires authentication and the normal CSRF header, with authentication enabled or not', async () => {
      const { instance, calls } = nativeApp({ authConfig: AUTH_CONFIG });
      await request(instance).get(url(projectA.id)).set('Accept', 'application/json').expect(401);
      await act(instance, 'acknowledge', { operationId: OP }).expect(401);
      const { agent, csrfToken } = await authenticate(instance);
      const send = (token) => {
        const sending = agent.post(url(projectA.id, 'acknowledge'));
        return (token ? sending.set('X-CSRF-Token', token) : sending).send({ database: DATABASE, operationId: OP });
      };
      await send(null).expect(403);
      await send('invalid').expect(403);
      await send(csrfToken).expect(200);
      expect(calls).toEqual([['acknowledge', projectA.id, OP]]);

      const authentication = installationAuthentication(tmpDir);
      const open = nativeApp({ authentication });
      const visitor = request.agent(open.instance);
      const listing = await visitor.get(url(projectA.id)).expect(200);
      const cookie = listing.headers['set-cookie'].find((value) => value.startsWith('cc_csrf_anon='));
      const token = authentication.visitorToken(decodeURIComponent(cookie.split(';')[0].split('=')[1]));
      await visitor.post(url(projectA.id, 'check')).send({ database: DATABASE }).expect(403);
      await visitor.post(url(projectA.id, 'check')).set('X-CSRF-Token', token).send({ database: DATABASE }).expect(200);
    });

    it('reads records only: a listing opens no project storage', async () => {
      const { instance } = nativeApp();
      activeEvidence(db, projectA.id, { artifactPath: 'originals/a.png' });
      await request(instance).get(url(projectA.id)).expect(200);
      const { response, calls } = await captureFsCalls(() => request(instance).get(url(projectA.id)));
      expect(response.status).toBe(200);
      expect(calls).toEqual([]);
    });

    it('reports recovery failures as their causes, never as success', async () => {
      const failing = (error) => () => Promise.reject(error);
      const native = (code) => Object.assign(new Error(code), { name: 'NativeRecoveryError', code });
      const cases = [
        [native('interrupted'), 503, 'RECOVERY_INTERRUPTED'],
        [native('project_not_owned'), 409, 'RECOVERY_STORAGE_UNVERIFIED'],
        [native('generation_changed'), 409, 'RECOVERY_DATABASE_CHANGED'],
        [native('scan_failed'), 502, 'RECOVERY_SCAN_FAILED'],
        [Object.assign(new Error('x'), { name: 'WorkerErrorResponse', code: 'recovery_refused' }), 409, 'RECOVERY_DECISION_UNAVAILABLE'],
        [new Error('worker connection closed'), 503, 'RECOVERY_UNAVAILABLE'],
      ];
      for (const [error, status, code] of cases) {
        const { instance } = nativeApp({ client: { checkAgain: failing(error) } });
        const response = await act(instance, 'check');
        expect([response.status, response.body.ok, response.body.error.code]).toEqual([status, false, code]);
        expect(response.headers['retry-after']).toBeUndefined();
      }
      // Temporary overload admitted nothing: asked again shortly, whether a
      // job's delivery or a read's channel refused it.
      for (const name of ['NativeRecoveryError', 'NativeJobError']) {
        const error = Object.assign(new Error('busy'), { name, code: 'native_busy' });
        const { instance } = nativeApp({ client: { checkAgain: failing(error) } });
        const response = await act(instance, 'check');
        expect([response.status, response.body.ok, response.body.error.code]).toEqual([503, false, 'RECOVERY_BUSY']);
        expect(response.headers['retry-after']).toBe('1');
      }
    });
  });

  describe('earlier records recovery has not taken over', () => {
    // As Core counts them, which its own tests establish.
    const page = (unadopted) => ({ processing_restricted: false, unadopted_legacy: unadopted, entries: [], next: null });
    const told = async (unadopted) => {
      const { instance } = nativeApp({ client: { view: async () => page(unadopted) } });
      return (await request(instance).get(url(projectA.id)).expect(200)).body.unadoptedLegacy;
    };

    it('tells how many there are and whether they keep processing closed, a gate being a record too', async () => {
      expect(await told(UNADOPTED_NONE)).toBeNull();
      expect(await told({ groups: 2, files: 3, gated: false })).toEqual({ records: 2, files: 3, restrictsProcessing: false });
      expect(await told({ groups: 2, files: 3, gated: true })).toEqual({ records: 3, files: 3, restrictsProcessing: true });
      expect(await told({ groups: 0, files: 0, gated: true })).toEqual({ records: 1, files: 0, restrictsProcessing: true });
    });

    it('offers no action on them: neither a scan nor any recovery request removes them or opens the gate', async () => {
      const { instance } = nativeApp({ client: {
        view: async () => page({ groups: 1, files: 1, gated: true }), processingRestricted: async () => true,
      } });
      activeEvidence(db, projectA.id, { artifactPath: 'originals/a.png' });
      requireRecovery(db, projectA.id);
      const before = legacyRows();
      for (const target of ['scan', 'scan/manual']) {
        const scanned = await request(instance).post(`/projects/${projectA.id}/${target}`).set('Accept', 'application/json').send({}).expect(200);
        expect(scanned.body).toEqual({ ok: true, scan: { added: 0, updated: 0, missing: 0, total: 0 } });
      }
      for (const action of ['check', 'reconcile']) await act(instance, action, action === 'check' ? {} : { operationId: OP }).expect(200);
      expect(legacyRows()).toEqual(before);
      const refused = await request(instance).post(`/projects/${projectA.id}/assets/processing/convert/plan`).send({}).expect(409);
      expect(refused.body.error.code).toBe('PROCESSING_RECOVERY_REQUIRED');
    });
  });
});
