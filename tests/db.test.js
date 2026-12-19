import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import Database from 'better-sqlite3';
import {
  openDatabase, runMigrations, assertMigrationsApplied, closeDatabase, DatabaseError, registerSqlFunctions,
} from '../src/db.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));

describe('database and migrations', () => {
  let tmpDir;
  let dbPath;
  let db;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-db-'));
    dbPath = path.join(tmpDir, 'test.db');
    db = null;
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('opens a database at the configured path', () => {
    db = openDatabase(dbPath);
    expect(db).toBeInstanceOf(Database);
    expect(fs.existsSync(dbPath)).toBe(true);
  });

  it('creates the migration bookkeeping table', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const row = db
      .prepare('SELECT name FROM sqlite_master WHERE type = ? AND name = ?')
      .get('table', 'schema_migrations');
    expect(row).toBeTruthy();
  });

  it('applies migrations successfully', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const row = db
      .prepare('SELECT name FROM sqlite_master WHERE type = ? AND name = ?')
      .get('table', 'app_meta');
    expect(row).toBeTruthy();
  });

  it('creates intended project indexes without a duplicate slug index', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const indexes = db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'projects'")
      .pluck()
      .all();

    expect(indexes).toContain('idx_projects_archived_updated');
    expect(indexes).toContain('idx_projects_status_archived');
    expect(indexes).toContain('idx_projects_title');
    expect(indexes).toContain('idx_projects_description');
    expect(indexes).toContain('idx_projects_notes');
    expect(indexes).not.toContain('idx_projects_slug');
    expect(indexes.some((name) => name.startsWith('sqlite_autoindex_projects_'))).toBe(true);
  });

  it('creates the project_dir column in the baseline schema', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const columns = db
      .prepare("SELECT name FROM pragma_table_info('projects')")
      .pluck()
      .all();
    expect(columns).toContain('project_dir');
  });

  it('adds idx_projects_project_dir index', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const indexes = db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'projects'")
      .pluck()
      .all();
    expect(indexes).toContain('idx_projects_project_dir');
  });

  it('records every migration in order and is idempotent across repeated runs', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    runMigrations(db, MIGRATIONS_DIR);
    const applied = db.prepare('SELECT filename FROM schema_migrations ORDER BY rowid').pluck().all();
    expect(applied).toEqual([
      '001_initial.sql',
      '002_add_completed_status.sql',
      '003_remove_project_priority.sql',
      '004_add_primary_image_provenance.sql',
      '005_add_notes_table.sql',
      '006_add_note_associations.sql',
      '007_add_asset_picker_order_index.sql',
      '008_add_note_hierarchy.sql',
      '009_add_note_book_id.sql',
      '010_add_book_contents.sql',
      '011_add_watermark_asset_provenance.sql',
      '012_add_watermark_generated_variant.sql',
      '013_add_generated_artifacts.sql',
        '014_add_managed_watermarks.sql',
        '015_add_watermark_scale_maps.sql',
         '016_add_processing_presets.sql',
         '017_add_project_watermarks.sql',
         '018_add_project_watermark_asset_provenance.sql',
         '019_add_global_watermark_sources.sql',
         '020_retire_project_watermarks.sql',
         '021_clear_processing_preset_scale_map_bindings.sql',
          '022_add_project_type.sql',
          '023_drop_generated_watermark_asset_id.sql',
          '024_add_project_page_defaults.sql',
          '025_add_book_primary_images.sql',
          '026_add_application_logs.sql',
          '027_add_social_preparation.sql',
          '028_remove_release_asset_source_role.sql',
       ]);
  });

  it('creates the complete fresh-install table set with foreign keys enabled', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);

    const tables = db.prepare(`
      SELECT name
      FROM sqlite_master
      WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
      ORDER BY name
    `).pluck().all();

    expect(tables).toEqual([
      'app_meta',
      'application_logs',
      'asset_category_defaults',
      'asset_tags',
       'assets',
       'book_contents',
       'book_primary_images',
      'books',
      'chapters',
      'generated_artifacts',
      'note_assets',
      'note_projects',
       'notes',
       'processing_presets',
       'project_asset_browser_preferences',
       'project_asset_categories',
       'project_page_defaults',
      'project_primary_images',
      'project_tags',
      'projects',
      'release_assets',
       'release_social_platforms',
       'releases',
       'schema_migrations',
       'sessions',
       'social_prep_session_assets',
       'social_prep_sessions',
      'tags',
       'watermark_scale_maps',
       'watermarks',
    ]);
    expect(db.pragma('foreign_keys', { simple: true })).toBe(1);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('creates managed Watermark scale maps without changing existing provenance tables', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const columns = db.prepare("SELECT name FROM pragma_table_info('watermark_scale_maps')").pluck().all();
    expect(columns).toEqual(['id', 'display_name', 'definition_json', 'created_at', 'updated_at', 'system_key']);
    expect(() => db.prepare(`
      INSERT INTO watermark_scale_maps (display_name, definition_json) VALUES ('Same', '{}'), ('same', '{}')
    `).run()).toThrow(/UNIQUE constraint failed/i);
    expect(db.prepare("SELECT name FROM pragma_table_info('assets')").pluck().all()).not.toContain('generated_scale_map_id');
  });

  it('upgrades a 014 database to 015 without changing existing Watermark provenance', () => {
    const legacyMigrationsDir = path.join(tmpDir, 'migrations-through-014');
    fs.mkdirSync(legacyMigrationsDir);
    for (const filename of fs.readdirSync(MIGRATIONS_DIR).filter((name) => name <= '014_add_managed_watermarks.sql')) {
      fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(legacyMigrationsDir, filename));
    }
    db = openDatabase(dbPath);
    runMigrations(db, legacyMigrationsDir);
    const watermarkId = Number(db.prepare(`
      INSERT INTO watermarks (display_name, storage_key, sha256, width, height)
      VALUES ('Existing', 'wm-00000000-0000-0000-0000-000000000000.png', ?, 1, 1)
    `).run('a'.repeat(64)).lastInsertRowid);

    runMigrations(db, MIGRATIONS_DIR);

    expect(db.prepare('SELECT id, display_name FROM watermarks WHERE id = ?').get(watermarkId))
      .toEqual({ id: watermarkId, display_name: 'Existing' });
    expect(db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'watermark_scale_maps'").get())
      .toBeTruthy();
    expect(db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'processing_presets'").get())
      .toBeTruthy();
  });

  it('upgrades a 015 database to 016 while retaining scale maps and enforcing preset resource FKs', () => {
    const legacyMigrationsDir = path.join(tmpDir, 'migrations-through-015');
    fs.mkdirSync(legacyMigrationsDir);
    for (const filename of fs.readdirSync(MIGRATIONS_DIR).filter((name) => name <= '015_add_watermark_scale_maps.sql')) {
      fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(legacyMigrationsDir, filename));
    }
    db = openDatabase(dbPath);
    runMigrations(db, legacyMigrationsDir);
    const scaleMapId = Number(db.prepare(`
      INSERT INTO watermark_scale_maps (display_name, definition_json) VALUES ('Existing map', '{}')
    `).run().lastInsertRowid);

    runMigrations(db, MIGRATIONS_DIR);

    expect(db.prepare('SELECT id, system_key FROM watermark_scale_maps WHERE id = ?').get(scaleMapId))
      .toEqual({ id: scaleMapId, system_key: null });
    expect(db.prepare("SELECT name FROM pragma_table_info('processing_presets')").pluck().all())
      .toEqual(['id', 'operation_type', 'display_name', 'system_key', 'config_version', 'config_json', 'watermark_id', 'scale_map_id', 'created_at', 'updated_at']);
    expect(() => db.prepare(`
      INSERT INTO processing_presets (operation_type, display_name, config_json, scale_map_id)
      VALUES ('watermark', 'Bound map', '{}', ?)
    `).run(scaleMapId)).not.toThrow();
    expect(() => db.prepare('DELETE FROM watermark_scale_maps WHERE id = ?').run(scaleMapId))
      .toThrow(/FOREIGN KEY constraint failed/i);
  });


  it('upgrades a 020 database by clearing preset bindings while preserving all scale-map rows', () => {
    const legacyMigrationsDir = path.join(tmpDir, 'migrations-through-020');
    fs.mkdirSync(legacyMigrationsDir);
    for (const filename of fs.readdirSync(MIGRATIONS_DIR).filter((name) => name <= '020_retire_project_watermarks.sql')) {
      fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(legacyMigrationsDir, filename));
    }
    db = openDatabase(dbPath);
    runMigrations(db, legacyMigrationsDir);
    const canonicalId = Number(db.prepare(`
      INSERT INTO watermark_scale_maps (display_name, system_key, definition_json)
      VALUES ('Reference', 'reference-watermark-scale-map', '{}')
    `).run().lastInsertRowid);
    const historicalId = Number(db.prepare(`
      INSERT INTO watermark_scale_maps (display_name, definition_json)
      VALUES ('Historical', '{}')
    `).run().lastInsertRowid);
    db.prepare(`
      INSERT INTO processing_presets (operation_type, display_name, config_json, scale_map_id)
      VALUES ('watermark', 'Legacy binding', '{}', ?)
    `).run(historicalId);

    runMigrations(db, MIGRATIONS_DIR);

    expect(db.prepare('SELECT scale_map_id FROM processing_presets WHERE display_name = ?').get('Legacy binding'))
      .toEqual({ scale_map_id: null });
    expect(db.prepare('SELECT id, system_key FROM watermark_scale_maps ORDER BY id').all())
      .toEqual([{ id: canonicalId, system_key: 'reference-watermark-scale-map' }, { id: historicalId, system_key: null }]);
  });

  it('rejects published as a project status', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);

    expect(() => db.prepare(`
      INSERT INTO projects (title, slug, status)
      VALUES ('Published Project', 'published-project', 'published')
    `).run()).toThrow(/CHECK constraint failed/i);
  });

  it('closes cleanly', () => {
    db = openDatabase(dbPath);
    expect(() => closeDatabase(db)).not.toThrow();
  });

  // ─── Phase 4: asset migration tests ──────────────────────────────

  it('creates the assets table from the baseline schema', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const row = db
      .prepare("SELECT name FROM sqlite_master WHERE type = ? AND name = ?")
      .get('table', 'assets');
    expect(row).toBeTruthy();
  });

  it('assets table has foreign key to projects', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    // Verify foreign key exists by checking table DDL
    const ddl = db
      .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'assets'")
      .pluck()
      .get();
    expect(ddl).toMatch(/FOREIGN KEY\s*\(project_id\)\s*REFERENCES\s*projects\(id\)/i);
  });

  it('assets table has expected indexes', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const indexes = db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'assets'")
      .pluck()
      .all();

    expect(indexes).toContain('idx_assets_project_id');
    expect(indexes).toContain('idx_assets_extension');
    expect(indexes).toContain('idx_assets_filename');
    expect(indexes).toContain('idx_assets_modified_at');
    expect(indexes).toContain('idx_assets_project_path');
    expect(indexes).toContain('idx_assets_picker_project_filename');
  });

  it('assets table has expected columns', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const columns = db
      .prepare("SELECT name FROM pragma_table_info('assets')")
      .pluck()
      .all();

    expect(columns).toContain('id');
    expect(columns).toContain('project_id');
    expect(columns).toContain('relative_path');
    expect(columns).toContain('filename');
    expect(columns).toContain('extension');
    expect(columns).toContain('mime_type');
    expect(columns).toContain('size_bytes');
    expect(columns).toContain('modified_at');
    expect(columns).toContain('created_at');
    expect(columns).toContain('updated_at');
  });

  // ─── Phase 5B: release migration tests ──────────────────────────────

  it('creates the releases table from the baseline schema', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const row = db
      .prepare("SELECT name FROM sqlite_master WHERE type = ? AND name = ?")
      .get('table', 'releases');
    expect(row).toBeTruthy();
  });

  it('releases table has foreign key to projects', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const ddl = db
      .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'releases'")
      .pluck()
      .get();
    expect(ddl).toMatch(/FOREIGN KEY\s*\(project_id\)\s*REFERENCES\s*projects\(id\)/i);
  });

  it('releases table has expected indexes', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const indexes = db
      .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'index' AND tbl_name = 'releases'")
      .all();

    expect(indexes.map((index) => index.name)).toContain('idx_releases_project_id');
    expect(indexes.map((index) => index.name)).toContain('idx_releases_planned_date');
    expect(indexes.map((index) => index.name)).toContain('idx_releases_overdue');
    expect(indexes.map((index) => index.name)).toContain('idx_releases_archived');
    expect(indexes.map((index) => index.name)).not.toContain('idx_releases_status');

    const plannedDate = indexes.find((index) => index.name === 'idx_releases_planned_date');
    expect(plannedDate.sql).toMatch(/WHERE archived_at IS NULL AND published_date IS NULL/i);

    const overdue = indexes.find((index) => index.name === 'idx_releases_overdue');
    expect(overdue.sql).toMatch(
      /WHERE archived_at IS NULL AND published_date IS NULL AND planned_date IS NOT NULL/i
    );
  });

  it('releases table has expected columns', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const columns = db
      .prepare("SELECT name FROM pragma_table_info('releases')")
      .pluck()
      .all();

    expect(columns).toContain('id');
    expect(columns).toContain('project_id');
    expect(columns).toContain('title');
    expect(columns).toContain('description');
    expect(columns).toContain('notes');
    expect(columns).not.toContain('status');
    expect(columns).toContain('planned_date');
    expect(columns).toContain('planned_time');
    expect(columns).toContain('published_date');
    expect(columns).toContain('patreon_url');
    expect(columns).toContain('created_at');
    expect(columns).toContain('updated_at');
    expect(columns).toContain('archived_at');
  });

  it('releases table has no obsolete status check constraint', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const ddl = db
      .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'releases'")
      .pluck()
      .get();
    expect(ddl).not.toMatch(/\bstatus\b/i);
  });

  it('creates releases without an obsolete status column in fresh databases', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);

    const projectId = db.prepare(`
      INSERT INTO projects (title, slug, status)
      VALUES ('Status Project', 'status-project', 'tbd')
    `).run().lastInsertRowid;

    const release = db.prepare(`
      INSERT INTO releases (project_id, title, notes)
      VALUES (?, 'Default Release', 'Release notes')
    `).run(projectId);

    expect(db.prepare('SELECT id, title, notes FROM releases WHERE id = ?').get(release.lastInsertRowid))
      .toMatchObject({ title: 'Default Release', notes: 'Release notes' });
    expect(db.prepare('SELECT name FROM pragma_table_info(\'releases\')').pluck().all()).not.toContain('status');
  });

  // ─── Phase 5C: release_assets migration tests ──────────────────────────

  it('creates the release_assets table from the baseline schema', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const row = db
      .prepare("SELECT name FROM sqlite_master WHERE type = ? AND name = ?")
      .get('table', 'release_assets');
    expect(row).toBeTruthy();
  });

  it('release_assets has composite primary key on (release_id, asset_id)', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const pk = db
      .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'release_assets'")
      .pluck()
      .get();
    expect(pk).toMatch(/PRIMARY\s+KEY\s*\(\s*release_id\s*,\s*asset_id\s*\)/i);
  });

  it('release_assets has foreign key to releases with cascade delete', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const ddl = db
      .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'release_assets'")
      .pluck()
      .get();
    expect(ddl).toMatch(/FOREIGN\s+KEY\s*\(\s*release_id\s*\)\s*REFERENCES\s+releases\s*\(\s*id\s*\)\s+ON\s+DELETE\s+CASCADE/i);
  });

  it('release_assets has foreign key to assets with cascade delete', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const ddl = db
      .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'release_assets'")
      .pluck()
      .get();
    expect(ddl).toMatch(/FOREIGN\s+KEY\s*\(\s*asset_id\s*\)\s*REFERENCES\s+assets\s*\(\s*id\s*\)\s+ON\s+DELETE\s+CASCADE/i);
  });

  it('release_assets has role check constraint', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const ddl = db
      .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'release_assets'")
      .pluck()
      .get();
    expect(ddl).toMatch(/CHECK\s*\(\s*role\s+IN\s*\(\s*'primary'\s*,\s*'preview'\s*,\s*'attachment'\s*\)\s*\)/i);
  });

  it('release_assets has sort_order check constraint (non-negative)', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const ddl = db
      .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'release_assets'")
      .pluck()
      .get();
    expect(ddl).toMatch(/CHECK\s*\(\s*sort_order\s*>=\s*0\s*\)/i);
  });

  it('release_assets has expected indexes', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const indexes = db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'release_assets'")
      .pluck()
      .all();

    expect(indexes).toContain('idx_release_assets_asset_id');
    expect(indexes).toContain('idx_release_assets_release_sort');
  });

  it('release_assets has expected columns', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const columns = db
      .prepare("SELECT name FROM pragma_table_info('release_assets')")
      .pluck()
      .all();

    expect(columns).toContain('release_id');
    expect(columns).toContain('asset_id');
    expect(columns).toContain('role');
    expect(columns).toContain('sort_order');
    expect(columns).toContain('created_at');
  });

  it('release_assets cascades delete when release is deleted', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);

    // Create project
    const projectId = db.prepare(`
      INSERT INTO projects (title, slug, description, notes, status, patreon_url)
      VALUES (?, ?, ?, ?, ?, ?)
    `).run('Test Project', 'test-project', '', '', 'tbd', null).lastInsertRowid;

    // Create release
    const releaseId = db.prepare(`
      INSERT INTO releases (project_id, title, description, notes, planned_date, patreon_url)
      VALUES (?, ?, ?, ?, ?, ?)
    `).run(projectId, 'R1', '', '', null, null).lastInsertRowid;

    // Create asset
    const assetId = db.prepare(`
      INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present, last_seen_at)
      VALUES (?, ?, ?, ?, ?, ?, ?, 1, datetime('now'))
    `).run(projectId, 'file.txt', 'file.txt', 'txt', 'text/plain', 100, '2025-01-01').lastInsertRowid;

    // Insert release asset
    db.prepare('INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?, ?, ?, ?)')
      .run(releaseId, assetId, 'attachment', 0);

    expect(db.prepare('SELECT COUNT(*) AS c FROM release_assets WHERE release_id = ?').get(releaseId).c).toBe(1);

    // Delete release and verify cascade
    db.prepare('DELETE FROM releases WHERE id = ?').run(releaseId);
    expect(db.prepare('SELECT COUNT(*) AS c FROM release_assets WHERE release_id = ?').get(releaseId).c).toBe(0);
  });

  it('release_assets cascades delete when asset is deleted', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);

    const projectId = db.prepare(`
      INSERT INTO projects (title, slug, description, notes, status, patreon_url)
      VALUES (?, ?, ?, ?, ?, ?)
    `).run('Test Project', 'test-project', '', '', 'tbd', null).lastInsertRowid;

    const releaseId = db.prepare(`
      INSERT INTO releases (project_id, title, description, notes, planned_date, patreon_url)
      VALUES (?, ?, ?, ?, ?, ?)
    `).run(projectId, 'R1', '', '', null, null).lastInsertRowid;

    const assetId = db.prepare(`
      INSERT INTO assets (project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present, last_seen_at)
      VALUES (?, ?, ?, ?, ?, ?, ?, 1, datetime('now'))
    `).run(projectId, 'file.txt', 'file.txt', 'txt', 'text/plain', 100, '2025-01-01').lastInsertRowid;

    db.prepare('INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?, ?, ?, ?)')
      .run(releaseId, assetId, 'attachment', 0);

    expect(db.prepare('SELECT COUNT(*) AS c FROM release_assets WHERE asset_id = ?').get(assetId).c).toBe(1);

    // Delete asset and verify cascade
    db.prepare('DELETE FROM assets WHERE id = ?').run(assetId);
    expect(db.prepare('SELECT COUNT(*) AS c FROM release_assets WHERE asset_id = ?').get(assetId).c).toBe(0);
  });

  // ─── Phase 1: asset category migration tests ────────────────────────

  it('creates the asset category tables from the baseline schema', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const tables = db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name IN (?, ?)")
      .all('asset_category_defaults', 'project_asset_categories')
      .map((row) => row.name);
    expect(tables).toContain('asset_category_defaults');
    expect(tables).toContain('project_asset_categories');
  });

  it('seeds the five required defaults, enabled, in exact order', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const rows = db
      .prepare('SELECT display_name, directory_slug, display_order, enabled FROM asset_category_defaults ORDER BY display_order ASC, id ASC')
      .all();

    expect(rows).toEqual([
      { display_name: 'Final', directory_slug: 'final', display_order: 0, enabled: 1 },
      { display_name: 'WIP', directory_slug: 'wip', display_order: 1, enabled: 1 },
      { display_name: 'KRZ', directory_slug: 'krz', display_order: 2, enabled: 1 },
      { display_name: 'WM', directory_slug: 'wm', display_order: 3, enabled: 1 },
      { display_name: 'WM-LQ', directory_slug: 'wm-lq', display_order: 4, enabled: 1 },
    ]);
  });

  it('does not seed obsolete defaults or nested export paths', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const slugs = db
      .prepare('SELECT directory_slug FROM asset_category_defaults')
      .pluck()
      .all();

    for (const obsolete of ['raw', 'promo', 'source', 'exports', 'extras', 'references', 'thumbnails', 'exports/full', 'exports/web']) {
      expect(slugs).not.toContain(obsolete);
    }
    expect(slugs).toHaveLength(5);
  });

  it('project_asset_categories references the owning project correctly', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);

    const ddl = db
      .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'project_asset_categories'")
      .pluck()
      .get();
    expect(ddl).toMatch(/FOREIGN KEY\s*\(project_id\)\s*REFERENCES\s*projects\(id\)/i);

    const projectId = db.prepare(`
      INSERT INTO projects (title, slug, description, notes, status, patreon_url)
      VALUES (?, ?, ?, ?, ?, ?)
    `).run('Test Project', 'test-project', '', '', 'tbd', null).lastInsertRowid;

    const categoryId = db.prepare(`
      INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
      VALUES (?, ?, ?, ?, ?)
    `).run(projectId, 'Source', 'source', 0, 1).lastInsertRowid;

    const row = db.prepare('SELECT project_id FROM project_asset_categories WHERE id = ?').get(categoryId);
    expect(row.project_id).toBe(projectId);
  });

  it('project_asset_categories has no live relationship to asset_category_defaults', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    const columns = db
      .prepare("SELECT name FROM pragma_table_info('project_asset_categories')")
      .pluck()
      .all();
    expect(columns).not.toContain('default_category_id');
  });

  it('produces the expected final assets table schema in the baseline', () => {
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);

    const columns = db
      .prepare("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info('assets')")
      .all();

    expect(columns).toEqual([
      { name: 'id', type: 'INTEGER', notnull: 0, dflt_value: null, pk: 1 },
      { name: 'project_id', type: 'INTEGER', notnull: 1, dflt_value: null, pk: 0 },
      { name: 'category_id', type: 'INTEGER', notnull: 0, dflt_value: null, pk: 0 },
      { name: 'relative_path', type: 'TEXT', notnull: 1, dflt_value: null, pk: 0 },
      { name: 'nested_path', type: 'TEXT', notnull: 1, dflt_value: "''", pk: 0 },
      { name: 'filename', type: 'TEXT', notnull: 1, dflt_value: null, pk: 0 },
      { name: 'extension', type: 'TEXT', notnull: 1, dflt_value: "''", pk: 0 },
      { name: 'mime_type', type: 'TEXT', notnull: 1, dflt_value: "'application/octet-stream'", pk: 0 },
      { name: 'size_bytes', type: 'INTEGER', notnull: 1, dflt_value: '0', pk: 0 },
      { name: 'modified_at', type: 'TEXT', notnull: 0, dflt_value: null, pk: 0 },
      { name: 'created_at', type: 'TEXT', notnull: 1, dflt_value: "datetime('now')", pk: 0 },
      { name: 'updated_at', type: 'TEXT', notnull: 1, dflt_value: "datetime('now')", pk: 0 },
      { name: 'is_present', type: 'INTEGER', notnull: 1, dflt_value: '1', pk: 0 },
      { name: 'last_seen_at', type: 'TEXT', notnull: 0, dflt_value: null, pk: 0 },
      { name: 'missing_since', type: 'TEXT', notnull: 0, dflt_value: null, pk: 0 },
      { name: 'generated_by', type: 'TEXT', notnull: 0, dflt_value: null, pk: 0 },
      { name: 'generated_source_asset_id', type: 'INTEGER', notnull: 0, dflt_value: null, pk: 0 },
      { name: 'generated_mode', type: 'TEXT', notnull: 0, dflt_value: null, pk: 0 },
      { name: 'generated_source_relative_path', type: 'TEXT', notnull: 0, dflt_value: null, pk: 0 },
      { name: 'generated_output_sha256', type: 'TEXT', notnull: 0, dflt_value: null, pk: 0 },
      { name: 'generated_variant', type: 'TEXT', notnull: 0, dflt_value: null, pk: 0 },
       { name: 'generated_watermark_id', type: 'INTEGER', notnull: 0, dflt_value: null, pk: 0 },
    ]);
  });
});

// A frontend launched by the native host only confirms the host
// initializer's result; it never migrates (assertMigrationsApplied).
describe('hosted migration confirmation', () => {
  let tmpDir;
  let db;

  const schemaOf = (connection) => connection
    .prepare("SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name")
    .all();
  const ledgerOf = (connection) => connection
    .prepare('SELECT filename, applied_at FROM schema_migrations ORDER BY filename')
    .all();

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-hosted-db-'));
    db = openDatabase(path.join(tmpDir, 'test.db'));
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('accepts a database whose every migration is recorded and changes nothing', () => {
    runMigrations(db, MIGRATIONS_DIR);
    const schema = schemaOf(db);
    const ledger = ledgerOf(db);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).not.toThrow();
    expect(schemaOf(db)).toEqual(schema);
    expect(ledgerOf(db)).toEqual(ledger);
  });

  it('refuses a database without a migration ledger and creates nothing', () => {
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(DatabaseError);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(/no migration ledger/);
    expect(schemaOf(db)).toEqual([]);
  });

  it('attaches only an existing database file when asked to, creating nothing', () => {
    const missing = path.join(tmpDir, 'missing.db');
    expect(() => openDatabase(missing, { existing: true })).toThrow(DatabaseError);
    expect(fs.existsSync(missing)).toBe(false);
    const existing = openDatabase(path.join(tmpDir, 'test.db'), { existing: true });
    closeDatabase(existing);
  });

  it('refuses a pending migration, naming it, without applying it', () => {
    runMigrations(db, MIGRATIONS_DIR);
    const [first] = ledgerOf(db);
    db.prepare('DELETE FROM schema_migrations WHERE filename = ?').run(first.filename);
    const schema = schemaOf(db);
    const ledger = ledgerOf(db);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(DatabaseError);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(new RegExp(`${first.filename}.*never migrates`));
    expect(schemaOf(db)).toEqual(schema);
    expect(ledgerOf(db)).toEqual(ledger);
  });

  // The native initializer finds the ledger case-insensitively, as SQLite
  // resolves table names; a ledger it accepts is accepted here too.
  const renameLedger = (connection, name) => {
    connection.exec(`ALTER TABLE schema_migrations RENAME TO ledger_rename; ALTER TABLE ledger_rename RENAME TO ${name}`);
  };

  it('accepts a ledger whose table name differs only in case and changes nothing', () => {
    runMigrations(db, MIGRATIONS_DIR);
    const recorded = ledgerOf(db);
    renameLedger(db, 'SCHEMA_MIGRATIONS');
    expect(db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'SCHEMA_MIGRATIONS'").pluck().get())
      .toBe('SCHEMA_MIGRATIONS');
    expect(db.prepare("SELECT count(*) FROM sqlite_master WHERE name = 'schema_migrations'").pluck().get()).toBe(0);
    const schema = schemaOf(db);
    expect(recorded.length).toBeGreaterThan(0);
    expect(ledgerOf(db)).toEqual(recorded);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).not.toThrow();
    expect(schemaOf(db)).toEqual(schema);
    expect(ledgerOf(db)).toEqual(recorded);
  });

  it('still compares recorded filenames exactly in a case-variant ledger', () => {
    runMigrations(db, MIGRATIONS_DIR);
    renameLedger(db, 'Schema_Migrations');
    const [first] = ledgerOf(db);
    db.prepare('UPDATE schema_migrations SET filename = ? WHERE filename = ?').run(first.filename.toUpperCase(), first.filename);
    const schema = schemaOf(db);
    const ledger = ledgerOf(db);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(new RegExp(`${first.filename}.*never migrates`));
    expect(schemaOf(db)).toEqual(schema);
    expect(ledgerOf(db)).toEqual(ledger);
  });

  it('refuses a ledger that is not a table, or that cannot be read, and changes nothing', () => {
    db.exec("CREATE VIEW schema_migrations AS SELECT '001_initial.sql' AS filename");
    let schema = schemaOf(db);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(/no migration ledger/);
    expect(schemaOf(db)).toEqual(schema);
    db.exec('DROP VIEW schema_migrations; CREATE TABLE SCHEMA_MIGRATIONS (name TEXT)');
    schema = schemaOf(db);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(DatabaseError);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(/migration ledger cannot be read/);
    expect(schemaOf(db)).toEqual(schema);
  });
});

// The hosted frontend attaches only the database the native host initialized
// (A06): the host's generation is confirmed on the file actually opened.
describe('hosted database attachment identity', () => {
  let tmpDir;
  const opened = [];

  const generationOf = (connection) => connection
    .prepare("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'")
    .pluck()
    .get();
  const digest = (file) => crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
  const attach = (file, generation) => {
    const connection = openDatabase(file, { existing: true, generation });
    opened.push(connection);
    return connection;
  };

  // A fully migrated database with its own creation generation, established
  // the way an independent installation would be, then closed.
  function establish(name, { journal = 'wal' } = {}) {
    const file = path.join(tmpDir, name);
    const connection = new Database(file);
    connection.pragma(`journal_mode = ${journal}`);
    registerSqlFunctions(connection);
    runMigrations(connection, MIGRATIONS_DIR);
    const generation = generationOf(connection);
    connection.close();
    return { file, generation };
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-hosted-identity-'));
  });

  afterEach(() => {
    for (const connection of opened.splice(0)) closeDatabase(connection);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('attaches the initialized database whose generation the host verified', () => {
    const initialized = establish('app.db');
    expect(initialized.generation).toMatch(/^[0-9a-f]{32}$/);
    const db = attach(initialized.file, initialized.generation);
    expect(generationOf(db)).toBe(initialized.generation);
    expect(db.pragma('journal_mode', { simple: true })).toBe('wal');
    expect(db.pragma('foreign_keys', { simple: true })).toBe(1);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).not.toThrow();
  });

  it('refuses a missing database without creating one', () => {
    const initialized = establish('app.db');
    const missing = path.join(tmpDir, 'missing.db');
    expect(() => attach(missing, initialized.generation)).toThrow(DatabaseError);
    expect(fs.existsSync(missing)).toBe(false);
  });

  it('refuses a fully migrated substituted database unchanged and closes it', () => {
    const initialized = establish('app.db');
    // Substituted in rollback-journal mode, so any configuration of the
    // refused connection (journal_mode = WAL) would change its header.
    const substitute = establish('substitute.db', { journal: 'delete' });
    expect(substitute.generation).not.toBe(initialized.generation);
    const before = digest(substitute.file);

    expect(() => attach(substitute.file, initialized.generation)).toThrow(DatabaseError);
    expect(() => attach(substitute.file, initialized.generation)).toThrow(/not the database the native host initialized/);

    expect(digest(substitute.file)).toBe(before);
    expect(fs.readdirSync(tmpDir).sort()).toEqual(['app.db', 'substitute.db']);
    // The refused connection is closed: the file can be moved away (Windows
    // refuses to rename a file SQLite still holds open).
    fs.renameSync(substitute.file, path.join(tmpDir, 'moved.db'));
    const reopened = new Database(path.join(tmpDir, 'moved.db'), { readonly: true });
    try {
      expect(reopened.pragma('journal_mode', { simple: true })).toBe('delete');
      expect(generationOf(reopened)).toBe(substitute.generation);
    } finally {
      reopened.close();
    }
  });

  it('refuses a database whose generation differs from the host one and keeps migration checks', () => {
    const initialized = establish('app.db');
    const other = initialized.generation.replace(/^./, (c) => (c === '0' ? '1' : '0'));
    expect(() => attach(initialized.file, other)).toThrow(/creation generation differs/);

    const db = attach(initialized.file, initialized.generation);
    const [first] = db.prepare('SELECT filename FROM schema_migrations ORDER BY filename').pluck().all();
    db.prepare('DELETE FROM schema_migrations WHERE filename = ?').run(first);
    expect(() => assertMigrationsApplied(db, MIGRATIONS_DIR)).toThrow(new RegExp(`${first}.*never migrates`));
  });

  it('refuses a database without a creation generation and changes nothing', () => {
    const initialized = establish('app.db');
    const bare = path.join(tmpDir, 'bare.db');
    new Database(bare).close();
    const before = digest(bare);
    expect(() => attach(bare, initialized.generation)).toThrow(/no readable creation generation/);
    expect(digest(bare)).toBe(before);
  });

  it('refuses an absent or malformed host generation before opening anything', () => {
    const initialized = establish('app.db');
    for (const generation of ['', undefined, initialized.generation.toUpperCase(), `${initialized.generation}0`]) {
      expect(() => attach(path.join(tmpDir, 'never.db'), generation ?? '')).toThrow(/no usable application database generation/);
    }
    expect(fs.existsSync(path.join(tmpDir, 'never.db'))).toBe(false);
  });
});
