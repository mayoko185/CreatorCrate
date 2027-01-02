import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));

function makePre011MigrationsDir(parentDir) {
  const legacyDir = path.join(parentDir, 'pre-011-migrations');
  fs.mkdirSync(legacyDir);
  for (const filename of [
    '001_initial.sql', '002_add_completed_status.sql', '003_remove_project_priority.sql',
    '004_add_primary_image_provenance.sql', '005_add_notes_table.sql',
    '006_add_note_associations.sql', '007_add_asset_picker_order_index.sql',
    '008_add_note_hierarchy.sql', '009_add_note_book_id.sql', '010_add_book_contents.sql',
  ]) {
    fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(legacyDir, filename));
  }
  return legacyDir;
}
describe('migration 012 (generated_variant)', () => {
  let migrationDb;
  let migrationDbPath;
  let tmpDir;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-variant-migration-'));
    migrationDbPath = path.join(tmpDir, 'migration-test.db');
  });

  afterEach(() => {
    if (migrationDb) closeDatabase(migrationDb);
    migrationDb = undefined;
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('adds generated_variant column on clean install', () => {
    migrationDb = openTestDatabase(migrationDbPath);
    const columns = migrationDb.prepare("SELECT name FROM pragma_table_info('assets')").pluck().all();
    expect(columns).toContain('generated_variant');
  });

  it('upgrades from 011 to 012 adding generated_variant', () => {
    const legacyDir = makePre011MigrationsDir(tmpDir);
    // Copy 011 too for the upgrade baseline
    fs.copyFileSync(
      path.join(MIGRATIONS_DIR, '011_add_watermark_asset_provenance.sql'),
      path.join(legacyDir, '011_add_watermark_asset_provenance.sql'),
    );

    migrationDb = openMigratedDatabase(migrationDbPath, legacyDir);

    const appliedBefore = migrationDb.prepare('SELECT filename FROM schema_migrations ORDER BY rowid').pluck().all();
    expect(appliedBefore).not.toContain('012_add_watermark_generated_variant.sql');
    expect(migrationDb.prepare("SELECT name FROM pragma_table_info('assets')").pluck().all()).not.toContain('generated_variant');

    closeDatabase(migrationDb);
    migrationDb = openMigratedDatabase(migrationDbPath);

    const appliedAfter = migrationDb.prepare('SELECT filename FROM schema_migrations ORDER BY rowid').pluck().all();
    expect(appliedAfter).toContain('012_add_watermark_generated_variant.sql');
    expect(migrationDb.prepare("SELECT name FROM pragma_table_info('assets')").pluck().all()).toContain('generated_variant');
  });

  it('keeps existing historical rows readable after upgrade', () => {
    const legacyDir = makePre011MigrationsDir(tmpDir);
    fs.copyFileSync(
      path.join(MIGRATIONS_DIR, '011_add_watermark_asset_provenance.sql'),
      path.join(legacyDir, '011_add_watermark_asset_provenance.sql'),
    );

    migrationDb = openMigratedDatabase(migrationDbPath, legacyDir);

    // Insert a historical row with watermark provenance (no generated_variant column yet)
    const projectId = migrationDb.prepare("INSERT INTO projects (title, slug, status) VALUES ('Hist', 'hist', 'tbd') RETURNING id").get().id;
    const historicalHash = 'a'.repeat(64);
    migrationDb.prepare(`
      INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension, mime_type, size_bytes, modified_at,
                          is_present, last_seen_at, generated_by, generated_source_asset_id, generated_source_relative_path,
                          generated_mode, generated_output_sha256)
      VALUES (?, 'Final/hist.png', NULL, '', 'hist.png', 'png', 'image/png', 100, '2026-01-01', 1, datetime('now'),
              'watermark', ?, 'Final/source.png', 'patreon', ?)
    `).run(projectId, projectId, historicalHash);

    closeDatabase(migrationDb);
    migrationDb = openMigratedDatabase(migrationDbPath);

    const row = migrationDb.prepare('SELECT * FROM assets WHERE relative_path = ?').get('Final/hist.png');
    expect(row).toBeTruthy();
    expect(row.generated_by).toBe('watermark');
    expect(row.generated_variant).toBeNull();
    expect(row.generated_output_sha256).toBe('a'.repeat(64));
  });
});
