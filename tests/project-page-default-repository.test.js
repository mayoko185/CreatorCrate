import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';
import { projectPageDefaultsOf } from './helpers/saved-settings.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PROJECT_DEFAULTS_MIGRATION_FILENAME = '024_add_project_page_defaults.sql';
const PAGE_SCOPE_MIGRATION_FILENAME = '035_add_project_page_default_scopes.sql';

function createProject(repository, title) {
  return repository.create({
    title,
    slug: title.toLowerCase().replaceAll(' ', '-'),
    description: '',
    notes: '',
    status: 'tbd',
    projectType: 'images',
    priority: 'normal',
    plannedDate: null,
    publishedDate: null,
    patreonUrl: null,
  });
}

function createPreProjectPageDefaultsMigrationsDir(parentDir) {
  const legacyDir = path.join(parentDir, 'pre-project-page-defaults-migrations');
  fs.mkdirSync(legacyDir);

  for (const filename of fs.readdirSync(MIGRATIONS_DIR)) {
    if (filename.endsWith('.sql') && Number.parseInt(filename, 10) < 24) {
      fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(legacyDir, filename));
    }
  }

  return legacyDir;
}

function createPrePageScopeMigrationsDir(parentDir) {
  const legacyDir = path.join(parentDir, 'pre-page-scope-migrations');
  fs.mkdirSync(legacyDir);

  for (const filename of fs.readdirSync(MIGRATIONS_DIR)) {
    if (filename.endsWith('.sql') && Number.parseInt(filename, 10) < 35) {
      fs.copyFileSync(path.join(MIGRATIONS_DIR, filename), path.join(legacyDir, filename));
    }
  }

  return legacyDir;
}

describe('project page-default tables', () => {
  let tmpDir;
  let db;
  let repository;
  let projectRepository;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-project-page-defaults-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    repository = projectPageDefaultsOf(db);
    projectRepository = createProjectRepository(db);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('rejects unsupported active scopes without persisting them', () => {
    const project = createProject(projectRepository, 'Project One');

    expect(() => repository.setPageScope(project.id, 'projectAssets', 'retired'))
      .toThrow(/CHECK constraint failed/i);
    expect(repository.getPageScope(project.id, 'projectAssets')).toBeUndefined();
  });

  it('cascades page-default rows when a project is deleted', () => {
    const project = createProject(projectRepository, 'Project One');

    repository.setOption(project.id, 'projectAssets', 'sort', 'filename');
    repository.setPageScope(project.id, 'projectAssets', 'project');
    db.prepare('DELETE FROM projects WHERE id = ?').run(project.id);

    expect(db.prepare('SELECT COUNT(*) AS count FROM project_page_defaults WHERE project_id = ?').get(project.id).count)
      .toBe(0);
    expect(db.prepare('SELECT COUNT(*) AS count FROM project_page_default_scopes WHERE project_id = ?')
      .get(project.id).count).toBe(0);
  });

  it('backfills active scopes without changing existing defaults, projects, or sequence state', () => {
    closeDatabase(db);
    db = undefined;

    const dbPath = path.join(tmpDir, 'pre-page-scope.db');
    const legacyDir = createPrePageScopeMigrationsDir(tmpDir);
    db = openMigratedDatabase(dbPath, legacyDir);
    projectRepository = createProjectRepository(db);
    const projectWithRows = createProject(projectRepository, 'Project With Rows');
    const projectWithoutRows = createProject(projectRepository, 'Project Without Rows');
    const archivedProject = createProject(projectRepository, 'Archived Project');
    db.prepare("UPDATE projects SET archived_at = datetime('now') WHERE id = ?").run(archivedProject.id);
    db.prepare(`
      INSERT INTO project_page_defaults (project_id, page_key, option_key, value)
      VALUES (?, 'projectAssets', 'sort', 'size'),
             (?, 'projectAssets', 'view', 'list')
    `).run(projectWithRows.id, archivedProject.id);
    db.prepare(`
      INSERT INTO app_meta (key, value)
      VALUES ('page_defaults.project_assets.sort', 'modified')
      ON CONFLICT(key) DO UPDATE SET value = excluded.value
    `).run();
    const sequenceBefore = db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'projects'").pluck().get();

    db = migrateDatabase(db);
    repository = projectPageDefaultsOf(db);

    expect(db.pragma("table_info('project_page_default_scopes')").map(({ name }) => name)).toEqual([
      'project_id',
      'page_key',
      'active_scope',
      'created_at',
      'updated_at',
    ]);
    expect(db.prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?").pluck()
      .get('project_page_default_scopes')).toMatch(/active_scope IN \('global', 'project'\)/);
    expect(repository.getPageScope(projectWithRows.id, 'projectAssets')).toBe('project');
    expect(repository.getPageScope(projectWithoutRows.id, 'projectAssets')).toBe('global');
    expect(repository.getPageScope(archivedProject.id, 'projectAssets')).toBe('project');
    expect(db.prepare('SELECT COUNT(*) FROM project_page_default_scopes').pluck().get()).toBe(3);
    expect(repository.getOption(projectWithRows.id, 'projectAssets', 'sort')).toBe('size');
    expect(repository.getOption(archivedProject.id, 'projectAssets', 'view')).toBe('list');
    expect(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck()
      .get('page_defaults.project_assets.sort')).toBe('modified');
    expect(db.prepare('SELECT id FROM projects ORDER BY id').pluck().all()).toEqual([
      projectWithRows.id,
      projectWithoutRows.id,
      archivedProject.id,
    ]);
    expect(db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'projects'").pluck().get())
      .toBe(sequenceBefore);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename = ?').pluck()
      .get(PAGE_SCOPE_MIGRATION_FILENAME)).toBe(PAGE_SCOPE_MIGRATION_FILENAME);
    expect(db.pragma('foreign_key_check')).toEqual([]);

    db = migrateDatabase(db);
    expect(db.prepare('SELECT COUNT(*) FROM project_page_default_scopes').pluck().get()).toBe(3);
  });

  it('applies to an existing installation without altering global defaults', () => {
    closeDatabase(db);
    db = undefined;

    const dbPath = path.join(tmpDir, 'existing.db');
    const legacyDir = createPreProjectPageDefaultsMigrationsDir(tmpDir);
    db = openMigratedDatabase(dbPath, legacyDir);
    db.prepare(`
      INSERT INTO app_meta (key, value)
      VALUES ('page_defaults.projects.view', 'list'),
             ('asset_browser.default_category', 'exports')
      ON CONFLICT(key) DO UPDATE SET value = excluded.value
    `).run();

    db = migrateDatabase(db);

    expect(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get('page_defaults.projects.view'))
      .toBe('list');
    expect(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get('asset_browser.default_category'))
      .toBe('exports');
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename = ?').pluck()
      .get(PROJECT_DEFAULTS_MIGRATION_FILENAME)).toBe(PROJECT_DEFAULTS_MIGRATION_FILENAME);
    expect(db.prepare('SELECT COUNT(*) AS count FROM project_page_defaults').get().count).toBe(0);
  });
});
