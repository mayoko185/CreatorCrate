import { afterEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { migrateDatabase, openMigratedDatabase } from './helpers/database.js';
import { noteServiceOf } from './helpers/note-records.js';

// The places a project gives its related notes (migration 048). What they
// order, and how they are saved, is in note-service.test.js.

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations/', import.meta.url));
const MIGRATION = '048_add_project_related_note_order.sql';

describe('migration 048: project_related_note_order', () => {
  let root;
  let db;

  afterEach(() => {
    if (db?.open) closeDatabase(db);
    if (root) fs.rmSync(root, { recursive: true, force: true });
    db = null;
    root = null;
  });

  function open({ before048 = false } = {}) {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-related-order-migration-'));
    const dir = path.join(root, 'migrations');
    fs.mkdirSync(dir);
    for (const name of fs.readdirSync(MIGRATIONS_DIR)) {
      if (!before048 || name < MIGRATION) fs.copyFileSync(path.join(MIGRATIONS_DIR, name), path.join(dir, name));
    }
    db = openMigratedDatabase(path.join(root, 'test.sqlite'), dir);
  }

  function seed() {
    db.exec(`
      INSERT INTO projects (id, title, slug, status, project_type) VALUES (1, 'One', 'one', 'tbd', 'images');
      INSERT INTO projects (id, title, slug, status, project_type) VALUES (2, 'Two', 'two', 'tbd', 'images');
      INSERT INTO books (id, title, sort_order) VALUES (1, 'Book', 0);
      INSERT INTO chapters (id, book_id, title, sort_order) VALUES (1, 1, 'Chapter', 0);
      INSERT INTO notes (id, book_id, chapter_id, title, content, sort_order) VALUES (1, 1, 1, 'A', '', 0);
      INSERT INTO notes (id, book_id, chapter_id, title, content, sort_order) VALUES (2, 1, 1, 'B', '', 1);
      INSERT INTO notes (id, book_id, chapter_id, title, content, sort_order) VALUES (3, 1, 1, 'C', '', 2);
      INSERT INTO note_projects (note_id, project_id) VALUES (1, 1), (2, 1), (3, 1), (2, 2);
    `);
  }

  it('creates the table, keys, checks and indexes on a fresh install', () => {
    open();
    const columns = db.prepare('PRAGMA table_info(project_related_note_order)').all();
    expect(columns.map(({ name, type, notnull, pk }) => ({ name, type, notnull, pk }))).toEqual([
      { name: 'project_id', type: 'INTEGER', notnull: 1, pk: 1 },
      { name: 'note_id', type: 'INTEGER', notnull: 1, pk: 2 },
      { name: 'sort_order', type: 'INTEGER', notnull: 1, pk: 0 },
    ]);
    const fks = db.prepare('PRAGMA foreign_key_list(project_related_note_order)').all();
    expect(fks.map(({ table, from, to, on_delete: onDelete }) => ({ table, from, to, onDelete }))
      .sort((a, b) => a.table.localeCompare(b.table))).toEqual([
      { table: 'notes', from: 'note_id', to: 'id', onDelete: 'CASCADE' },
      { table: 'projects', from: 'project_id', to: 'id', onDelete: 'CASCADE' },
    ]);
    const indexes = db.prepare('PRAGMA index_list(project_related_note_order)').all()
      .map(({ name, unique }) => ({ name, unique })).filter(({ name }) => !name.startsWith('sqlite_'));
    expect(indexes.sort((a, b) => a.name.localeCompare(b.name))).toEqual([
      { name: 'project_related_note_order_note_id_idx', unique: 0 },
      { name: 'project_related_note_order_project_sort_idx', unique: 1 },
    ]);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('upgrades from 047 without touching existing data, idempotently, keeping hierarchy order', async () => {
    open({ before048: true });
    seed();
    const snapshot = () => ({
      projects: db.prepare('SELECT * FROM projects ORDER BY id').all(),
      notes: db.prepare('SELECT * FROM notes ORDER BY id').all(),
      chapters: db.prepare('SELECT * FROM chapters ORDER BY id').all(),
      links: db.prepare('SELECT * FROM note_projects ORDER BY note_id, project_id').all(),
    });
    const before = snapshot();

    db = migrateDatabase(db);
    db = migrateDatabase(db);

    expect(snapshot()).toEqual(before);
    expect(db.prepare('SELECT COUNT(*) AS n FROM schema_migrations WHERE filename = ?').get(MIGRATION).n).toBe(1);
    expect(db.prepare('SELECT COUNT(*) AS n FROM project_related_note_order').get().n).toBe(0);
    expect((await noteServiceOf(db).listRelatedNotesForProject(1)).notes.map((note) => note.id)).toEqual([1, 2, 3]);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('cascades Project and Note deletion and enforces its checks', () => {
    open();
    seed();
    db.exec(`INSERT INTO project_related_note_order (project_id, note_id, sort_order)
      VALUES (1, 3, 0), (1, 1, 1), (1, 2, 2), (2, 2, 0)`);

    expect(() => db.prepare('INSERT INTO project_related_note_order VALUES (2, 1, -1)').run()).toThrow(/CHECK/);
    expect(() => db.prepare("INSERT INTO project_related_note_order VALUES (2, 1, 1.5)").run()).toThrow(/CHECK/);
    expect(() => db.prepare('INSERT INTO project_related_note_order VALUES (2, 1, 0)').run()).toThrow(/UNIQUE/);
    expect(() => db.prepare('INSERT INTO project_related_note_order VALUES (9, 1, 5)').run()).toThrow(/FOREIGN KEY/);

    db.prepare('DELETE FROM notes WHERE id = 2').run();
    expect(db.prepare('SELECT project_id, note_id FROM project_related_note_order ORDER BY project_id, sort_order').all())
      .toEqual([{ project_id: 1, note_id: 3 }, { project_id: 1, note_id: 1 }]);
    db.prepare('DELETE FROM projects WHERE id = 1').run();
    expect(db.prepare('SELECT COUNT(*) AS n FROM project_related_note_order').get().n).toBe(0);
  });
});
