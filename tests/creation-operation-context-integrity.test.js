// ID-F3 — the authorization context of an admission is privately owned,
// immutable data. The caller's objects (and anything an adapter hook does)
// cannot change the identity a later hook of the same admission sees, and a
// later request is always authorized as itself. Every assertion checks the
// context the adapter actually received and the real SQLite owner and graph.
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
  CreationAdmissionError,
  CreationContextError,
} from '../src/services/creation-operation-orchestrator.js';
import {
  addShelf, counts, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE,
} from './helpers/creation-fixture-domain.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '3'.repeat(64);
const T0 = 1_800_000_000_000;
const SCOPE = shelfScope(1);
const operator = (username, extra = {}) => ({ enabled: true, authenticated: true, username, ...extra });

describe('admission authorization context integrity (ID-F3)', () => {
  let tmpDir;
  let db;
  let orchestrator;
  let seen;
  let hooks;
  let ownerOf;

  // Records the context every hook of the adapter receives, by hook name.
  function recordingAdapter(overrides = {}) {
    const normal = createWidgetAdapter(hooks);
    const note = (hook, context) => seen.push({ hook, username: context?.auth?.username, context });
    return createWidgetAdapter(hooks, {
      canonicalize(input, args) { note('canonicalize', args.context); return normal.canonicalize(input, args); },
      create(args) { note('create', args.context); return normal.create(args); },
      resolveResult(args) { note('resolveResult', args.context); return normal.resolveResult(args); },
      afterFirstCommit(args) { note('afterFirstCommit', args.context); },
      ...overrides,
    });
  }

  function build(adapter = recordingAdapter()) {
    const repository = createCreationOperationRepository(db);
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => T0 });
    orchestrator = createCreationOperationOrchestrator({ db, repository, service, adapters: [adapter] });
    ownerOf = (auth, visitorSecret) => orchestrator.resolveOwnerKey({ auth, visitorSecret });
    return orchestrator;
  }

  const row = (operationId) => db.prepare('SELECT state, owner_key, payload_fingerprint FROM creation_operations WHERE operation_id = ?').get(operationId);
  const rowsOwnedBy = (ownerKey) => db.prepare('SELECT COUNT(*) FROM creation_operations WHERE owner_key = ?').pluck().get(ownerKey);
  const widgets = () => db.prepare('SELECT shelf_id, title, creation_key FROM fixture_widgets ORDER BY id').all();
  const usernames = (hook) => seen.filter((s) => s.hook === hook).map((s) => s.username);
  const issue = (ownerKey, context) => orchestrator.issue({ ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, context });
  const request = (ticket, ownerKey, input, context) => ({ ticket, ownerKey, operationType: WIDGET_TYPE, scope: SCOPE, input, context });

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-context-'));
    db = openDatabase(path.join(tmpDir, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    installFixtureSchema(db);
    addShelf(db, 1);
    addShelf(db, 2);
    seen = [];
    hooks = {};
    build();
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('A: the exact ID-R2 reproduction — mutating context.auth.username after admit cannot change the executing identity', () => {
    const adminKey = ownerOf(operator('admin'));
    const substitutedKey = ownerOf(operator('different-owner'));
    const { ticket, operationId } = issue(adminKey);
    const context = { auth: { username: 'admin' } };
    const admitted = orchestrator.admit(request(ticket, adminKey, { title: 'A', parts: [] }, context));
    expect(admitted.disposition).toBe('admitted');
    expect(row(operationId)).toMatchObject({ state: 'accepted', owner_key: adminKey });
    const fingerprint = row(operationId).payload_fingerprint;

    context.auth.username = 'different-owner';
    const completed = orchestrator.complete(admitted.admission);

    expect(completed).toMatchObject({ disposition: 'committed', replayed: false, operationId });
    // Every hook of this admission saw only the admitted identity.
    expect(usernames('canonicalize')).toEqual(['admin']);
    expect(usernames('create')).toEqual(['admin']);
    expect(usernames('resolveResult')).toEqual(['admin']);
    expect(usernames('afterFirstCommit')).toEqual(['admin']);
    expect(seen.some((s) => s.username === 'different-owner')).toBe(false);
    // The operation identity, owner and fingerprint are unchanged; exactly
    // one graph exists, keyed by this operation; nothing belongs to the
    // substituted identity.
    expect(row(operationId)).toEqual({ state: 'committed', owner_key: adminKey, payload_fingerprint: fingerprint });
    expect(widgets()).toEqual([{ shelf_id: 1, title: 'A', creation_key: operationId }]);
    expect(rowsOwnedBy(substitutedKey)).toBe(0);
    // The caller's own object was neither frozen nor restored.
    expect(Object.isFrozen(context.auth)).toBe(false);
    expect(context.auth.username).toBe('different-owner');
  });

  it('A (enabled operator): the same substitution of a full route-shaped auth object executes as admin', () => {
    const adminKey = ownerOf(operator('admin'));
    const { ticket, operationId } = issue(adminKey);
    const context = { auth: operator('admin', { csrfSecret: 'session-csrf-secret' }) };
    const admitted = orchestrator.admit(request(ticket, adminKey, { title: 'Enabled', parts: ['p'] }, context));
    context.auth.username = 'different-owner';
    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    expect(usernames('create')).toEqual(['admin']);
    // Only the narrow authentication values are captured: never the CSRF secret.
    for (const { context: received } of seen) {
      expect(received.auth).toEqual({ enabled: true, authenticated: true, username: 'admin' });
      expect(JSON.stringify(received)).not.toContain('session-csrf-secret');
    }
    expect(row(operationId)).toMatchObject({ state: 'committed', owner_key: adminKey });
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
  });

  it('B: mutation of every nested authentication field after admission is not observed', () => {
    const adminKey = ownerOf(operator('admin'));
    const { ticket } = issue(adminKey);
    const context = { auth: operator('admin') };
    const admitted = orchestrator.admit(request(ticket, adminKey, { title: 'B', parts: [] }, context));
    context.auth.enabled = false;
    context.auth.authenticated = false;
    context.auth.csrfSecret = 'late';
    delete context.auth.username;
    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    for (const hook of ['create', 'resolveResult', 'afterFirstCommit']) {
      expect(seen.find((s) => s.hook === hook).context.auth).toEqual({ enabled: true, authenticated: true, username: 'admin' });
    }
  });

  it('C: replacing the original auth object (or the whole context) after admission is not observed', () => {
    const adminKey = ownerOf(operator('admin'));
    const { ticket, operationId } = issue(adminKey);
    const context = { auth: operator('admin'), denyResults: false };
    const admitted = orchestrator.admit(request(ticket, adminKey, { title: 'C', parts: [] }, context));
    context.auth = operator('intruder');
    context.denyResults = true;
    context.extra = { injected: true };
    const completed = orchestrator.complete(admitted.admission);
    expect(completed).toMatchObject({ disposition: 'committed', result: { state: 'available', result: { title: 'C' } } });
    expect(usernames('create')).toEqual(['admin']);
    expect(seen.find((s) => s.hook === 'create').context).toEqual({ auth: operator('admin'), denyResults: false });
    expect(row(operationId).owner_key).toBe(adminKey);
    expect(rowsOwnedBy(ownerOf(operator('intruder')))).toBe(0);
  });

  it('D: a disabled-mode visitor admission keeps its own owner and context; the visitor secret never reaches adapters', () => {
    const visitorSecret = 'v'.repeat(43);
    const visitorKey = ownerOf({ enabled: false }, visitorSecret);
    const adminKey = ownerOf(operator('admin'));
    expect(visitorKey).toMatch(/^[0-9a-f]{64}$/);
    const context = { auth: { enabled: false, authenticated: false } };
    const { ticket, operationId } = issue(visitorKey, context);
    const admitted = orchestrator.admit(request(ticket, visitorKey, { title: 'Visitor', parts: [] }, context));
    // The caller turns its context into an authenticated operator's.
    Object.assign(context.auth, { enabled: true, authenticated: true, username: 'admin' });
    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    for (const { context: received } of seen) {
      expect(received.auth).toEqual({ enabled: false, authenticated: false });
      expect(JSON.stringify(received)).not.toContain(visitorSecret);
    }
    expect(row(operationId)).toMatchObject({ state: 'committed', owner_key: visitorKey });
    expect(rowsOwnedBy(adminKey)).toBe(0);
  });

  it('E: other nested authorization values (objects and arrays) are detached at admission', () => {
    const adminKey = ownerOf(operator('admin'));
    const { ticket } = issue(adminKey);
    const context = { auth: operator('admin'), denyResults: false, grants: { shelves: [1], roles: ['editor'] } };
    const admitted = orchestrator.admit(request(ticket, adminKey, { title: 'E', parts: [] }, context));
    context.grants.shelves.push(2);
    context.grants.roles[0] = 'owner';
    context.grants.extra = 'added';
    context.denyResults = true;
    const completed = orchestrator.complete(admitted.admission);
    expect(completed.result.state).toBe('available');
    const received = seen.find((s) => s.hook === 'create').context;
    expect(received).toEqual({ auth: operator('admin'), denyResults: false, grants: { shelves: [1], roles: ['editor'] } });
    // The caller's nested objects stay its own (never frozen as a side effect).
    expect(Object.isFrozen(context.grants)).toBe(false);
    expect(Object.isFrozen(context.grants.shelves)).toBe(false);
  });

  it('F: an adapter hook cannot change the context a later hook of the same admission sees', () => {
    const attempts = [];
    const tryMutate = (hook, context) => {
      const tries = [
        () => { context.auth.username = `${hook}-mutated`; },
        () => { context.auth = { username: `${hook}-replaced` }; },
        () => { context.denyResults = true; },
        () => { delete context.auth; },
        () => { Object.defineProperty(context.auth, 'username', { value: `${hook}-defined` }); },
      ];
      for (const attempt of tries) {
        try { attempt(); attempts.push({ hook, threw: false }); } catch (error) { attempts.push({ hook, threw: error instanceof TypeError }); }
      }
    };
    const normal = createWidgetAdapter(hooks);
    let createCalls = 0;
    build(recordingAdapter({
      canonicalize(input, args) {
        tryMutate('canonicalize', args.context);
        seen.push({ hook: 'canonicalize', username: args.context.auth.username, context: args.context });
        return normal.canonicalize(input, args);
      },
      create(args) {
        createCalls += 1;
        seen.push({ hook: 'create', username: args.context.auth.username, context: args.context });
        // The first execution attempts a mutation it does not catch: that
        // attempt fails and rolls back; the retry still sees the original.
        if (createCalls === 1) args.context.auth.username = 'create-mutated';
        tryMutate('create', args.context);
        return normal.create(args);
      },
      resolveResult(args) {
        tryMutate('resolveResult', args.context);
        seen.push({ hook: 'resolveResult', username: args.context.auth.username, context: args.context });
        return normal.resolveResult(args);
      },
    }));
    const adminKey = ownerOf(operator('admin'));
    const { ticket, operationId } = issue(adminKey);
    const admitted = orchestrator.admit(request(ticket, adminKey, { title: 'F', parts: [] }, { auth: operator('admin'), denyResults: false }));
    expect(orchestrator.complete(admitted.admission)).toMatchObject({ disposition: 'execution-failed', committed: false });
    expect(row(operationId).state).toBe('accepted');
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    const completed = orchestrator.complete(admitted.admission);
    expect(completed).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    expect(attempts.length).toBeGreaterThan(0);
    expect(attempts.every((a) => a.threw)).toBe(true);
    expect(seen.map((s) => s.username)).toEqual(seen.map(() => 'admin'));
    for (const { context } of seen) expect(context).toEqual({ auth: operator('admin'), denyResults: false });
    expect(widgets()).toEqual([{ shelf_id: 1, title: 'F', creation_key: operationId }]);
    expect(row(operationId).owner_key).toBe(adminKey);
  });

  it('G: completion uses only the privately owned admission context; no context can be supplied through the handle', () => {
    const adminKey = ownerOf(operator('admin'));
    const { ticket } = issue(adminKey);
    const admitted = orchestrator.admit(request(ticket, adminKey, { title: 'G', parts: [] }, { auth: operator('admin') }));
    expect(Object.keys(admitted.admission)).toEqual(['operationId', 'operationType', 'scope']);
    expect('context' in admitted.admission).toBe(false);
    expect(() => { admitted.admission.context = { auth: operator('intruder') }; }).toThrow(TypeError);
    const carrier = Object.create(admitted.admission, { context: { value: { auth: operator('intruder') } } });
    expect(() => orchestrator.complete(carrier)).toThrow(CreationAdmissionError);
    expect(() => orchestrator.complete({ ...admitted.admission, context: { auth: operator('intruder') } })).toThrow(CreationAdmissionError);
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(orchestrator.complete(admitted.admission).disposition).toBe('committed');
    expect(usernames('create')).toEqual(['admin']);
  });

  it('H: a later independent replay or status request is authorized as itself, never by the admission snapshot', () => {
    const adminKey = ownerOf(operator('admin'));
    const bobKey = ownerOf(operator('bob'));
    const { ticket, operationId } = issue(adminKey);
    const input = { title: 'H', parts: [] };
    expect(orchestrator.deliver(request(ticket, adminKey, input, { auth: operator('admin'), denyResults: false })).result.state).toBe('available');
    seen = [];
    // The same owner replays later with its current domain authorization:
    // the current request's context governs result visibility.
    const replay = orchestrator.deliver(request(ticket, adminKey, input, { auth: operator('admin'), denyResults: true }));
    expect(replay).toMatchObject({ disposition: 'committed', replayed: true, result: { state: 'unavailable' } });
    expect(seen.find((s) => s.hook === 'resolveResult').context.denyResults).toBe(true);
    // Another operator, authorized as itself, cannot read or replay it.
    expect(orchestrator.status({ ticket, ownerKey: bobKey, context: { auth: operator('bob') } }).disposition).toBe('not-found');
    expect(orchestrator.deliver(request(ticket, bobKey, input, { auth: operator('bob') })).disposition).toBe('not-found');
    // A request whose context contradicts the owner it claims is refused.
    expect(orchestrator.status({ ticket, ownerKey: adminKey, context: { auth: operator('bob') } }).disposition).toBe('not-found');
    expect(orchestrator.status({ ticket, ownerKey: adminKey, context: { auth: operator('admin') } }).disposition).toBe('committed');
    expect(row(operationId)).toMatchObject({ state: 'committed', owner_key: adminKey });
    expect(counts(db)).toEqual({ widgets: 1, parts: 0 });
  });

  it('H: an admission whose context names a different operator than its owner is refused before anything binds', () => {
    const adminKey = ownerOf(operator('admin'));
    const { ticket, operationId } = issue(adminKey);
    const refused = orchestrator.admit(request(ticket, adminKey, { title: 'Mismatch', parts: [] }, { auth: operator('different-owner') }));
    expect(refused.disposition).toBe('not-found');
    expect(refused.admission).toBeUndefined();
    expect(row(operationId)).toMatchObject({ state: 'issued', owner_key: adminKey, payload_fingerprint: null });
    expect(seen).toEqual([]);
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    // Issuing for an owner the context contradicts is refused as well.
    expect(issue(adminKey, { auth: operator('different-owner') }).disposition).toBe('not-found');
    // The legitimate matching admission still works.
    expect(orchestrator.deliver(request(ticket, adminKey, { title: 'Mismatch', parts: [] }, { auth: operator('admin') })).disposition).toBe('committed');
    expect(widgets()).toEqual([{ shelf_id: 1, title: 'Mismatch', creation_key: operationId }]);
  });

  it('I: unsupported mutable or capability-bearing context input is refused without admitting or freezing it', () => {
    const adminKey = ownerOf(operator('admin'));
    const { ticket, operationId } = issue(adminKey);
    class Session { constructor() { this.username = 'admin'; } }
    const cyclic = { auth: operator('admin') };
    cyclic.self = cyclic;
    const unsupported = [
      { db },
      { save: () => {} },
      { session: new Session() },
      { auth: new Session() },
      { bytes: Buffer.from('x') },
      { when: new Date(T0) },
      { roles: new Map() },
      { roles: new Set(['a']) },
      { [Symbol('hidden')]: 1 },
      { get auth() { return operator('admin'); } },
      { auth: { enabled: 'yes' } },
      { auth: { enabled: true, authenticated: true, username: 42 } },
      { limit: Infinity },
      { list: Object.assign([1], { extra: true }) },
      cyclic,
      new Session(),
    ];
    for (const context of unsupported) {
      expect(() => orchestrator.admit(request(ticket, adminKey, { title: 'I', parts: [] }, context))).toThrow(CreationContextError);
      expect(Object.isFrozen(context)).toBe(false);
    }
    expect(() => issue(adminKey, { req: new Session() })).toThrow(CreationContextError);
    expect(row(operationId)).toMatchObject({ state: 'issued', payload_fingerprint: null });
    expect(seen).toEqual([]);
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    // Supported shapes: absent context, null-prototype objects, undefined entries.
    const bare = Object.assign(Object.create(null), { auth: operator('admin'), note: undefined });
    expect(orchestrator.deliver(request(ticket, adminKey, { title: 'I', parts: [] }, bare)).disposition).toBe('committed');
    expect(seen.find((s) => s.hook === 'create').context).toEqual({ auth: operator('admin') });
  });

  it('K: execution rollback and retry keep the original admitted context and owner', () => {
    hooks.failures = { remaining: 1 };
    build();
    const adminKey = ownerOf(operator('admin'));
    const { ticket, operationId } = issue(adminKey);
    const context = { auth: operator('admin') };
    const input = { title: 'K', parts: ['k'] };
    const admitted = orchestrator.admit(request(ticket, adminKey, input, context));
    const fingerprint = row(operationId).payload_fingerprint;
    context.auth.username = 'different-owner';
    expect(orchestrator.complete(admitted.admission)).toMatchObject({ disposition: 'execution-failed', retryable: true });
    expect(row(operationId)).toEqual({ state: 'accepted', owner_key: adminKey, payload_fingerprint: fingerprint });
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(orchestrator.complete(admitted.admission)).toMatchObject({ disposition: 'committed', replayed: false });
    expect(usernames('create')).toEqual(['admin', 'admin']);
    expect(row(operationId)).toEqual({ state: 'committed', owner_key: adminKey, payload_fingerprint: fingerprint });
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
    // A fresh matching delivery from the real owner replays.
    expect(orchestrator.deliver(request(ticket, adminKey, input, { auth: operator('admin') }))).toMatchObject({ disposition: 'committed', replayed: true });
  });

  it('L: cross-owner and cross-scope refusals are unchanged', () => {
    const adminKey = ownerOf(operator('admin'));
    const bobKey = ownerOf(operator('bob'));
    const { ticket, operationId } = issue(adminKey);
    const input = { title: 'L', parts: [] };
    expect(orchestrator.admit(request(ticket, bobKey, input, { auth: operator('bob') })).disposition).toBe('not-found');
    expect(orchestrator.admit({ ...request(ticket, adminKey, input, { auth: operator('admin') }), scope: shelfScope(2) }))
      .toMatchObject({ disposition: 'ticket-mismatch' });
    expect(row(operationId)).toMatchObject({ state: 'issued', payload_fingerprint: null });
    expect(counts(db)).toEqual({ widgets: 0, parts: 0 });
    expect(orchestrator.deliver(request(ticket, adminKey, input, { auth: operator('admin') })).disposition).toBe('committed');
    expect(orchestrator.close({ ticket, ownerKey: bobKey, context: { auth: operator('bob') } }).disposition).toBe('not-found');
    expect(row(operationId)).toMatchObject({ state: 'committed', owner_key: adminKey });
    expect(widgets()).toEqual([{ shelf_id: 1, title: 'L', creation_key: operationId }]);
  });
});
