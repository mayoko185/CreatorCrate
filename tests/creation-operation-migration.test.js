// ID-01 — migration 049 (creation-operation ledger and database generation):
// clean install, populated upgrade, rollback atomicity and restart.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase } from '../src/db.js';
import { CREATION_GENERATION_META_KEY } from '../src/data/creation-operation-repository.js';
import { databaseGeneration as readCreationGeneration } from '../src/db.js';
import { createCreationOperationRepository } from './helpers/creation-ledger.js';
import { applyMigrations, migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '049_add_creation_operations.sql';

function copyMigrations(target, { before = MIGRATION, transform } = {}) {
  fs.mkdirSync(target);
  for (const filename of fs.readdirSync(MIGRATIONS_DIR)) {
    if (!filename.endsWith('.sql')) continue;
    if (filename < before) {
      fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(target, filename));
    } else if (filename === MIGRATION && transform) {
      fs.writeFileSync(path.join(target, filename), transform(fs.readFileSync(path.join(MIGRATIONS_DIR, filename), 'utf8')));
    }
  }
  return target;
}

// Exact Markdown bytes: CRLF, trailing spaces, tabs, NUL-free unicode, HTML-like text.
const NOTE_SOURCES = [
  '# Title\r\n\r\nLine with trailing spaces   \r\n\tTabbed\r\n',
  'Unicode: É K 漢字 🎨\n\n```js\nconst x = 1;\n```\n',
  '<div>raw html</div>\n\n- [ ] task\n- [x] done\n\n| a | b |\n|---|---|\n| 1 | 2 |',
  '',
];

function seed(db) {
  const projectA = Number(db.prepare(`INSERT INTO projects (title, slug, status, project_type) VALUES ('Alpha', 'alpha', 'tbd', 'images')`).run().lastInsertRowid);
  const projectB = Number(db.prepare(`INSERT INTO projects (title, slug, status, project_type) VALUES ('Beta', 'beta', 'tbd', 'images')`).run().lastInsertRowid);
  const assets = [1, 2, 3].map((n) => Number(db.prepare(`INSERT INTO assets (project_id, relative_path, filename) VALUES (?, ?, ?)`)
    .run(projectA, `img/${n}.png`, `${n}.png`).lastInsertRowid));
  const release = Number(db.prepare(`INSERT INTO releases (project_id, title, description) VALUES (?, 'R1', 'desc')`).run(projectA).lastInsertRowid);
  assets.forEach((assetId, index) => db.prepare(`INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?, ?, ?, ?)`)
    .run(release, assetId, index === 0 ? 'primary' : 'attachment', index));
  const book = Number(db.prepare(`INSERT INTO books (title, sort_order) VALUES ('Book', 0)`).run().lastInsertRowid);
  const chapter = Number(db.prepare(`INSERT INTO chapters (book_id, title, sort_order) VALUES (?, 'Ch', 0)`).run(book).lastInsertRowid);
  NOTE_SOURCES.forEach((content, index) => {
    const noteId = Number(db.prepare(`INSERT INTO notes (book_id, chapter_id, title, content, sort_order) VALUES (?, ?, ?, ?, ?)`)
      .run(book, index % 2 ? chapter : null, `N${index}`, content, index).lastInsertRowid);
    db.prepare('INSERT INTO note_projects (note_id, project_id) VALUES (?, ?)').run(noteId, index % 2 ? projectB : projectA);
  });
  // A deleted row leaves an AUTOINCREMENT high-water mark that must survive.
  const doomed = Number(db.prepare(`INSERT INTO projects (title, slug, status, project_type) VALUES ('Gone', 'gone', 'tbd', 'images')`).run().lastInsertRowid);
  db.prepare('DELETE FROM projects WHERE id = ?').run(doomed);
}

function snapshotUserData(db) {
  const tables = db.prepare(`SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_stat%'
    AND name NOT IN ('creation_operations') ORDER BY name`).pluck().all();
  const out = {};
  for (const table of tables) {
    const rows = db.prepare(`SELECT * FROM "${table}" ORDER BY 1, 2`).raw().all();
    out[table] = table === 'app_meta' ? rows.filter(([key]) => key !== CREATION_GENERATION_META_KEY) : rows;
  }
  out.schema = db.prepare(`SELECT type, name, sql FROM sqlite_master WHERE tbl_name <> 'creation_operations'
    AND name NOT LIKE 'app_meta_creation_generation%' ORDER BY type, name`).raw().all();
  return out;
}

describe('migration 049 — creation operations', () => {
  let tmpDir;
  let db;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-mig-'));
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('is the next migration after the verified last one', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    const index = files.indexOf(MIGRATION);
    expect(files[index - 1]).toBe('048_add_project_related_note_order.sql');
    // ID-04 (Notes), ID-06.1 (Release), ID-07.1a (Book), ID-07.1b (Chapter) and ID-07.2a
    // (Release signature result identity)
    // add the only later migrations; the upgrade and rollback checks below
    // apply migrations through 049 only.
    expect(files.slice(index + 1)).toEqual([
      '050_add_note_creation_operations.sql',
      '051_add_release_creation_operations.sql',
      '052_add_book_creation_operations.sql',
      '053_add_chapter_creation_operations.sql',
      '054_add_release_signature_creation_operations.sql',
      '055_add_settings_creation_operations.sql',
      '056_add_project_asset_category_creation_operations.sql',
      '057_add_project_option_creation_operations.sql',
      '058_add_processing_preset_creation_operations.sql',
      '059_add_processing_preset_import_batches.sql',
      '060_add_social_prep_creation_operations.sql',
    ]);
  });

  it('clean install: ledger, constraints, indexes, triggers and generation exist', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const columns = db.prepare('PRAGMA table_info(creation_operations)').all();
    expect(columns.map((c) => c.name)).toEqual([
      'operation_id', 'generation', 'owner_key', 'operation_type', 'target_scope', 'state', 'fingerprint_version',
      'payload_fingerprint', 'issued_at', 'admission_deadline', 'accepted_at', 'resolved_at', 'updated_at',
      'result_version', 'result_refs', 'outcome_code',
    ]);
    expect(columns.find((c) => c.name === 'operation_id').pk).toBe(1);
    expect(db.prepare('PRAGMA foreign_key_list(creation_operations)').all()).toEqual([]);
    const indexes = db.prepare(`SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'creation_operations' AND sql IS NOT NULL ORDER BY name`).pluck().all();
    expect(indexes).toEqual(['creation_operations_owner_scope_idx', 'creation_operations_unadmitted_deadline_idx']);
    const triggers = db.prepare(`SELECT name FROM sqlite_master WHERE type = 'trigger' AND (tbl_name = 'creation_operations' OR name LIKE 'app_meta_creation%') ORDER BY name`).pluck().all();
    expect(triggers).toEqual([
      'app_meta_creation_generation_delete', 'app_meta_creation_generation_insert', 'app_meta_creation_generation_update',
      'creation_operations_delete_unadmitted_only', 'creation_operations_identity_immutable',
      'creation_operations_identity_minted_once', // ID-F1 replacement guard
      'creation_operations_insert_issued_only', 'creation_operations_legal_transition',
      'creation_operations_payload_bound_once', 'creation_operations_terminal_immutable',
    ]);
    expect(readCreationGeneration(db)).toMatch(/^[0-9a-f]{32}$/);
    // The cleanup and recovery queries use their indexes.
    const cleanupPlan = db.prepare(`EXPLAIN QUERY PLAN SELECT operation_id FROM creation_operations
      WHERE state = 'issued' AND admission_deadline <= 5 ORDER BY admission_deadline LIMIT 10`).all().map((r) => r.detail).join(' ');
    expect(cleanupPlan).toContain('creation_operations_unadmitted_deadline_idx');
    const ownerPlan = db.prepare(`EXPLAIN QUERY PLAN SELECT * FROM creation_operations
      WHERE owner_key = 'a' AND operation_type = 'b' AND target_scope = 'c' ORDER BY issued_at DESC LIMIT 5`).all().map((r) => r.detail).join(' ');
    expect(ownerPlan).toContain('creation_operations_owner_scope_idx');
  });

  it('gives separate installations distinct generations', () => {
    const a = openTestDatabase(path.join(tmpDir, 'a.db'), { ownGeneration: true });
    const b = openTestDatabase(path.join(tmpDir, 'b.db'), { ownGeneration: true });
    try {
      expect(readCreationGeneration(a)).not.toBe(readCreationGeneration(b));
    } finally {
      a.close();
      b.close();
    }
  });

  it('upgrades a populated database without modifying existing records', () => {
    const legacy = copyMigrations(path.join(tmpDir, 'pre-049'));
    const dbPath = path.join(tmpDir, 'populated.db');
    db = openMigratedDatabase(dbPath, legacy);
    seed(db);
    const before = snapshotUserData(db);
    const historyBefore = db.prepare('SELECT filename, applied_at FROM schema_migrations ORDER BY filename').all();
    expect(historyBefore.at(-1).filename).toBe('048_add_project_related_note_order.sql');

    db = migrateDatabase(db, copyMigrations(path.join(tmpDir, 'through-049'), { before: '050' }));

    const after = snapshotUserData(db);
    const historyAfter = db.prepare('SELECT filename, applied_at FROM schema_migrations ORDER BY filename').all();
    expect({ ...after, schema_migrations: undefined }).toEqual({ ...before, schema_migrations: undefined });
    expect(historyAfter.slice(0, -1)).toEqual(historyBefore);
    expect(historyAfter.at(-1).filename).toBe(MIGRATION);
    // Exact Notes source bytes.
    const contents = db.prepare('SELECT content FROM notes ORDER BY id').pluck().all();
    expect(contents.map((c) => Buffer.from(c, 'utf8').toString('hex'))).toEqual(NOTE_SOURCES.map((c) => Buffer.from(c, 'utf8').toString('hex')));
    // Project / Release relations, and no inferred historical receipts.
    expect(db.prepare('SELECT release_id, asset_id, role, sort_order FROM release_assets ORDER BY sort_order').all()).toHaveLength(3);
    expect(db.prepare('SELECT COUNT(*) FROM note_projects').pluck().get()).toBe(NOTE_SOURCES.length);
    expect(db.prepare('SELECT COUNT(*) FROM creation_operations').pluck().get()).toBe(0);
    expect(db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'projects'").pluck().get()).toBe(3);
    expect(db.pragma('foreign_key_check')).toEqual([]);
    expect(db.pragma('integrity_check', { simple: true })).toBe('ok');
  });

  for (const [label, injection] of [
    ['a failure inside the migration body', { transform: (sql) => `${sql}\nINSERT INTO creation_operations_missing_table VALUES (1);\n`, failure: new RegExp(`Migration "${MIGRATION}" failed.*creation_operations_missing_table`) }],
    ['a failure recording the migration history entry', {
      transform: (sql) => `${sql}\nCREATE TRIGGER fail_049_history BEFORE INSERT ON schema_migrations
        WHEN NEW.filename = '${MIGRATION}' BEGIN SELECT RAISE(ABORT, 'injected history failure'); END;\n`,
      failure: new RegExp(`Migration "${MIGRATION}" failed.*injected history failure`),
    }],
  ]) {
    it(`rolls back atomically on ${label}, then retries successfully`, () => {
      const legacy = copyMigrations(path.join(tmpDir, 'pre-049'));
      const dbPath = path.join(tmpDir, 'rollback.db');
      db = openMigratedDatabase(dbPath, legacy);
      seed(db);
      const before = snapshotUserData(db);
      const historyBefore = db.prepare('SELECT * FROM schema_migrations ORDER BY filename').all();

      const through049 = copyMigrations(path.join(tmpDir, 'through-049'), { before: '050' });
      const faulty = copyMigrations(path.join(tmpDir, 'faulty'), { transform: injection.transform });
      closeDatabase(db);
      expect(() => applyMigrations(dbPath, faulty)).toThrow(injection.failure);
      db = openDatabase(dbPath);

      expect(db.prepare("SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'creation_operations%' OR name LIKE 'app_meta_creation%'").pluck().get()).toBe(0);
      expect(db.prepare('SELECT value FROM app_meta WHERE key = ?').get(CREATION_GENERATION_META_KEY)).toBeUndefined();
      expect(db.prepare('SELECT * FROM schema_migrations ORDER BY filename').all()).toEqual(historyBefore);
      expect(snapshotUserData(db)).toEqual(before);
      expect(db.pragma('foreign_keys', { simple: true })).toBe(1);

      db = migrateDatabase(db, through049);
      expect(readCreationGeneration(db)).toMatch(/^[0-9a-f]{32}$/);
      expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename = ?').pluck().get(MIGRATION)).toBe(MIGRATION);
      expect({ ...snapshotUserData(db), schema_migrations: undefined }).toEqual({ ...before, schema_migrations: undefined });
    });
  }

  it('restart: reopening keeps receipts and the generation; migrations are not re-run', () => {
    const dbPath = path.join(tmpDir, 'restart.db');
    db = openTestDatabase(dbPath);
    const repo = createCreationOperationRepository(db);
    const generation = repo.getCurrentGeneration();
    const identity = {
      operationId: 'c'.repeat(32), generation, ownerKey: 'd'.repeat(64), operationType: 'note.create', targetScope: 'book:1',
    };
    repo.insertIssued({ ...identity, issuedAt: 10, admissionDeadline: 20 });
    repo.bindPayload({ ...identity, fingerprintVersion: 1, payloadFingerprint: 'e'.repeat(64), now: 11 });
    repo.recordCommitted({ ...identity, fingerprintVersion: 1, payloadFingerprint: 'e'.repeat(64), resultVersion: 1, resultRefs: [{ kind: 'note', id: 1 }], now: 12 });
    const appliedAt = db.prepare('SELECT applied_at FROM schema_migrations WHERE filename = ?').pluck().get(MIGRATION);
    closeDatabase(db);

    for (let restart = 0; restart < 3; restart += 1) {
      db = openMigratedDatabase(dbPath);
      const reopened = createCreationOperationRepository(db);
      expect(reopened.getCurrentGeneration()).toBe(generation);
      expect(reopened.findOwnedOperation(identity)).toMatchObject({ state: 'committed', resultRefs: [{ kind: 'note', id: 1 }] });
      expect(db.prepare('SELECT applied_at FROM schema_migrations WHERE filename = ?').pluck().get(MIGRATION)).toBe(appliedAt);
      closeDatabase(db);
    }
    db = null;
  });
});
