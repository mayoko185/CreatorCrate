// ID-06.1 — concurrent deliveries of one standard Release creation operation
// from independent SQLite connections (worker threads, deterministic
// barriers): the production adapter creates the Release graph exactly once,
// and a different payload racing the original can never take it over.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { Worker } from 'node:worker_threads';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createCreationOperationRepository } from '../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator } from '../src/services/creation-operation-orchestrator.js';
import {
  createReleaseCreationAdapters, RELEASE_CREATE_OPERATION, RELEASE_CREATE_SCOPE,
} from '../src/services/release-creation-operations.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const WORKER = new URL('./helpers/release-creation-worker.js', import.meta.url);
const PEPPER = '4'.repeat(64);
const T0 = 1_800_000_000_000;
const AUTH = { enabled: true, authenticated: true, username: 'admin' };

describe('standard Release creation under real contention (ID-06.1)', () => {
  let tmpDir;
  let dbPath;
  let db;
  let orchestrator;
  let ownerKey;
  let projectId;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id061-conc-'));
    dbPath = path.join(tmpDir, 'creatorcrate.db');
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    projectId = Number(db.prepare(`INSERT INTO projects (title, slug, description, notes, status, patreon_url, project_type)
      VALUES ('Host', 'host', '', '', 'tbd', NULL, 'images')`).run().lastInsertRowid);
    db.prepare("INSERT INTO app_meta (key, value) VALUES ('social_prep.platforms', 'patreon,x')").run();
    const repository = createCreationOperationRepository(db);
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => T0 });
    orchestrator = createCreationOperationOrchestrator({ db, repository, service, adapters: createReleaseCreationAdapters() });
    ownerKey = orchestrator.resolveOwnerKey({ auth: AUTH });
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function runWorkers(specs) {
    const barrier = new SharedArrayBuffer(8);
    return Promise.all(specs.map((spec) => new Promise((resolve, reject) => {
      const worker = new Worker(WORKER, {
        workerData: { dbPath, pepper: PEPPER, now: T0, ownerKey, barrier, parties: specs.length, ...spec },
      });
      worker.on('message', (message) => message.done && resolve(message.done));
      worker.on('error', reject);
      worker.on('exit', (code) => { if (code !== 0) reject(new Error(`worker exited ${code}`)); });
    })));
  }

  const snapshot = () => ({
    releases: db.prepare('SELECT id, project_id, title, planned_date, planned_time FROM releases ORDER BY id').all(),
    platforms: db.prepare('SELECT release_id, platform FROM release_social_platforms WHERE is_selected = 1 ORDER BY platform').all(),
    identities: db.prepare('SELECT release_id, operation_id FROM release_creation_operations').all(),
  });
  const input = () => ({
    projectId: String(projectId), title: 'Raced', description: 'a\r\nb', plannedDate: '2031-04-06', plannedTime: '09:30',
    selectedPlatformsPresent: '1', selectedPlatforms: ['x', 'patreon'],
  });

  it.each([
    ['all admitted before any executes', 'admit-barrier-complete'],
    ['simultaneous whole deliveries', 'deliver-barrier'],
  ])('%s: exactly one Release graph', async (_label, mode) => {
    const issued = orchestrator.issue({ ownerKey, operationType: RELEASE_CREATE_OPERATION, scope: RELEASE_CREATE_SCOPE, context: { auth: AUTH } });
    const results = await runWorkers(Array.from({ length: 6 }, () => ({
      mode, operationType: RELEASE_CREATE_OPERATION, scope: RELEASE_CREATE_SCOPE, ticket: issued.ticket, input: input(),
    })));
    expect(results.every((r) => !r.error), JSON.stringify(results)).toBe(true);
    const completed = results.map((r) => r.completed);
    expect(completed.every((c) => c.disposition === 'committed')).toBe(true);
    expect(completed.filter((c) => c.replayed === false)).toHaveLength(1);
    const ids = new Set(completed.map((c) => c.resultId));
    expect(ids.size).toBe(1);
    if (mode === 'admit-barrier-complete') expect(results.filter((r) => r.admitted.newlyBound === true)).toHaveLength(1);
    const [id] = [...ids];
    expect(snapshot()).toEqual({
      releases: [{ id, project_id: projectId, title: 'Raced', planned_date: '2031-04-06', planned_time: '09:30' }],
      platforms: [{ release_id: id, platform: 'patreon' }, { release_id: id, platform: 'x' }],
      identities: [{ release_id: id, operation_id: issued.operationId }],
    });
    expect(db.prepare('SELECT state FROM creation_operations WHERE operation_id = ?').get(issued.operationId).state).toBe('committed');
  });

  it('different payloads racing on one operation: one binds, the others are refused, one Release', async () => {
    const issued = orchestrator.issue({ ownerKey, operationType: RELEASE_CREATE_OPERATION, scope: RELEASE_CREATE_SCOPE, context: { auth: AUTH } });
    const results = await runWorkers(Array.from({ length: 5 }, (_, i) => ({
      mode: 'deliver-barrier', operationType: RELEASE_CREATE_OPERATION, scope: RELEASE_CREATE_SCOPE, ticket: issued.ticket,
      input: { ...input(), title: `Variant ${i}` },
    })));
    const completed = results.map((r) => r.completed);
    expect(completed.filter((c) => c.disposition === 'committed')).toHaveLength(1);
    expect(completed.filter((c) => c.disposition === 'payload-mismatch')).toHaveLength(4);
    expect(snapshot().releases).toHaveLength(1);
  });
});
