// ID-01 — database-generation fencing across managed backup restore and
// application-context replacement, using disposable databases and backup dirs.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import Database from 'better-sqlite3';
import { closeDatabase } from '../src/db.js';
import { createNativeRestoreDouble } from './helpers/native-restore-double.js';
import { createApplicationContext } from './helpers/app.js';
import { readCreationGeneration } from '../src/data/creation-operation-repository.js';
import { createCreationOperationRepository } from './helpers/creation-ledger.js';
import { encodeFingerprintFields } from '../src/services/creation-operation-service.js';
import { createCreationServiceDouble, installationAuthentication } from './helpers/native-authentication-double.js';
import { openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '5'.repeat(64);
const FOREIGN_PEPPER = '6'.repeat(64);
const TYPE = 'note.create';
const SCOPE = 'chapter:3';

function preLedgerMigrations(target) {
  fs.mkdirSync(target);
  for (const filename of fs.readdirSync(MIGRATIONS_DIR)) {
    if (filename.endsWith('.sql') && filename < '049') fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(target, filename));
  }
  return target;
}

describe('creation generation across managed restore', () => {
  let tmpDir;
  let appDataRoot;
  let databasePath;
  let db;
  let backupService;
  let clock;

  const serviceFor = (connection, installationSecret = PEPPER) => createCreationServiceDouble({
    installation: installationSecret, repository: createCreationOperationRepository(connection), now: () => clock,
  });
  const ownerOf = (svc) => svc.deriveOwnerKey({ kind: 'operator', identity: 'admin' });
  const verify = (svc, ticket, purpose) => svc.verifyTicket(ticket, { ownerKey: ownerOf(svc), operationType: TYPE, targetScope: SCOPE, purpose });

  function commitOperation(svc, connection, noteId) {
    const issued = svc.issue({ ownerKey: ownerOf(svc), operationType: TYPE, targetScope: SCOPE });
    const { claims } = verify(svc, issued.ticket, 'admit');
    const fp = svc.computeFingerprint(TYPE, encodeFingerprintFields([['title', `n${noteId}`]]));
    const repo = createCreationOperationRepository(connection);
    connection.transaction(() => {
      repo.bindPayload({ ...claims, ...fp, now: clock });
      repo.recordCommitted({ ...claims, ...fp, resultVersion: 1, resultRefs: [{ kind: 'note', id: noteId }], now: clock });
    }).immediate();
    return issued;
  }

  async function restore(filename) {
    db = await backupService.restoreInto(filename, db);
  }

  // Places `file` in the managed directory, as an operator's copy of a Backup.
  function manage(file) {
    const filename = 'creatorcrate-2027-01-15T080000Z.sqlite';
    fs.mkdirSync(backupService.directory, { recursive: true });
    fs.copyFileSync(file, path.join(backupService.directory, filename));
    return filename;
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-restore-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openTestDatabase(databasePath);
    backupService = createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
    clock = 1_800_000_000_000;
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('A: restores a pre-ledger backup intact, migrates it and gives it a new generation', async () => {
    const legacyPath = path.join(tmpDir, 'legacy.db');
    const legacy = openMigratedDatabase(legacyPath, preLedgerMigrations(path.join(tmpDir, 'pre-049')));
    legacy.prepare(`INSERT INTO projects (title, slug, status, project_type) VALUES ('Legacy', 'legacy', 'tbd', 'images')`).run();
    legacy.prepare(`INSERT INTO books (title, sort_order) VALUES ('B', 0)`).run();
    legacy.prepare(`INSERT INTO notes (book_id, title, content) VALUES (1, 'N', ?)`).run('exact\r\nbytes  \n');
    legacy.pragma('journal_mode = DELETE');
    legacy.close();
    const filename = manage(legacyPath);
    const liveGeneration = readCreationGeneration(db);

    await restore(filename);

    expect(db.prepare('SELECT title FROM projects').pluck().all()).toEqual(['Legacy']);
    expect(db.prepare('SELECT content FROM notes').pluck().get()).toBe('exact\r\nbytes  \n');
    expect(db.prepare("SELECT COUNT(*) FROM schema_migrations WHERE filename = '049_add_creation_operations.sql'").pluck().get()).toBe(1);
    const restoredGeneration = readCreationGeneration(db);
    expect(restoredGeneration).toMatch(/^[0-9a-f]{32}$/);
    expect(restoredGeneration).not.toBe(liveGeneration);
  });

  it('B/C/D: keeps receipts, rotates the generation, fences old tickets and never treats a lost outcome as fresh', async () => {
    let svc = serviceFor(db);
    const beforeBackup = commitOperation(svc, db, 11);
    const pendingInBackup = svc.issue({ ownerKey: ownerOf(svc), operationType: TYPE, targetScope: SCOPE });
    const generationAtBackup = readCreationGeneration(db);
    const backup = await backupService.createBackup(db);
    const afterBackup = commitOperation(svc, db, 12);
    const issuedAfterBackup = svc.issue({ ownerKey: ownerOf(svc), operationType: TYPE, targetScope: SCOPE });

    await restore(backup.filename);
    svc = serviceFor(db);
    const restoredGeneration = readCreationGeneration(db);
    expect(restoredGeneration).not.toBe(generationAtBackup);

    // B: included receipts survive with their original generation.
    expect(db.prepare('SELECT COUNT(*) FROM creation_operations').pluck().get()).toBe(2);
    for (const ticket of [beforeBackup.ticket, pendingInBackup.ticket, afterBackup.ticket, issuedAfterBackup.ticket]) {
      expect(verify(svc, ticket, 'admit').code).toBe('TICKET_GENERATION_FENCED');
    }
    const pendingClaims = verify(svc, pendingInBackup.ticket, 'recover').claims;
    const fp = svc.computeFingerprint(TYPE, encodeFingerprintFields([['title', 'late']]));
    expect(createCreationOperationRepository(db).bindPayload({ ...pendingClaims, ...fp, now: clock }).status).toBe('generation-fenced');
    expect(svc.assess(pendingClaims)).toMatchObject({ status: 'historical', executable: false });

    // C: the committed receipt in the snapshot is recognizable historical evidence.
    const historical = svc.assess(verify(svc, beforeBackup.ticket, 'recover').claims);
    expect(historical).toMatchObject({ status: 'historical', executable: false });
    expect(historical.operation).toMatchObject({ state: 'committed', generation: generationAtBackup, resultRefs: [{ kind: 'note', id: 11 }] });
    const otherOwner = svc.deriveOwnerKey({ kind: 'browser', identity: 'someone-else' });
    expect(svc.verifyTicket(beforeBackup.ticket, { ownerKey: otherOwner, operationType: TYPE, targetScope: SCOPE, purpose: 'recover' }).ok).toBe(false);

    // D: operations from the replaced timeline are unknown here — not fresh.
    for (const ticket of [afterBackup.ticket, issuedAfterBackup.ticket]) {
      expect(svc.assess(verify(svc, ticket, 'recover').claims)).toEqual({ status: 'replaced-timeline', executable: false, operation: null });
    }

    // New operations in the restored timeline work normally.
    const fresh = commitOperation(svc, db, 13);
    expect(svc.assess(verify(svc, fresh.ticket, 'recover').claims).status).toBe('committed');
  });

  it('G: restores another installation’s backup but never trusts its tickets or owners', async () => {
    const foreignPath = path.join(tmpDir, 'foreign.db');
    const foreignDb = openTestDatabase(foreignPath, { ownGeneration: true });
    const foreignSvc = serviceFor(foreignDb, FOREIGN_PEPPER);
    const foreignTicket = commitOperation(foreignSvc, foreignDb, 31);
    foreignDb.prepare(`INSERT INTO projects (title, slug, status, project_type) VALUES ('Foreign', 'foreign', 'tbd', 'images')`).run();
    foreignDb.pragma('wal_checkpoint(TRUNCATE)');
    foreignDb.pragma('journal_mode = DELETE');
    foreignDb.close();
    const filename = manage(foreignPath);

    await restore(filename);

    expect(db.prepare('SELECT title FROM projects').pluck().all()).toEqual(['Foreign']);
    const svc = serviceFor(db);
    expect(verify(svc, foreignTicket.ticket, 'recover').code).toBe('TICKET_FOREIGN_INSTALLATION');
    expect(verify(svc, foreignTicket.ticket, 'admit').code).toBe('TICKET_FOREIGN_INSTALLATION');
    const row = db.prepare('SELECT operation_id, generation, owner_key FROM creation_operations').get();
    expect(row.owner_key).not.toBe(ownerOf(svc));
    expect(createCreationOperationRepository(db).findOwnedOperation({
      operationId: row.operation_id, generation: row.generation, ownerKey: ownerOf(svc),
    })).toBeNull();
  });

  it('H: gives every successfully adopted timeline a distinct generation', async () => {
    const seen = new Set([readCreationGeneration(db)]);
    const backup = await backupService.createBackup(db);
    for (let i = 0; i < 4; i += 1) {
      await restore(backup.filename);
      const generation = readCreationGeneration(db);
      expect(seen.has(generation)).toBe(false);
      seen.add(generation);
    }
    const backupDb = new Database(path.join(backupService.directory, backup.filename), { readonly: true });
    try {
      // The backup file itself is never modified by restoring it.
      expect(seen.has(readCreationGeneration(backupDb))).toBe(true);
    } finally {
      backupDb.close();
    }
  });

  it('F: a replaced application context cannot authorize writes; the new context uses the new generation', async () => {
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    const context = createApplicationContext({
      appName: 'CreatorCrate',
      projectsRoot,
      appOpts: {
        appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR, backupService, hostedDatabase: backupService.hostedDatabase,
        maintenanceState: { active: false }, authentication: installationAuthentication(PEPPER),
      },
    }, db);
    const oldApp = context.app;
    const oldService = serviceFor(context.db);
    const owner = ownerOf(oldService);
    const before = oldService.issue({ ownerKey: owner, operationType: TYPE, targetScope: SCOPE });
    const oldGeneration = before.generation;
    const backup = await backupService.createBackup(context.db);

    const maintenance = context.beginReplacement();
    try {
      context.replaceDatabase(await backupService.restoreInto(backup.filename, context.db), maintenance);
    } finally {
      maintenance.release();
    }
    db = context.db;
    expect(context.app).not.toBe(oldApp);
    expect(context.app.locals.creationOperationService).not.toBe(oldApp.locals.creationOperationService);
    const newService = serviceFor(context.db);

    // The obsolete graph's ledger is bound to the closed, replaced connection.
    expect(() => oldService.issue({ ownerKey: owner, operationType: TYPE, targetScope: SCOPE })).toThrow(/not open|closed/i);
    const oldClaims = newService.verifyTicket(before.ticket, { ownerKey: owner, operationType: TYPE, targetScope: SCOPE, purpose: 'recover' }).claims;
    expect(() => oldApp.locals.creationOperationService.assess(oldClaims)).toThrow(/not open|closed/i);

    // The published graph reads the rotated generation and fences the old ticket.
    const newGeneration = readCreationGeneration(context.db);
    expect(newGeneration).not.toBe(oldGeneration);
    expect(newService.verifyTicket(before.ticket, { ownerKey: owner, operationType: TYPE, targetScope: SCOPE, purpose: 'admit' }).code)
      .toBe('TICKET_GENERATION_FENCED');
    expect(context.app.locals.creationOperationService.assess(oldClaims)).toMatchObject({ status: 'historical', executable: false });
    const after = newService.issue({ ownerKey: owner, operationType: TYPE, targetScope: SCOPE });
    expect(after.generation).toBe(newGeneration);
    // Even a stale caller that still holds the old generation cannot write through the new connection.
    const staleWrite = createCreationOperationRepository(context.db).bindPayload({
      ...oldClaims, fingerprintVersion: 1, payloadFingerprint: 'f'.repeat(64), now: clock,
    });
    expect(staleWrite.status).toBe('generation-fenced');
  });
});
