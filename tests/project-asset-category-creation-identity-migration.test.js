// ID-07.2c — migration 056 (project_asset_category_creation_operations): the
// stable result identity of keyed disabled Project category creations.
// Additive: an upgrade changes no existing category and adds no identity
// rows; rows are constrained, immutable and follow their category, and the
// reader trusts only the pairing within the Project.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '056_add_project_asset_category_creation_operations.sql';
const OP = 'ab'.repeat(16);
const OP2 = 'cd'.repeat(16);

function copyBefore(dir) {
  fs.mkdirSync(dir, { recursive: true });
  for (const file of fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql') && f < MIGRATION)) {
    fs.copyFileSync(path.join(MIGRATIONS_DIR, file), path.join(dir, file));
  }
  return dir;
}

function insertProject(db, title) {
  return db.prepare("INSERT INTO projects (title, slug, status, project_type) VALUES (?, ?, 'tbd', 'images') RETURNING id")
    .get(title, title.toLowerCase()).id;
}

describe('migration 056 — disabled Project category creation identity', () => {
  let tmpDir;
  let db;

  beforeEach(() => { tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-056-')); });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('is followed only by 057–060 and upgrades a populated database without changing existing rows', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    // ID-07.2d's Project option identity (057) and ID-07.2e's processing
    // preset identity (058), ID-07.3's preset import batches (059) and
    // ID-11b.1's Social Preparation attempt identity (060) are the only later
    // migrations.
    expect(files.at(-5)).toBe(MIGRATION);
    expect(files.at(-4)).toBe('057_add_project_option_creation_operations.sql');
    expect(files.at(-3)).toBe('058_add_processing_preset_creation_operations.sql');
    expect(files.at(-2)).toBe('059_add_processing_preset_import_batches.sql');
    expect(files.at(-1)).toBe('060_add_social_prep_creation_operations.sql');
    expect(files.at(-6)).toBe('055_add_settings_creation_operations.sql');
    db = openMigratedDatabase(path.join(tmpDir, 'upgrade.db'), copyBefore(path.join(tmpDir, 'pre-056')));
    const projectId = insertProject(db, 'Kept');
    db.prepare(`INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
      VALUES (?, 'Kept', 'kept-slug', 0, 0)`).run(projectId);
    const before = db.prepare('SELECT * FROM project_asset_categories ORDER BY id').all();
    db = migrateDatabase(db);
    expect(db.prepare('SELECT * FROM project_asset_categories ORDER BY id').all()).toEqual(before);
    expect(db.prepare('SELECT COUNT(*) FROM project_asset_category_creation_operations').pluck().get()).toBe(0);
    expect(db.prepare('SELECT filename FROM schema_migrations ORDER BY filename DESC LIMIT 5').pluck().all())
      .toEqual(['060_add_social_prep_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '058_add_processing_preset_creation_operations.sql', '057_add_project_option_creation_operations.sql', MIGRATION]);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('constrains, freezes and cascades identity rows; the reader trusts only the pairing in its Project', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const projectId = insertProject(db, 'Host');
    const otherProjectId = insertProject(db, 'Other');
    const insertCategory = db.prepare(`INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
      VALUES (?, ?, ?, 90, 0) RETURNING id`);
    const a = insertCategory.get(projectId, 'A', 'id072c-a').id;
    const b = insertCategory.get(projectId, 'B', 'id072c-b').id;
    const insertPair = db.prepare('INSERT INTO project_asset_category_creation_operations (category_id, operation_id) VALUES (?, ?)');
    const recorder = { record: (...values) => insertPair.run(...values) };
    // As Core resolves a result (persistence/category/ledger.rs).
    const paired = db.prepare(`SELECT c.id, c.project_id, c.display_name, c.directory_slug, c.enabled FROM project_asset_categories c JOIN project_asset_category_creation_operations o ON o.category_id = c.id
      WHERE c.id = ? AND c.project_id = ? AND o.operation_id = ?`);
    const reader = { findCreatedCategory: (...values) => paired.get(...values) };
    recorder.record(a, OP);
    expect(() => recorder.record(b, OP)).toThrow(/UNIQUE/);
    expect(() => recorder.record(a, OP2)).toThrow(/UNIQUE|PRIMARY/);
    expect(() => recorder.record(0, OP2)).toThrow(/constraint|cannot be bound/i);
    expect(() => recorder.record(b, 'XYZ')).toThrow(/constraint|cannot be bound/i);
    expect(() => recorder.record(999999, OP2)).toThrow(/FOREIGN KEY/);
    const insert = db.prepare('INSERT INTO project_asset_category_creation_operations (category_id, operation_id) VALUES (?, ?)');
    expect(() => insert.run(b, 'A'.repeat(32))).toThrow(/CHECK/);
    expect(() => insert.run('x', OP2)).toThrow(/CHECK|datatype|mismatch/);
    expect(() => db.prepare('UPDATE project_asset_category_creation_operations SET operation_id = ? WHERE category_id = ?').run(OP2, a))
      .toThrow(/immutable/);
    expect(reader.findCreatedCategory(a, projectId, OP)).toEqual({
      id: a, project_id: projectId, display_name: 'A', directory_slug: 'id072c-a', enabled: 0,
    });
    expect(reader.findCreatedCategory(a, projectId, OP2)).toBeUndefined();
    expect(reader.findCreatedCategory(b, projectId, OP)).toBeUndefined();
    expect(reader.findCreatedCategory(a, otherProjectId, OP)).toBeUndefined();
    db.prepare('DELETE FROM project_asset_categories WHERE id = ?').run(a);
    expect(db.prepare('SELECT COUNT(*) FROM project_asset_category_creation_operations').pluck().get()).toBe(0);
    expect(reader.findCreatedCategory(a, projectId, OP)).toBeUndefined();
    // Deleting the Project cascades through its categories.
    recorder.record(b, OP2);
    db.prepare('DELETE FROM projects WHERE id = ?').run(projectId);
    expect(db.prepare('SELECT COUNT(*) FROM project_asset_category_creation_operations').pluck().get()).toBe(0);
  });
});
