/**
 * A test double of the native worker's Backup and Restore, for tests of what
 * the application does around them: Settings, graph adoption, and the live
 * repositories' behavior in a restored database. It offers the surface of
 * `createNativeBackupService` over real files, and never stands in for the
 * worker's own validation, publication or recovery, which
 * native/creatorcrate-native (backup.rs, restore.rs, restore/transform.rs)
 * implements and tests.
 */
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import Database from 'better-sqlite3';
import { assertMigrationsApplied, closeDatabase, openDatabase } from '../../src/db.js';
import { createAppMetaRepository } from '../../src/data/app-meta-repository.js';
import { CREATION_GENERATION_META_KEY, readCreationGeneration } from '../../src/data/creation-operation-repository.js';
import { BACKFILL_OUTCOMES, GENERATED_IMAGE_PUBLICATION_LIFECYCLE_KEY } from '../../src/data/generated-image-publication-lifecycle-repository.js';
import { NativeBackupError } from '../../src/native/backup-client.js';
import { createReleaseNotificationService } from '../../src/services/release-notification-service.js';
import { isManagedBackupFilename } from '../../src/storage/backup-storage.js';
import { initializeDatabaseFile } from './database.js';

/** The restored database's fresh creation generation (`rotate_generation`). */
export function rotateRestoredGeneration(db) {
  const previous = readCreationGeneration(db);
  const generation = crypto.randomBytes(16).toString('hex');
  db.prepare('UPDATE app_meta SET value = ? WHERE key = ?').run(generation, CREATION_GENERATION_META_KEY);
  return { previous, generation };
}

/** The restored publication index: empty, marked for regeneration (`reset_generated_images`). */
export function resetRestoredPublications(db, { now = () => new Date() } = {}) {
  db.transaction(() => {
    db.prepare('DELETE FROM generated_image_derivatives').run();
    db.prepare('DELETE FROM generated_image_publications').run();
    db.prepare('DELETE FROM generated_image_publication_intents').run();
    createAppMetaRepository(db).setValue(GENERATED_IMAGE_PUBLICATION_LIFECYCLE_KEY, JSON.stringify({
      version: 1, mode: 'restore', phase: 'completed', cursor: 0, upperBound: 0, repairRequired: true,
      counts: Object.fromEntries(BACKFILL_OUTCOMES.map((outcome) => [outcome, 0])), updatedAt: now().toISOString(),
    }));
  })();
}

/** Every change a Restore makes to the restored copy before it is served. */
export function transformRestored(db, { now = () => new Date() } = {}) {
  resetRestoredPublications(db, { now });
  const notifications = createReleaseNotificationService({ db, now });
  const { version: _version, activation: _activation, ...preferences } = notifications.getSettings();
  if (preferences.enabled) notifications.updateSettings({ ...preferences, enabled: false });
  notifications.invalidateStaleDeliveries({ destinations: {} });
  db.prepare('DELETE FROM note_deletion_snapshots').run();
  return rotateRestoredGeneration(db);
}

/**
 * @param {object} opts
 * @param {string} opts.appDataRoot
 * @param {string} opts.databasePath
 * @param {string} opts.migrationsDir
 * @param {() => Date} [opts.now]
 * @returns the native Backup client's surface, plus for tests:
 *   `hostedDatabase` (pass it to createApp beside this service),
 *   `filenames()` (newest first), `directory` and `restoreInto(filename, db)`,
 *   a complete Restore without an application, resolving with the reopened
 *   database. Methods may be replaced to inject an outcome.
 */
export function createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir, now = () => new Date() }) {
  const directory = path.join(appDataRoot, 'backups');
  const stagePath = `${databasePath}.restoring`;
  const retiredPath = `${databasePath}.retired`;
  let held = null;
  const removeAll = (file) => { for (const suffix of ['', '-wal', '-shm']) fs.rmSync(`${file}${suffix}`, { force: true }); };
  const onFile = (file, run, options = { readonly: true, fileMustExist: true }) => {
    const db = new Database(file, options);
    try { return run(db); } finally { db.close(); }
  };

  function entry(filename) {
    const file = path.join(directory, filename);
    const stat = fs.statSync(file);
    let valid = false;
    try {
      valid = onFile(file, (db) => db.pragma('integrity_check', { simple: true }) === 'ok'
        && db.prepare("SELECT count(*) FROM schema_migrations WHERE filename = '001_initial.sql'").pluck().get() === 1);
    } catch { /* not a usable application database */ }
    return { filename, createdAt: stat.mtime.toISOString(), sizeBytes: stat.size, valid };
  }
  const filenames = () => (fs.existsSync(directory) ? fs.readdirSync(directory) : [])
    .filter(isManagedBackupFilename)
    .map((name) => ({ name, at: fs.statSync(path.join(directory, name)).mtimeMs }))
    .sort((a, b) => b.at - a.at || (a.name < b.name ? 1 : -1))
    .map(({ name }) => name);

  const double = {
    directory,
    filenames,
    hostedDatabase: {
      close: closeDatabase,
      open(generation) {
        const db = openDatabase(databasePath, { generation });
        assertMigrationsApplied(db, migrationsDir);
        return db;
      },
    },
    async createBackup() {
      fs.mkdirSync(directory, { recursive: true });
      const stamp = now().toISOString().replace(/\.\d+Z$/, 'Z').replace(/(T\d\d):(\d\d):/, '$1$2');
      let filename = `creatorcrate-${stamp}.sqlite`;
      for (let n = 1; fs.existsSync(path.join(directory, filename)); n += 1) filename = `creatorcrate-${stamp}-${n}.sqlite`;
      const source = new Database(databasePath, { fileMustExist: true });
      try { await source.backup(path.join(directory, filename)); } finally { source.close(); }
      onFile(path.join(directory, filename), (db) => db.pragma('journal_mode = DELETE'), { fileMustExist: true });
      return { ...entry(filename), warnings: [], pruneWarnings: [], retention: null };
    },
    async deleteBackup(filename) {
      if (!filenames().includes(filename)) throw new NativeBackupError('not_found', 'The Backup was not found.');
      fs.rmSync(path.join(directory, filename));
      return { filename };
    },
    async listBackupPage() {
      const backups = filenames().map(entry);
      return { backups, total: backups.length, newer: 0, older: 0, next: null, previous: null };
    },
    async summarizeBackups() {
      const backups = filenames().map(entry);
      return { count: backups.length, invalidCount: backups.filter((b) => !b.valid).length, latest: backups[0] ?? null };
    },
    async findBackup(filename) {
      return filenames().includes(filename) ? entry(filename) : null;
    },
    async prepareRestore(filename) {
      if (held) return { operation: 'restore_prepare', outcome: 'refused', refusal: 'preparation_held' };
      if (!filenames().includes(filename)) return { operation: 'restore_prepare', outcome: 'refused', refusal: 'not_found' };
      if (!entry(filename).valid) return { operation: 'restore_prepare', outcome: 'refused', refusal: 'invalid' };
      const live = onFile(databasePath, readCreationGeneration);
      fs.copyFileSync(path.join(directory, filename), stagePath);
      // As the worker does, a Backup of an earlier release is completed first.
      initializeDatabaseFile(stagePath, { existing: true });
      const staged = openDatabase(stagePath);
      let generation;
      try {
        ({ generation } = transformRestored(staged, { now }));
        staged.pragma('journal_mode = DELETE');
      } finally {
        closeDatabase(staged);
      }
      held = { token: crypto.randomBytes(16).toString('hex'), reference: crypto.randomBytes(16).toString('hex'), live, generation };
      return { operation: 'restore_prepare', outcome: 'prepared', token: held.token, generation: live };
    },
    async installRestore(token) {
      if (held?.token !== token) return { operation: 'restore_install', outcome: 'refused', refusal: 'not_held', generation: null };
      fs.renameSync(databasePath, retiredPath);
      for (const suffix of ['-wal', '-shm']) fs.rmSync(`${databasePath}${suffix}`, { force: true });
      fs.renameSync(stagePath, databasePath);
      return { operation: 'restore_install', outcome: 'installed', token, generation: held.generation };
    },
    async settleRestore(token) {
      removeAll(stagePath);
      removeAll(retiredPath);
      held = null;
      return { operation: 'restore_settle', outcome: 'settled', token };
    },
    async observeRestore() {
      return { operation: 'restore_observe', outcome: 'observed', held: held ? 'prepared' : 'none', reference: held?.reference ?? null };
    },
    async discardRestore({ token = null, reference = null } = {}) {
      if (!held || (token !== held.token && reference !== held.reference)) return { operation: 'restore_discard', outcome: 'absent' };
      removeAll(stagePath);
      held = null;
      return { operation: 'restore_discard', outcome: 'discarded', token, reference };
    },
    async restoreInto(filename, db) {
      const prepared = await double.prepareRestore(filename);
      if (prepared.outcome !== 'prepared') throw new Error(`Restore ${prepared.outcome}: ${prepared.refusal}`);
      closeDatabase(db);
      const installed = await double.installRestore(prepared.token);
      const restored = double.hostedDatabase.open(installed.generation);
      await double.settleRestore(prepared.token);
      return restored;
    },
  };
  return double;
}
