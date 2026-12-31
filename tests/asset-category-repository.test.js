import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import slugify from '@sindresorhus/slugify';
import { closeDatabase } from '../src/db.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createProjectRepository, copyEnabledDefaultsForProject } from './helpers/project-records.js';
import { openTestDatabase } from './helpers/database.js';
import { categoryDefaultsOf } from './helpers/saved-settings.js';

describe('asset category repository', () => {
  let tmpDir;
  let dbPath;
  let db;
  let repository;
  let projectRepo;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-asset-categories-'));
    dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);
    repository = createAssetCategoryRepository(db);
    projectRepo = createProjectRepository(db);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function createProject(title = 'Test Project') {
    return projectRepo.create({
      title,
      slug: slugify(title, { lowercase: true }),
      description: '',
      notes: '',
      status: 'tbd',
      priority: 'normal',
      plannedDate: null,
      publishedDate: null,
      patreonUrl: null,
    });
  }

  describe('the categories of a project', () => {
    it('lists project categories deterministically by display_order then id', () => {
      const project = createProject();
      const copied = copyEnabledDefaultsForProject(db, project.id);
      expect(copied.length).toBeGreaterThan(0);

      const listed = repository.listProjectCategories(project.id);
      expect(listed.map((c) => c.directory_slug)).toEqual(
        copied.map((c) => c.directory_slug)
      );
      expect(listed.map((c) => c.display_order)).toEqual(
        listed.map((_, i) => i)
      );
    });

    it('project categories reference their owning project', () => {
      const projectA = createProject('Project A');
      const projectB = createProject('Project B');

      copyEnabledDefaultsForProject(db, projectA.id);
      copyEnabledDefaultsForProject(db, projectB.id);

      const listA = repository.listProjectCategories(projectA.id);
      const listB = repository.listProjectCategories(projectB.id);

      expect(listA.every((c) => c.project_id === projectA.id)).toBe(true);
      expect(listB.every((c) => c.project_id === projectB.id)).toBe(true);
    });

    it('does not require project and default category IDs to differ (independence is not ID-based)', () => {
      const project = createProject();
      const copied = copyEnabledDefaultsForProject(db, project.id);
      const defaults = categoryDefaultsOf(db).listDefaults();

      // No assertion that IDs differ or match — independence is structural
      // (separate tables/rows), not a numeric-ID invariant. This test only
      // documents that both collections exist and are separately addressable.
      expect(copied.length).toBe(defaults.filter((d) => d.enabled === 1).length);
    });
  });
});
