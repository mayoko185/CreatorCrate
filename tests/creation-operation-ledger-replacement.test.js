// ID-F1 / F5 — database-level receipt immutability against SQLite conflict
// resolution. REPLACE deletes a conflicting row without firing DELETE
// triggers unless recursive_triggers is on, so the ledger refuses to recreate
// an existing identity in a BEFORE INSERT guard, and operation_id is
// explicitly NOT NULL. Exercised on real databases opened by the production
// opener, with recursive_triggers both off (the production setting) and on.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createCreationOperationRepository } from '../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator } from '../src/services/creation-operation-orchestrator.js';
import {
  addShelf, counts, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE,
} from './helpers/creation-fixture-domain.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '3'.repeat(64);
const T0 = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;
const SCOPE = shelfScope(1);
const COLUMNS = '(operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)';
const VALUES = "VALUES (@operationId, @generation, @ownerKey, @operationType, @targetScope, 'issued', @issuedAt, @admissionDeadline, @issuedAt)";
// Any of the pre-existing UPDATE guards is a correct refusal; which fires
// first depends on SQLite's trigger order.
const GUARDED = /immutable|bound once|illegal state transition/;
const RESET_SET = `state = 'issued', fingerprint_version = NULL, payload_fingerprint = NULL, accepted_at = NULL,
  resolved_at = NULL, result_version = NULL, result_refs = NULL, outcome_code = NULL`;

// Every SQL path that could recreate or overwrite an existing identity.
const ATTEMPTS = {
  'INSERT': `INSERT INTO creation_operations ${COLUMNS} ${VALUES}`,
  'INSERT OR REPLACE': `INSERT OR REPLACE INTO creation_operations ${COLUMNS} ${VALUES}`,
  'REPLACE INTO': `REPLACE INTO creation_operations ${COLUMNS} ${VALUES}`,
  'INSERT OR IGNORE': `INSERT OR IGNORE INTO creation_operations ${COLUMNS} ${VALUES}`,
  'INSERT OR ABORT': `INSERT OR ABORT INTO creation_operations ${COLUMNS} ${VALUES}`,
  'UPSERT DO NOTHING': `INSERT INTO creation_operations ${COLUMNS} ${VALUES} ON CONFLICT DO NOTHING`,
  'UPSERT DO UPDATE reopen': `INSERT INTO creation_operations ${COLUMNS} ${VALUES}
    ON CONFLICT (operation_id) DO UPDATE SET ${RESET_SET}`,
  'UPSERT DO UPDATE fingerprint': `INSERT INTO creation_operations ${COLUMNS} ${VALUES}
    ON CONFLICT (operation_id) DO UPDATE SET payload_fingerprint = '${'0'.repeat(64)}'`,
  'UPSERT DO UPDATE refs': `INSERT INTO creation_operations ${COLUMNS} ${VALUES}
    ON CONFLICT (operation_id) DO UPDATE SET result_refs = '[{"kind":"fixture_widget","id":999}]'`,
};

describe('ledger receipt replacement guard (ID-F1 / F5)', () => {
  let tmpDir;
  let db;
  let orchestrator;
  let repository;
  let ownerKey;
  let clock;

  const row = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  // rowid included: a delete-and-reinsert would change it even with equal columns.
  const table = () => db.prepare('SELECT rowid AS row_id, * FROM creation_operations ORDER BY rowid').all();
  const issue = () => orchestrator.issue({ ownerKey, operationType: WIDGET_TYPE, scope: SCOPE });
  const deliver = (ticket, input) => orchestrator.deliver({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input });
  const params = (operationId) => {
    const r = row(operationId);
    return {
      operationId, generation: r.generation, ownerKey: r.owner_key, operationType: r.operation_type,
      targetScope: r.target_scope, issuedAt: r.issued_at, admissionDeadline: r.admission_deadline,
    };
  };

  /** One operation in each ledger state, created through the real orchestrator. */
  function operationsInEveryState() {
    const issued = issue();
    const accepted = issue();
    orchestrator.admit({ ticket: accepted.ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Accepted' } });
    const committed = issue();
    deliver(committed.ticket, { title: 'Committed', parts: ['p'] });
    const rejected = issue();
    deliver(rejected.ticket, { title: 'Rejected', parts: ['REFUSE'] });
    const closed = issue();
    orchestrator.close({ ticket: closed.ticket, ownerKey });
    const ids = {
      issued: issued.operationId, accepted: accepted.operationId, committed: committed.operationId,
      rejected: rejected.operationId, closed: closed.operationId,
    };
    for (const [state, id] of Object.entries(ids)) expect(row(id).state).toBe(state);
    return ids;
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-replace-'));
    db = openDatabase(path.join(tmpDir, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    installFixtureSchema(db);
    addShelf(db, 1);
    clock = T0;
    repository = createCreationOperationRepository(db);
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => clock });
    orchestrator = createCreationOperationOrchestrator({ db, repository, service, adapters: [createWidgetAdapter()] });
    ownerKey = orchestrator.resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'admin' } });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('the production opener leaves recursive_triggers off and foreign keys on', () => {
    expect(db.pragma('recursive_triggers', { simple: true })).toBe(0);
    expect(db.pragma('foreign_keys', { simple: true })).toBe(1);
    expect(db.pragma('journal_mode', { simple: true })).toBe('wal');
  });

  it('a NULL, empty, malformed or non-text operation identity is rejected', () => {
    const template = params(issue().operationId);
    const insert = db.prepare(`INSERT INTO creation_operations ${COLUMNS} ${VALUES}`);
    const before = table();
    const bad = [null, '', 'A'.repeat(32), 'g'.repeat(32), '0'.repeat(31), '0'.repeat(33), ` ${'0'.repeat(31)}`, 1, 1.5];
    for (const operationId of bad) {
      expect(() => insert.run({ ...template, operationId }), String(operationId)).toThrow(/NOT NULL|CHECK constraint/);
    }
    expect(() => db.prepare(`INSERT INTO creation_operations ${COLUMNS}
      VALUES (CAST(? AS BLOB), ?, ?, ?, ?, 'issued', ?, ?, ?)`).run(
      'a'.repeat(32), template.generation, template.ownerKey, template.operationType, template.targetScope,
      template.issuedAt, template.admissionDeadline, template.issuedAt,
    )).toThrow(/CHECK constraint/);
    expect(db.prepare('SELECT COUNT(*) FROM creation_operations WHERE operation_id IS NULL').pluck().get()).toBe(0);
    expect(table()).toEqual(before);
  });

  it('a valid first issuance is accepted, and normal transitions still succeed', () => {
    const fresh = { ...params(issue().operationId), operationId: 'b'.repeat(32) };
    expect(db.prepare(`INSERT INTO creation_operations ${COLUMNS} ${VALUES}`).run(fresh).changes).toBe(1);
    expect(row('b'.repeat(32)).state).toBe('issued');
    const ids = operationsInEveryState();
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
    expect(JSON.parse(row(ids.committed).result_refs)).toEqual([{ kind: 'fixture_widget', id: 1, key: ids.committed }]);
  });

  for (const recursive of [0, 1]) {
    for (const [name, sql] of Object.entries(ATTEMPTS)) {
      it(`${name} cannot recreate or alter any existing identity (recursive_triggers=${recursive})`, () => {
        const ids = operationsInEveryState();
        db.pragma(`recursive_triggers = ${recursive ? 'ON' : 'OFF'}`);
        expect(db.pragma('recursive_triggers', { simple: true })).toBe(recursive);
        const before = table();
        const widgets = counts(db);
        const statement = db.prepare(sql);
        for (const [state, operationId] of Object.entries(ids)) {
          expect(() => statement.run(params(operationId)), `${state}`).toThrow(/never reissued or replaced/);
        }
        // Every receipt — state, fingerprint, result references, rowid — is unchanged.
        expect(table()).toEqual(before);
        expect(counts(db)).toEqual(widgets);
        // The committed operation still replays its original result.
        const committedRow = row(ids.committed);
        expect(committedRow).toMatchObject({ state: 'committed', result_refs: before.find((r) => r.operation_id === ids.committed).result_refs });
      });
    }
  }

  it('the rowid of a terminal receipt survives replacement attempts (no delete-and-reinsert)', () => {
    const { committed } = operationsInEveryState();
    const rowidBefore = db.prepare('SELECT rowid FROM creation_operations WHERE operation_id = ?').pluck().get(committed);
    for (const recursive of ['OFF', 'ON']) {
      db.pragma(`recursive_triggers = ${recursive}`);
      expect(() => db.prepare(ATTEMPTS['INSERT OR REPLACE']).run(params(committed))).toThrow(/never reissued/);
    }
    expect(db.prepare('SELECT rowid FROM creation_operations WHERE operation_id = ?').pluck().get(committed)).toBe(rowidBefore);
  });

  it('UPDATE paths, including UPDATE OR REPLACE, still cannot reopen or re-key a terminal receipt', () => {
    const ids = operationsInEveryState();
    const before = table();
    expect(() => db.prepare(`UPDATE OR REPLACE creation_operations SET ${RESET_SET} WHERE operation_id = ?`).run(ids.committed))
      .toThrow(GUARDED);
    expect(() => db.prepare('UPDATE OR REPLACE creation_operations SET operation_id = ? WHERE operation_id = ?').run(ids.issued, ids.accepted))
      .toThrow(GUARDED);
    expect(() => db.prepare("UPDATE creation_operations SET state = 'accepted' WHERE operation_id = ?").run(ids.closed))
      .toThrow(GUARDED);
    expect(table()).toEqual(before);
  });

  it('expired unused-ticket cleanup still removes only expired issued rows', () => {
    const ids = operationsInEveryState();
    clock = T0 + 8 * DAY;
    const removed = repository.deleteExpiredUnadmitted({ now: clock, limit: 25 });
    expect(removed).toBe(1);
    expect(row(ids.issued)).toBeUndefined();
    for (const state of ['accepted', 'committed', 'rejected', 'closed']) expect(row(ids[state]).state).toBe(state);
  });

  it('the accepted fingerprint survives replacement attempts and the original still executes', () => {
    const { ticket, operationId } = issue();
    orchestrator.admit({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Survivor', parts: ['s'] } });
    const fingerprint = row(operationId).payload_fingerprint;
    for (const sql of Object.values(ATTEMPTS)) expect(() => db.prepare(sql).run(params(operationId))).toThrow(/never reissued/);
    expect(row(operationId)).toMatchObject({ state: 'accepted', payload_fingerprint: fingerprint });
    expect(deliver(ticket, { title: 'Survivor', parts: ['s'] })).toMatchObject({ disposition: 'committed', replayed: false });
    expect(row(operationId)).toMatchObject({ state: 'committed', payload_fingerprint: fingerprint });
  });
});
