import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { closeDatabase, openDatabase } from '../src/db.js';
import { applyMigrations, migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const insert = (db, { id, storageKey, namespace, mimeType, sizeBytes, width, height, sha256 }) => db.prepare(`INSERT INTO managed_assets
  (id, storage_key, namespace, mime_type, size_bytes, width, height, sha256) VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING *`)
  .get(id, storageKey, namespace, mimeType, sizeBytes, width, height, sha256);
const find = (db, id) => db.prepare('SELECT * FROM managed_assets WHERE id = ?').get(id);
const isReferenced = (db, id) => db.prepare('SELECT 1 FROM book_primary_images WHERE managed_asset_id = ?').get(id) !== undefined;

const migrations = fileURLToPath(new URL('../migrations', import.meta.url));
const migration = '029_add_managed_assets.sql';
const record = (overrides = {}) => ({
  id: randomUUID(), storageKey: `book-covers/${randomUUID()}/source.png`,
  namespace: 'book-covers', mimeType: 'image/png', sizeBytes: 123,
  width: 10, height: 20, sha256: 'a'.repeat(64), ...overrides,
});

describe('managed assets foundation', () => {
  let db;
  let tmp;
  beforeEach(() => { db = openTestDatabase(); });
  afterEach(() => {
    closeDatabase(db);
    if (tmp) fs.rmSync(tmp, { recursive: true, force: true });
    tmp = undefined;
  });

  function legacyDatabase() {
    tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-managed-assets-'));
    closeDatabase(db);
    for (const file of fs.readdirSync(migrations)) {
      if (file.endsWith('.sql') && file < migration) {
        fs.copyFileSync(path.join(migrations, file), path.join(tmp, file));
      }
    }
    db = openMigratedDatabase(path.join(tmp, 'existing.db'), tmp);
    db.exec(`
      INSERT INTO books (id, title, sort_order) VALUES (1, 'One', 0), (2, 'Two', 1), (3, 'Three', 2);
      INSERT INTO projects (id, title, slug, status) VALUES (1, 'Existing', 'existing', 'ready');
      INSERT INTO assets (id, project_id, relative_path, filename)
        VALUES (1, 1, 'cover.png', 'cover.png'), (2, 1, 'other.png', 'other.png');
      INSERT INTO book_primary_images (book_id, asset_id) VALUES (1, 1), (2, 1), (3, 2);
    `);
  }

  it('upgrades all existing covers unchanged, preserves indexes and legacy repository operations', () => {
    legacyDatabase();
    const covers = db.prepare('SELECT * FROM book_primary_images ORDER BY book_id').all();
    const assets = db.prepare('SELECT * FROM assets ORDER BY id').all();
    const books = db.prepare('SELECT * FROM books ORDER BY id').all();
    closeDatabase(db);
    db = openMigratedDatabase(path.join(tmp, 'existing.db'));
    expect(db.prepare('SELECT * FROM book_primary_images ORDER BY book_id').all())
      .toEqual(covers.map((row) => ({ ...row, managed_asset_id: null })));
    expect(db.prepare('SELECT * FROM assets ORDER BY id').all()).toEqual(assets);
    expect(db.prepare('SELECT * FROM books ORDER BY id').all()).toEqual(books);
    expect(db.prepare('SELECT * FROM managed_assets').all()).toEqual([]);
    expect(db.pragma('index_list(book_primary_images)').map((row) => row.name))
      .toEqual(expect.arrayContaining(['idx_book_primary_images_asset_id', 'idx_book_primary_images_managed_asset_id']));
    expect(db.prepare('UPDATE book_primary_images SET asset_id = 2 WHERE book_id = 1 RETURNING *').get())
      .toEqual({ book_id: 1, asset_id: 2, managed_asset_id: null });
    expect(db.prepare('DELETE FROM book_primary_images WHERE book_id = 1 AND asset_id = 2').run().changes).toBe(1);
    db.exec('DELETE FROM assets WHERE id = 1; DELETE FROM books WHERE id = 3;');
    expect(db.prepare('SELECT * FROM book_primary_images').all()).toEqual([]);
    db = migrateDatabase(db);
    expect(db.prepare('SELECT count(*) FROM schema_migrations WHERE filename = ?').pluck().get(migration)).toBe(1);
    expect(db.pragma('foreign_key_check')).toEqual([]);
    expect(db.pragma('foreign_keys', { simple: true })).toBe(1);
  });

  it('rolls back the rebuild when existing references violate FK integrity', () => {
    legacyDatabase();
    db.pragma('foreign_keys = OFF');
    db.exec('UPDATE book_primary_images SET asset_id = 999 WHERE book_id = 1');
    db.pragma('foreign_keys = ON');
    const databasePath = db.name;
    closeDatabase(db);
    expect(() => applyMigrations(databasePath, migrations)).toThrow(/029_add_managed_assets/);
    db = openDatabase(databasePath);
    expect(db.pragma('table_info(book_primary_images)').map((row) => row.name)).toEqual(['book_id', 'asset_id']);
    expect(db.prepare('SELECT count(*) FROM schema_migrations WHERE filename = ?').pluck().get(migration)).toBe(0);
    expect(db.pragma('foreign_keys', { simple: true })).toBe(1);
  });

  it('enforces exactly one source and FKs while retaining unreferenced managed originals', () => {
    legacyDatabase();
    db = migrateDatabase(db);
    const managed = insert(db, record());
    const update = db.prepare('UPDATE book_primary_images SET asset_id = ?, managed_asset_id = ? WHERE book_id = 1');
    expect(() => update.run(null, null)).toThrow(/CHECK/);
    expect(() => update.run(1, managed.id)).toThrow(/CHECK/);
    expect(() => update.run(null, 'missing')).toThrow(/FOREIGN KEY/);
    expect(() => update.run(999, null)).toThrow(/FOREIGN KEY/);
    expect(() => db.prepare('INSERT INTO book_primary_images (book_id, managed_asset_id) VALUES (999, ?)').run(managed.id)).toThrow(/FOREIGN KEY/);
    update.run(null, managed.id);
    expect(isReferenced(db, managed.id)).toBe(true);
    expect(() => db.prepare('DELETE FROM managed_assets WHERE id = ?').run(managed.id)).toThrow(/FOREIGN KEY/);
    expect(() => db.prepare('INSERT INTO book_primary_images (book_id, asset_id) VALUES (1, 1)').run()).toThrow(/UNIQUE/);
    db.exec('DELETE FROM books WHERE id = 1');
    expect(isReferenced(db, managed.id)).toBe(false);
    expect(find(db, managed.id)).toEqual(managed);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('records an image without any Project, each under its own identity and key', () => {
    const input = record();
    const saved = insert(db, input);
    expect(saved).toEqual({ id: input.id, storage_key: input.storageKey, namespace: input.namespace,
      mime_type: input.mimeType, size_bytes: input.sizeBytes, width: 10, height: 20,
      sha256: input.sha256, created_at: expect.any(String) });
    expect(isReferenced(db, input.id)).toBe(false);
    expect(db.pragma('foreign_key_list(managed_assets)')).toEqual([]);
    expect(db.pragma('table_info(managed_assets)').map((row) => row.name)).not.toContain('project_id');
    expect(() => insert(db, record({ id: input.id }))).toThrow(/UNIQUE/);
    expect(() => insert(db, record({ storageKey: input.storageKey }))).toThrow(/UNIQUE/);
    // Equal content hashes do not imply equal identities or storage keys.
    expect(insert(db, record()).sha256).toBe(input.sha256);
  });
});
