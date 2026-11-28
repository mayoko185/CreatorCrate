// ID-01 — creation-operation ledger persistence, state invariants and
// contention, against real disposable SQLite databases.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { Worker } from 'node:worker_threads';
import { fileURLToPath } from 'node:url';
import Database from 'better-sqlite3';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import {
  createCreationOperationRepository,
  CreationOperationValidationError,
  CreationOperationIntegrityError,
  readCreationGeneration,
  rotateCreationGenerationForRestore,
  serializeResultRefs,
  MAX_RESULT_REFS,
} from '../src/data/creation-operation-repository.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const WORKER = new URL('./helpers/creation-operation-contention-worker.js', import.meta.url);
const T0 = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;
const OWNER = 'a'.repeat(64);
const OTHER_OWNER = 'b'.repeat(64);
const FP1 = '1'.repeat(64);
const FP2 = '2'.repeat(64);

let counter = 0;
function opId() {
  counter += 1;
  return counter.toString(16).padStart(32, '0');
}

describe('creation-operation repository', () => {
  let tmpDir;
  let dbPath;
  let db;
  let repo;
  let generation;

  function issue(overrides = {}) {
    const identity = {
      operationId: opId(), generation, ownerKey: OWNER, operationType: 'note.create', targetScope: 'chapter:7',
      ...overrides,
    };
    const result = repo.insertIssued({ ...identity, issuedAt: T0, admissionDeadline: T0 + 7 * DAY });
    expect(result.status).toBe('issued');
    return identity;
  }

  function accept(identity, fingerprint = FP1, now = T0 + 1) {
    return repo.bindPayload({ ...identity, fingerprintVersion: 1, payloadFingerprint: fingerprint, now });
  }

  function commit(identity, fingerprint = FP1, now = T0 + 2, refs = [{ kind: 'note', id: 42 }]) {
    return repo.recordCommitted({
      ...identity, fingerprintVersion: 1, payloadFingerprint: fingerprint, resultVersion: 1, resultRefs: refs, now,
    });
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-repo-'));
    dbPath = path.join(tmpDir, 'creatorcrate.db');
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    repo = createCreationOperationRepository(db);
    generation = repo.getCurrentGeneration();
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed by test */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('identity and uniqueness', () => {
    it('inserts an issued operation with no payload, result or outcome', () => {
      const identity = issue();
      const row = repo.findOwnedOperation(identity);
      expect(row).toMatchObject({
        ...identity, state: 'issued', fingerprintVersion: null, payloadFingerprint: null,
        acceptedAt: null, resolvedAt: null, resultVersion: null, resultRefs: null, outcomeCode: null,
        issuedAt: T0, admissionDeadline: T0 + 7 * DAY, updatedAt: T0,
      });
    });

    it('enforces operation identity uniqueness', () => {
      const identity = issue();
      expect(() => repo.insertIssued({ ...identity, ownerKey: OTHER_OWNER, issuedAt: T0, admissionDeadline: T0 + DAY }))
        // ID-F1: the BEFORE INSERT mint-once guard refuses the duplicate
        // before SQLite's own PRIMARY KEY check is reached.
        .toThrow(/never reissued or replaced|UNIQUE|PRIMARY KEY/);
    });

    it('refuses issuance in a generation that is not current', () => {
      const result = repo.insertIssued({
        operationId: opId(), generation: 'f'.repeat(32), ownerKey: OWNER, operationType: 'note.create',
        targetScope: 'chapter:7', issuedAt: T0, admissionDeadline: T0 + DAY,
      });
      expect(result).toEqual({ status: 'generation-fenced', operation: null });
      expect(db.prepare('SELECT COUNT(*) FROM creation_operations').pluck().get()).toBe(0);
    });

    it('validates every identity field before touching SQL', () => {
      const base = { operationId: opId(), generation, ownerKey: OWNER, operationType: 'note.create', targetScope: 'chapter:7', issuedAt: T0, admissionDeadline: T0 + 1 };
      for (const bad of [
        { operationId: 'ABC' }, { operationId: 'g'.repeat(32) }, { generation: '1'.repeat(31) },
        { ownerKey: 'A'.repeat(64) }, { operationType: 'Note' }, { operationType: 'x'.repeat(65) },
        { targetScope: '' }, { targetScope: 'chapter 7' }, { targetScope: 'a'.repeat(201) },
        { issuedAt: -1 }, { admissionDeadline: T0 },
      ]) {
        expect(() => repo.insertIssued({ ...base, ...bad }), JSON.stringify(bad)).toThrow(CreationOperationValidationError);
      }
    });

    it('finds an operation only for its owner and generation', () => {
      const identity = issue();
      expect(repo.findOwnedOperation({ ...identity, ownerKey: OTHER_OWNER })).toBeNull();
      expect(repo.findOwnedOperation({ ...identity, generation: 'e'.repeat(32) })).toBeNull();
      expect(repo.findOwnedOperation(identity)?.operationId).toBe(identity.operationId);
    });

    it('lists only one owner’s operations for one type and target scope', () => {
      const mine = [issue(), issue()];
      issue({ ownerKey: OTHER_OWNER });
      issue({ targetScope: 'chapter:8' });
      issue({ operationType: 'book.create' });
      const listed = repo.listOwnerScopeOperations({ ownerKey: OWNER, operationType: 'note.create', targetScope: 'chapter:7' });
      expect(listed.map((row) => row.operationId).sort()).toEqual(mine.map((m) => m.operationId).sort());
    });
  });

  describe('guarded state transitions', () => {
    it('follows issued → accepted → committed with a durable bounded receipt', () => {
      const identity = issue();
      const bound = accept(identity);
      expect(bound).toMatchObject({ status: 'accepted', bound: true });
      expect(bound.operation).toMatchObject({ acceptedAt: T0 + 1, payloadFingerprint: FP1, fingerprintVersion: 1 });
      const committed = commit(identity);
      expect(committed).toMatchObject({ status: 'committed', transitioned: true });
      expect(committed.operation.resultRefs).toEqual([{ kind: 'note', id: 42 }]);
      expect(committed.operation).toMatchObject({ resolvedAt: T0 + 2, resultVersion: 1, outcomeCode: null });
    });

    it('records an authoritative rejection only for the bound payload', () => {
      const identity = issue();
      accept(identity);
      const wrong = repo.recordRejected({ ...identity, fingerprintVersion: 1, payloadFingerprint: FP2, outcomeCode: 'PARENT_MISSING', now: T0 + 2 });
      expect(wrong).toMatchObject({ transitioned: false, status: 'accepted' });
      const rejected = repo.recordRejected({ ...identity, fingerprintVersion: 1, payloadFingerprint: FP1, outcomeCode: 'PARENT_MISSING', now: T0 + 2 });
      expect(rejected).toMatchObject({ status: 'rejected', transitioned: true });
      expect(rejected.operation).toMatchObject({ outcomeCode: 'PARENT_MISSING', resultRefs: null });
    });

    it('closes an unadmitted operation and a fenced admitted one', () => {
      const unadmitted = issue();
      expect(repo.close({ ...unadmitted, expectedState: 'issued', outcomeCode: 'CLOSED_BY_OWNER', now: T0 + 1 }))
        .toMatchObject({ status: 'closed', transitioned: true });
      const admitted = issue();
      accept(admitted);
      expect(repo.close({ ...admitted, expectedState: 'issued', outcomeCode: 'CLOSED_BY_OWNER', now: T0 + 2 }))
        .toMatchObject({ transitioned: false, status: 'accepted' });
      const closed = repo.close({ ...admitted, expectedState: 'accepted', outcomeCode: 'CLOSED_BY_OWNER', now: T0 + 2 });
      expect(closed).toMatchObject({ status: 'closed', transitioned: true });
      expect(closed.operation.payloadFingerprint).toBe(FP1);
    });

    it('refuses commit or rejection of an operation that was never admitted', () => {
      const identity = issue();
      expect(commit(identity)).toMatchObject({ transitioned: false, status: 'issued' });
      expect(repo.recordRejected({ ...identity, fingerprintVersion: 1, payloadFingerprint: FP1, outcomeCode: 'X', now: T0 + 1 }))
        .toMatchObject({ transitioned: false, status: 'issued' });
    });

    it('keeps the first payload identity: a different fingerprint cannot replace it', () => {
      const identity = issue();
      accept(identity, FP1);
      const second = accept(identity, FP2, T0 + 5);
      expect(second).toMatchObject({ status: 'accepted', bound: false, fingerprintMatches: false });
      const same = accept(identity, FP1, T0 + 5);
      expect(same).toMatchObject({ status: 'accepted', bound: false, fingerprintMatches: true });
      expect(commit(identity, FP2)).toMatchObject({ transitioned: false, status: 'accepted' });
      expect(repo.findOwnedOperation(identity)).toMatchObject({ payloadFingerprint: FP1, acceptedAt: T0 + 1 });
    });

    it('never reopens or alters a terminal receipt through the repository', () => {
      for (const finish of ['commit', 'reject', 'close']) {
        const identity = issue();
        accept(identity);
        if (finish === 'commit') commit(identity);
        if (finish === 'reject') repo.recordRejected({ ...identity, fingerprintVersion: 1, payloadFingerprint: FP1, outcomeCode: 'REFUSED', now: T0 + 2 });
        if (finish === 'close') repo.close({ ...identity, expectedState: 'accepted', outcomeCode: 'FENCED', now: T0 + 2 });
        const before = repo.findOwnedOperation(identity);
        expect(accept(identity, FP1, T0 + 9).bound).toBe(false);
        expect(commit(identity, FP1, T0 + 9).transitioned).toBe(false);
        expect(repo.recordRejected({ ...identity, fingerprintVersion: 1, payloadFingerprint: FP1, outcomeCode: 'X', now: T0 + 9 }).transitioned).toBe(false);
        expect(repo.close({ ...identity, expectedState: 'accepted', outcomeCode: 'X', now: T0 + 9 }).transitioned).toBe(false);
        expect(repo.findOwnedOperation(identity)).toEqual(before);
      }
    });

    it('requires the full operation identity for every transition (ownership preserved)', () => {
      const identity = issue();
      for (const swap of [{ ownerKey: OTHER_OWNER }, { operationType: 'book.create' }, { targetScope: 'chapter:8' }]) {
        expect(accept({ ...identity, ...swap })).toMatchObject({ status: 'missing', operation: null });
      }
      accept(identity);
      expect(commit({ ...identity, ownerKey: OTHER_OWNER })).toMatchObject({ transitioned: false, status: 'missing', operation: null });
      expect(repo.findOwnedOperation(identity).state).toBe('accepted');
    });

    it('refuses admission at and after the admission deadline, and keeps an admitted operation past it', () => {
      const late = issue();
      expect(accept(late, FP1, T0 + 7 * DAY)).toMatchObject({ status: 'expired', bound: false });
      expect(repo.findOwnedOperation(late).state).toBe('issued');
      const onTime = issue();
      expect(accept(onTime, FP1, T0 + 7 * DAY - 1).bound).toBe(true);
      expect(commit(onTime, FP1, T0 + 30 * DAY)).toMatchObject({ status: 'committed', transitioned: true });
    });

    it('refuses writes for operations of an earlier generation', () => {
      const issuedBefore = issue();
      const admittedBefore = issue();
      accept(admittedBefore);
      rotateCreationGenerationForRestore(db, { randomBytes: crypto.randomBytes });
      expect(accept(issuedBefore)).toMatchObject({ status: 'generation-fenced' });
      expect(commit(admittedBefore)).toMatchObject({ transitioned: false, status: 'generation-fenced' });
      expect(repo.close({ ...admittedBefore, expectedState: 'accepted', outcomeCode: 'X', now: T0 + 3 }))
        .toMatchObject({ transitioned: false, status: 'generation-fenced' });
      expect(repo.findOwnedOperation(admittedBefore).state).toBe('accepted');
    });
  });

  describe('database-level invariants (any SQL, not only the repository)', () => {
    it('rejects inserts that do not start issued, and malformed shapes', () => {
      const id = opId();
      expect(() => db.prepare(`INSERT INTO creation_operations
        (operation_id, generation, owner_key, operation_type, target_scope, state, fingerprint_version, payload_fingerprint,
         issued_at, admission_deadline, accepted_at, resolved_at, updated_at, result_version, result_refs)
        VALUES (?, ?, ?, 'note.create', 'chapter:7', 'committed', 1, ?, ?, ?, ?, ?, ?, 1, '[]')`)
        .run(id, generation, OWNER, FP1, T0, T0 + DAY, T0, T0, T0)).toThrow(/start issued/);
      expect(() => db.prepare(`INSERT INTO creation_operations
        (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at, payload_fingerprint)
        VALUES (?, ?, ?, 'note.create', 'chapter:7', 'issued', ?, ?, ?, ?)`)
        .run(id, generation, OWNER, T0, T0 + DAY, T0, FP1)).toThrow(/CHECK/);
      expect(() => db.prepare(`INSERT INTO creation_operations
        (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
        VALUES (?, ?, ?, 'note.create', 'chapter:7', 'bogus', ?, ?, ?)`)
        .run(id, generation, OWNER, T0, T0 + DAY, T0)).toThrow(/CHECK|start issued/);
    });

    it('refuses illegal transitions, terminal edits, payload rebinding and identity changes', () => {
      const identity = issue();
      const raw = (sql, ...args) => () => db.prepare(sql).run(...args, identity.operationId);
      expect(raw(`UPDATE creation_operations SET state = 'committed', resolved_at = 1, result_version = 1, result_refs = '[]',
        payload_fingerprint = '${FP1}', fingerprint_version = 1, accepted_at = ${T0} WHERE operation_id = ?`)).toThrow(/illegal state transition/);
      expect(raw('UPDATE creation_operations SET owner_key = ? WHERE operation_id = ?', OTHER_OWNER)).toThrow(/identity is immutable|illegal state transition/);
      expect(raw('UPDATE creation_operations SET admission_deadline = admission_deadline + 1 WHERE operation_id = ?')).toThrow(/identity is immutable|illegal state transition/);
      accept(identity);
      expect(raw(`UPDATE creation_operations SET payload_fingerprint = '${FP2}' WHERE operation_id = ?`)).toThrow(/bound once/);
      expect(raw(`UPDATE creation_operations SET state = 'issued', payload_fingerprint = NULL, fingerprint_version = NULL, accepted_at = NULL WHERE operation_id = ?`))
        .toThrow(/illegal state transition|bound once/);
      commit(identity);
      expect(raw(`UPDATE creation_operations SET state = 'accepted', resolved_at = NULL, result_refs = NULL, result_version = NULL WHERE operation_id = ?`))
        .toThrow(/terminal receipts are immutable|illegal state transition/);
      expect(raw(`UPDATE creation_operations SET result_refs = '[{"kind":"note","id":99}]' WHERE operation_id = ?`)).toThrow(/terminal receipts are immutable|illegal state transition/);
      expect(raw('DELETE FROM creation_operations WHERE operation_id = ?')).toThrow(/retained/);
    });

    it('bounds persisted result references in the schema as well', () => {
      const identity = issue();
      accept(identity);
      const huge = JSON.stringify(Array.from({ length: 200 }, (_, i) => ({ kind: 'note', id: i + 1 })));
      expect(() => db.prepare(`UPDATE creation_operations SET state = 'committed', resolved_at = ?, result_version = 1, result_refs = ?
        WHERE operation_id = ?`).run(T0 + 2, huge, identity.operationId)).toThrow(/CHECK/);
      expect(() => db.prepare(`UPDATE creation_operations SET state = 'committed', resolved_at = ?, result_version = 1, result_refs = '{"a":1}'
        WHERE operation_id = ?`).run(T0 + 2, identity.operationId)).toThrow(/CHECK/);
    });

    it('protects the generation record from deletion, reuse and malformed values', () => {
      expect(() => db.prepare("DELETE FROM app_meta WHERE key = 'creation_operation_generation'").run()).toThrow(/cannot be removed/);
      expect(() => db.prepare("UPDATE app_meta SET value = value WHERE key = 'creation_operation_generation'").run()).toThrow(/rotates/);
      expect(() => db.prepare("UPDATE app_meta SET value = 'XYZ' WHERE key = 'creation_operation_generation'").run()).toThrow(/rotates/);
      expect(readCreationGeneration(db)).toBe(generation);
    });
  });

  describe('result references', () => {
    it('accepts bounded, versioned typed references with optional stable keys', () => {
      expect(serializeResultRefs(1, [{ kind: 'note', id: 3 }, { kind: 'chapter', id: 9, key: 'g1:9' }]))
        .toBe('[{"kind":"note","id":3},{"kind":"chapter","id":9,"key":"g1:9"}]');
    });

    it('refuses unversioned, arbitrary or unbounded result data', () => {
      for (const [version, refs] of [
        [2, [{ kind: 'note', id: 1 }]], [1, []], [1, {}], [1, [{ kind: 'note', id: 0 }]],
        [1, [{ kind: 'Note', id: 1 }]], [1, [{ kind: 'note', id: 1, payload: 'x' }]],
        [1, [{ kind: 'note', id: 1, key: 'has space' }]],
        [1, Array.from({ length: MAX_RESULT_REFS + 1 }, (_, i) => ({ kind: 'note', id: i + 1 }))],
        [1, Array.from({ length: 8 }, (_, i) => ({ kind: 'n'.repeat(32), id: i + 1, key: 'k'.repeat(128) }))],
      ]) {
        expect(() => serializeResultRefs(version, refs), JSON.stringify(refs).slice(0, 60)).toThrow(CreationOperationValidationError);
      }
    });

    it('re-validates persisted references on read', () => {
      const identity = issue();
      accept(identity);
      commit(identity);
      // Simulate external corruption that bypasses triggers (never done by the app).
      db.exec('DROP TRIGGER creation_operations_terminal_immutable; DROP TRIGGER creation_operations_legal_transition');
      db.prepare(`UPDATE creation_operations SET result_refs = '[{"kind":"note","id":-1}]' WHERE operation_id = ?`).run(identity.operationId);
      expect(() => repo.findOwnedOperation(identity)).toThrow(CreationOperationIntegrityError);
    });
  });

  describe('retention and entity independence', () => {
    it('keeps receipts when the created entity is deleted (no cascade, no reopening)', () => {
      const projectId = Number(db.prepare(`INSERT INTO projects (title, slug, status, project_type) VALUES ('P', 'p', 'tbd', 'images')`).run().lastInsertRowid);
      const bookId = Number(db.prepare(`INSERT INTO books (title, sort_order) VALUES ('B', 0)`).run().lastInsertRowid);
      const noteId = Number(db.prepare(`INSERT INTO notes (title, content, book_id) VALUES ('N', 'body', ?)`).run(bookId).lastInsertRowid);
      db.prepare('INSERT INTO note_projects (note_id, project_id) VALUES (?, ?)').run(noteId, projectId);
      const identity = issue({ targetScope: `book:${bookId}` });
      accept(identity);
      commit(identity, FP1, T0 + 2, [{ kind: 'note', id: noteId }]);
      db.prepare('DELETE FROM notes WHERE id = ?').run(noteId);
      db.prepare('DELETE FROM books WHERE id = ?').run(bookId);
      db.prepare('DELETE FROM projects WHERE id = ?').run(projectId);
      expect(db.prepare('SELECT COUNT(*) FROM notes WHERE id = ?').pluck().get(noteId)).toBe(0);
      const receipt = repo.findOwnedOperation(identity);
      expect(receipt).toMatchObject({ state: 'committed', resultRefs: [{ kind: 'note', id: noteId }] });
      expect(accept(identity, FP1, T0 + 3).bound).toBe(false);
      // AUTOINCREMENT: the deleted note's id is not handed to a new note.
      const nextBook = Number(db.prepare(`INSERT INTO books (title, sort_order) VALUES ('B2', 1)`).run().lastInsertRowid);
      const nextNote = Number(db.prepare(`INSERT INTO notes (title, content, book_id) VALUES ('N2', '', ?)`).run(nextBook).lastInsertRowid);
      expect(nextNote).toBeGreaterThan(noteId);
    });

    it('cleans up only expired unadmitted operations, in bounded batches', () => {
      const expired = [issue(), issue(), issue()];
      const admitted = issue();
      accept(admitted);
      const committed = issue();
      accept(committed);
      commit(committed);
      const closed = issue();
      repo.close({ ...closed, expectedState: 'issued', outcomeCode: 'CLOSED_BY_OWNER', now: T0 + 1 });
      const fresh = repo.insertIssued({
        operationId: opId(), generation, ownerKey: OWNER, operationType: 'note.create', targetScope: 'chapter:7',
        issuedAt: T0 + 5 * DAY, admissionDeadline: T0 + 12 * DAY,
      });
      const at = T0 + 7 * DAY;
      expect(repo.deleteExpiredUnadmitted({ now: at - 1, limit: 10 })).toBe(0);
      expect(repo.deleteExpiredUnadmitted({ now: at, limit: 2 })).toBe(2);
      expect(repo.deleteExpiredUnadmitted({ now: T0 + 365 * DAY * 50, limit: 10 })).toBe(2);
      expect(expired.every((e) => repo.findOwnedOperation(e) === null)).toBe(true);
      expect(repo.findOwnedOperation(fresh.operation)).toBeNull();
      for (const kept of [admitted, committed, closed]) expect(repo.findOwnedOperation(kept)).not.toBeNull();
      expect(() => repo.deleteExpiredUnadmitted({ now: at, limit: 501 })).toThrow(CreationOperationValidationError);
    });
  });

  describe('contention across separate SQLite connections', () => {
    function runWorkers(specs) {
      const barrier = new SharedArrayBuffer(8);
      const gate = new Int32Array(barrier);
      const workers = specs.map((spec) => new Worker(WORKER, { workerData: { dbPath, barrier, ...spec } }));
      const done = workers.map((worker) => new Promise((resolve, reject) => {
        worker.once('message', resolve);
        worker.once('error', reject);
      }));
      return (async () => {
        while (Atomics.load(gate, 1) < specs.length) await new Promise((r) => setImmediate(r));
        Atomics.store(gate, 0, 1);
        Atomics.notify(gate, 0);
        const results = await Promise.all(done);
        await Promise.all(workers.map((worker) => worker.terminate()));
        return results;
      })();
    }

    it('lets exactly one of many concurrent admissions bind each operation', async () => {
      const operations = Array.from({ length: 40 }, () => issue());
      const fingerprints = Array.from({ length: 6 }, (_, i) => String(i + 3).repeat(64));
      const results = await runWorkers(fingerprints.map((fingerprint) => ({
        action: 'bind', operations, now: T0 + 1, fingerprint,
      })));
      for (const identity of operations) {
        const attempts = results.map((list, worker) => ({ worker, ...list.find((r) => r.operationId === identity.operationId) }));
        expect(attempts.every((a) => !a.error), JSON.stringify(attempts)).toBe(true);
        const winners = attempts.filter((a) => a.bound);
        expect(winners).toHaveLength(1);
        expect(repo.findOwnedOperation(identity).payloadFingerprint).toBe(fingerprints[winners[0].worker]);
      }
    });

    it('never lets cleanup race an admission into a deleted-but-bound or executable-again state', async () => {
      const operations = Array.from({ length: 150 }, () => issue());
      const deadline = T0 + 7 * DAY;
      const [admissions] = await runWorkers([
        { action: 'bind', operations, now: deadline - 1, fingerprint: FP1 },
        { action: 'cleanup', operations: operations.slice(0, 50), now: deadline },
      ]);
      let kept = 0;
      let removed = 0;
      for (const identity of operations) {
        const admission = admissions.find((r) => r.operationId === identity.operationId);
        expect(admission.error).toBeUndefined();
        const row = repo.findOwnedOperation(identity);
        if (admission.bound) {
          expect(row?.state).toBe('accepted');
          kept += 1;
        } else {
          expect(admission.status).toBe('missing');
          expect(row).toBeNull();
          removed += 1;
          // The removed ticket can never be admitted later.
          expect(accept(identity, FP1, deadline - 1).status).toBe('missing');
        }
      }
      expect(kept + removed).toBe(operations.length);
    });

    it('lets exactly one of a concurrent commit and close resolve an admitted operation', async () => {
      const operations = Array.from({ length: 60 }, () => issue());
      for (const identity of operations) accept(identity);
      const [commits, closes] = await runWorkers([
        { action: 'commit', operations, now: T0 + 2, fingerprint: FP1 },
        { action: 'close', operations, now: T0 + 2, fingerprint: FP1 },
      ]);
      for (const identity of operations) {
        const c = commits.find((r) => r.operationId === identity.operationId);
        const z = closes.find((r) => r.operationId === identity.operationId);
        expect(c.error ?? z.error).toBeUndefined();
        expect(Number(c.transitioned) + Number(z.transitioned)).toBe(1);
        expect(repo.findOwnedOperation(identity).state).toBe(c.transitioned ? 'committed' : 'closed');
      }
    });

    it('participates in a caller’s immediate writer transaction and rolls back with it', () => {
      const identity = issue();
      const other = new Database(dbPath, { timeout: 0 });
      try {
        const otherRepo = createCreationOperationRepository(other);
        const tx = db.transaction(() => {
          expect(accept(identity).bound).toBe(true);
          // A second connection cannot write while the writer transaction is open.
          expect(() => otherRepo.bindPayload({ ...identity, fingerprintVersion: 1, payloadFingerprint: FP2, now: T0 + 1 }))
            .toThrow(/busy|locked/i);
          throw new Error('domain write failed');
        });
        expect(() => tx.immediate()).toThrow('domain write failed');
        expect(repo.findOwnedOperation(identity).state).toBe('issued');
        expect(otherRepo.bindPayload({ ...identity, fingerprintVersion: 1, payloadFingerprint: FP2, now: T0 + 1 }).bound).toBe(true);
      } finally {
        other.close();
      }
    });
  });
});
