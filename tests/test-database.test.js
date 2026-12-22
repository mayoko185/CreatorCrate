// The shared test database fixture (tests/helpers/database.js) against the
// real Core initializer.
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import Database from 'better-sqlite3';
import { DatabaseError, assertMigrationsApplied, openDatabase } from '../src/db.js';
import { loadReleaseVersions } from '../src/release-versions.js';
import {
  MIGRATIONS_DIR, applyMigrations, createDatabaseFile, createTestDatabases, initializeDatabaseFile, migrateDatabase,
  openMigratedDatabase, openTestDatabase,
} from './helpers/database.js';

const GENERATION = /^[0-9a-f]{32}$/;
const migrations = fs.readdirSync(MIGRATIONS_DIR).filter((name) => name.endsWith('.sql')).sort();

describe('test database fixture', () => {
  let root;
  let opened;

  beforeEach(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-test-database-'));
    opened = [];
  });

  afterEach(() => {
    for (const db of opened) db.close();
    fs.rmSync(root, { recursive: true, force: true });
  });

  const at = (name) => path.join(root, name);
  const track = (db) => { opened.push(db); return db; };
  const generationOf = (db) => db.prepare("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'").pluck().get();
  const projects = (db) => db.prepare('SELECT title FROM projects ORDER BY id').pluck().all();
  const addProject = (db, title) => db.prepare("INSERT INTO projects (title, slug, status, project_type) VALUES (?, ?, 'tbd', 'comic')").run(title, title);
  // An executable the fixture is given instead of Core.
  const program = (name, script, mode = 0o755) => {
    fs.writeFileSync(at(name), `#!/bin/sh\n${script}\n`, { mode });
    return at(name);
  };
  const preparing = (options) => {
    const temporaryRoot = at('temporary');
    fs.mkdirSync(temporaryRoot, { recursive: true });
    return { temporaryRoot, ...createTestDatabases({ temporaryRoot, ...options }) };
  };

  it('attaches a complete Core-initialized database as the application does', () => {
    const db = track(openTestDatabase(at('test.db')));

    expect(db.prepare('SELECT filename FROM schema_migrations').pluck().all().sort()).toEqual(migrations);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).not.toThrow();
    expect(generationOf(db)).toMatch(GENERATION);
    expect(db.prepare("SELECT count(*) FROM sqlite_master WHERE name = 'native_operations'").pluck().get()).toBe(1);
    // Core enrolls the permanent identity of an installation it hosts; no
    // copy may carry one.
    expect(db.prepare("SELECT count(*) FROM app_meta WHERE key = 'application_database_identity'").pluck().get()).toBe(0);
    expect(db.pragma('integrity_check', { simple: true })).toBe('ok');
    expect(db.pragma('journal_mode', { simple: true })).toBe('wal');
    expect(db.pragma('foreign_keys', { simple: true })).toBe(1);
    expect(db.prepare("SELECT cc_js_lower('É')").pluck().get()).toBe('é');
  });

  it('gives a private in-memory database with the same schema', () => {
    const file = track(openTestDatabase(at('test.db')));
    const memory = track(openTestDatabase());
    const other = track(openTestDatabase(':memory:'));
    const schema = (db) => db.prepare('SELECT type, name, sql FROM sqlite_master ORDER BY type, name').all();

    expect(memory.memory).toBe(true);
    expect(memory.pragma('foreign_keys', { simple: true })).toBe(1);
    expect(memory.prepare("SELECT cc_js_lower('É')").pluck().get()).toBe('é');
    expect(schema(memory)).toEqual(schema(file));
    addProject(memory, 'memory');
    expect(projects(other)).toEqual([]);
  });

  it('keeps writable copies and the template apart', () => {
    const first = track(openTestDatabase(at('first.db')));
    const second = track(openTestDatabase(at('second.db')));
    addProject(first, 'first');
    first.exec('CREATE TABLE only_in_first (id INTEGER)');
    addProject(second, 'second');
    const later = track(openTestDatabase(at('later.db')));

    expect(projects(first)).toEqual(['first']);
    expect(projects(second)).toEqual(['second']);
    expect(projects(later)).toEqual([]);
    expect(later.prepare("SELECT count(*) FROM sqlite_master WHERE name = 'only_in_first'").pluck().get()).toBe(0);
    // A copy keeps its original's generation, as a copied real database does.
    expect(generationOf(later)).toBe(generationOf(first));
  });

  it('supports several handles on one file, and leaves nothing beside it once closed', () => {
    const file = at('shared.db');
    const generation = createDatabaseFile(file);
    const writer = openDatabase(file, { generation });
    const reader = openDatabase(file, { generation });
    addProject(writer, 'seen');
    expect(projects(reader)).toEqual(['seen']);
    reader.close();
    writer.close();

    expect(fs.readdirSync(root)).toEqual(['shared.db']);
    expect(() => fs.renameSync(file, at('moved.db'))).not.toThrow();
  });

  it('initializes a separate database where a test needs its own generation', () => {
    const copy = track(openTestDatabase(at('copy.db')));
    const one = track(openTestDatabase(at('one.db'), { ownGeneration: true }));
    const two = track(openTestDatabase(at('two.db'), { ownGeneration: true }));

    const memory = track(openTestDatabase(':memory:', { ownGeneration: true }));

    expect(new Set([copy, one, two, memory].map(generationOf)).size).toBe(4);
    expect(() => openDatabase(at('one.db'), { generation: generationOf(two) })).toThrow(/creation generation differs/);
  });

  it('completes an existing closed database without changing its generation or rows', () => {
    const generation = createDatabaseFile(at('existing.db'));
    const db = new Database(at('existing.db'));
    addProject(db, 'kept');
    db.close();

    expect(initializeDatabaseFile(at('existing.db'), { existing: true })).toMatchObject({ applied: [], generation });
    expect(projects(track(new Database(at('existing.db'))))).toEqual(['kept']);
  });

  it('never replaces an existing file or creates one it was told exists', () => {
    fs.writeFileSync(at('taken.db'), 'mine');

    expect(() => openTestDatabase(at('taken.db'))).toThrow(/EEXIST/);
    expect(() => openTestDatabase(at('taken.db'), { ownGeneration: true })).toThrow(/EEXIST/);
    expect(() => initializeDatabaseFile(at('taken.db'))).toThrow(/already exists/);
    expect(fs.readFileSync(at('taken.db'), 'utf8')).toBe('mine');
    expect(() => initializeDatabaseFile(at('absent.db'), { existing: true })).toThrow(/Core did not initialize/);
    expect(fs.existsSync(at('absent.db'))).toBe(false);
  });

  it('refuses a missing or unusable Core instead of preparing a database another way', () => {
    const cases = [
      [at('nowhere'), /Core is required and is not usable at .*nowhere \(ENOENT\)/],
      [program('not-executable', 'exit 0', 0o644), /not usable at .*not-executable \(EACCES\)/],
      [program('failing', 'exit 3'), /not this release's Core: .*exit status 3/],
      [program('another-version', 'echo "creatorcrate-native-worker 9.9.9"'), /not this release's Core: .*9\.9\.9/],
    ];
    for (const [core, message] of cases) {
      const { openTestDatabase: open, temporaryRoot } = preparing({ core });
      expect(() => open(at('refused.db'))).toThrow(message);
      expect(() => open()).toThrow(message);
      expect(fs.existsSync(at('refused.db'))).toBe(false);
      expect(fs.readdirSync(temporaryRoot)).toEqual([]);
    }
  });

  it('refuses a source tree without a required migration, and leaves no template behind', () => {
    const incomplete = at('migrations');
    fs.mkdirSync(incomplete);
    for (const name of migrations.slice(0, -1)) fs.copyFileSync(path.join(MIGRATIONS_DIR, name), path.join(incomplete, name));
    const { openTestDatabase: open, temporaryRoot } = preparing({ migrationsDir: incomplete });

    expect(() => open(at('refused.db'))).toThrow(migrations.at(-1));
    expect(fs.existsSync(at('refused.db'))).toBe(false);
    expect(fs.readdirSync(temporaryRoot)).toEqual([]);
  });

  it('refuses a template that Core reported but did not settle', () => {
    const report = JSON.stringify({ initialized: true, generation: 'a'.repeat(32), applied: migrations, candidate: 'installed' });
    const { openTestDatabase: open, temporaryRoot } = preparing({
      core: program('unsettled', `[ "$1" = --build-info ] && exec ${JSON.stringify(process.execPath)} -p '"creatorcrate-native-worker ${loadReleaseVersions().components.core}"'
: > "$2"; : > "$2-wal"
echo '${report}'`),
    });

    expect(() => open(at('refused.db'))).toThrow(/unsettled database: template\.db, template\.db-wal/);
    expect(fs.readdirSync(temporaryRoot)).toEqual([]);
  });

  describe('migration history', () => {
    const ledger = (db) => db.prepare('SELECT filename, applied_at FROM schema_migrations ORDER BY filename').all();
    const recorded = (db) => ledger(db).map(({ filename }) => filename);
    const native = (db) => db.prepare("SELECT count(*) FROM sqlite_master WHERE name LIKE 'native\\_%' ESCAPE '\\'").pluck().get();
    // The first `count` migrations, each content changed where `change` names it.
    const history = (name, count, change = {}) => {
      fs.mkdirSync(at(name));
      for (const file of migrations.slice(0, count)) {
        const sql = fs.readFileSync(path.join(MIGRATIONS_DIR, file), 'utf8');
        fs.writeFileSync(path.join(at(name), file), change[file]?.(sql) ?? sql);
      }
      return at(name);
    };

    it('stops history after the given migrations, then upgrades keeping rows, times and generation', () => {
      let db = track(openMigratedDatabase(at('history.db'), history('through-049', 49)));
      expect(recorded(db)).toEqual(migrations.slice(0, 49));
      expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(migrations[49]);
      expect(native(db)).toBe(0);
      const generation = generationOf(db);
      expect(generation).toMatch(GENERATION);
      addProject(db, 'kept');
      db.exec("UPDATE schema_migrations SET applied_at = '2001-02-03 04:05:06'");
      const before = ledger(db);

      const retired = db;
      db = track(migrateDatabase(db, history('through-050', 50)));
      expect(retired.open).toBe(false);
      expect(recorded(db)).toEqual(migrations.slice(0, 50));

      db = track(migrateDatabase(db));
      expect(recorded(db)).toEqual(migrations);
      expect(ledger(db).slice(0, 49)).toEqual(before);
      expect(generationOf(db)).toBe(generation);
      expect(projects(db)).toEqual(['kept']);
      expect(native(db)).toBeGreaterThan(0);
      const complete = ledger(db);
      db = track(migrateDatabase(db));
      expect(ledger(db)).toEqual(complete);
    });

    it('names a failing migration, commits the earlier ones and nothing of it, and a retry completes', () => {
      const failing = migrations[50];
      const faulty = history('faulty', 52, { [failing]: (sql) => `${sql}\nCREATE TABLE left_behind (id INTEGER);\nSELECT * FROM no_such_table;\n` });
      const attempt = () => applyMigrations(at('failing.db'), faulty);
      expect(attempt).toThrow(DatabaseError);
      expect(attempt).toThrow(new RegExp(`^Migration "${failing}" failed\\. Core: .*no_such_table`));

      const db = track(openDatabase(at('failing.db')));
      expect(recorded(db)).toEqual(migrations.slice(0, 50));
      expect(db.prepare("SELECT count(*) FROM sqlite_master WHERE name = 'left_behind'").pluck().get()).toBe(0);
      expect(recorded(track(migrateDatabase(db)))).toEqual(migrations);
    });

    it('leaves a complete database without the native schema only where asked', () => {
      const db = track(openMigratedDatabase(at('plain.db'), MIGRATIONS_DIR, { nativeSchema: false }));
      expect(recorded(db)).toEqual(migrations);
      expect(native(db)).toBe(0);
      expect(native(track(migrateDatabase(db)))).toBeGreaterThan(0);
    });

    it('refuses a set with a gap, and any result Core did not reach', () => {
      const gap = history('gap', 3);
      fs.rmSync(path.join(gap, migrations[1]));
      expect(() => applyMigrations(at('gap.db'), gap)).toThrow(`${migrations[1]} is missing before ${migrations[2]}`);
      expect(fs.existsSync(at('gap.db'))).toBe(false);

      const { applyMigrations: apply, temporaryRoot } = preparing({
        core: program('claims', `[ "$1" = --build-info ] && echo "creatorcrate-native-worker ${loadReleaseVersions().components.core}" && exit 0
echo '{"initialized":true}'`),
      });
      expect(() => apply(at('claimed.db'))).toThrow(/did not record exactly the migrations given/);
      expect(() => apply(at('claimed.db'), history('two', 2))).toThrow(/Core did not migrate/);
      expect(fs.readdirSync(temporaryRoot)).toEqual([]);
    });
  });
});
