/**
 * Application databases for tests, prepared by CreatorCrate Core.
 *
 * Core is the only authority that creates or migrates the application
 * database, so tests never carry a migration engine of their own. The first
 * request in a test process runs Core's own initializer once, on a disposable
 * file, and verifies the result; every database is then a separate copy of
 * those bytes. No database file is ever shared, and nothing holds the
 * template open.
 *
 * Copies carry the template's creation generation, as an exact copy of a real
 * database does. A test that needs databases with different identities asks
 * for `ownGeneration`, which runs the initializer again for that one alone.
 *
 * Historical databases, upgrades and failing migrations are Core's work too:
 * `applyMigrations` only chooses the migration files Core is given.
 *
 * Core runs on Linux AMD64 only, and so do these tests. The executable is the
 * one `pnpm start` uses (`native/bin/`); without a matching one, preparation
 * is refused rather than replaced by anything else.
 */
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import Database from 'better-sqlite3';
import { DatabaseError, assertMigrationsApplied, closeDatabase, openDatabase, registerSqlFunctions } from '../../src/db.js';
import { bundledWorkerPath } from '../../src/native/worker-supervisor.js';
import { loadReleaseVersions } from '../../src/release-versions.js';

export const MIGRATIONS_DIR = fileURLToPath(new URL('../../migrations', import.meta.url));

const CORE_TIMEOUT_MS = 60_000;
const GENERATION_SQL = "SELECT value FROM app_meta WHERE key = 'creation_operation_generation'";
// Bytes 18 and 19 of a SQLite file are its write and read versions: 2 is WAL,
// 1 a rollback journal. An in-memory database cannot use WAL.
const FORMAT_VERSION_OFFSET = 18;

// Stands in for a migration that history has not reached. Core stops at it and
// rolls it back, which leaves exactly the migrations before it committed.
const HISTORY_END = 'creatorcrate_test_history_ends_here';

const refuse = (message, options) => { throw new Error(`Test database preparation: ${message}`, options); };

function runCore(core, args) {
  const result = spawnSync(core, args, { encoding: 'utf8', timeout: CORE_TIMEOUT_MS, stdio: ['ignore', 'pipe', 'pipe'] });
  if (result.error) {
    refuse(
      `CreatorCrate Core is required and is not usable at ${core} (${result.error.code}). These tests run on Linux AMD64 `
      + 'with the matching executable installed there; see docs/native/DEPLOYMENT.md.',
      { cause: result.error },
    );
  }
  return result;
}

const migrationFiles = (directory) => fs.readdirSync(directory).filter((name) => name.endsWith('.sql')).sort();

/** The migration filenames a closed database file records; none without a file or a ledger. */
function recordedMigrations(databasePath) {
  if (!fs.existsSync(databasePath)) return [];
  const db = new Database(databasePath, { readonly: true });
  try {
    const ledger = db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations' COLLATE NOCASE").get();
    return ledger ? db.prepare('SELECT filename FROM schema_migrations').pluck().all() : [];
  } finally {
    db.close();
  }
}

/** An in-memory database over a copy of a closed database file's bytes. */
function openBytes(bytes) {
  const copy = Buffer.from(bytes);
  copy[FORMAT_VERSION_OFFSET] = 1;
  copy[FORMAT_VERSION_OFFSET + 1] = 1;
  return new Database(copy);
}

export function createTestDatabases({
  core = bundledWorkerPath(),
  migrationsDir = MIGRATIONS_DIR,
  temporaryRoot = os.tmpdir(),
} = {}) {
  let coreChecked = false;
  let template = null;

  function requireMatchingCore() {
    if (coreChecked) return;
    const expected = `creatorcrate-native-worker ${loadReleaseVersions().components.core}`;
    const { status, stdout } = runCore(core, ['--build-info']);
    const [reported] = stdout.split('\n');
    if (status !== 0 || reported !== expected) {
      refuse(`the executable at ${core} is not this release's Core: expected "${expected}", got ${JSON.stringify(reported)} (exit status ${status}).`);
    }
    coreChecked = true;
  }

  /**
   * Runs Core's initializer on `databasePath`, which no connection may have
   * open. A new file is created; with `existing`, a file is brought up to the
   * complete schema. Returns Core's report.
   */
  function initializeDatabaseFile(databasePath, { existing = false } = {}) {
    requireMatchingCore();
    // Core may create the file, but would also accept one that is there.
    if (!existing && fs.existsSync(databasePath)) refuse(`${databasePath} already exists.`);
    const { status, stdout, stderr } = runCore(core, [
      '--initialize-database', path.resolve(databasePath), migrationsDir, existing ? 'existing' : 'create', 'install-candidate',
    ]);
    let report;
    try { report = JSON.parse(stdout); } catch { report = null; }
    if (status !== 0 || report?.initialized !== true) {
      refuse(`Core did not initialize ${databasePath} (exit status ${status}): ${(report?.detail ?? stdout) || stderr}`);
    }
    return report;
  }

  /**
   * Applies the pending migrations of `directory` to `databasePath`, which no
   * connection may have open; a missing file is created. Core refuses an
   * incomplete set of migrations, so each required one that is neither in
   * `directory` nor recorded is represented by a statement that cannot
   * succeed: Core commits every migration before the first of them and stops.
   * Such a historical database has no native schema. `nativeSchema: false`
   * leaves a complete one without it as well.
   *
   * A migration that fails is a `DatabaseError` naming it. Core has then
   * committed the earlier ones and nothing of the failing one.
   */
  function applyMigrations(databasePath, directory = migrationsDir, { nativeSchema = true } = {}) {
    requireMatchingCore();
    const supplied = migrationFiles(directory);
    const before = new Set(recordedMigrations(databasePath));
    const absent = migrationFiles(migrationsDir).filter((name) => !supplied.includes(name) && !before.has(name));
    const unreachable = supplied.filter((name) => !before.has(name) && absent.length > 0 && name > absent[0]);
    if (unreachable.length > 0) refuse(`${absent[0]} is missing before ${unreachable.join(', ')}.`);

    const staged = absent.length > 0 ? fs.mkdtempSync(path.join(temporaryRoot, 'creatorcrate-test-history-')) : null;
    let result;
    try {
      if (staged) {
        for (const name of supplied) fs.copyFileSync(path.join(directory, name), path.join(staged, name));
        for (const name of absent) fs.writeFileSync(path.join(staged, name), `SELECT ${HISTORY_END};\n`);
      }
      result = runCore(core, [
        '--initialize-database', path.resolve(databasePath), path.resolve(staged ?? directory),
        fs.existsSync(databasePath) ? 'existing' : 'create', nativeSchema ? 'install-candidate' : 'existing-candidate',
      ]);
    } finally {
      if (staged) fs.rmSync(staged, { recursive: true, force: true });
    }

    let report;
    try { report = JSON.parse(result.stdout); } catch { report = {}; }
    const detail = report.detail ?? (result.stdout || result.stderr);
    const ended = absent.length > 0
      ? report.stage === 'migration' && report.migration === absent[0] && detail.includes(HISTORY_END)
      : nativeSchema
        ? report.initialized === true
        : report.initialized === true || (report.stage === 'candidate' && detail.includes('native effect schema is not installed'));
    if (!ended) {
      if (report.stage === 'migration') throw new DatabaseError(`Migration "${report.migration}" failed. Core: ${detail}`);
      refuse(`Core did not migrate ${databasePath} (exit status ${result.status}): ${detail}`);
    }
    const expected = [...new Set([...before, ...supplied])].sort();
    if (JSON.stringify(recordedMigrations(databasePath).sort()) !== JSON.stringify(expected)) {
      refuse(`Core did not record exactly the migrations given for ${databasePath}.`);
    }
  }

  /** Applies `directory` as `applyMigrations` does and attaches the database. */
  function openMigratedDatabase(databasePath, directory, options) {
    applyMigrations(databasePath, directory, options);
    return openDatabase(databasePath);
  }

  /**
   * Upgrades the database open on `db` as a new release does: the connection
   * is retired, Core migrates the file, and a new connection is returned.
   */
  function migrateDatabase(db, directory, options) {
    const databasePath = db.name;
    closeDatabase(db);
    return openMigratedDatabase(databasePath, directory, options);
  }

  /** The verified bytes and generation of a newly initialized database. */
  function initializeBytes() {
    const directory = fs.mkdtempSync(path.join(temporaryRoot, 'creatorcrate-test-template-'));
    try {
      const file = path.join(directory, 'template.db');
      const report = initializeDatabaseFile(file);
      if (JSON.stringify([...report.applied].sort()) !== JSON.stringify(migrationFiles(migrationsDir))) {
        refuse('Core did not apply exactly the migrations of this source tree.');
      }
      // The last connection to close checkpoints the log and removes it, so a
      // file that is alone is complete and open nowhere.
      const left = fs.readdirSync(directory);
      if (left.length !== 1) refuse(`Core left an unsettled database: ${left.join(', ')}.`);
      const bytes = fs.readFileSync(file);
      const db = openBytes(bytes);
      try {
        if (db.pragma('integrity_check', { simple: true }) !== 'ok') refuse('the initialized database is damaged.');
        if (db.pragma('foreign_key_check').length > 0) refuse('the initialized database violates its foreign keys.');
        assertMigrationsApplied(db, migrationsDir);
        const generation = db.prepare(GENERATION_SQL).pluck().get();
        if (!/^[0-9a-f]{32}$/.test(generation) || generation !== report.generation) {
          refuse('the initialized database does not record the generation Core reported.');
        }
        return { bytes, generation };
      } finally {
        db.close();
      }
    } finally {
      fs.rmSync(directory, { recursive: true, force: true });
    }
  }

  function databaseBytes({ ownGeneration = false } = {}) {
    if (ownGeneration) return initializeBytes();
    template ??= initializeBytes();
    return template;
  }

  /**
   * Creates a complete, closed application database at `databasePath`, which
   * must not exist, and returns its creation generation.
   */
  function createDatabaseFile(databasePath, options) {
    const { bytes, generation } = databaseBytes(options);
    fs.writeFileSync(databasePath, bytes, { flag: 'wx' });
    return generation;
  }

  /**
   * A new, complete application database at `databasePath`, attached as the
   * application attaches it. `:memory:` gives a private in-memory one. The
   * caller closes it.
   */
  function openTestDatabase(databasePath = ':memory:', options) {
    if (databasePath !== ':memory:') {
      const generation = createDatabaseFile(databasePath, options);
      return openDatabase(databasePath, { generation });
    }
    const db = openBytes(databaseBytes(options).bytes);
    try {
      db.pragma('foreign_keys = ON');
      return registerSqlFunctions(db);
    } catch (err) {
      closeDatabase(db);
      throw err;
    }
  }

  return {
    initializeDatabaseFile, createDatabaseFile, openTestDatabase, applyMigrations, openMigratedDatabase, migrateDatabase,
  };
}

export const {
  initializeDatabaseFile, createDatabaseFile, openTestDatabase, applyMigrations, openMigratedDatabase, migrateDatabase,
} = createTestDatabases();
