// ID-06.1 — migration 051 (release_creation_operations): the stable result
// identity of keyed standard Release creation. Additive: an upgrade keeps
// every existing record and adds no identity row; the identity is
// constrained, immutable, and follows its Release on deletion.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import {
  createReleaseCreationIdentityRecorder, createReleaseCreationResultReader,
} from '../src/data/release-creation-identity.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '051_add_release_creation_operations.sql';
const OP = 'ab'.repeat(16);

function copyBefore(target) {
  fs.mkdirSync(target);
  for (const filename of fs.readdirSync(MIGRATIONS_DIR)) {
    if (filename.endsWith('.sql') && filename < MIGRATION) fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(target, filename));
  }
  return target;
}

describe('migration 051 — release creation identity', () => {
  let tmpDir;
  let db;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id061-migration-'));
  });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function seedReleases() {
    const project = Number(db.prepare(`INSERT INTO projects (title, slug, description, notes, status, patreon_url, project_type)
      VALUES ('P', 'p', '', '', 'tbd', NULL, 'images')`).run().lastInsertRowid);
    const ids = ['R1', 'R2'].map((title) => Number(db.prepare('INSERT INTO releases (project_id, title) VALUES (?, ?)').run(project, title).lastInsertRowid));
    return { project, ids };
  }

  it('is followed only by 052, 053 and 054 and upgrades a populated database without changing existing Releases', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    // ID-07.1a's Book (052), ID-07.1b's Chapter (053) and ID-07.2a's Release signature (054)
    // identity migrations are the only later ones.
    expect(files.slice(files.indexOf(MIGRATION) + 1)).toEqual(['052_add_book_creation_operations.sql', '053_add_chapter_creation_operations.sql', '054_add_release_signature_creation_operations.sql', '055_add_settings_creation_operations.sql', '056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    db = openMigratedDatabase(path.join(tmpDir, 'upgrade.db'), copyBefore(path.join(tmpDir, 'pre-051')));
    seedReleases();
    const before = db.prepare('SELECT * FROM releases ORDER BY id').all();
    const sequence = db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'releases'").pluck().get();
    db = migrateDatabase(db);
    expect(db.prepare('SELECT * FROM releases ORDER BY id').all()).toEqual(before);
    expect(db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'releases'").pluck().get()).toBe(sequence);
    expect(db.prepare('SELECT COUNT(*) FROM release_creation_operations').pluck().get()).toBe(0);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([MIGRATION, '052_add_book_creation_operations.sql', '053_add_chapter_creation_operations.sql', '054_add_release_signature_creation_operations.sql', '055_add_settings_creation_operations.sql', '056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('constrains, freezes and cascades identity rows; the reader trusts only the pairing', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const { project, ids: [first, second] } = seedReleases();
    const recorder = createReleaseCreationIdentityRecorder(db);
    const reader = createReleaseCreationResultReader(db);
    recorder.record(first, OP);
    expect(() => recorder.record(second, OP)).toThrow(/UNIQUE/);
    expect(() => recorder.record(second, 'XYZ')).toThrow(/invalid/);
    expect(() => db.prepare('INSERT INTO release_creation_operations (release_id, operation_id) VALUES (?, ?)').run(second, 'A'.repeat(32))).toThrow(/CHECK/);
    expect(() => db.prepare('INSERT INTO release_creation_operations (release_id, operation_id) VALUES (?, ?)').run(9999, 'cd'.repeat(16))).toThrow(/FOREIGN KEY/);
    expect(() => db.prepare('UPDATE release_creation_operations SET operation_id = ? WHERE release_id = ?').run('ef'.repeat(16), first)).toThrow(/immutable/);
    expect(reader.findCreatedRelease(first, OP)).toEqual({ id: first, project_id: project, title: 'R1' });
    expect(reader.findCreatedRelease(second, OP)).toBeUndefined();
    db.prepare('DELETE FROM releases WHERE id = ?').run(first);
    expect(db.prepare('SELECT COUNT(*) FROM release_creation_operations').pluck().get()).toBe(0);
    db.prepare("INSERT INTO releases (id, project_id, title) VALUES (?, ?, 'Reused')").run(first, project);
    expect(reader.findCreatedRelease(first, OP)).toBeUndefined();
  });
});
