// WP04A-F1 — orchestrator.issueExclusive: issuance withheld while an earlier
// operation of the same owner, type and scope could still create (admitted
// unresolved, or issued and still deliverable), as one writer transaction.
// A failed look never clears issuance; plain `issue` stays unrestricted.
// Real disposable SQLite databases and the fixture widget domain.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import {
  createCreationOperationRepository,
  rotateCreationGenerationForRestore,
} from '../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator } from '../src/services/creation-operation-orchestrator.js';
import {
  addShelf, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE,
} from './helpers/creation-fixture-domain.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '5'.repeat(64);
const T0 = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;
const SCOPE = shelfScope(1);

describe('WP04A-F1 exclusive issuance', () => {
  let tmpDir;
  let db;
  let clock;
  let hooks;
  let logged;
  let orchestrator;
  let ownerA;
  let ownerB;

  function build(repositoryOverride = null) {
    const base = createCreationOperationRepository(db);
    const repository = repositoryOverride ? repositoryOverride(base) : base;
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => clock });
    return createCreationOperationOrchestrator({
      db, repository, service, adapters: [createWidgetAdapter(hooks)],
      applicationLogger: { error: (r) => logged.push(r), warn: (r) => logged.push(r) },
    });
  }

  const rows = () => db.prepare('SELECT operation_id, owner_key, target_scope, state FROM creation_operations ORDER BY rowid').all();
  const exclusive = (ownerKey = ownerA, scope = SCOPE) => orchestrator.issueExclusive({ ownerKey, operationType: WIDGET_TYPE, scope });
  const deliver = (ticket, input) => orchestrator.deliver({ ticket, ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE, input });

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-exclusive-issue-'));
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

  it('issues on an empty state; a second call beside the unused ticket is withheld and writes nothing', () => {
    const first = exclusive();
    expect(first).toMatchObject({ disposition: 'issued', scope: SCOPE });
    expect(first.ticket).toMatch(/^cco1\./);
    const second = exclusive();
    expect(second).toEqual({ disposition: 'unresolved', operationType: WIDGET_TYPE, scope: SCOPE, counts: { accepted: 0, unused: 1 } });
    expect(rows()).toHaveLength(1);
  });

  it('is per owner, type and scope; plain issue is not restricted', () => {
    expect(exclusive().disposition).toBe('issued');
    expect(exclusive(ownerB).disposition).toBe('issued');
    expect(exclusive(ownerA, shelfScope(2)).disposition).toBe('issued');
    expect(orchestrator.issue({ ownerKey: ownerA, operationType: WIDGET_TYPE, scope: SCOPE }).disposition).toBe('issued');
    expect(exclusive().disposition).toBe('unresolved');
  });

  it('an unused ticket fences until its admission deadline, never after it', () => {
    exclusive();
    clock += 7 * DAY - 1;
    expect(exclusive().disposition).toBe('unresolved');
    clock += 1;
    expect(exclusive().disposition).toBe('issued');
  });

  it('an accepted operation keeps fencing beyond its unused-ticket deadline until it is settled', () => {
    const { ticket } = exclusive();
    hooks.failures = { remaining: 1 };
    expect(deliver(ticket, { title: 'Kept', parts: ['a'] }).disposition).toBe('execution-failed');
    expect(rows()[0].state).toBe('accepted');
    clock += 30 * DAY;
    expect(exclusive()).toMatchObject({ disposition: 'unresolved', counts: { accepted: 1, unused: 0 } });
    expect(deliver(ticket, { title: 'Kept', parts: ['a'] }).disposition).toBe('committed');
    expect(exclusive().disposition).toBe('issued');
  });

  it('terminal operations (committed, closed) do not fence', () => {
    const a = exclusive();
    expect(deliver(a.ticket, { title: 'Done', parts: ['a'] }).disposition).toBe('committed');
    const b = exclusive();
    expect(b.disposition).toBe('issued');
    expect(orchestrator.close({ ticket: b.ticket, ownerKey: ownerA }).disposition).toBe('closed');
    expect(exclusive().disposition).toBe('issued');
  });

  it('an accepted operation of a replaced database timeline does not fence', () => {
    const { ticket } = exclusive();
    hooks.failures = { remaining: 1 };
    deliver(ticket, { title: 'Old', parts: ['a'] });
    rotateCreationGenerationForRestore(db, { randomBytes: crypto.randomBytes });
    expect(exclusive().disposition).toBe('issued');
  });

  it('a failed look never clears issuance', () => {
    orchestrator = build((base) => ({
      ...base,
      countOwnerScopeAttention: () => { throw new Error('read failed'); },
    }));
    expect(exclusive()).toMatchObject({ disposition: 'outcome-unknown', retryable: true });
    expect(rows()).toHaveLength(0);
    expect(logged.some((record) => JSON.stringify(record).includes('creation.issue.exclusive_failed'))).toBe(true);
  });

  it('a busy writer lock is contention; nothing is issued', () => {
    const other = openDatabase(db.name);
    db.pragma('busy_timeout = 0');
    other.exec('BEGIN IMMEDIATE');
    try {
      expect(exclusive()).toMatchObject({ disposition: 'contention', retryable: true });
    } finally {
      other.exec('ROLLBACK');
      closeDatabase(other);
    }
    expect(rows()).toHaveLength(0);
    expect(exclusive().disposition).toBe('issued');
  });

  it('an unknown owner context or scope is refused before anything is read', () => {
    expect(orchestrator.issueExclusive({ ownerKey: ownerA, operationType: 'nope.type', scope: SCOPE }).disposition).toBe('unsupported-type');
    expect(orchestrator.issueExclusive({ ownerKey: ownerA, operationType: WIDGET_TYPE, scope: 'bad scope' }).disposition).toBe('invalid-scope');
    expect(rows()).toHaveLength(0);
  });
});
