// ID-01 — database-generation fencing across managed backup restore and
// application-context replacement, using disposable databases and backup dirs.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import Database from 'better-sqlite3';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createBackupService, BackupError } from '../src/services/backup-service.js';
import { beginReplacementMaintenance } from '../src/services/managed-upload-tracker.js';
import { createApplicationContext } from '../src/app-context.js';
import { resolveBackupDir, generateBackupFilename } from '../src/storage/backup-storage.js';
import { createCreationOperationRepository, readCreationGeneration } from '../src/data/creation-operation-repository.js';
import { createCreationOperationService, encodeFingerprintFields } from '../src/services/creation-operation-service.js';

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

  const serviceFor = (connection, installationSecret = PEPPER) => createCreationOperationService({
    installationSecret, repository: createCreationOperationRepository(connection), now: () => clock,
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
    const connection = db;
    const owner = beginReplacementMaintenance(connection, () => db === connection && connection.open);
    try {
      const result = await backupService.restoreBackup(filename, connection, owner);
      db = result.db;
      return result;
    } catch (error) {
      if (error instanceof BackupError && error.db) db = error.db;
      throw error;
    } finally {
      owner.release();
    }
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-restore-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openDatabase(databasePath);
    runMigrations(db, MIGRATIONS_DIR);
    backupService = createBackupService({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
    clock = 1_800_000_000_000;
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('A: restores a pre-ledger backup intact, migrates it and gives it a new generation', async () => {
    const legacyPath = path.join(tmpDir, 'legacy.db');
    const legacy = openDatabase(legacyPath);
    runMigrations(legacy, preLedgerMigrations(path.join(tmpDir, 'pre-049')));
    legacy.prepare(`INSERT INTO projects (title, slug, status, project_type) VALUES ('Legacy', 'legacy', 'tbd', 'images')`).run();
    legacy.prepare(`INSERT INTO books (title, sort_order) VALUES ('B', 0)`).run();
    legacy.prepare(`INSERT INTO notes (book_id, title, content) VALUES (1, 'N', ?)`).run('exact\r\nbytes  \n');
    legacy.pragma('journal_mode = DELETE');
    legacy.close();
    const backupDir = resolveBackupDir(appDataRoot);
    const filename = generateBackupFilename(backupDir, new Date(clock));
    fs.copyFileSync(legacyPath, path.join(backupDir, filename));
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

  it('E: a failed restore leaves the live database and its generation authoritative', async () => {
    const svc = serviceFor(db);
    const live = commitOperation(svc, db, 21);
    const liveGeneration = readCreationGeneration(db);
    const backup = await backupService.createBackup(db);
    let stagedGeneration;
    backupService = createBackupService({
      appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR,
      _hooks: {
        afterStagedRestorePrepared(stagingPath) {
          const staged = new Database(stagingPath, { readonly: true });
          try { stagedGeneration = readCreationGeneration(staged); } finally { staged.close(); }
          throw new Error('injected adoption failure');
        },
      },
    });

    await expect(restore(backup.filename)).rejects.toBeInstanceOf(BackupError);

    expect(stagedGeneration).toMatch(/^[0-9a-f]{32}$/);
    expect(stagedGeneration).not.toBe(liveGeneration);
    expect(readCreationGeneration(db)).toBe(liveGeneration);
    const recovered = serviceFor(db);
    expect(recovered.assess(verify(recovered, live.ticket, 'recover').claims).status).toBe('committed');
    const next = recovered.issue({ ownerKey: ownerOf(recovered), operationType: TYPE, targetScope: SCOPE });
    expect(verify(recovered, next.ticket, 'admit').ok).toBe(true);
    expect(fs.readdirSync(appDataRoot).filter((name) => /restoring|rollback/.test(name))).toEqual([]);
  });

  it('G: restores another installation’s backup but never trusts its tickets or owners', async () => {
    const foreignPath = path.join(tmpDir, 'foreign.db');
    const foreignDb = openDatabase(foreignPath);
    runMigrations(foreignDb, MIGRATIONS_DIR);
    const foreignSvc = serviceFor(foreignDb, FOREIGN_PEPPER);
    const foreignTicket = commitOperation(foreignSvc, foreignDb, 31);
    foreignDb.prepare(`INSERT INTO projects (title, slug, status, project_type) VALUES ('Foreign', 'foreign', 'tbd', 'images')`).run();
    foreignDb.pragma('wal_checkpoint(TRUNCATE)');
    foreignDb.pragma('journal_mode = DELETE');
    foreignDb.close();
    const backupDir = resolveBackupDir(appDataRoot);
    const filename = generateBackupFilename(backupDir, new Date(clock));
    fs.copyFileSync(foreignPath, path.join(backupDir, filename));
    expect(backupService.validateBackup(filename)).toEqual({ valid: true, errors: [] });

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
    const backupDb = new Database(path.join(resolveBackupDir(appDataRoot), backup.filename), { readonly: true });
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
        appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR, backupService,
        maintenanceState: { active: false }, authState: { csrfPepper: PEPPER },
      },
    }, db);
    const oldService = context.app.locals.creationOperationService;
    expect(oldService.isConfigured()).toBe(true);
    const owner = ownerOf(oldService);
    const before = oldService.issue({ ownerKey: owner, operationType: TYPE, targetScope: SCOPE });
    const oldGeneration = before.generation;
    const backup = await backupService.createBackup(context.db);

    const maintenance = context.beginReplacement();
    let result;
    try {
      result = await backupService.restoreBackup(backup.filename, context.db, maintenance);
      context.replaceDatabase(result.db, maintenance);
    } finally {
      maintenance.release();
    }
    db = context.db;
    const newService = context.app.locals.creationOperationService;
    expect(newService).not.toBe(oldService);
    expect(newService.installationId).toBe(oldService.installationId);

    // The obsolete graph's ledger is bound to the closed, replaced connection.
    expect(() => oldService.issue({ ownerKey: owner, operationType: TYPE, targetScope: SCOPE })).toThrow(/not open|closed/i);
    const oldClaims = newService.verifyTicket(before.ticket, { ownerKey: owner, operationType: TYPE, targetScope: SCOPE, purpose: 'recover' }).claims;
    expect(() => oldService.assess(oldClaims)).toThrow(/not open|closed/i);

    // The published graph reads the rotated generation and fences the old ticket.
    const newGeneration = readCreationGeneration(context.db);
    expect(newGeneration).not.toBe(oldGeneration);
    expect(newService.verifyTicket(before.ticket, { ownerKey: owner, operationType: TYPE, targetScope: SCOPE, purpose: 'admit' }).code)
      .toBe('TICKET_GENERATION_FENCED');
    expect(newService.assess(oldClaims)).toMatchObject({ status: 'historical', executable: false });
    const after = newService.issue({ ownerKey: owner, operationType: TYPE, targetScope: SCOPE });
    expect(after.generation).toBe(newGeneration);
    // Even a stale caller that still holds the old generation cannot write through the new connection.
    const staleWrite = createCreationOperationRepository(context.db).bindPayload({
      ...oldClaims, fingerprintVersion: 1, payloadFingerprint: 'f'.repeat(64), now: clock,
    });
    expect(staleWrite.status).toBe('generation-fenced');
  });
});
