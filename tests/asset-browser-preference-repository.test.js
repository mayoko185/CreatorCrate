import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetBrowserPreferenceRepository } from '../src/data/asset-browser-preference-repository.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { openTestDatabase } from './helpers/database.js';
import { preferencesOf } from './helpers/saved-settings.js';

describe('asset-browser preference repository', () => {
  let tmpDir;
  let db;
  let repository;
  let records;
  let projectRepository;
  let assetCategoryRepository;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-asset-browser-repository-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    repository = createAssetBrowserPreferenceRepository(db);
    records = preferencesOf(db);
    projectRepository = createProjectRepository(db);
    assetCategoryRepository = createAssetCategoryRepository(db);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function createProject(title = 'Repository Project') {
    return projectRepository.create({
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

  it('creates a missing preference as inherit and preserves an existing one', () => {
    const project = createProject();
    const [category] = assetCategoryRepository.copyEnabledDefaultsForProject(project.id);
    expect(records.findProjectPreference(project.id)).toBeUndefined();

    repository.ensureProjectPreference(project.id);
    expect(records.findProjectPreference(project.id)).toMatchObject({ default_category_mode: 'inherit', default_category_id: null });

    records.upsertProjectPreference(project.id, 'category', category.id);
    repository.ensureProjectPreference(project.id);
    expect(records.findProjectPreference(project.id)).toMatchObject({ default_category_mode: 'category', default_category_id: category.id });
    expect(db.prepare('SELECT COUNT(*) AS count FROM project_asset_browser_preferences WHERE project_id = ?').get(project.id).count)
      .toBe(1);
  });

  it('exposes the reset operation without nesting a transaction', () => {
    const project = createProject();
    const [category, otherCategory] = assetCategoryRepository.copyEnabledDefaultsForProject(project.id);
    records.upsertProjectPreference(project.id, 'category', category.id);

    const reset = db.transaction(() => repository.resetProjectPreferenceIfCategory(project.id, category.id));

    expect(reset()).toBe(true);
    expect(records.findProjectPreference(project.id).default_category_mode).toBe('inherit');
    expect(repository.resetProjectPreferenceIfCategory(project.id, category.id)).toBe(false);

    records.upsertProjectPreference(project.id, 'all', null);
    expect(repository.resetProjectPreferenceIfCategory(project.id, category.id)).toBe(false);
    records.upsertProjectPreference(project.id, 'category', otherCategory.id);
    expect(repository.resetProjectPreferenceIfCategory(project.id, category.id)).toBe(false);
    expect(records.findProjectPreference(project.id).default_category_id).toBe(otherCategory.id);
  });
});
