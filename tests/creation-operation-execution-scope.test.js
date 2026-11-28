// ID-F1 / F2 — transaction-scoped adapter access. Adapters never receive the
// raw connection: `create` gets a write handle leased for Transaction B only,
// every other hook a read-only handle leased for that call. Revocation is
// synchronous, so deferred continuations (returned Promises, thenables,
// microtasks, timers) find every handle, statement, nested transaction
// function and iterator dead. Rows are inspected after deferred work settles.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createCreationOperationRepository } from '../src/data/creation-operation-repository.js';
import { createTagRepository } from '../src/data/tag-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import {
  createCreationOperationOrchestrator,
  CreationExecutionScopeError,
  CreationRefusal,
} from '../src/services/creation-operation-orchestrator.js';
import { leadingSqlKeyword, openCreationDatabaseScope } from '../src/services/creation-execution-scope.js';
import {
  addShelf, counts, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE,
} from './helpers/creation-fixture-domain.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '3'.repeat(64);
const T0 = 1_800_000_000_000;
const SCOPE = shelfScope(1);
const INSERT_ESCAPE = 'INSERT INTO fixture_widgets (shelf_id, title, creation_key) VALUES (1, ?, ?)';

// Let every kind of deferred continuation run: microtasks, immediates, timers.
const settle = () => new Promise((resolve) => setTimeout(() => setImmediate(resolve), 25));

describe('transaction-scoped adapter access (ID-F1 / F2)', () => {
  let tmpDir;
  let db;
  let logged;
  let orchestrator;
  let ownerKey;

  function build(adapter) {
    const repository = createCreationOperationRepository(db);
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => T0 });
    orchestrator = createCreationOperationOrchestrator({
      db, repository, service, adapters: [adapter],
      applicationLogger: { error: (r) => logged.push(r), warn: (r) => logged.push(r) },
    });
    ownerKey = orchestrator.resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'admin' } });
    return orchestrator;
  }

  const row = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const issue = () => orchestrator.issue({ ownerKey, operationType: WIDGET_TYPE, scope: SCOPE });
  const deliver = (ticket, input) => orchestrator.deliver({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input });
  const titles = () => db.prepare('SELECT title FROM fixture_widgets ORDER BY id').pluck().all();
  const deferredLogs = () => logged.filter((r) => r.event === 'creation.adapter.deferred_settled').map((r) => r.context);

  /** Expect the operation to be accepted, unresolved, with its admitted fingerprint. */
  function expectAcceptedUnresolved(operationId, fingerprint) {
    expect(row(operationId)).toMatchObject({
      state: 'accepted', payload_fingerprint: fingerprint, result_refs: null, resolved_at: null,
    });
  }

  /** A legitimate retry creates exactly one complete graph that the receipt references. */
  function expectRetryCreatesOneGraph(ticket, operationId, input) {
    const retried = deliver(ticket, input);
    expect(retried).toMatchObject({ disposition: 'committed', replayed: false });
    expect(counts(db)).toEqual({ widgets: 1, parts: input.parts.length });
    const widget = db.prepare('SELECT id, title, creation_key FROM fixture_widgets').get();
    expect(widget).toMatchObject({ title: input.title, creation_key: operationId });
    const receipt = row(operationId);
    expect(receipt.state).toBe('committed');
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'fixture_widget', id: widget.id, key: operationId }]);
    expect(retried.result.result).toEqual({ widgetId: widget.id, title: input.title, partCount: input.parts.length });
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-scope-'));
    db = openDatabase(path.join(tmpDir, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    installFixtureSchema(db);
    addShelf(db, 1);
    logged = [];
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('A: the independent Promise.resolve().then(create) case writes nothing after settling, and a matching retry creates exactly one graph', async () => {
    const normal = createWidgetAdapter();
    let deferred = true;
    build(createWidgetAdapter({}, {
      create(context) {
        return deferred ? Promise.resolve().then(() => normal.create(context)) : normal.create(context);
      },
    }));
    const input = { title: 'Escaped callback', parts: ['part'] };
    const { ticket, operationId } = issue();
    expect(deliver(ticket, input)).toMatchObject({ disposition: 'execution-failed', retryable: true, committed: false });
    const fingerprint = row(operationId).payload_fingerprint;
    expect(fingerprint).toMatch(/^[0-9a-f]{64}$/);

    await settle();
    // 1. admission remains accepted; 2. nothing escaped; 3. no committed receipt.
    expectAcceptedUnresolved(operationId, fingerprint);
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    // The continuation really ran, and failed at the revoked handle.
    expect(deferredLogs()).toEqual([{
      operationType: WIDGET_TYPE, hook: 'create', settlement: 'rejected',
      errorName: 'CreationExecutionScopeError', errorCode: 'SCOPE_REVOKED',
    }]);

    // 4/5. a legitimate matching retry creates one graph the receipt references.
    deferred = false;
    expectRetryCreatesOneGraph(ticket, operationId, input);
    await settle();
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });

  it('B: an ordinary callback returning a thenable cannot write when the thenable is resolved', async () => {
    let thenError = null;
    build(createWidgetAdapter({}, {
      create({ db: handle, operationId }) {
        return {
          then(resolve, reject) {
            try {
              handle.prepare(INSERT_ESCAPE).run('thenable', operationId);
              resolve({ resultRefs: [{ kind: 'fixture_widget', id: 1 }] });
            } catch (error) {
              thenError = error;
              reject(error);
            }
          },
        };
      },
    }));
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 'thenable' }).disposition).toBe('execution-failed');
    await settle();
    expect(thenError).toBeInstanceOf(CreationExecutionScopeError);
    expect(thenError.code).toBe('SCOPE_REVOKED');
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(row(operationId).state).toBe('accepted');
    expect(deferredLogs()).toEqual([expect.objectContaining({ hook: 'create', settlement: 'rejected', errorCode: 'SCOPE_REVOKED' })]);
  });

  it('C: deferred writes scheduled before returning a normal result fail, and only the synchronous graph commits', async () => {
    const failures = [];
    const attemptLater = (handle, operationId, tag) => () => {
      try {
        handle.prepare(INSERT_ESCAPE).run(`escaped-${tag}`, `${operationId}-${tag}`);
        failures.push({ tag, wrote: true });
      } catch (error) {
        failures.push({ tag, code: error.code, name: error.name });
      }
    };
    const normal = createWidgetAdapter();
    build(createWidgetAdapter({}, {
      create(context) {
        const { db: handle, operationId } = context;
        queueMicrotask(attemptLater(handle, operationId, 'microtask'));
        Promise.resolve().then(attemptLater(handle, operationId, 'promise'));
        process.nextTick(attemptLater(handle, operationId, 'tick'));
        setImmediate(attemptLater(handle, operationId, 'immediate'));
        setTimeout(attemptLater(handle, operationId, 'timer'), 0);
        return normal.create(context);
      },
    }));
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 'Sync', parts: ['a', 'b'] })).toMatchObject({ disposition: 'committed', replayed: false });
    await settle();
    expect(failures.map((f) => f.tag).sort()).toEqual(['immediate', 'microtask', 'promise', 'tick', 'timer']);
    expect(failures.every((f) => f.name === 'CreationExecutionScopeError' && f.code === 'SCOPE_REVOKED')).toBe(true);
    expect(titles()).toEqual(['Sync']);
    expect(counts(db)).toEqual({ widgets: 1, parts: 2 });
    expect(row(operationId).state).toBe('committed');
  });

  it('D: a deferred write scheduled before throwing fails; the execution rolls back and stays retryable', async () => {
    let deferredError = null;
    let throwNow = true;
    const normal = createWidgetAdapter();
    build(createWidgetAdapter({}, {
      create(context) {
        if (!throwNow) return normal.create(context);
        const { db: handle, operationId } = context;
        handle.prepare(INSERT_ESCAPE).run('partial', operationId);
        setTimeout(() => {
          try { handle.prepare(INSERT_ESCAPE).run('after-throw', `${operationId}-late`); } catch (error) { deferredError = error; }
        }, 0);
        throw new Error('Simulated failure after scheduling');
      },
    }));
    const input = { title: 'Throws', parts: ['p'] };
    const { ticket, operationId } = issue();
    expect(deliver(ticket, input).disposition).toBe('execution-failed');
    const fingerprint = row(operationId).payload_fingerprint;
    await settle();
    expect(deferredError?.code).toBe('SCOPE_REVOKED');
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expectAcceptedUnresolved(operationId, fingerprint);
    throwNow = false;
    expectRetryCreatesOneGraph(ticket, operationId, input);
  });

  it('E: a deferred write scheduled before a controlled refusal fails; the refusal is recorded and nothing is written', async () => {
    let deferredError = null;
    build(createWidgetAdapter({}, {
      create({ db: handle, operationId }) {
        handle.prepare(INSERT_ESCAPE).run('partial', operationId);
        Promise.resolve().then(() => {
          try { handle.prepare(INSERT_ESCAPE).run('after-refusal', `${operationId}-late`); } catch (error) { deferredError = error; }
        });
        throw new CreationRefusal('WIDGET_PART_REFUSED');
      },
    }));
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 'Refused' })).toMatchObject({ disposition: 'rejected', outcomeCode: 'WIDGET_PART_REFUSED' });
    await settle();
    expect(deferredError?.code).toBe('SCOPE_REVOKED');
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(row(operationId)).toMatchObject({ state: 'rejected', outcome_code: 'WIDGET_PART_REFUSED', result_refs: null });
  });

  it('F/G: retained statements, nested transaction functions, iterators and repositories die with the scope after commit', async () => {
    const retained = {};
    const normal = createWidgetAdapter();
    build(createWidgetAdapter({}, {
      create(context) {
        const { db: handle } = context;
        retained.handle = handle;
        retained.insert = handle.prepare(INSERT_ESCAPE);
        retained.count = handle.prepare('SELECT COUNT(*) FROM fixture_widgets').pluck();
        retained.nested = handle.transaction((title, key) => retained.insert.run(title, key));
        retained.tags = createTagRepository(handle);
        retained.tag = retained.tags.create({ displayName: 'Scoped', normalizedName: 'scoped' });
        expect(handle.inTransaction).toBe(true);
        return normal.create(context);
      },
    }));
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 'Kept', parts: ['p'] }).disposition).toBe('committed');
    await settle();
    const revoked = (fn) => {
      try { fn(); } catch (error) { return error instanceof CreationExecutionScopeError ? error.code : `unexpected ${error}`; }
      return 'no error';
    };
    // G. access after a successful commit.
    expect(retained.handle.inTransaction).toBe(false);
    expect(retained.handle.active).toBe(false);
    expect(revoked(() => retained.handle.prepare('SELECT 1'))).toBe('SCOPE_REVOKED');
    expect(revoked(() => retained.handle.transaction(() => {}))).toBe('SCOPE_REVOKED');
    // F. retained capabilities obtained during the execution.
    expect(revoked(() => retained.insert.run('late', `${operationId}-late`))).toBe('SCOPE_REVOKED');
    expect(revoked(() => retained.count.get())).toBe('SCOPE_REVOKED');
    expect(revoked(() => retained.insert.pluck())).toBe('SCOPE_REVOKED');
    expect(revoked(() => retained.nested('late', `${operationId}-nested`))).toBe('SCOPE_REVOKED');
    expect(revoked(() => retained.nested.immediate('late', `${operationId}-nested`))).toBe('SCOPE_REVOKED');
    expect(revoked(() => retained.tags.create({ displayName: 'Late', normalizedName: 'late' }))).toBe('SCOPE_REVOKED');
    expect(revoked(() => retained.tags.findById(retained.tag.id))).toBe('SCOPE_REVOKED');
    // The tag written legitimately inside the execution committed with the graph.
    expect(db.prepare('SELECT normalized_name FROM tags').pluck().all()).toEqual(['scoped']);
    expect(titles()).toEqual(['Kept']);
    expect(row(operationId).state).toBe('committed');
  });

  it('H: retained capabilities die with the scope after rollback', async () => {
    const retained = {};
    build(createWidgetAdapter({}, {
      create({ db: handle, operationId }) {
        retained.handle = handle;
        retained.insert = handle.prepare(INSERT_ESCAPE);
        retained.insert.run('partial', operationId);
        throw new Error('transient');
      },
    }));
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 'Rolled' }).disposition).toBe('execution-failed');
    await settle();
    expect(() => retained.insert.run('late', 'k-late')).toThrow(expect.objectContaining({ code: 'SCOPE_REVOKED' }));
    expect(() => retained.handle.prepare('SELECT 1')).toThrow(expect.objectContaining({ code: 'SCOPE_REVOKED' }));
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(row(operationId).state).toBe('accepted');
  });

  it('I: legitimate nested synchronous repository transactions keep savepoint semantics inside the execution', () => {
    build(createWidgetAdapter({}, {
      create({ db: handle, intent, operationId }) {
        // A repository-style object built over the handle, as an integration
        // would build an existing CreatorCrate repository.
        const insertWidget = handle.prepare('INSERT INTO fixture_widgets (shelf_id, title, creation_key) VALUES (1, ?, ?)');
        const insertPart = handle.prepare('INSERT INTO fixture_widget_parts (widget_id, position, label) VALUES (?, ?, ?)');
        const addParts = handle.transaction((widgetId, labels) => {
          labels.forEach((label, position) => insertPart.run(widgetId, position, label));
        });
        const failingParts = handle.transaction((widgetId) => {
          insertPart.run(widgetId, 99, 'discarded');
          throw new Error('inner savepoint failure');
        });
        const tags = createTagRepository(handle);
        const createGraph = handle.transaction(() => {
          const widgetId = Number(insertWidget.run(intent.title, operationId).lastInsertRowid);
          addParts.immediate(widgetId, intent.parts);
          // An inner failure the domain handles rolls back only its savepoint.
          expect(() => failingParts(widgetId)).toThrow('inner savepoint failure');
          tags.create({ displayName: intent.title, normalizedName: intent.title.toLowerCase() });
          return widgetId;
        });
        const widgetId = createGraph();
        expect(handle.inTransaction).toBe(true);
        return { resultRefs: [{ kind: 'fixture_widget', id: widgetId, key: operationId }] };
      },
    }));
    const { ticket, operationId } = issue();
    const committed = deliver(ticket, { title: 'Nested', parts: ['a', 'b', 'c'] });
    expect(committed).toMatchObject({ disposition: 'committed', result: { state: 'available', result: { title: 'Nested', partCount: 3 } } });
    expect(db.prepare('SELECT label FROM fixture_widget_parts ORDER BY position').pluck().all()).toEqual(['a', 'b', 'c']);
    expect(db.prepare('SELECT normalized_name FROM tags').pluck().all()).toEqual(['nested']);
    expect(row(operationId).state).toBe('committed');
  });

  it('I (refusal): a refusal thrown inside a nested repository transaction still rolls back the whole adapter savepoint', () => {
    build(createWidgetAdapter({}, {
      create({ db: handle, operationId }) {
        const tags = createTagRepository(handle);
        handle.transaction(() => {
          handle.prepare(INSERT_ESCAPE).run('nested refusal', operationId);
          tags.create({ displayName: 'Nope', normalizedName: 'nope' });
          throw new CreationRefusal('WIDGET_SHELF_UNAVAILABLE');
        })();
        return { resultRefs: [{ kind: 'fixture_widget', id: 1 }] };
      },
    }));
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 'X' })).toMatchObject({ disposition: 'rejected', outcomeCode: 'WIDGET_SHELF_UNAVAILABLE' });
    expect(counts(db).widgets).toBe(0);
    expect(db.prepare('SELECT COUNT(*) FROM tags').pluck().get()).toBe(0);
    expect(row(operationId).state).toBe('rejected');
  });

  it('J: a matching retry after a refused asynchronous execution (thenable) creates exactly one graph', async () => {
    const normal = createWidgetAdapter();
    let attempts = 0;
    build(createWidgetAdapter({}, {
      create(context) {
        attempts += 1;
        if (attempts === 1) {
          context.db.prepare(INSERT_ESCAPE).run('sync part of async attempt', context.operationId);
          return { then: (resolve) => setTimeout(() => { try { resolve(normal.create(context)); } catch { /* revoked */ } }, 0) };
        }
        return normal.create(context);
      },
    }));
    const input = { title: 'Retry after async', parts: ['x', 'y'] };
    const { ticket, operationId } = issue();
    expect(deliver(ticket, input).disposition).toBe('execution-failed');
    const fingerprint = row(operationId).payload_fingerprint;
    await settle();
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expectAcceptedUnresolved(operationId, fingerprint);
    expectRetryCreatesOneGraph(ticket, operationId, input);
    // Replays do not execute again.
    expect(deliver(ticket, input)).toMatchObject({ disposition: 'committed', replayed: true });
    expect(attempts).toBe(2);
    await settle();
    expect(counts(db)).toEqual({ widgets: 1, parts: 2 });
  });

  it('the write handle refuses statements that would end, escape or reconfigure the transaction, and exposes no raw connection', () => {
    let observed;
    build(createWidgetAdapter({}, {
      create(context) {
        const { db: handle } = context;
        const refused = (sql) => {
          try { handle.prepare(sql); return 'prepared'; } catch (error) { return error.code ?? error.message; }
        };
        observed = {
          commit: refused('COMMIT'),
          end: refused('  /* hidden */ -- also\n end transaction'),
          rollback: refused(';ROLLBACK'),
          savepoint: refused('SAVEPOINT x'),
          release: refused('RELEASE x'),
          pragma: refused('PRAGMA foreign_keys = OFF'),
          attach: refused("ATTACH DATABASE ':memory:' AS other"),
          vacuum: refused('VACUUM'),
          keys: Object.keys(handle).sort(),
          hasExec: 'exec' in handle, hasPragma: 'pragma' in handle,
          statementDatabase: 'database' in handle.prepare('SELECT 1'),
          frozen: Object.isFrozen(handle) && Object.isFrozen(handle.prepare('SELECT 1')),
          stillInTransaction: handle.inTransaction,
        };
        return createWidgetAdapter().create(context);
      },
    }));
    expect(deliver(issue().ticket, { title: 'Guarded' }).disposition).toBe('committed');
    expect(observed).toEqual({
      commit: 'SCOPE_STATEMENT_REFUSED', end: 'SCOPE_STATEMENT_REFUSED', rollback: 'SCOPE_STATEMENT_REFUSED',
      savepoint: 'SCOPE_STATEMENT_REFUSED', release: 'SCOPE_STATEMENT_REFUSED', pragma: 'SCOPE_STATEMENT_REFUSED',
      attach: 'SCOPE_STATEMENT_REFUSED', vacuum: 'SCOPE_STATEMENT_REFUSED',
      keys: ['access', 'active', 'inTransaction', 'prepare', 'transaction'],
      hasExec: false, hasPragma: false, statementDatabase: false, frozen: true, stillInTransaction: true,
    });
    expect(leadingSqlKeyword('/* a */ -- b\n  insert into t values (1)')).toBe('INSERT');
  });

  it('non-create hooks get read-only access for the duration of the call only', async () => {
    const seen = {};
    const base = createWidgetAdapter();
    build(createWidgetAdapter({}, {
      authorizeScope(args) {
        seen.authorizeWrite ??= (() => {
          try { args.db.prepare(INSERT_ESCAPE); return 'prepared'; } catch (error) { return error.code; }
        })();
        seen.authorizeHandle = args.db;
        return base.authorizeScope(args);
      },
      resolveResult(args) {
        seen.resolveHandle = args.db;
        seen.resolveStatement = args.db.prepare('SELECT COUNT(*) FROM fixture_widgets').pluck();
        return base.resolveResult(args);
      },
      afterFirstCommit({ db: handle }) {
        seen.afterCommitWrite = (() => {
          try { handle.prepare(INSERT_ESCAPE); return 'prepared'; } catch (error) { return error.code; }
        })();
        seen.afterCommitTransaction = handle.inTransaction;
      },
    }));
    const { ticket } = issue();
    expect(deliver(ticket, { title: 'Read only' }).disposition).toBe('committed');
    await settle();
    expect(seen.authorizeWrite).toBe('SCOPE_READ_ONLY');
    expect(seen.afterCommitWrite).toBe('SCOPE_READ_ONLY');
    expect(seen.afterCommitTransaction).toBe(false);
    expect(() => seen.authorizeHandle.prepare('SELECT 1')).toThrow(expect.objectContaining({ code: 'SCOPE_REVOKED' }));
    expect(() => seen.resolveHandle.prepare('SELECT 1')).toThrow(expect.objectContaining({ code: 'SCOPE_REVOKED' }));
    expect(() => seen.resolveStatement.get()).toThrow(expect.objectContaining({ code: 'SCOPE_REVOKED' }));
    expect(counts(db).widgets).toBe(1);
  });

  it('a write lease cannot be granted outside a transaction, and is bound to the open transaction', () => {
    expect(() => openCreationDatabaseScope(db, { access: 'write' })).toThrow(expect.objectContaining({ code: 'SCOPE_NO_TRANSACTION' }));
    let lease;
    db.transaction(() => {
      lease = openCreationDatabaseScope(db, { access: 'write' });
      lease.handle.prepare(INSERT_ESCAPE).run('inside', 'k-inside');
    })();
    // Not revoked explicitly, but the transaction it was granted for ended:
    // the lease dies and never serves a later transaction.
    expect(() => lease.handle.prepare(INSERT_ESCAPE)).toThrow(expect.objectContaining({ code: 'SCOPE_NO_TRANSACTION' }));
    db.transaction(() => {
      expect(() => lease.handle.prepare(INSERT_ESCAPE)).toThrow(expect.objectContaining({ code: 'SCOPE_REVOKED' }));
    })();
    expect(db.prepare("SELECT COUNT(*) FROM fixture_widgets WHERE creation_key = 'k-inside'").pluck().get()).toBe(1);
  });

  it('an iterator open when its scope is revoked stops and releases its cursor', () => {
    db.prepare('INSERT INTO fixture_shelves (id, title) VALUES (2, ?), (3, ?)').run('Two', 'Three');
    const lease = openCreationDatabaseScope(db, { access: 'read' });
    const iterator = lease.handle.prepare('SELECT id FROM fixture_shelves ORDER BY id').pluck().iterate();
    expect(iterator.next()).toEqual({ value: 1, done: false });
    lease.revoke();
    expect(() => iterator.next()).toThrow(expect.objectContaining({ code: 'SCOPE_REVOKED' }));
    // The cursor was released: the connection is usable again.
    expect(db.prepare('SELECT COUNT(*) FROM fixture_shelves').pluck().get()).toBe(3);
  });
});
