// ID-02 — real concurrency and crash verification for creation orchestration:
// independent SQLite connections in worker threads (deterministic
// SharedArrayBuffer barriers, never sleeps) and child processes terminated
// mid-operation, followed by restart and recovery.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fork } from 'node:child_process';
import { Worker } from 'node:worker_threads';
import { fileURLToPath } from 'node:url';
import Database from 'better-sqlite3';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createCreationOperationRepository } from '../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator } from '../src/services/creation-operation-orchestrator.js';
import { addShelf, counts, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE } from './helpers/creation-fixture-domain.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const WORKER = new URL('./helpers/creation-orchestration-worker.js', import.meta.url);
const CHILD = fileURLToPath(new URL('./helpers/creation-orchestration-child.js', import.meta.url));
const PEPPER = '9'.repeat(64);
const T0 = 1_800_000_000_000;
const SCOPE = shelfScope(1);

describe('creation orchestration under real contention and crashes (ID-02)', () => {
  let tmpDir;
  let dbPath;
  let db;
  let orchestrator;
  let ownerKey;

  function build(connection) {
    const repository = createCreationOperationRepository(connection);
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => T0 });
    return createCreationOperationOrchestrator({ db: connection, repository, service, adapters: [createWidgetAdapter()] });
  }
  const row = (operationId) => db.prepare('SELECT state FROM creation_operations WHERE operation_id = ?').get(operationId);

  function startWorker(spec, barrier, onMessage = () => {}) {
    const worker = new Worker(WORKER, {
      workerData: { dbPath, pepper: PEPPER, now: T0, ownerKey, scope: SCOPE, barrier, ...spec },
    });
    const done = new Promise((resolve, reject) => {
      worker.on('message', (message) => (message.done ? resolve(message.done) : onMessage(message)));
      worker.on('error', reject);
      worker.on('exit', (code) => { if (code !== 0) reject(new Error(`worker exited ${code}`)); });
    });
    return { worker, done };
  }

  function runChild(message) {
    return new Promise((resolve, reject) => {
      const child = fork(CHILD, [], { stdio: ['ignore', 'ignore', 'ignore', 'ipc'] });
      child.on('error', reject);
      child.on('exit', (code) => resolve(code));
      child.send({ dbPath, pepper: PEPPER, now: T0, ownerKey, scope: SCOPE, ...message });
    });
  }

  function reopen() {
    closeDatabase(db);
    db = openDatabase(dbPath);
    orchestrator = build(db);
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-conc-'));
    dbPath = path.join(tmpDir, 'creatorcrate.db');
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    installFixtureSchema(db);
    addShelf(db, 1);
    orchestrator = build(db);
    ownerKey = orchestrator.resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'admin' } });
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const issue = () => orchestrator.issue({ ownerKey, operationType: WIDGET_TYPE, scope: SCOPE });

  it('D: concurrent identical deliveries all observe accepted, exactly one creates, the rest replay', async () => {
    const parties = 6;
    const { ticket, operationId } = issue();
    const barrier = new SharedArrayBuffer(16);
    const input = { title: 'Concurrent', parts: ['a', 'b'] };
    const results = await Promise.all(Array.from({ length: parties }, () => startWorker({
      mode: 'admit-barrier-complete', parties, ticket, input,
    }, barrier).done));
    expect(results.every((r) => r.admitted.disposition === 'admitted')).toBe(true);
    expect(results.filter((r) => r.admitted.newlyBound).length).toBe(1);
    const created = results.filter((r) => r.completed.disposition === 'committed' && r.completed.replayed === false);
    const replayed = results.filter((r) => r.completed.disposition === 'committed' && r.completed.replayed === true);
    expect(created).toHaveLength(1);
    expect(replayed).toHaveLength(parties - 1);
    for (const r of replayed) expect(r.completed.result).toEqual(created[0].completed.result);
    expect(counts(db)).toEqual({ widgets: 1, parts: 2 });
    expect(row(operationId).state).toBe('committed');
  });

  it('E: concurrent same-key deliveries with different payloads bind exactly one payload and create one graph', async () => {
    const parties = 5;
    const { ticket } = issue();
    const barrier = new SharedArrayBuffer(16);
    const results = await Promise.all(Array.from({ length: parties }, (_, i) => startWorker({
      mode: 'admit-barrier-complete', parties, ticket, input: { title: `Variant ${i}`, parts: [String(i)] },
    }, barrier).done));
    const winners = results.filter((r) => r.admitted.disposition === 'admitted');
    expect(winners).toHaveLength(1);
    expect(results.filter((r) => r.admitted.disposition === 'payload-mismatch')).toHaveLength(parties - 1);
    expect(winners[0].completed).toMatchObject({ disposition: 'committed', replayed: false });
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
    expect(db.prepare('SELECT title FROM fixture_widgets').pluck().get()).toBe(winners[0].completed.result.result.title);
  });

  it('O: real SQLITE_BUSY contention is retryable, keeps the operation identity, and the retry commits once', async () => {
    const { ticket, operationId } = issue();
    const barrier = new SharedArrayBuffer(16);
    const gate = new Int32Array(barrier);
    const locker = new Database(dbPath, { timeout: 0 });
    let firstCompletion;
    const run = startWorker({ mode: 'admit-wait-complete', ticket, input: { title: 'Busy' }, busyTimeout: 50 }, barrier, (message) => {
      if (message.admitted) {
        locker.exec('BEGIN IMMEDIATE'); // a real competing writer holds the lock
        Atomics.store(gate, 1, 1);
        Atomics.notify(gate, 1);
      }
      if (message.firstCompletion) {
        firstCompletion = message.firstCompletion;
        locker.exec('ROLLBACK');
        Atomics.store(gate, 3, 1);
        Atomics.notify(gate, 3);
      }
    });
    const result = await run.done;
    locker.close();
    expect(result.admitted.disposition).toBe('admitted');
    expect(firstCompletion).toMatchObject({ disposition: 'contention', retryable: true, state: 'accepted' });
    expect(result.retried).toMatchObject({ disposition: 'committed', replayed: false });
    expect(row(operationId).state).toBe('committed');
    expect(counts(db).widgets).toBe(1);
  });

  it('O: busy contention during first admission admits nothing and leaves the ticket usable', async () => {
    const { ticket, operationId } = issue();
    const locker = new Database(dbPath, { timeout: 0 });
    locker.exec('BEGIN IMMEDIATE');
    const result = await startWorker({ mode: 'deliver', ticket, input: { title: 'Busy' }, busyTimeout: 50 }, new SharedArrayBuffer(16)).done;
    locker.exec('ROLLBACK');
    locker.close();
    expect(result.completed).toMatchObject({ disposition: 'contention', retryable: true });
    expect(row(operationId).state).toBe('issued');
    expect(orchestrator.deliver({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Busy' } }).disposition).toBe('committed');
  });

  it('P: Close issued while execution holds the writer lock waits and returns the committed result', async () => {
    const { ticket, operationId } = issue();
    const barrier = new SharedArrayBuffer(16);
    const gate = new Int32Array(barrier);
    const holder = startWorker({ mode: 'hold-in-transaction', ticket, input: { title: 'Holder', parts: ['x'] } }, barrier);
    const closer = startWorker({ mode: 'close-after-holder', ticket }, barrier, (message) => {
      if (message.closing) {
        Atomics.store(gate, 3, 1); // let the holder finish and commit
        Atomics.notify(gate, 3);
      }
    });
    const [held, closed] = await Promise.all([holder.done, closer.done]);
    expect(held.completed).toMatchObject({ disposition: 'committed', replayed: false });
    expect(closed.closed).toMatchObject({ disposition: 'committed', replayed: true });
    expect(closed.closed.result).toEqual(held.completed.result);
    expect(row(operationId).state).toBe('committed');
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });

  it('P: Close that wins the writer lock fences a concurrently waiting execution before any domain write', async () => {
    const { ticket, operationId } = issue();
    orchestrator.admit({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Loser' } });
    db.exec('BEGIN IMMEDIATE'); // the Close transaction holds the lock first
    const waiting = startWorker({ mode: 'deliver', ticket, input: { title: 'Loser' } }, new SharedArrayBuffer(16), (message) => {
      if (message.starting) {
        // Nested inside the held writer transaction (a savepoint), then COMMIT.
        const closed = orchestrator.close({ ticket, ownerKey });
        db.exec('COMMIT');
        expect(closed).toMatchObject({ disposition: 'closed', replayed: false });
      }
    });
    const result = await waiting.done;
    expect(result.completed).toMatchObject({ disposition: 'closed', replayed: true });
    expect(row(operationId).state).toBe('closed');
    expect(counts(db).widgets).toBe(0);
  });

  it('L/N: a process killed after durable admission leaves an accepted operation that a restarted server completes', async () => {
    const { ticket, operationId } = issue();
    expect(await runChild({ mode: 'admit-then-exit', ticket, input: { title: 'Crash A', parts: ['p'] } })).toBe(40);
    reopen();
    expect(row(operationId).state).toBe('accepted');
    expect(orchestrator.status({ ticket, ownerKey })).toMatchObject({ disposition: 'accepted', outcomeKnown: false });
    expect(orchestrator.deliver({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Crash A', parts: ['x'] } }).disposition)
      .toBe('payload-mismatch');
    const recovered = orchestrator.deliver({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Crash A', parts: ['p'] } });
    expect(recovered).toMatchObject({ disposition: 'committed', replayed: false });
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });

  it('L/N: a process killed inside the domain transaction leaves no partial graph and the operation retryable', async () => {
    const { ticket, operationId } = issue();
    expect(await runChild({ mode: 'exit-inside-transaction', ticket, input: { title: 'Crash B', parts: ['p', 'q'] } })).toBe(41);
    reopen();
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(row(operationId).state).toBe('accepted');
    const recovered = orchestrator.deliver({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Crash B', parts: ['p', 'q'] } });
    expect(recovered).toMatchObject({ disposition: 'committed', replayed: false });
    expect(counts(db)).toEqual({ widgets: 1, parts: 2 });
  });

  it('M/N: a process killed after commit but before responding is recovered as the committed result', async () => {
    const { ticket, operationId } = issue();
    expect(await runChild({ mode: 'exit-after-commit', ticket, input: { title: 'Crash C', parts: ['p'] } })).toBe(42);
    reopen();
    expect(row(operationId).state).toBe('committed');
    const status = orchestrator.status({ ticket, ownerKey });
    expect(status).toMatchObject({ disposition: 'committed', result: { state: 'available', result: { title: 'Crash C', partCount: 1 } } });
    const replay = orchestrator.deliver({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Crash C', parts: ['p'] } });
    expect(replay).toMatchObject({ disposition: 'committed', replayed: true });
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });
});
