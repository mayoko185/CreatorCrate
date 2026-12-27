// ID-07.1b — migration 053 (chapter_creation_operations): the stable result
// identity of keyed Chapter creations. Additive: an upgrade changes no
// existing Chapter and adds no identity rows; rows are constrained, immutable
// and follow their Chapter.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '053_add_chapter_creation_operations.sql';
const OP = 'ab'.repeat(16);

function copyBefore(dir) {
  fs.mkdirSync(dir, { recursive: true });
  for (const file of fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql') && f < MIGRATION)) {
    fs.copyFileSync(path.join(MIGRATIONS_DIR, file), path.join(dir, file));
  }
  return dir;
}

describe('migration 053 — chapter creation identity', () => {
  let tmpDir;
  let db;

  beforeEach(() => { tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-053-')); });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const seedChapters = () => {
    const bookId = db.prepare("INSERT INTO books (title, sort_order) VALUES ('B', 0)").run().lastInsertRowid;
    return ['C1', 'C2'].map((title, index) => Number(
      db.prepare('INSERT INTO chapters (book_id, title, sort_order) VALUES (?, ?, ?)').run(bookId, title, index).lastInsertRowid,
    ));
  };

  it('is followed only by 054 and upgrades a populated database without changing existing Chapters', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    // ID-07.2a's Release signature identity migration (054) is the only later one.
    expect(files.slice(files.indexOf(MIGRATION) + 1)).toEqual(['054_add_release_signature_creation_operations.sql', '055_add_settings_creation_operations.sql', '056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    expect(files[files.indexOf(MIGRATION) - 1]).toBe('052_add_book_creation_operations.sql');
    db = openMigratedDatabase(path.join(tmpDir, 'upgrade.db'), copyBefore(path.join(tmpDir, 'pre-053')));
    seedChapters();
    const before = db.prepare('SELECT * FROM chapters ORDER BY id').all();
    const sequence = db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'chapters'").pluck().get();
    db = migrateDatabase(db);
    expect(db.prepare('SELECT * FROM chapters ORDER BY id').all()).toEqual(before);
    expect(db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'chapters'").pluck().get()).toBe(sequence);
    expect(db.prepare('SELECT COUNT(*) FROM chapter_creation_operations').pluck().get()).toBe(0);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([MIGRATION, '054_add_release_signature_creation_operations.sql', '055_add_settings_creation_operations.sql', '056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('constrains, freezes and cascades identity rows; a receipt resolves only by the pairing', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const [first, second] = seedChapters();
    const record = db.prepare('INSERT INTO chapter_creation_operations (chapter_id, operation_id) VALUES (?, ?)');
    // As Core resolves a receipt (persistence/books.rs, `created_chapter`).
    const created = (id, operationId) => db.prepare(`SELECT id FROM chapters
      WHERE id = (SELECT chapter_id FROM chapter_creation_operations WHERE chapter_id = ? AND operation_id = ?)`).pluck().get(id, operationId);
    record.run(first, OP);
    expect(() => record.run(second, OP)).toThrow(/UNIQUE/);
    expect(() => record.run(second, 'XYZ')).toThrow(/CHECK/);
    expect(() => record.run(0, 'cd'.repeat(16))).toThrow(/CHECK/);
    expect(() => db.prepare('INSERT INTO chapter_creation_operations (chapter_id, operation_id) VALUES (?, ?)').run(second, 'A'.repeat(32))).toThrow(/CHECK/);
    expect(() => db.prepare('INSERT INTO chapter_creation_operations (chapter_id, operation_id) VALUES (?, ?)').run(9999, 'cd'.repeat(16))).toThrow(/FOREIGN KEY/);
    expect(() => db.prepare('UPDATE chapter_creation_operations SET operation_id = ? WHERE chapter_id = ?').run('ef'.repeat(16), first)).toThrow(/immutable/);
    const bookId = db.prepare('SELECT book_id FROM chapters WHERE id = ?').pluck().get(first);
    expect(created(first, OP)).toBe(first);
    expect(created(second, OP)).toBeUndefined();
    db.prepare('DELETE FROM chapters WHERE id = ?').run(first);
    expect(db.prepare('SELECT COUNT(*) FROM chapter_creation_operations').pluck().get()).toBe(0);
    db.prepare("INSERT INTO chapters (id, book_id, title, sort_order) VALUES (?, ?, 'Reused', 9)").run(first, bookId);
    expect(created(first, OP)).toBeUndefined();
  });
});
