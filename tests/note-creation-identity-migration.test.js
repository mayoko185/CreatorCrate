// ID-04 — migration 050 (note_creation_operations): the stable result identity
// of keyed Page creation. Upgrade keeps every existing record, the identity is
// constrained and immutable, follows its Page on deletion, and Page deletion
// Undo carries it through the deletion graph.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { createNoteRepository } from '../src/data/note-repository.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '050_add_note_creation_operations.sql';
const OP = 'ab'.repeat(16);

function copyBefore(target) {
  fs.mkdirSync(target);
  for (const filename of fs.readdirSync(MIGRATIONS_DIR)) {
    if (filename.endsWith('.sql') && filename < MIGRATION) fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(target, filename));
  }
  return target;
}

describe('migration 050 — note creation identity', () => {
  let tmpDir;
  let db;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id04-migration-'));
  });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function seedNotes() {
    const book = Number(db.prepare("INSERT INTO books (title, sort_order) VALUES ('B', 0)").run().lastInsertRowid);
    const ids = ['a\r\nb', '', '  x\t'].map((content, i) => Number(db.prepare(
      'INSERT INTO notes (book_id, chapter_id, title, content, sort_order) VALUES (?, NULL, ?, ?, ?)',
    ).run(book, `N${i}`, content, i).lastInsertRowid));
    return { book, ids };
  }

  it('upgrades a populated database without changing existing Notes, and adds no identity rows', () => {
    db = openMigratedDatabase(path.join(tmpDir, 'upgrade.db'), copyBefore(path.join(tmpDir, 'pre-050')));
    seedNotes();
    const before = db.prepare('SELECT * FROM notes ORDER BY id').all();
    const sequence = db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'notes'").pluck().get();
    db = migrateDatabase(db);
    expect(db.prepare('SELECT * FROM notes ORDER BY id').all()).toEqual(before);
    expect(db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'notes'").pluck().get()).toBe(sequence);
    expect(db.prepare('SELECT COUNT(*) FROM note_creation_operations').pluck().get()).toBe(0);
    // ID-06.1's Release (051), ID-07.1a's Book (052), ID-07.1b's Chapter (053) and ID-07.2a's
    // Release signature (054) identity migrations
    // are the only later ones.
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([
        MIGRATION, '051_add_release_creation_operations.sql', '052_add_book_creation_operations.sql',
        '053_add_chapter_creation_operations.sql', '054_add_release_signature_creation_operations.sql',
        '055_add_settings_creation_operations.sql',
        '056_add_project_asset_category_creation_operations.sql',
        '057_add_project_option_creation_operations.sql',
        '058_add_processing_preset_creation_operations.sql',
        '059_add_processing_preset_import_batches.sql',
        '060_add_social_prep_creation_operations.sql',
      ]);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('constrains, cascades and freezes identity rows; Undo carries the identity', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const { ids: [first, second] } = seedNotes();
    const repo = createNoteRepository(db);
    repo.recordCreationOperation(first, OP);
    expect(() => repo.recordCreationOperation(second, OP)).toThrow(/UNIQUE/);
    expect(() => repo.recordCreationOperation(second, 'XYZ')).toThrow(/invalid/);
    expect(() => db.prepare('INSERT INTO note_creation_operations (note_id, operation_id) VALUES (?, ?)').run(second, 'A'.repeat(32))).toThrow(/CHECK/);
    expect(() => db.prepare('INSERT INTO note_creation_operations (note_id, operation_id) VALUES (?, ?)').run(9999, 'cd'.repeat(16))).toThrow(/FOREIGN KEY/);
    expect(() => db.prepare('UPDATE note_creation_operations SET operation_id = ? WHERE note_id = ?').run('ef'.repeat(16), first)).toThrow(/immutable/);
    expect(repo.isCreationOperationRecorded(OP)).toBe(true);

    const graph = repo.readDeletionGraph(first);
    expect(graph.creationOperationId).toBe(OP);
    expect(Object.hasOwn(repo.readDeletionGraph(second), 'creationOperationId')).toBe(false);
    db.prepare('DELETE FROM notes WHERE id = ?').run(first);
    expect(db.prepare('SELECT COUNT(*) FROM note_creation_operations').pluck().get()).toBe(0);
    repo.restoreDeletedGraph(graph);
    expect(db.prepare('SELECT note_id, operation_id FROM note_creation_operations').all()).toEqual([{ note_id: first, operation_id: OP }]);
    expect(repo.readDeletionGraph(first)).toEqual(graph);
    // A pre-ID-04 snapshot (no identity field) restores unchanged.
    const legacy = repo.readDeletionGraph(second);
    db.prepare('DELETE FROM notes WHERE id = ?').run(second);
    repo.restoreDeletedGraph(legacy);
    expect(repo.readDeletionGraph(second)).toEqual(legacy);
  });
});
