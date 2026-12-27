import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import {
  createAssetBrowserPreferenceService,
  AssetCategoryValidationError,
  AUTO_RENAME_UNAVAILABLE_REASONS,
  PREFERENCE_FALLBACK_REASONS,
} from '../src/services/asset-browser-preference-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';
import { categoryDefaultsOf, preferencesOf, storedSettings } from './helpers/saved-settings.js';

describe('asset-browser preference service', () => {
  let tmpDir;
  let db;
  let preferenceRepository;
  let projectRepository;
  let assetCategoryRepository;
  let service;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-asset-browser-service-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    preferenceRepository = preferencesOf(db);
    projectRepository = createProjectRepository(db);
    assetCategoryRepository = createAssetCategoryRepository(db);
    service = createAssetBrowserPreferenceService({
      settings: storedSettings(db),
      changes: catalogueChangesOf(db),
      reads: catalogueReadsOf(db).projects,
    });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function createProject(title = 'Preference Project') {
    const project = projectRepository.create({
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
    const categories = assetCategoryRepository.copyEnabledDefaultsForProject(project.id)
      .map(({ created_at: _created, updated_at: _updated, ...category }) => category);
    return { project, categories };
  }

  // A category as Core tells it: without its times.
  function categoryOf(projectId, categoryId) {
    const { created_at: _created, updated_at: _updated, ...category } = assetCategoryRepository.findProjectCategoryById(projectId, categoryId);
    return category;
  }

  function setProjectCategoryEnabled(projectId, categoryId, enabled) {
    assetCategoryRepository.setProjectCategoryEnabled(projectId, categoryId, enabled);
  }

  it('reads a missing project row as inherit without creating it', async () => {
    const { project } = createProject();
    db.prepare('DELETE FROM project_asset_browser_preferences WHERE project_id = ?').run(project.id);

    expect(await service.getProjectPreference(project.id)).toEqual({ mode: 'inherit', categoryId: null });
    expect(preferenceRepository.findProjectPreference(project.id)).toBeUndefined();
  });

  const stored = (projectId, value) => {
    const [mode, id] = value.split(':');
    preferenceRepository.upsertProjectPreference(projectId, mode, id === undefined ? null : Number(id));
  };

  it('sets inherit, all, and a valid owned enabled category', async () => {
    const { project, categories } = createProject();

    expect(await service.setProjectPreference(project.id, 'all')).toEqual({ mode: 'all', categoryId: null });
    expect(await service.setProjectPreference(project.id, 'inherit')).toEqual({ mode: 'inherit', categoryId: null });
    expect(await service.setProjectPreference(project.id, `category:${categories[0].id}`)).toEqual({
      mode: 'category',
      categoryId: categories[0].id,
    });
    expect(await service.getProjectPreference(project.id)).toEqual({ mode: 'category', categoryId: categories[0].id });
  });

  it('rejects malformed tokens and categories the project cannot use', async () => {
    const { project, categories } = createProject('First Project');
    const second = createProject('Second Project');
    setProjectCategoryEnabled(project.id, categories[0].id, false);
    for (const value of ['', 'inherit ', 'ALL', 'category:', 'category:0', 'category:-1', 'category:1.5', 'category:01x',
      `category:${second.categories[0].id}`, `category:${categories[0].id}`]) {
      // eslint-disable-next-line no-await-in-loop
      await expect(service.setProjectPreference(project.id, value), value).rejects.toThrow(AssetCategoryValidationError);
    }
    expect(await service.getProjectPreference(project.id)).toEqual({ mode: 'inherit', categoryId: null });
  });

  describe('effective resolution', () => {
    it('exposes presentation state through the same fallback implementation', async () => {
      const { project, categories } = createProject('Presentation State');
      stored(project.id, `category:${categories[0].id}`);

      const state = await service.getProjectPreferenceState(project.id);
      expect(state.preference).toEqual({ mode: 'category', categoryId: categories[0].id });
      expect(state.resolution).toEqual(await service.resolveEffectiveCategory(project.id));
    });

    it('resolves project all to All', async () => {
      const { project } = createProject();
      stored(project.id, 'all');

      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        storedMode: 'all',
        storedCategoryId: null,
        effective: { kind: 'all', category: null },
        fallback: false,
        fallbackReason: null,
      });
    });

    it('resolves a specific enabled category', async () => {
      const { project, categories } = createProject();
      stored(project.id, `category:${categories[0].id}`);

      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        storedMode: 'category',
        storedCategoryId: categories[0].id,
        effective: { kind: 'category', category: categories[0] },
        fallback: false,
        fallbackReason: null,
      });
    });

    it('uses an explicit enabled category and lets it override the stored default', async () => {
      const { project, categories } = createProject('Explicit Category');
      stored(project.id, `category:${categories[1].id}`);

      const resolution = await service.resolveEffectiveCategory(project.id, {
        explicitCategory: categories[0].id,
      });

      expect(resolution).toMatchObject({
        storedMode: 'category',
        storedCategoryId: categories[1].id,
        effective: { kind: 'category', category: categories[0] },
        autoRenameAvailable: true,
        autoRenameUnavailableReason: null,
      });
    });

    it('uses the existing concrete project default when no explicit category is supplied', async () => {
      const { project, categories } = createProject('Default Category');
      stored(project.id, `category:${categories[1].id}`);

      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        effective: { kind: 'category', category: categories[1] },
        autoRenameAvailable: true,
        autoRenameUnavailableReason: null,
      });
    });

    it.each([
      ['all', AUTO_RENAME_UNAVAILABLE_REASONS.ALL],
      ['uncategorized', AUTO_RENAME_UNAVAILABLE_REASONS.UNCATEGORIZED],
    ])('marks explicit %s unavailable without falling back', async (value, reason) => {
      const { project, categories } = createProject(`Unsupported ${value}`);
      stored(project.id, `category:${categories[0].id}`);

      expect(await service.resolveEffectiveCategory(project.id, { explicitCategory: value })).toMatchObject({
        effective: { kind: 'all', category: null },
        autoRenameAvailable: false,
        autoRenameUnavailableReason: reason,
      });
    });

    it('marks a missing concrete default unavailable without inventing a replacement', async () => {
      const { project } = createProject('No Concrete Default');
      stored(project.id, 'inherit');
      preferenceRepository.setGlobalDefault('all');

      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        effective: { kind: 'all', category: null },
        autoRenameAvailable: false,
        autoRenameUnavailableReason: AUTO_RENAME_UNAVAILABLE_REASONS.ALL,
      });
    });

    it('controls missing and deleted explicit categories', async () => {
      const { project, categories } = createProject('Missing Explicit Category');
      const missingCategoryId = categories[0].id;
      db.prepare('DELETE FROM project_asset_categories WHERE project_id = ? AND id = ?')
        .run(project.id, missingCategoryId);

      expect(await service.resolveEffectiveCategory(project.id, { explicitCategory: missingCategoryId })).toMatchObject({
        effective: { kind: 'all', category: null },
        autoRenameAvailable: false,
        autoRenameUnavailableReason: AUTO_RENAME_UNAVAILABLE_REASONS.MISSING,
      });
    });

    it('controls disabled explicit categories', async () => {
      const { project, categories } = createProject('Disabled Explicit Category');
      setProjectCategoryEnabled(project.id, categories[0].id, false);

      expect(await service.resolveEffectiveCategory(project.id, { explicitCategory: categories[0].id })).toMatchObject({
        effective: { kind: 'all', category: null },
        autoRenameAvailable: false,
        autoRenameUnavailableReason: AUTO_RENAME_UNAVAILABLE_REASONS.DISABLED,
      });
    });

    it('controls cross-project explicit categories', async () => {
      const owner = createProject('Explicit Owner');
      const foreign = createProject('Explicit Foreign');

      expect(await service.resolveEffectiveCategory(owner.project.id, {
        explicitCategory: foreign.categories[0].id,
      })).toMatchObject({
        effective: { kind: 'all', category: null },
        autoRenameAvailable: false,
        autoRenameUnavailableReason: AUTO_RENAME_UNAVAILABLE_REASONS.CROSS_PROJECT,
      });
    });

    it.each([0, -1, '0', '1.5', '+1', 'category:1', null])
      ('controls invalid explicit category ID %p without falling back', async (value) => {
        const { project, categories } = createProject('Invalid Explicit Category');
        stored(project.id, `category:${categories[0].id}`);

        expect(await service.resolveEffectiveCategory(project.id, { explicitCategory: value })).toMatchObject({
          effective: { kind: 'all', category: null },
          autoRenameAvailable: false,
          autoRenameUnavailableReason: AUTO_RENAME_UNAVAILABLE_REASONS.INVALID,
        });
      });

    it('falls back from a disabled specific category while retaining the stored preference', async () => {
      const { project, categories } = createProject();
      stored(project.id, `category:${categories[0].id}`);
      setProjectCategoryEnabled(project.id, categories[0].id, false);

      const resolution = await service.resolveEffectiveCategory(project.id);
      expect(resolution).toMatchObject({
        storedMode: 'category',
        storedCategoryId: categories[0].id,
        effective: { kind: 'all', category: null },
        fallback: true,
        fallbackReason: PREFERENCE_FALLBACK_REASONS.PROJECT_CATEGORY_DISABLED,
      });
      expect(await service.getProjectPreference(project.id)).toEqual({
        mode: 'category',
        categoryId: categories[0].id,
      });

      setProjectCategoryEnabled(project.id, categories[0].id, true);
      expect((await service.resolveEffectiveCategory(project.id)).effective).toEqual({
        kind: 'category',
        category: categoryOf(project.id, categories[0].id),
      });
    });

    it('falls back from a missing category while retaining the stored preference', async () => {
      const { project, categories } = createProject();
      stored(project.id, `category:${categories[0].id}`);
      db.prepare('DELETE FROM project_asset_categories WHERE project_id = ? AND id = ?')
        .run(project.id, categories[0].id);

      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        storedMode: 'category',
        storedCategoryId: categories[0].id,
        effective: { kind: 'all', category: null },
        fallback: true,
        fallbackReason: PREFERENCE_FALLBACK_REASONS.PROJECT_CATEGORY_MISSING,
      });
    });

    it('resolves inherit plus global all to All', async () => {
      const { project } = createProject();
      stored(project.id, 'inherit');
      preferenceRepository.setGlobalDefault('all');

      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        storedMode: 'inherit',
        effective: { kind: 'all', category: null },
        fallback: false,
        fallbackReason: null,
      });
    });

    it('resolves inherit plus a matching enabled global/project slug', async () => {
      const { project, categories } = createProject();
      const final = categories.find((category) => category.directory_slug === 'final');
      preferenceRepository.setGlobalDefault('final');
      stored(project.id, 'inherit');

      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        effective: { kind: 'category', category: final },
        fallback: false,
        fallbackReason: null,
      });
    });

    it('falls back when the global category has no project match', async () => {
      const { project } = createProject();
      preferenceRepository.setGlobalDefault('final');
      db.prepare('DELETE FROM project_asset_categories WHERE project_id = ? AND directory_slug = ?')
        .run(project.id, 'final');

      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        effective: { kind: 'all', category: null },
        fallback: true,
        fallbackReason: PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_NOT_IN_PROJECT,
      });
    });

    it('falls back when the matching project category is disabled and restores it when re-enabled', async () => {
      const { project, categories } = createProject();
      const final = categories.find((category) => category.directory_slug === 'final');
      preferenceRepository.setGlobalDefault('final');
      setProjectCategoryEnabled(project.id, final.id, false);

      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        effective: { kind: 'all', category: null },
        fallback: true,
        fallbackReason: PREFERENCE_FALLBACK_REASONS.GLOBAL_PROJECT_CATEGORY_DISABLED,
      });

      setProjectCategoryEnabled(project.id, final.id, true);
      expect((await service.resolveEffectiveCategory(project.id)).effective).toEqual({
        kind: 'category',
        category: categoryOf(project.id, final.id),
      });
    });

    it('falls back for malformed or stale global values without rewriting them', async () => {
      const { project } = createProject();
      stored(project.id, 'inherit');

      preferenceRepository.setGlobalDefault('category:12');
      expect(await service.resolveEffectiveCategory(project.id)).toMatchObject({
        effective: { kind: 'all', category: null },
        fallback: true,
        fallbackReason: PREFERENCE_FALLBACK_REASONS.GLOBAL_PREFERENCE_MALFORMED,
      });
      expect(service.getGlobalPreference()).toBe('category:12');

      preferenceRepository.setGlobalDefault('does-not-exist');
      expect((await service.resolveEffectiveCategory(project.id)).fallbackReason)
        .toBe(PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_MISSING);

      preferenceRepository.setGlobalDefault('');
      expect((await service.resolveEffectiveCategory(project.id)).fallbackReason)
        .toBe(PREFERENCE_FALLBACK_REASONS.GLOBAL_PREFERENCE_MALFORMED);
      expect(service.getGlobalPreference()).toBe('');
    });

    it.each(['disabled', 'deleted', 'renamed'])('falls back when the global category is %s', async (change) => {
      const { project } = createProject();
      const global = assetCategoryRepository.listDefaults().find((category) => category.directory_slug === 'final');
      preferenceRepository.setGlobalDefault('final');

      if (change === 'disabled') {
        categoryDefaultsOf(db).setDefaultEnabled(global.id, false);
      } else if (change === 'deleted') {
        categoryDefaultsOf(db).deleteDefault(global.id);
      } else {
        categoryDefaultsOf(db).editDefault(global.id, {
          displayName: global.display_name,
          directorySlug: 'renamed-source',
        });
      }

      const resolution = await service.resolveEffectiveCategory(project.id);
      expect(resolution.effective).toEqual({ kind: 'all', category: null });
      expect(resolution.fallback).toBe(true);
      expect([
        PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_DISABLED,
        PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_MISSING,
        PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_NOT_IN_PROJECT,
      ]).toContain(resolution.fallbackReason);
      expect(service.getGlobalPreference()).toBe('final');

      if (change === 'disabled') {
        categoryDefaultsOf(db).setDefaultEnabled(global.id, true);
        expect((await service.resolveEffectiveCategory(project.id)).effective.kind).toBe('category');
        expect((await service.resolveEffectiveCategory(project.id)).effective.category.directory_slug).toBe('final');
      }
    });
  });

  it('sets all and an enabled global slug, and nothing else', async () => {
    expect(await service.setGlobalPreference('wip')).toEqual({ value: 'wip', changed: true });
    expect(await service.setGlobalPreference('wip')).toEqual({ value: 'wip', changed: false });
    categoryDefaultsOf(db).setDefaultEnabled(categoryDefaultsOf(db).listDefaults().find((category) => category.directory_slug === 'final').id, false);
    for (const value of ['unknown-slug', 'final', '']) {
      // eslint-disable-next-line no-await-in-loop
      await expect(service.setGlobalPreference(value)).rejects.toThrow(AssetCategoryValidationError);
    }
    expect(service.getGlobalPreference()).toBe('wip');
    expect(await service.setGlobalPreference('all')).toEqual({ value: 'all', changed: true });
  });
});
