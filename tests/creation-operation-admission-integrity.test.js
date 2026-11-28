// ID-F1 / F3 — the admitted canonical intent is the only intent that can
// execute. `admit` returns an opaque handle; the claims, fingerprint bytes,
// a detached snapshot of the intent and the context stay private to the
// orchestrator that minted it. Every assertion inspects real SQLite rows.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createCreationOperationRepository } from '../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import {
  createCreationOperationOrchestrator,
  CreationAdapterContractError,
  CreationAdmissionError,
} from '../src/services/creation-operation-orchestrator.js';
import {
  addShelf, counts, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE,
} from './helpers/creation-fixture-domain.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '3'.repeat(64);
const T0 = 1_800_000_000_000;
const SCOPE = shelfScope(1);

describe('admission integrity (ID-F1 / F3)', () => {
  let tmpDir;
  let db;
  let orchestrator;
  let ownerKey;
  let hooks;

  function buildOn(connection, adapter) {
    const repository = createCreationOperationRepository(connection);
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => T0 });
    const built = createCreationOperationOrchestrator({ db: connection, repository, service, adapters: [adapter] });
    ownerKey = built.resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'admin' } });
    return built;
  }
  const build = (adapter = createWidgetAdapter(hooks)) => { orchestrator = buildOn(db, adapter); return orchestrator; };

  const row = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const operationCount = () => db.prepare('SELECT COUNT(*) FROM creation_operations').pluck().get();
  const issue = () => orchestrator.issue({ ownerKey, operationType: WIDGET_TYPE, scope: SCOPE });
  const request = (ticket, input) => ({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input });
  const graph = () => ({
    titles: db.prepare('SELECT title FROM fixture_widgets ORDER BY id').pluck().all(),
    parts: db.prepare('SELECT label FROM fixture_widget_parts ORDER BY widget_id, position').pluck().all(),
  });

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-admission-'));
    db = openDatabase(path.join(tmpDir, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    installFixtureSchema(db);
    addShelf(db, 1);
    hooks = {};
    build();
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('A: the independent title/parts mutation cannot change what executes; replaying A returns A', () => {
    const { ticket, operationId } = issue();
    const original = request(ticket, { title: 'Original A', parts: ['one'] });
    const admitted = orchestrator.admit(original);
    expect(admitted.disposition).toBe('admitted');
    const fingerprint = row(operationId).payload_fingerprint;

    // The handle exposes no intent, and cannot be extended or rewritten.
    expect(Object.keys(admitted.admission)).toEqual(['operationId', 'operationType', 'scope']);
    expect(admitted.admission.intent).toBeUndefined();
    expect(() => { admitted.admission.intent.title = 'Edited B'; }).toThrow(TypeError);
    expect(() => { admitted.admission.intent = { title: 'Edited B', parts: ['edited part'] }; }).toThrow(TypeError);
    expect(() => { admitted.admission.operationId = '0'.repeat(32); }).toThrow(TypeError);
    original.input.title = 'Edited B';
    original.input.parts[0] = 'edited part';

    expect(orchestrator.complete(admitted.admission)).toMatchObject({
      disposition: 'committed', replayed: false, result: { result: { title: 'Original A', partCount: 1 } },
    });
    expect(graph()).toEqual({ titles: ['Original A'], parts: ['one'] });
    expect(row(operationId)).toMatchObject({ state: 'committed', payload_fingerprint: fingerprint });

    const replay = orchestrator.deliver(request(ticket, { title: 'Original A', parts: ['one'] }));
    expect(replay).toMatchObject({ disposition: 'committed', replayed: true, result: { result: { title: 'Original A' } } });
    // Content B under A's ticket is a mismatch, never a write.
    expect(orchestrator.deliver(request(ticket, { title: 'Edited B', parts: ['edited part'] })).disposition).toBe('payload-mismatch');
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });

  it('B: mutating or replacing the caller input after admission changes nothing', () => {
    const { ticket } = issue();
    const input = { title: 'Kept', parts: ['p1', 'p2'] };
    const admitted = orchestrator.admit(request(ticket, input));
    input.parts.push('p3');
    input.parts.splice(0, 1);
    input.title += ' changed';
    Object.setPrototypeOf(input, { injected: true });
    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    expect(graph()).toEqual({ titles: ['Kept'], parts: ['p1', 'p2'] });
  });

  it('C/D: nested arrays, objects, binary values and adapter-retained fingerprint fields are detached at admission', () => {
    let retained;
    let received;
    const nested = createWidgetAdapter({}, {
      canonicalize(input) {
        // Deliberately aliased: the intent and fingerprint fields are the
        // caller's own nested structures, and the adapter keeps them too.
        const fingerprintFields = [['title', input.title], ['parts', { list: input.sections.flatMap((s) => s.items) }]];
        retained = { intent: input, fingerprintFields };
        return { intent: input, fingerprintFields };
      },
      create({ db: handle, intent, operationId }) {
        received = intent;
        const widgetId = Number(handle.prepare('INSERT INTO fixture_widgets (shelf_id, title, creation_key) VALUES (1, ?, ?)')
          .run(`${intent.title}|${intent.meta.tone}|${Buffer.from(intent.blob).toString('hex')}`, operationId).lastInsertRowid);
        intent.sections.flatMap((s) => s.items).forEach((label, position) => handle
          .prepare('INSERT INTO fixture_widget_parts (widget_id, position, label) VALUES (?, ?, ?)').run(widgetId, position, label));
        return { resultRefs: [{ kind: 'fixture_widget', id: widgetId, key: operationId }] };
      },
    });
    build(nested);
    const { ticket, operationId } = issue();
    const input = {
      title: 'Nested', meta: { tone: 'calm' }, blob: Buffer.from([1, 2, 3]),
      sections: [{ heading: 'one', items: ['a', 'b'] }, { heading: 'two', items: ['c'] }],
    };
    const admitted = orchestrator.admit(request(ticket, input));
    const fingerprint = row(operationId).payload_fingerprint;
    // Mutate every nested level, the binary value and the adapter-retained
    // fingerprint fields after admission.
    input.meta.tone = 'loud';
    input.sections[0].items[0] = 'Z';
    input.sections[1].items.push('extra');
    input.sections.reverse();
    input.blob[0] = 9;
    retained.fingerprintFields[0][1] = 'Forged';
    retained.fingerprintFields[1][1].list.push('forged');
    retained.intent.title = 'Forged';

    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    expect(graph()).toEqual({ titles: ['Nested|calm|010203'], parts: ['a', 'b', 'c'] });
    expect(row(operationId).payload_fingerprint).toBe(fingerprint);
    // The execution received a detached, deeply frozen copy.
    expect(received).not.toBe(input);
    expect(Object.isFrozen(received) && Object.isFrozen(received.sections[0].items) && Object.isFrozen(received.meta)).toBe(true);
    expect(Buffer.from(received.blob)).toEqual(Buffer.from([1, 2, 3]));
  });

  it('C: an intent that cannot be detached is refused before anything is admitted', () => {
    class Rich { constructor() { this.title = 'x'; } }
    const cases = [
      { intent: new Rich() },
      { intent: { title: 'x', fn: () => {} } },
      { intent: (() => { const cyclic = { title: 'x' }; cyclic.self = cyclic; return cyclic; })() },
      { intent: { title: 'x', get live() { return 'value'; } } },
      { intent: { title: 'x', when: new Date(0) } },
    ];
    for (const { intent } of cases) {
      build(createWidgetAdapter({}, { canonicalize: () => ({ intent, fingerprintFields: [['title', 'x']] }) }));
      const { ticket, operationId } = issue();
      expect(() => orchestrator.admit(request(ticket, {}))).toThrow(CreationAdapterContractError);
      expect(row(operationId).state).toBe('issued');
    }
    expect(counts(db).widgets).toBe(0);
  });

  it('C: a "__proto__" key in an intent stays data', () => {
    let received;
    build(createWidgetAdapter({}, {
      canonicalize: (input) => ({ intent: JSON.parse('{"title":"P","parts":[],"__proto__":{"polluted":true}}'), fingerprintFields: [['title', input.title]] }),
      create(context) {
        received = context.intent;
        return createWidgetAdapter().create(context);
      },
    }));
    expect(orchestrator.deliver(request(issue().ticket, { title: 'P' })).disposition).toBe('committed');
    expect(Object.getPrototypeOf(received)).toBe(Object.prototype);
    expect(received.polluted).toBeUndefined();
    expect(Object.keys(received)).toContain('__proto__');
  });

  it('E/F: forged, copied, foreign or unrelated admission objects are refused and write nothing', () => {
    const { ticket, operationId } = issue();
    const admitted = orchestrator.admit(request(ticket, { title: 'Real', parts: ['r'] }));
    const forgeries = [
      null, undefined, 'admission', 42,
      { ...admitted.admission },
      Object.freeze(Object.create(null, { operationId: { value: operationId, enumerable: true } })),
      // The pre-F1 public shape, with a substituted intent.
      { adapter: orchestrator.getAdapter(WIDGET_TYPE), claims: { operationId }, canonicalBytes: Buffer.alloc(0), intent: { title: 'Forged', parts: [] }, context: {} },
      Object.create(admitted.admission),
    ];
    for (const forged of forgeries) expect(() => orchestrator.complete(forged)).toThrow(CreationAdmissionError);

    // Another orchestrator on the same connection, and one on another database.
    const sibling = buildOn(db, createWidgetAdapter());
    expect(() => sibling.complete(admitted.admission)).toThrow(CreationAdmissionError);
    const otherDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-admission-other-'));
    const other = openDatabase(path.join(otherDir, 'creatorcrate.db'));
    try {
      runMigrations(other, MIGRATIONS_DIR);
      installFixtureSchema(other);
      addShelf(other, 1);
      expect(() => buildOn(other, createWidgetAdapter()).complete(admitted.admission)).toThrow(CreationAdmissionError);
      expect(other.prepare('SELECT COUNT(*) FROM fixture_widgets').pluck().get()).toBe(0);
    } finally {
      closeDatabase(other);
      fs.rmSync(otherDir, { recursive: true, force: true });
    }
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(row(operationId).state).toBe('accepted');

    // The genuine handle still executes exactly its own admitted content.
    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    expect(graph()).toEqual({ titles: ['Real'], parts: ['r'] });
  });

  it('E: each handle executes only its own operation, owner, scope and content', () => {
    addShelf(db, 2);
    const first = issue();
    const second = orchestrator.issue({ ownerKey, operationType: WIDGET_TYPE, scope: shelfScope(2) });
    const a = orchestrator.admit(request(first.ticket, { title: 'First', parts: ['1'] }));
    const b = orchestrator.admit({ ...request(second.ticket, { title: 'Second', parts: ['2'] }), scope: shelfScope(2) });
    expect(orchestrator.complete(b.admission).disposition).toBe('committed');
    expect(orchestrator.complete(a.admission).disposition).toBe('committed');
    expect(db.prepare('SELECT shelf_id, title, creation_key FROM fixture_widgets ORDER BY title').all()).toEqual([
      { shelf_id: 1, title: 'First', creation_key: first.operationId },
      { shelf_id: 2, title: 'Second', creation_key: second.operationId },
    ]);
    // Completing a handle again replays its own receipt.
    expect(orchestrator.complete(a.admission)).toMatchObject({ disposition: 'committed', replayed: true, operationId: first.operationId });
  });

  it('E: the admitted context is fixed at admission', () => {
    const context = { denyResults: false };
    const { ticket } = issue();
    const admitted = orchestrator.admit({ ...request(ticket, { title: 'Ctx' }), context });
    context.denyResults = true;
    expect(orchestrator.complete(admitted.admission)).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
  });

  it('G: association order is preserved exactly, and a reordering is a different payload', () => {
    const { ticket, operationId } = issue();
    const input = { title: 'Ordered', parts: ['c', 'a', 'b'] };
    const admitted = orchestrator.admit(request(ticket, input));
    input.parts.sort();
    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    expect(graph().parts).toEqual(['c', 'a', 'b']);
    expect(orchestrator.deliver(request(ticket, { title: 'Ordered', parts: ['a', 'b', 'c'] })).disposition).toBe('payload-mismatch');
    expect(row(operationId).state).toBe('committed');
  });

  it('H: exact whitespace and explicit empty values execute exactly as admitted', () => {
    const { ticket } = issue();
    const input = { title: '  spaced\t title \n', parts: ['', ' ', 'x '] };
    const admitted = orchestrator.admit(request(ticket, input));
    input.title = input.title.trim();
    input.parts[0] = 'filled';
    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    expect(graph()).toEqual({ titles: ['  spaced\t title \n'], parts: ['', ' ', 'x '] });
    expect(orchestrator.deliver(request(ticket, { title: 'spaced\t title', parts: ['', ' ', 'x '] })).disposition).toBe('payload-mismatch');

    const empty = issue();
    expect(orchestrator.deliver(request(empty.ticket, { title: '', parts: [''] })).disposition).toBe('committed');
    expect(db.prepare('SELECT title FROM fixture_widgets WHERE creation_key = ?').pluck().get(empty.operationId)).toBe('');
  });

  it('I: replay after the original commit returns the actual result of A and mints no operation', () => {
    const { ticket, operationId } = issue();
    const input = { title: 'Replay A', parts: ['x'] };
    const first = orchestrator.deliver(request(ticket, input));
    const operations = operationCount();
    input.title = 'Replay B';
    expect(orchestrator.deliver(request(ticket, input)).disposition).toBe('payload-mismatch');
    const replay = orchestrator.deliver(request(ticket, { title: 'Replay A', parts: ['x'] }));
    expect(replay).toMatchObject({ disposition: 'committed', replayed: true });
    expect(replay.result).toEqual(first.result);
    expect(replay.result.result.title).toBe('Replay A');
    expect(operationCount()).toBe(operations);
    expect(row(operationId).state).toBe('committed');
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });

  it('J: a matching retry after execution rollback runs the original admitted intent under the surviving fingerprint', () => {
    hooks.failures = { remaining: 1 };
    build();
    const { ticket, operationId } = issue();
    const input = { title: 'Retry A', parts: ['k'] };
    const admitted = orchestrator.admit(request(ticket, input));
    const fingerprint = row(operationId).payload_fingerprint;
    expect(orchestrator.complete(admitted.admission).disposition).toBe('execution-failed');
    expect(row(operationId)).toMatchObject({ state: 'accepted', payload_fingerprint: fingerprint });
    input.title = 'Retry B';
    input.parts[0] = 'changed';
    // Through the same handle, and through a fresh matching delivery.
    expect(orchestrator.complete(admitted.admission)).toMatchObject({ disposition: 'committed', replayed: false });
    expect(graph()).toEqual({ titles: ['Retry A'], parts: ['k'] });
    expect(orchestrator.deliver(request(ticket, { title: 'Retry A', parts: ['k'] }))).toMatchObject({ disposition: 'committed', replayed: true });
    expect(row(operationId).payload_fingerprint).toBe(fingerprint);
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });

  it('J: an adapter that mutates its execution copy fails that attempt only; the retry still receives the admitted intent', () => {
    let attempts = 0;
    const normal = createWidgetAdapter();
    build(createWidgetAdapter({}, {
      create(context) {
        attempts += 1;
        if (attempts === 1) context.intent.title = 'Mutated in execution';
        return normal.create(context);
      },
    }));
    const { ticket } = issue();
    const admitted = orchestrator.admit(request(ticket, { title: 'Pristine', parts: [] }));
    expect(orchestrator.complete(admitted.admission).disposition).toBe('execution-failed');
    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    expect(graph().titles).toEqual(['Pristine']);
  });
});
