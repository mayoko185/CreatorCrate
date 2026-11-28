// ID-02 — creation orchestration across a managed backup restore: historical
// receipts stay readable, nothing from an earlier timeline can resume a write,
// and a graph bound to the replaced connection cannot write at all.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createBackupService, BackupError } from '../src/services/backup-service.js';
import { beginReplacementMaintenance } from '../src/services/managed-upload-tracker.js';
import { createCreationOperationRepository, readCreationGeneration } from '../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator, CreationAdmissionError } from '../src/services/creation-operation-orchestrator.js';
import { addShelf, counts, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE } from './helpers/creation-fixture-domain.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '4'.repeat(64);
const FOREIGN_PEPPER = 'e'.repeat(64);
const SCOPE = shelfScope(1);

describe('creation orchestration across managed restore (ID-02)', () => {
  let tmpDir;
  let appDataRoot;
  let databasePath;
  let db;
  let backupService;
  const clock = 1_800_000_000_000;

  const build = (connection, installationSecret = PEPPER) => {
    const repository = createCreationOperationRepository(connection);
    const service = createCreationOperationService({ installationSecret, repository, now: () => clock });
    return createCreationOperationOrchestrator({ db: connection, repository, service, adapters: [createWidgetAdapter()] });
  };
  const ownerOf = (orchestrator) => orchestrator.resolveOwnerKey({ auth: { enabled: true, authenticated: true, username: 'admin' } });
  const request = (orchestrator, ticket, title) => ({
    ticket, ownerKey: ownerOf(orchestrator), operationType: WIDGET_TYPE, scope: SCOPE, input: { title, parts: ['p'] },
  });

  async function restore(filename) {
    const connection = db;
    const owner = beginReplacementMaintenance(connection, () => db === connection && connection.open);
    try {
      const result = await backupService.restoreBackup(filename, connection, owner);
      db = result.db;
    } catch (error) {
      if (error instanceof BackupError && error.db) db = error.db;
      throw error;
    } finally {
      owner.release();
    }
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-orch-restore-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openDatabase(databasePath);
    runMigrations(db, MIGRATIONS_DIR);
    installFixtureSchema(db);
    addShelf(db, 1);
    backupService = createBackupService({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('Y/Z: historical receipts stay readable, earlier-timeline operations never resume, an obsolete graph cannot write', async () => {
    const old = build(db);
    const owner = ownerOf(old);
    const issue = () => old.issue({ ownerKey: owner, operationType: WIDGET_TYPE, scope: SCOPE });

    const committed = issue();
    const created = old.deliver(request(old, committed.ticket, 'Before backup'));
    const acceptedInBackup = issue();
    const admittedBeforeBackup = old.admit(request(old, acceptedInBackup.ticket, 'Admitted only'));
    expect(admittedBeforeBackup.disposition).toBe('admitted');
    const unusedInBackup = issue();
    const generationAtBackup = readCreationGeneration(db);
    const { filename } = await backupService.createBackup(db);

    const afterBackup = issue(); // its receipt will not exist in the restored database
    old.deliver(request(old, afterBackup.ticket, 'After backup'));
    const verifiedBeforeRestore = issue();
    const admittedBeforeRestore = old.admit(request(old, verifiedBeforeRestore.ticket, 'In flight'));

    await restore(filename);
    expect(readCreationGeneration(db)).not.toBe(generationAtBackup);
    const fresh = build(db);
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });
    const before = db.prepare('SELECT * FROM creation_operations ORDER BY operation_id').all();

    // Included historical committed receipt: readable when authorized.
    const status = fresh.status({ ticket: committed.ticket, ownerKey: owner });
    expect(status).toMatchObject({ disposition: 'historical', executable: false, state: 'committed' });
    expect(status.result).toEqual(created.result);
    expect(fresh.deliver(request(fresh, committed.ticket, 'Before backup'))).toMatchObject({ disposition: 'historical', state: 'committed' });

    // Old-generation accepted and unused operations can never resume writes.
    expect(fresh.deliver(request(fresh, acceptedInBackup.ticket, 'Admitted only'))).toMatchObject({ disposition: 'historical', state: 'accepted' });
    // ID-F1: an admission handle is bound to the orchestrator (and so the
    // connection) that minted it; the rebuilt graph refuses it outright
    // instead of reaching its generation fence. Same-orchestrator fencing
    // across a rotation is covered in creation-operation-orchestrator.test.js.
    expect(() => fresh.complete(admittedBeforeBackup.admission)).toThrow(CreationAdmissionError);
    expect(fresh.deliver(request(fresh, unusedInBackup.ticket, 'Unused'))).toMatchObject({ disposition: 'historical', state: 'issued' });
    expect(fresh.close({ ticket: acceptedInBackup.ticket, ownerKey: owner }).disposition).toBe('historical');

    // Missing historical receipts remain non-executable, with unknown outcome.
    expect(fresh.status({ ticket: afterBackup.ticket, ownerKey: owner })).toMatchObject({ disposition: 'replaced-timeline', outcomeKnown: false });
    expect(fresh.deliver(request(fresh, afterBackup.ticket, 'After backup')).disposition).toBe('replaced-timeline');

    // A ticket verified and admitted before the replacement cannot execute after it.
    expect(() => fresh.complete(admittedBeforeRestore.admission)).toThrow(CreationAdmissionError);
    expect(fresh.deliver(request(fresh, verifiedBeforeRestore.ticket, 'In flight')).disposition).toBe('replaced-timeline');
    expect(old.complete(admittedBeforeRestore.admission)).toMatchObject({ disposition: 'outcome-unknown' });
    expect(old.deliver(request(old, verifiedBeforeRestore.ticket, 'In flight')).disposition).not.toBe('committed');

    expect(db.prepare('SELECT * FROM creation_operations ORDER BY operation_id').all()).toEqual(before);
    expect(counts(db)).toEqual({ widgets: 1, parts: 1 });

    // Foreign-installation tickets remain invalid.
    const foreign = build(db, FOREIGN_PEPPER);
    const foreignTicket = foreign.issue({ ownerKey: ownerOf(foreign), operationType: WIDGET_TYPE, scope: SCOPE }).ticket;
    expect(fresh.status({ ticket: foreignTicket, ownerKey: owner })).toEqual({ disposition: 'not-found' });
    expect(fresh.deliver(request(fresh, foreignTicket, 'Foreign'))).toEqual({ disposition: 'not-found' });

    // The restored timeline still creates normally with new tickets.
    const next = fresh.issue({ ownerKey: owner, operationType: WIDGET_TYPE, scope: SCOPE });
    expect(fresh.deliver(request(fresh, next.ticket, 'New timeline')).disposition).toBe('committed');
  });
});
