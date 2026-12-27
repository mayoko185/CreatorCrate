// ID-07.1a — migration 052 (book_creation_operations): the stable result
// identity of keyed coverless Book creation. Additive: an upgrade keeps every
// existing Book and adds no identity row; the identity is constrained,
// immutable, and follows its Book on deletion.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '052_add_book_creation_operations.sql';
const OP = 'ab'.repeat(16);

function copyBefore(target) {
  fs.mkdirSync(target);
  for (const filename of fs.readdirSync(MIGRATIONS_DIR)) {
    if (filename.endsWith('.sql') && filename < MIGRATION) fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(target, filename));
  }
  return target;
}

describe('migration 052 — book creation identity', () => {
  let tmpDir;
  let db;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id071a-migration-'));
  });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const seedBooks = () => ['B1', 'B2'].map((title, index) => Number(
    db.prepare('INSERT INTO books (title, sort_order) VALUES (?, ?)').run(title, index).lastInsertRowid,
  ));

  it('is followed only by 053 and 054 and upgrades a populated database without changing existing Books', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    // ID-07.1b's Chapter (053) and ID-07.2a's Release signature (054) identity migrations are the only later ones.
    expect(files.slice(files.indexOf(MIGRATION) + 1)).toEqual(['053_add_chapter_creation_operations.sql', '054_add_release_signature_creation_operations.sql', '055_add_settings_creation_operations.sql', '056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    db = openMigratedDatabase(path.join(tmpDir, 'upgrade.db'), copyBefore(path.join(tmpDir, 'pre-052')));
    seedBooks();
    const before = db.prepare('SELECT * FROM books ORDER BY id').all();
    const sequence = db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'books'").pluck().get();
    db = migrateDatabase(db);
    expect(db.prepare('SELECT * FROM books ORDER BY id').all()).toEqual(before);
    expect(db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'books'").pluck().get()).toBe(sequence);
    expect(db.prepare('SELECT COUNT(*) FROM book_creation_operations').pluck().get()).toBe(0);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([MIGRATION, '053_add_chapter_creation_operations.sql', '054_add_release_signature_creation_operations.sql', '055_add_settings_creation_operations.sql', '056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('constrains, freezes and cascades identity rows; a receipt resolves only by the pairing', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const [first, second] = seedBooks();
    const record = db.prepare('INSERT INTO book_creation_operations (book_id, operation_id) VALUES (?, ?)');
    // As Core resolves a receipt (persistence/books.rs, `created_book`).
    const created = (id, operationId) => db.prepare(`SELECT id FROM books
      WHERE id = (SELECT book_id FROM book_creation_operations WHERE book_id = ? AND operation_id = ?)`).pluck().get(id, operationId);
    record.run(first, OP);
    expect(() => record.run(second, OP)).toThrow(/UNIQUE/);
    expect(() => record.run(second, 'XYZ')).toThrow(/CHECK/);
    expect(() => db.prepare('INSERT INTO book_creation_operations (book_id, operation_id) VALUES (?, ?)').run(second, 'A'.repeat(32))).toThrow(/CHECK/);
    expect(() => db.prepare('INSERT INTO book_creation_operations (book_id, operation_id) VALUES (?, ?)').run(9999, 'cd'.repeat(16))).toThrow(/FOREIGN KEY/);
    expect(() => db.prepare('UPDATE book_creation_operations SET operation_id = ? WHERE book_id = ?').run('ef'.repeat(16), first)).toThrow(/immutable/);
    expect(created(first, OP)).toBe(first);
    expect(created(second, OP)).toBeUndefined();
    db.prepare('DELETE FROM books WHERE id = ?').run(first);
    expect(db.prepare('SELECT COUNT(*) FROM book_creation_operations').pluck().get()).toBe(0);
    db.prepare("INSERT INTO books (id, title, sort_order) VALUES (?, 'Reused', 9)").run(first);
    expect(created(first, OP)).toBeUndefined();
  });
});
