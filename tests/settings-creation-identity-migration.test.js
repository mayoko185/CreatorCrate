// ID-07.2b — migration 055 (tag_creation_operations and
// asset_category_default_creation_operations): the stable result identity of
// keyed Settings Tag and Default Asset category creations. Additive: an
// upgrade changes no existing Tag or category and adds no identity rows; rows
// are constrained, immutable and follow their entity, and the readers trust
// only the pairing.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import {
  createAssetCategoryDefaultCreationIdentityRecorder,
  createAssetCategoryDefaultCreationResultReader,
  createTagCreationIdentityRecorder,
  createTagCreationResultReader,
} from '../src/data/settings-creation-identity.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '055_add_settings_creation_operations.sql';
const OP = 'ab'.repeat(16);
const OP2 = 'cd'.repeat(16);

function copyBefore(dir) {
  fs.mkdirSync(dir, { recursive: true });
  for (const file of fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql') && f < MIGRATION)) {
    fs.copyFileSync(path.join(MIGRATIONS_DIR, file), path.join(dir, file));
  }
  return dir;
}

describe('migration 055 — Settings Tag and Default Asset category creation identity', () => {
  let tmpDir;
  let db;

  beforeEach(() => { tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-055-')); });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('is the latest migration and upgrades a populated database without changing existing rows', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    // ID-07.2c's disabled Project category identity (056) is the only later one.
    expect(files.slice(files.indexOf(MIGRATION) + 1)).toEqual(['056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    expect(files[files.indexOf(MIGRATION) - 1]).toBe('054_add_release_signature_creation_operations.sql');
    db = openDatabase(path.join(tmpDir, 'upgrade.db'));
    runMigrations(db, copyBefore(path.join(tmpDir, 'pre-055')));
    db.prepare("INSERT INTO tags (display_name, normalized_name) VALUES ('Kept', 'kept')").run();
    db.prepare("INSERT INTO asset_category_defaults (display_name, directory_slug, display_order) VALUES ('Kept', 'kept-slug', 99)").run();
    const before = {
      tags: db.prepare('SELECT * FROM tags ORDER BY id').all(),
      categories: db.prepare('SELECT * FROM asset_category_defaults ORDER BY id').all(),
    };
    runMigrations(db, MIGRATIONS_DIR);
    expect({
      tags: db.prepare('SELECT * FROM tags ORDER BY id').all(),
      categories: db.prepare('SELECT * FROM asset_category_defaults ORDER BY id').all(),
    }).toEqual(before);
    expect(db.prepare('SELECT COUNT(*) FROM tag_creation_operations').pluck().get()).toBe(0);
    expect(db.prepare('SELECT COUNT(*) FROM asset_category_default_creation_operations').pluck().get()).toBe(0);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([MIGRATION, '056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('constrains, freezes and cascades Tag identity rows; the reader trusts only the pairing', () => {
    db = openDatabase(path.join(tmpDir, 'clean.db'));
    runMigrations(db, MIGRATIONS_DIR);
    const insertTag = db.prepare('INSERT INTO tags (display_name, normalized_name) VALUES (?, ?) RETURNING id');
    const a = insertTag.get('A', 'a').id;
    const b = insertTag.get('B', 'b').id;
    const recorder = createTagCreationIdentityRecorder(db);
    const reader = createTagCreationResultReader(db);
    recorder.record(a, OP);
    expect(() => recorder.record(b, OP)).toThrow(/UNIQUE/);
    expect(() => recorder.record(a, OP2)).toThrow(/UNIQUE|PRIMARY/);
    expect(() => recorder.record(0, OP2)).toThrow(/invalid/);
    expect(() => recorder.record(b, 'XYZ')).toThrow(/invalid/);
    expect(() => recorder.record(9999, OP2)).toThrow(/FOREIGN KEY/);
    const insert = db.prepare('INSERT INTO tag_creation_operations (tag_id, operation_id) VALUES (?, ?)');
    expect(() => insert.run(b, 'A'.repeat(32))).toThrow(/CHECK/);
    expect(() => insert.run('x', OP2)).toThrow(/CHECK|datatype|mismatch/);
    expect(() => db.prepare('UPDATE tag_creation_operations SET operation_id = ? WHERE tag_id = ?').run(OP2, a)).toThrow(/immutable/);
    expect(reader.findCreatedTag(a, OP)).toEqual({ id: a, display_name: 'A' });
    expect(reader.findCreatedTag(a, OP2)).toBeUndefined();
    expect(reader.findCreatedTag(b, OP)).toBeUndefined();
    db.prepare('DELETE FROM tags WHERE id = ?').run(a);
    expect(db.prepare('SELECT COUNT(*) FROM tag_creation_operations').pluck().get()).toBe(0);
    expect(reader.findCreatedTag(a, OP)).toBeUndefined();
  });

  it('constrains, freezes and cascades category identity rows; the reader trusts only the pairing', () => {
    db = openDatabase(path.join(tmpDir, 'clean.db'));
    runMigrations(db, MIGRATIONS_DIR);
    const insertCategory = db.prepare(`
      INSERT INTO asset_category_defaults (display_name, directory_slug, display_order) VALUES (?, ?, 500) RETURNING id
    `);
    const a = insertCategory.get('A', 'id072b-a').id;
    const b = insertCategory.get('B', 'id072b-b').id;
    const recorder = createAssetCategoryDefaultCreationIdentityRecorder(db);
    const reader = createAssetCategoryDefaultCreationResultReader(db);
    recorder.record(a, OP);
    expect(() => recorder.record(b, OP)).toThrow(/UNIQUE/);
    expect(() => recorder.record(-1, OP2)).toThrow(/invalid/);
    expect(() => recorder.record(9999, OP2)).toThrow(/FOREIGN KEY/);
    expect(() => db.prepare('UPDATE asset_category_default_creation_operations SET category_id = ? WHERE category_id = ?').run(b, a))
      .toThrow(/immutable/);
    expect(reader.findCreatedCategory(a, OP)).toEqual({ id: a, display_name: 'A', directory_slug: 'id072b-a', enabled: 1 });
    expect(reader.findCreatedCategory(a, OP2)).toBeUndefined();
    db.prepare('DELETE FROM asset_category_defaults WHERE id = ?').run(a);
    expect(db.prepare('SELECT COUNT(*) FROM asset_category_default_creation_operations').pluck().get()).toBe(0);
  });
});
