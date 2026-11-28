// ID-02 — transactional creation orchestration on real disposable SQLite
// databases: two durable steps, replay, mismatch, refusal/rollback, Close,
// expiry, missing rows and result identity. Contention, crash and restore
// scenarios live in creation-operation-concurrency / -orchestrator-restore.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import {
  createCreationOperationRepository,
  rotateCreationGenerationForRestore,
} from '../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import {
  createCreationOperationOrchestrator,
  defineCreationAdapter,
  CreationAdapterContractError,
  CreationRefusal,
} from '../src/services/creation-operation-orchestrator.js';
import {
  addShelf, counts, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE,
} from './helpers/creation-fixture-domain.js';
import crypto from 'node:crypto';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '3'.repeat(64);
const T0 = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;
const SCOPE = shelfScope(1);

describe('creation orchestration (ID-02)', () => {
  let tmpDir;
  let db;
  let clock;
  let hooks;
  let logged;
  let orchestrator;
  let ownerA;
  let ownerB;

  function build(adapters = [createWidgetAdapter(hooks)]) {
    const repository = createCreationOperationRepository(db);
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => clock });
    return createCreationOperationOrchestrator({
      db, repository, service, adapters, applicationLogger: { error: (r) => logged.push(r), warn: (r) => logged.push(r) },
    });
  }

  const row = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const issue = (ownerKey = ownerA, scope = SCOPE) => orchestrator.issue({ ownerKey, operationType: WIDGET_TYPE, scope });
  const deliver = (ticket, input, { ownerKey = ownerA, scope = SCOPE, context } = {}) => orchestrator.deliver({
    ticket, ownerKey, operationType: WIDGET_TYPE, scope, input, context,
  });

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-orch-'));
    db = openDatabase(path.join(tmpDir, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    installFixtureSchema(db);
    addShelf(db, 1);
    addShelf(db, 2);
    clock = T0;
    hooks = {};
    logged = [];
    orchestrator = build();
    ownerA = orchestrator.resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'admin' } });
    ownerB = orchestrator.resolveOwnerKey({ auth: { enabled: false }, visitorSecret: 'visitor-b' });
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issuance inserts only an issued row and never a domain entity', () => {
    const issued = issue();
    expect(issued.disposition).toBe('issued');
    expect(row(issued.operationId).state).toBe('issued');
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(orchestrator.issue({ ownerKey: ownerA, operationType: 'note.create', scope: SCOPE }).disposition).toBe('unsupported-type');
    expect(orchestrator.issue({ ownerKey: ownerA, operationType: WIDGET_TYPE, scope: 'Fixture-Shelf:1' }).disposition).toBe('invalid-scope');
    expect(orchestrator.issue({ ownerKey: ownerA, operationType: WIDGET_TYPE, scope: shelfScope(99) }).disposition).toBe('scope-not-found');
  });

  it('A/K: first creation commits the whole graph and its receipt atomically', () => {
    const { ticket, operationId } = issue();
    const result = deliver(ticket, { title: 'One', parts: ['a', 'b', 'c'] });
    expect(result).toMatchObject({ disposition: 'committed', replayed: false, operationId });
    expect(result.result).toMatchObject({ state: 'available', result: { title: 'One', partCount: 3 } });
    expect(result.result.location).toBe(`/fixture/widgets/${result.result.result.widgetId}`);
    expect(counts(db)).toEqual({ widgets: 1, parts: 3 });
    const receipt = row(operationId);
    expect(receipt.state).toBe('committed');
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'fixture_widget', id: result.result.result.widgetId, key: operationId }]);
  });

  it('K: an invalid receipt rolls back the domain graph (entity and receipt are atomic)', () => {
    orchestrator = build([createWidgetAdapter({ resultRefs: () => ({ resultRefs: [{ kind: 'BAD KIND', id: 1 }] }) })]);
    const { ticket, operationId } = issue();
    const result = deliver(ticket, { title: 'Atomic', parts: ['x', 'y'] });
    expect(result).toMatchObject({ disposition: 'execution-failed', retryable: true, committed: false });
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(row(operationId).state).toBe('accepted');
  });

  it('B: an identical committed replay returns the original result without a second graph', () => {
    let firstCommits = 0;
    hooks.afterFirstCommit = () => { firstCommits += 1; };
    const { ticket } = issue();
    const first = deliver(ticket, { title: 'One', parts: ['a'] });
    const replay = deliver(ticket, { title: 'One', parts: ['a'] });
    expect(replay).toMatchObject({ disposition: 'committed', replayed: true });
    expect(replay.result).toEqual(first.result);
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
    expect(firstCommits).toBe(1);
  });

  it('C: two distinct keys with identical payloads create two distinct entities', () => {
    const a = deliver(issue().ticket, { title: 'Same', parts: ['p'] });
    const b = deliver(issue().ticket, { title: 'Same', parts: ['p'] });
    expect(a.result.result.widgetId).not.toBe(b.result.result.widgetId);
    expect(counts(db)).toEqual({ widgets: 2, parts: 2 });
  });

  it('same key with a different payload is refused before and after commit', () => {
    const { ticket, operationId } = issue();
    deliver(ticket, { title: 'One', parts: ['a'] });
    expect(deliver(ticket, { title: 'One', parts: ['a', 'b'] }).disposition).toBe('payload-mismatch');
    expect(deliver(ticket, { title: 'Two', parts: ['a'] }).disposition).toBe('payload-mismatch');
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
    expect(row(operationId).state).toBe('committed');
  });

  it('F/G + critical 1: admission commits, a partial domain write rolls back, the fingerprint survives, a different payload is refused, the original retries into exactly one graph', () => {
    hooks.failures = { remaining: 0 };
    let sawPartial = false;
    hooks.afterPart = ({ db: conn, widgetId, position }) => {
      if (position === 1 && hooks.failures.remaining === 0 && !sawPartial) {
        sawPartial = conn.prepare('SELECT COUNT(*) FROM fixture_widget_parts WHERE widget_id = ?').pluck().get(widgetId) === 2;
        hooks.failures.remaining = 1;
      }
    };
    const { ticket, operationId } = issue();
    const admitted = orchestrator.admit({ ticket, ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Roll', parts: ['a', 'b', 'c'] } });
    expect(admitted).toMatchObject({ disposition: 'admitted', newlyBound: true });
    const fingerprintAfterAdmission = row(operationId).payload_fingerprint;
    expect(row(operationId).state).toBe('accepted');

    const failed = orchestrator.complete(admitted.admission);
    expect(sawPartial).toBe(true);
    expect(failed).toMatchObject({ disposition: 'execution-failed', retryable: true, committed: false });
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(row(operationId)).toMatchObject({ state: 'accepted', payload_fingerprint: fingerprintAfterAdmission });

    expect(deliver(ticket, { title: 'Roll', parts: ['a', 'b'] }).disposition).toBe('payload-mismatch');
    expect(row(operationId).payload_fingerprint).toBe(fingerprintAfterAdmission);

    const retried = deliver(ticket, { title: 'Roll', parts: ['a', 'b', 'c'] });
    expect(retried).toMatchObject({ disposition: 'committed', replayed: false });
    expect(counts(db)).toEqual({ widgets: 1, parts: 3 });
    expect(db.prepare('SELECT title FROM fixture_widgets').pluck().all()).toEqual(['Roll']);
  });

  it('H/J/S: a definitive refusal after partial writes rolls them back, is recorded once and replays as rejected', () => {
    const { ticket, operationId } = issue();
    const refused = deliver(ticket, { title: 'Bad', parts: ['ok', 'ok2', 'REFUSE'] });
    expect(refused).toMatchObject({
      disposition: 'rejected', replayed: false, outcomeCode: 'WIDGET_PART_REFUSED',
      fields: { 'parts[2]': 'Part "REFUSE" is not allowed.' }, fieldsRetained: false,
    });
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(row(operationId)).toMatchObject({ state: 'rejected', outcome_code: 'WIDGET_PART_REFUSED', result_refs: null });

    const replay = deliver(ticket, { title: 'Bad', parts: ['ok', 'ok2', 'REFUSE'] });
    expect(replay).toMatchObject({
      disposition: 'rejected', replayed: true, outcomeCode: 'WIDGET_PART_REFUSED', fields: null,
      message: 'One of the parts was refused.',
    });
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
  });

  it('I: corrected content needs a fresh key and then commits', () => {
    const { ticket } = issue();
    deliver(ticket, { title: 'Bad', parts: ['REFUSE'] });
    expect(deliver(ticket, { title: 'Bad', parts: ['fixed'] }).disposition).toBe('payload-mismatch');
    const fresh = deliver(issue().ticket, { title: 'Bad', parts: ['fixed'] });
    expect(fresh).toMatchObject({ disposition: 'committed', replayed: false });
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });

  it('an undeclared refusal code is not definitive: everything rolls back and the operation stays retryable', () => {
    const adapter = createWidgetAdapter({ afterParent: () => { throw new CreationRefusal('NOT_DECLARED'); } });
    orchestrator = build([adapter]);
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 'X' }).disposition).toBe('execution-failed');
    expect(row(operationId).state).toBe('accepted');
    expect(counts(db).widgets).toBe(0);
  });

  it('refuses async adapters at registration and rolls back a thenable result', () => {
    expect(() => defineCreationAdapter({ ...createWidgetAdapter(), refusalCodes: [], async create() { return {}; } }))
      .toThrow(CreationAdapterContractError);
    const sneaky = createWidgetAdapter({}, {
      create({ db: conn, scope, operationId }) {
        conn.prepare('INSERT INTO fixture_widgets (shelf_id, title, creation_key) VALUES (1, ?, ?)').run('escape', operationId);
        return Promise.resolve({ resultRefs: [{ kind: 'fixture_widget', id: 1 }] });
      },
    });
    orchestrator = build([sneaky]);
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 'escape' }).disposition).toBe('execution-failed');
    expect(counts(db).widgets).toBe(0);
    expect(row(operationId).state).toBe('accepted');
  });

  it('malformed domain input is refused before admission and leaves the ticket usable', () => {
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 7 })).toMatchObject({ disposition: 'input-invalid' });
    expect(row(operationId).state).toBe('issued');
    expect(deliver(ticket, { title: 'Now valid' }).disposition).toBe('committed');
  });

  it('T + critical 2: an operation admitted within seven days retries and commits after its admission deadline', () => {
    hooks.failures = { remaining: 1 };
    const { ticket, operationId, admissionDeadline } = issue();
    clock = T0 + DAY;
    expect(deliver(ticket, { title: 'Late', parts: ['p'] }).disposition).toBe('execution-failed');
    expect(row(operationId).state).toBe('accepted');
    clock = admissionDeadline + DAY;
    expect(orchestrator.status({ ticket, ownerKey: ownerA }).disposition).toBe('accepted');
    const retried = deliver(ticket, { title: 'Late', parts: ['p'] });
    expect(retried).toMatchObject({ disposition: 'committed', replayed: false });
    expect(row(operationId).resolved_at).toBe(admissionDeadline + DAY);
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
    // A different payload is still a mismatch, not an expiry.
    expect(deliver(ticket, { title: 'Other' }).disposition).toBe('payload-mismatch');
  });

  it('U: a committed replay works long after the admission deadline', () => {
    const { ticket, admissionDeadline } = issue();
    const first = deliver(ticket, { title: 'Keep' });
    clock = admissionDeadline + 365 * DAY;
    const replay = deliver(ticket, { title: 'Keep' });
    expect(replay).toMatchObject({ disposition: 'committed', replayed: true });
    expect(replay.result).toEqual(first.result);
  });

  it('V: an expired unused ticket is refused, never bound, and stays refused after cleanup', () => {
    const { ticket, operationId, admissionDeadline } = issue();
    clock = admissionDeadline;
    expect(deliver(ticket, { title: 'Too late' })).toMatchObject({ disposition: 'expired', executable: false });
    expect(row(operationId)).toMatchObject({ state: 'issued', payload_fingerprint: null });
    expect(orchestrator.status({ ticket, ownerKey: ownerA }).disposition).toBe('expired');
    issue(); // issuance performs bounded cleanup of expired unused rows
    expect(row(operationId)).toBeUndefined();
    expect(deliver(ticket, { title: 'Too late' }).disposition).toBe('expired');
    expect(counts(db).widgets).toBe(0);
  });

  it('W: a missing operation is never recreated by a retry', () => {
    const { ticket, operationId } = issue();
    db.prepare('DELETE FROM creation_operations WHERE operation_id = ?').run(operationId);
    expect(deliver(ticket, { title: 'Ghost' })).toMatchObject({ disposition: 'missing', executable: false });
    expect(row(operationId)).toBeUndefined();
    expect(orchestrator.close({ ticket, ownerKey: ownerA }).disposition).toBe('missing');
    expect(row(operationId)).toBeUndefined();
    expect(counts(db).widgets).toBe(0);
  });

  it('Q: Close before a delayed original delivery fences it before any domain write', () => {
    const { ticket, operationId } = issue();
    const admitted = orchestrator.admit({ ticket, ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Late' } });
    expect(orchestrator.close({ ticket, ownerKey: ownerA })).toMatchObject({ disposition: 'closed', replayed: false, outcomeCode: 'CLOSED_BY_OWNER' });
    expect(orchestrator.complete(admitted.admission)).toMatchObject({ disposition: 'closed', replayed: true });
    expect(deliver(ticket, { title: 'Late' }).disposition).toBe('closed');
    expect(counts(db).widgets).toBe(0);
    expect(row(operationId)).toMatchObject({ state: 'closed', payload_fingerprint: expect.any(String) });
  });

  it('R/S: repeated Close is stable; Close of an unused ticket fences it; committed wins over Close', () => {
    const unused = issue();
    expect(orchestrator.close({ ticket: unused.ticket, ownerKey: ownerA }).disposition).toBe('closed');
    expect(orchestrator.close({ ticket: unused.ticket, ownerKey: ownerA })).toMatchObject({ disposition: 'closed', replayed: true });
    expect(deliver(unused.ticket, { title: 'No' })).toMatchObject({ disposition: 'closed', replayed: true });
    expect(row(unused.operationId)).toMatchObject({ state: 'closed', payload_fingerprint: null });

    const done = issue();
    const created = deliver(done.ticket, { title: 'Done' });
    const closeAfter = orchestrator.close({ ticket: done.ticket, ownerKey: ownerA });
    expect(closeAfter).toMatchObject({ disposition: 'committed', replayed: true });
    expect(closeAfter.result).toEqual(created.result);
    expect(row(done.operationId).state).toBe('committed');

    const refused = issue();
    deliver(refused.ticket, { title: 'R', parts: ['REFUSE'] });
    expect(orchestrator.close({ ticket: refused.ticket, ownerKey: ownerA })).toMatchObject({ disposition: 'rejected', replayed: true });
    expect(row(refused.operationId).state).toBe('rejected');
  });

  it('an external execution model can never be closed generically while accepted', () => {
    const external = createWidgetAdapter({}, { execution: 'external' });
    orchestrator = build([external]);
    const { ticket, operationId } = issue();
    orchestrator.admit({ ticket, ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Files' } });
    expect(orchestrator.close({ ticket, ownerKey: ownerA }).disposition).toBe('recovery-required');
    expect(row(operationId).state).toBe('accepted');
  });

  it('X: a deleted entity whose numeric id was reused is reported deleted, never as the unrelated entity, and never recreated', () => {
    const { ticket } = issue();
    const original = deliver(ticket, { title: 'Original', parts: ['o'] });
    const id = original.result.result.widgetId;
    db.prepare('DELETE FROM fixture_widgets WHERE id = ?').run(id);
    expect(deliver(ticket, { title: 'Original', parts: ['o'] }).result).toEqual({ state: 'deleted' });
    const unrelated = deliver(issue().ticket, { title: 'Unrelated' });
    expect(unrelated.result.result.widgetId).toBe(id); // the id really was reused
    const replay = deliver(ticket, { title: 'Original', parts: ['o'] });
    expect(replay).toMatchObject({ disposition: 'committed', replayed: true, result: { state: 'deleted' } });
    expect(JSON.stringify(replay)).not.toContain('Unrelated');
    expect(orchestrator.status({ ticket, ownerKey: ownerA }).result).toEqual({ state: 'deleted' });
    expect(counts(db).widgets).toBe(1);
  });

  it('replay stays available after the scope becomes ineligible, and an unauthorized result is concealed', () => {
    const { ticket } = issue();
    deliver(ticket, { title: 'Before archive' });
    db.prepare('UPDATE fixture_shelves SET archived = 1 WHERE id = 1').run();
    expect(issue().disposition).toBe('scope-not-found');
    const replay = deliver(ticket, { title: 'Before archive' });
    expect(replay.result).toMatchObject({ state: 'available', result: { title: 'Before archive' } });
    const denied = deliver(ticket, { title: 'Before archive' }, { context: { denyResults: true } });
    expect(denied.result).toEqual({ state: 'unavailable' });
  });

  it('owner, type and scope are bound: another owner sees nothing; a mismatched scope or type is refused', () => {
    const { ticket, operationId } = issue();
    expect(deliver(ticket, { title: 'X' }, { ownerKey: ownerB })).toEqual({ disposition: 'not-found' });
    expect(orchestrator.status({ ticket, ownerKey: ownerB })).toEqual({ disposition: 'not-found' });
    expect(orchestrator.close({ ticket, ownerKey: ownerB })).toEqual({ disposition: 'not-found' });
    expect(deliver(ticket, { title: 'X' }, { scope: shelfScope(2) })).toMatchObject({ disposition: 'ticket-mismatch' });
    expect(row(operationId).state).toBe('issued');
    expect(deliver('cco1.bad.ticket', { title: 'X' }).disposition).toBe('ticket-invalid');
  });

  it('status is read-only for every state', () => {
    const snapshot = () => db.prepare('SELECT * FROM creation_operations ORDER BY operation_id').all();
    const issued = issue();
    const accepted = issue();
    orchestrator.admit({ ticket: accepted.ticket, ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'A' } });
    const committed = issue();
    deliver(committed.ticket, { title: 'C' });
    const before = snapshot();
    expect(orchestrator.status({ ticket: issued.ticket, ownerKey: ownerA })).toMatchObject({ disposition: 'issued', executable: true });
    expect(orchestrator.status({ ticket: accepted.ticket, ownerKey: ownerA })).toMatchObject({ disposition: 'accepted', outcomeKnown: false });
    expect(orchestrator.status({ ticket: committed.ticket, ownerKey: ownerA })).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    expect(snapshot()).toEqual(before);
    expect(counts(db).widgets).toBe(1);
  });

  it('a generation rotation between admission and completion fences the write', () => {
    const { ticket, operationId } = issue();
    const admitted = orchestrator.admit({ ticket, ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'Fenced' } });
    rotateCreationGenerationForRestore(db, { randomBytes: crypto.randomBytes });
    expect(orchestrator.complete(admitted.admission)).toMatchObject({ disposition: 'historical', executable: false, state: 'accepted' });
    expect(deliver(ticket, { title: 'Fenced' }).disposition).toBe('historical');
    expect(orchestrator.close({ ticket, ownerKey: ownerA }).disposition).toBe('historical');
    expect(row(operationId).state).toBe('accepted');
    expect(counts(db).widgets).toBe(0);
  });

  it('recovery listing is owner-scoped, bounded and distinguishes unused, submitted and terminal operations', () => {
    const unused = issue();
    const submitted = issue();
    orchestrator.admit({ ticket: submitted.ticket, ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE, input: { title: 'S' } });
    clock += 1;
    const done = issue();
    deliver(done.ticket, { title: 'D' });
    issue(ownerB);
    const listing = orchestrator.list({ ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE });
    expect(listing.disposition).toBe('listed');
    const byId = Object.fromEntries(listing.operations.map((op) => [op.operationId, op]));
    expect(Object.keys(byId)).toHaveLength(3);
    expect(byId[unused.operationId].category).toBe('unused');
    expect(byId[submitted.operationId].category).toBe('submitted-unresolved');
    expect(byId[done.operationId]).toMatchObject({ category: 'committed', result: { state: 'available' } });
    const serialized = JSON.stringify(listing);
    expect(serialized).not.toMatch(/cco1\./);
    expect(serialized).not.toContain(ownerA);
    for (const { payload_fingerprint: fp } of db.prepare('SELECT payload_fingerprint FROM creation_operations WHERE payload_fingerprint IS NOT NULL').all()) {
      expect(serialized).not.toContain(fp);
    }
    expect(orchestrator.list({ ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE, limit: 1 }).operations).toHaveLength(1);
    expect(orchestrator.list({ ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE, limit: 51 }).disposition).toBe('invalid-limit');
    clock = unused.admissionDeadline;
    const later = orchestrator.list({ ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE });
    expect(later.operations.find((op) => op.operationId === unused.operationId).category).toBe('expired-unused');
  });

  it('foundation change: service.now() exposes the injected clock and validates it', () => {
    const repository = createCreationOperationRepository(db);
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => clock });
    expect(service.now()).toBe(T0);
    clock = T0 + 5;
    expect(service.now()).toBe(T0 + 5);
    const broken = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => -1 });
    expect(() => broken.now()).toThrow();
    // purpose:'admit' still refuses an expired ticket; retries of admitted
    // operations go through orchestration, which never uses it.
    const { ticket } = issue();
    clock = T0 + 8 * DAY;
    expect(service.verifyTicket(ticket, { ownerKey: ownerA, operationType: WIDGET_TYPE, targetScope: SCOPE, purpose: 'admit' }))
      .toEqual({ ok: false, code: 'TICKET_ADMISSION_EXPIRED' });
  });

  it('diagnostics never contain tickets, fingerprints, owner keys or submitted content', () => {
    hooks.failures = { remaining: 1 };
    const { ticket, operationId } = issue();
    deliver(ticket, { title: 'SECRET-TITLE-CONTENT', parts: ['SECRET-PART'] });
    expect(logged.length).toBeGreaterThan(0);
    const text = JSON.stringify(logged);
    expect(text).not.toContain(ticket);
    expect(text).not.toContain(row(operationId).payload_fingerprint);
    expect(text).not.toContain(ownerA);
    expect(text).not.toContain('SECRET');
  });
});
