/**
 * Phase 2 chunk 2: project-specific category mutations and filesystem
 * compensation — service + storage integration tests.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createAssetBrowserPreferenceRepository } from '../src/data/asset-browser-preference-repository.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { createProjectService } from '../src/services/project-service.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { createAssetBrowserPreferenceService } from '../src/services/asset-browser-preference-service.js';
import {
  createProjectAssetCategoryService,
  ProjectArchivedError,
  ProjectAssetCategoryError,
  ProjectNotFoundError,
  AssetCategoryNotFoundError,
  AssetCategoryValidationError,
} from '../src/services/project-asset-category-service.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';
import { MANIFEST_FILENAME } from '../src/storage/manifest.js';
import { openTestDatabase } from './helpers/database.js';
import { archiveProjectRecord } from './helpers/catalogue-records.js';
import { categoryDefaultsOf, preferencesOf, storedSettings } from './helpers/saved-settings.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';

function validProjectInput(overrides = {}) {
  return {
    title: 'Test Project',
    description: '',
    notes: '',
    status: 'tbd',
    priority: 'normal',
    plannedDate: null,
    publishedDate: null,
    patreonUrl: null,
    ...overrides,
  };
}

describe('project asset category service', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let projectRepository;
  let assetCategoryRepository;
  let assetBrowserPreferenceRepository;
  let assetRepository;
  let projectDirectoryOwnershipRepository;
  let projectService;
  let assetBrowserPreferenceService;
  let service;
  let project;
  let absPath;

  function makeService(overrides = {}) {
    return createProjectAssetCategoryService({
      db,
      projectRepository,
      assetCategoryRepository,
      assetRepository,
      assetBrowserPreferenceRepository,
      projectDirectoryOwnershipRepository,
      projectsRoot,
      catalogueReads: catalogueReadsOf(db),
      ...overrides,
    });
  }

  function insertRelease(projectId, title = 'Release') {
    return db.prepare(`
      INSERT INTO releases (project_id, title) VALUES (?, ?)
      RETURNING id
    `).get(projectId, title);
  }

  function linkReleaseAsset(releaseId, assetId) {
    db.prepare(`
      INSERT INTO release_assets (release_id, asset_id) VALUES (?, ?)
    `).run(releaseId, assetId);
  }

  /**
   * Force a REAL SQLite commit-time failure — not a thrown error — inside a
   * project-category mutation's own transaction. Spies on one repository
   * method that runs inside the transaction under test; on its
   * `targetCallIndex`-th invocation (1-based, across the whole operation),
   * it calls through to the real implementation and then inserts an
   * `assets` row referencing a nonexistent category id. The
   * `assets.category_id` foreign key (migration 011) is DEFERRABLE
   * INITIALLY DEFERRED, so the insert itself succeeds; the violation only
   * surfaces when the operation's own `db.transaction(...)` call reaches its
   * implicit COMMIT — after any filesystem work inside that transaction.
   *
   * @returns the vi spy — caller must `.mockRestore()` it.
   */
  function forceCommitFailureOn(repoObj, methodName, targetCallIndex, projectId) {
    const original = repoObj[methodName].bind(repoObj);
    let calls = 0;
    return vi.spyOn(repoObj, methodName).mockImplementation((...args) => {
      calls++;
      const result = original(...args);
      if (calls === targetCallIndex) {
        db.prepare(`
          INSERT INTO assets (project_id, category_id, relative_path, filename)
          VALUES (?, 999999, 'commit-fail-probe.tmp', 'commit-fail-probe.tmp')
        `).run(projectId);
      }
      return result;
    });
  }

  function expectNoManifest() {
    expect(fs.existsSync(path.join(absPath, MANIFEST_FILENAME))).toBe(false);
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-pacs-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    const dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);

    projectRepository = createProjectRepository(db);
    assetCategoryRepository = createAssetCategoryRepository(db);
    assetRepository = createAssetRepository(db);
    projectDirectoryOwnershipRepository = createProjectDirectoryOwnershipRepository(db);
    const assetCategoryService = createAssetCategoryService(assetCategoryRepository);
    assetBrowserPreferenceRepository = { ...createAssetBrowserPreferenceRepository(db), ...preferencesOf(db) };
    projectService = createProjectService(db, projectsRoot, {
      assetCategoryService,
      assetBrowserPreferenceRepository,
      projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
      projectDirectoryOwnershipRepository,
    });
    assetBrowserPreferenceService = createAssetBrowserPreferenceService({
      settings: storedSettings(db),
      reads: catalogueReadsOf(db).projects,
    });

    service = makeService();

    project = projectService.create(validProjectInput());
    absPath = resolveProjectDir(projectsRoot, project.project_dir);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // ─── Dependency injection ────────────────────────────────────────────

  describe('dependency injection', () => {
    it('requires every explicit dependency', () => {
      expect(() => createProjectAssetCategoryService({})).toThrow(/db dependency/);
      expect(() => createProjectAssetCategoryService({ db })).toThrow(/projectRepository dependency/);
      expect(() => createProjectAssetCategoryService({ db, projectRepository })).toThrow(/assetCategoryRepository dependency/);
      expect(() => createProjectAssetCategoryService({ db, projectRepository, assetCategoryRepository }))
        .toThrow(/assetRepository dependency/);
      expect(() => createProjectAssetCategoryService({ db, projectRepository, assetCategoryRepository, assetRepository }))
        .toThrow(/projectsRoot dependency/);
      expect(() => createProjectAssetCategoryService({
        db, projectRepository, assetCategoryRepository, assetRepository, projectsRoot,
      })).toThrow(/assetBrowserPreferenceRepository dependency/);
      expect(() => createProjectAssetCategoryService({
        db, projectRepository, assetCategoryRepository, assetRepository, projectsRoot,
        assetBrowserPreferenceRepository,
      })).toThrow(/projectDirectoryOwnershipRepository dependency/);
    });
  });

  // ─── Defect 2: validation before dependency access ──────────────────

  describe('validation before dependency access', () => {
    let findByIdSpy;
    let findProjectCategoryByIdSpy;
    let listProjectCategoriesSpy;
    let countByCategoryIdSpy;

    beforeEach(() => {
      findByIdSpy = vi.spyOn(projectRepository, 'findById');
      findProjectCategoryByIdSpy = vi.spyOn(assetCategoryRepository, 'findProjectCategoryById');
      listProjectCategoriesSpy = vi.spyOn(assetCategoryRepository, 'listProjectCategories');
      countByCategoryIdSpy = vi.spyOn(assetRepository, 'countByCategoryId');
    });

    afterEach(() => {
      findByIdSpy.mockRestore();
      findProjectCategoryByIdSpy.mockRestore();
      listProjectCategoriesSpy.mockRestore();
      countByCategoryIdSpy.mockRestore();
    });

    function expectZeroDependencyCalls() {
      expect(findByIdSpy).not.toHaveBeenCalled();
      expect(findProjectCategoryByIdSpy).not.toHaveBeenCalled();
      expect(listProjectCategoriesSpy).not.toHaveBeenCalled();
      expect(countByCategoryIdSpy).not.toHaveBeenCalled();
    }

    describe('add', () => {
      it('a malformed projectId throws the validation error with zero dependency calls', () => {
        expect(() => service.add('not-an-id', { displayName: 'X', directorySlug: 'x' }))
          .toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a non-object input throws with zero dependency calls (never a raw TypeError)', () => {
        expect(() => service.add(project.id, null)).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('an invalid displayName/directorySlug throws with zero dependency calls', () => {
        expect(() => service.add(project.id, { displayName: '', directorySlug: 'x' }))
          .toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a non-boolean enabled throws with zero dependency calls', () => {
        expect(() => service.add(project.id, { displayName: 'X', directorySlug: 'x', enabled: 'yes' }))
          .toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a valid projectId referring to a missing project still performs the lookup and reports not found', () => {
        expect(() => service.add(999999, { displayName: 'X', directorySlug: 'x' })).toThrow(ProjectNotFoundError);
        expect(findByIdSpy).toHaveBeenCalled();
      });
    });

    describe('editDisplayName', () => {
      it('a malformed projectId throws with zero dependency calls', () => {
        expect(() => service.editDisplayName('bad', 1, { displayName: 'X' })).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a malformed categoryId throws with zero dependency calls', () => {
        expect(() => service.editDisplayName(project.id, 'bad', { displayName: 'X' })).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a non-object input throws with zero dependency calls', () => {
        expect(() => service.editDisplayName(project.id, 1, undefined)).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('an invalid displayName throws with zero dependency calls', () => {
        expect(() => service.editDisplayName(project.id, 1, { displayName: '' })).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });
    });

    describe('setEnabled', () => {
      it('a malformed projectId throws with zero dependency calls', () => {
        expect(() => service.setEnabled('bad', 1, true)).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a malformed categoryId throws with zero dependency calls', () => {
        expect(() => service.setEnabled(project.id, 'bad', true)).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a non-boolean enabled throws with zero dependency calls', () => {
        expect(() => service.setEnabled(project.id, 1, 'yes')).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });
    });

    describe('reorder', () => {
      it('a malformed projectId throws with zero dependency calls', () => {
        expect(() => service.reorder('bad', [1, 2])).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a non-array order throws with zero dependency calls', () => {
        expect(() => service.reorder(project.id, 'not-an-array')).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a non-positive-integer ID in the order throws with zero dependency calls', () => {
        expect(() => service.reorder(project.id, [1, -2])).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a duplicate ID in the order throws with zero dependency calls', () => {
        expect(() => service.reorder(project.id, [1, 1])).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });
    });

    describe('delete', () => {
      it('a malformed projectId throws with zero dependency calls', () => {
        expect(() => service.delete('bad', 1)).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a malformed categoryId throws with zero dependency calls, even when projectId is valid', () => {
        expect(() => service.delete(project.id, 'bad')).toThrow(AssetCategoryValidationError);
        expectZeroDependencyCalls();
      });

      it('a valid but missing category still performs the lookup and reports not found', () => {
        expect(() => service.delete(project.id, 999999)).toThrow(AssetCategoryNotFoundError);
        expect(findByIdSpy).toHaveBeenCalled();
        expect(findProjectCategoryByIdSpy).toHaveBeenCalled();
      });
    });
  });

  // ─── list ──────────────────────────────────────────────────────────

  describe('list', () => {
    it('lists enabled and disabled categories in deterministic order', async () => {
      const listed = await service.list(project.id);
      expect(listed.length).toBeGreaterThan(0);
      expect(listed.map((c) => c.display_order)).toEqual(listed.map((_, i) => i));
    });

    it('throws ProjectNotFoundError for an unknown project', async () => {
      await expect(service.list(999999)).rejects.toThrow(ProjectNotFoundError);
    });

    it('allows listing an archived project (read-only)', async () => {
      archiveProjectRecord(db, project.id);
      await expect(service.list(project.id)).resolves.toBeDefined();
    });
  });

  // ─── mutability guard ─────────────────────────────────────────────

  describe('archived project mutability', () => {
    let category;

    beforeEach(() => {
      category = service.listForReorder(project.id)[0];
      archiveProjectRecord(db, project.id);
    });

    it('rejects add on an archived project', () => {
      expect(() => service.add(project.id, { displayName: 'Raw', directorySlug: 'raw' }))
        .toThrow(ProjectArchivedError);
    });

    it('rejects editDisplayName on an archived project', () => {
      expect(() => service.editDisplayName(project.id, category.id, { displayName: 'X' }))
        .toThrow(ProjectArchivedError);
    });

    it('rejects setEnabled on an archived project', () => {
      expect(() => service.setEnabled(project.id, category.id, false)).toThrow(ProjectArchivedError);
    });

    it('rejects reorder on an archived project', () => {
      expect(() => service.reorder(project.id, [category.id])).toThrow(ProjectArchivedError);
    });

    it('rejects delete on an archived project', () => {
      expect(() => service.delete(project.id, category.id)).toThrow(ProjectArchivedError);
    });
  });

  // ─── project/category scoping ─────────────────────────────────────

  describe('project scoping', () => {
    it('a category owned by another project behaves as not found', () => {
      const other = projectService.create(validProjectInput({ title: 'Other Project' }));
      const otherCategory = service.listForReorder(other.id)[0];

      expect(() => service.editDisplayName(project.id, otherCategory.id, { displayName: 'Hijack' }))
        .toThrow(AssetCategoryNotFoundError);
    });
  });

  // ─── Add ───────────────────────────────────────────────────────────

  describe('add', () => {
    it('creates one direct-child directory and a SQLite row when enabled, with no manifest', () => {
      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: true });

      expect(fs.existsSync(path.join(absPath, 'raw'))).toBe(true);
      expect(fs.statSync(path.join(absPath, 'raw')).isDirectory()).toBe(true);

      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id)).toMatchObject({
        display_name: 'Raw', directory_slug: 'raw', display_order: category.display_order, enabled: 1,
      });
      expectNoManifest();
    });

    it('creates no directory when disabled', () => {
      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: false });
      expect(fs.existsSync(path.join(absPath, 'raw'))).toBe(false);

      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id).enabled).toBe(0);
      expectNoManifest();
    });

    it('defaults to enabled when omitted', () => {
      service.add(project.id, { displayName: 'Raw', directorySlug: 'raw' });
      expect(fs.existsSync(path.join(absPath, 'raw'))).toBe(true);
    });

    it('appends at the next project-local position', () => {
      const before = service.listForReorder(project.id);
      const added = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw' });
      expect(added.display_order).toBe(before.length);
    });

    it('rejects an exact slug conflict with an existing project category', () => {
      const [existing] = service.listForReorder(project.id);
      let caught;
      try {
        service.add(project.id, { displayName: 'Dup', directorySlug: existing.directory_slug });
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeInstanceOf(ProjectAssetCategoryError);
      expect(caught.code).toBe('SLUG_CONFLICT');
    });

    it('rejects a slug conflict that differs only by case from an existing (raw-inserted) category', () => {
      const [existing] = service.listForReorder(project.id);
      // A differently-cased slug can never arrive through validated input,
      // but the conflict check itself must still be case-insensitive —
      // simulate a pre-existing raw-inserted row to prove that.
      db.prepare(`
        UPDATE project_asset_categories SET directory_slug = ? WHERE id = ?
      `).run(existing.directory_slug.toUpperCase(), existing.id);

      let caught;
      try {
        service.add(project.id, { displayName: 'Dup', directorySlug: existing.directory_slug });
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeInstanceOf(ProjectAssetCategoryError);
      expect(caught.code).toBe('SLUG_CONFLICT');
    });

    it('rejects invalid display name / slug input', () => {
      expect(() => service.add(project.id, { displayName: '', directorySlug: 'raw' }))
        .toThrow(AssetCategoryValidationError);
      expect(() => service.add(project.id, { displayName: 'Raw', directorySlug: 'Not Valid' }))
        .toThrow(AssetCategoryValidationError);
    });

    it('never removes a pre-existing directory when creation itself fails due to a race', () => {
      // Pre-create the destination out from under the service (simulates a
      // race between the case-insensitive preflight and the exclusive mkdir).
      fs.mkdirSync(path.join(absPath, 'raw'));
      fs.writeFileSync(path.join(absPath, 'raw', 'keep.txt'), 'keep');

      const preflightSpy = vi.spyOn(fs, 'readdirSync');
      // Let the case-insensitive preflight pass by pretending the dir isn't there yet.
      preflightSpy.mockImplementationOnce(() => []);

      try {
        expect(() => service.add(project.id, { displayName: 'Raw', directorySlug: 'raw' })).toThrow();
      } finally {
        preflightSpy.mockRestore();
      }

      expect(fs.existsSync(path.join(absPath, 'raw', 'keep.txt'))).toBe(true);
    });

    // A real SQLite commit-time failure happening AFTER the category
    // directory was already created inside the transaction.
    it('rolls back the inserted row and removes the created directory when the transaction fails at commit time', () => {
      const before = service.listForReorder(project.id);

      const spy = forceCommitFailureOn(assetCategoryRepository, 'addProjectCategory', 1, project.id);
      let caught;
      try {
        try {
          service.add(project.id, { displayName: 'Raw', directorySlug: 'raw' });
        } catch (err) {
          caught = err;
        }
      } finally {
        spy.mockRestore();
      }

      expect(caught).toBeInstanceOf(Error);
      expect(caught.message).toMatch(/FOREIGN KEY constraint failed/i);

      // Inserted row rolled back.
      expect(service.listForReorder(project.id)).toEqual(before);
      expectNoManifest();
      // The directory created inside the failed transaction was cleaned up.
      expect(fs.existsSync(path.join(absPath, 'raw'))).toBe(false);
    });
  });

  // ─── editDisplayName ───────────────────────────────────────────────

  describe('editDisplayName', () => {
    it('updates only the display name, with no filesystem change', () => {
      const [category] = service.listForReorder(project.id);

      const before = fs.readdirSync(absPath).sort();
      const updated = service.editDisplayName(project.id, category.id, { displayName: 'Renamed Display' });

      expect(updated.display_name).toBe('Renamed Display');
      expect(updated.directory_slug).toBe(category.directory_slug);
      expect(updated.id).toBe(category.id);
      expect(updated.display_order).toBe(category.display_order);
      expect(fs.readdirSync(absPath).sort()).toEqual(before);
      expectNoManifest();
    });

    it('rejects an invalid display name', () => {
      const [category] = service.listForReorder(project.id);
      expect(() => service.editDisplayName(project.id, category.id, { displayName: '' }))
        .toThrow(AssetCategoryValidationError);
    });

    it('throws AssetCategoryNotFoundError for an unknown category', () => {
      expect(() => service.editDisplayName(project.id, 999999, { displayName: 'X' }))
        .toThrow(AssetCategoryNotFoundError);
    });

  });

  // ─── setEnabled ────────────────────────────────────────────────────

  describe('setEnabled — disable', () => {
    it('preserves the directory and assets when disabling', () => {
      const [category] = service.listForReorder(project.id);
      const asset = assetRepository.upsert(project.id, `${category.directory_slug}/a.png`, {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 1, modifiedAt: null, categoryId: category.id,
      });

      const updated = service.setEnabled(project.id, category.id, false);

      expect(updated.enabled).toBe(0);
      expect(fs.existsSync(path.join(absPath, category.directory_slug))).toBe(true);
      expect(assetRepository.findById(asset.id)).toBeTruthy();
      expectNoManifest();
    });

  });

  describe('setEnabled — enable', () => {
    it('exclusively creates the directory when absent', () => {
      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: false });
      expect(fs.existsSync(path.join(absPath, 'raw'))).toBe(false);

      const updated = service.setEnabled(project.id, category.id, true);

      expect(updated.enabled).toBe(1);
      expect(fs.existsSync(path.join(absPath, 'raw'))).toBe(true);
    });

    it('validates an existing directory instead of recreating it', () => {
      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: false });
      fs.mkdirSync(path.join(absPath, 'raw'));
      fs.writeFileSync(path.join(absPath, 'raw', 'keep.txt'), 'keep');

      service.setEnabled(project.id, category.id, true);

      expect(fs.existsSync(path.join(absPath, 'raw', 'keep.txt'))).toBe(true);
    });

    it('rejects an existing file at the destination', () => {
      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: false });
      fs.writeFileSync(path.join(absPath, 'raw'), 'not a directory');

      expect(() => service.setEnabled(project.id, category.id, true)).toThrow();
    });

    it('never removes a pre-existing directory when enabling fails', () => {
      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: false });
      fs.mkdirSync(path.join(absPath, 'raw'));
      fs.writeFileSync(path.join(absPath, 'raw', 'keep.txt'), 'keep');

      const enableSpy = vi.spyOn(assetCategoryRepository, 'setProjectCategoryEnabled').mockImplementationOnce(() => {
        throw new Error('database write failed');
      });

      try {
        expect(() => service.setEnabled(project.id, category.id, true)).toThrow('database write failed');
      } finally {
        enableSpy.mockRestore();
      }

      expect(fs.existsSync(path.join(absPath, 'raw', 'keep.txt'))).toBe(true);
      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id).enabled).toBe(0);
    });

    it('rolls back a directory it created itself when enabling fails', () => {
      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: false });

      const enableSpy = vi.spyOn(assetCategoryRepository, 'setProjectCategoryEnabled').mockImplementationOnce(() => {
        // The directory was created before the database write.
        expect(fs.existsSync(path.join(absPath, 'raw'))).toBe(true);
        throw new Error('database write failed');
      });

      try {
        expect(() => service.setEnabled(project.id, category.id, true)).toThrow('database write failed');
      } finally {
        enableSpy.mockRestore();
      }

      expect(fs.existsSync(path.join(absPath, 'raw'))).toBe(false);
      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id).enabled).toBe(0);
      expectNoManifest();
    });

  });

  // ─── reorder ───────────────────────────────────────────────────────

  describe('reorder', () => {
    it('persists a full reorder in SQLite and writes no manifest', () => {
      const categories = service.listForReorder(project.id);
      const reversedIds = categories.map((c) => c.id).reverse();

      const reordered = service.reorder(project.id, reversedIds);

      expect(reordered.map((c) => c.id)).toEqual(reversedIds);
      expect(reordered.map((c) => c.display_order)).toEqual(reordered.map((_, i) => i));
      expect(service.listForReorder(project.id).map((c) => c.id)).toEqual(reversedIds);
      expectNoManifest();
    });

    it('preserves category metadata, asset assignments, browser preference, and directory identities', () => {
      const disabled = service.listForReorder(project.id)[0];
      service.setEnabled(project.id, disabled.id, false);
      const before = service.listForReorder(project.id);
      const assigned = before[1];
      const asset = assetRepository.upsert(project.id, `${assigned.directory_slug}/assigned.png`, {
        filename: 'assigned.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 1, modifiedAt: null, categoryId: assigned.id,
      });
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', assigned.id);

      const metadataBefore = before
        .map((category) => ({
          id: category.id,
          display_name: category.display_name,
          directory_slug: category.directory_slug,
          enabled: category.enabled,
        }))
        .sort((a, b) => a.id - b.id);
      const assignmentsBefore = db.prepare(`
        SELECT id, project_id, category_id, relative_path, filename
        FROM assets
        WHERE project_id = ?
        ORDER BY id
      `).all(project.id);
      const preferenceBefore = assetBrowserPreferenceRepository.findProjectPreference(project.id);
      const directoryIdentitiesBefore = new Map(before.map((category) => {
        const stats = fs.statSync(path.join(absPath, category.directory_slug));
        return [category.id, { dev: stats.dev, ino: stats.ino }];
      }));
      const orderedIds = [before[2].id, before[0].id, before[4].id, before[1].id, before[3].id];

      const reordered = service.reorder(project.id, orderedIds);

      expect(reordered.map((category) => category.id)).toEqual(orderedIds);
      expect(reordered.map((category) => category.display_order)).toEqual([0, 1, 2, 3, 4]);
      expect(reordered.map((category) => ({
        id: category.id,
        display_name: category.display_name,
        directory_slug: category.directory_slug,
        enabled: category.enabled,
      })).sort((a, b) => a.id - b.id)).toEqual(metadataBefore);
      expect(db.prepare(`
        SELECT id, project_id, category_id, relative_path, filename
        FROM assets
        WHERE project_id = ?
        ORDER BY id
      `).all(project.id)).toEqual(assignmentsBefore);
      expect(assetRepository.findById(asset.id).category_id).toBe(assigned.id);
      expect(assetBrowserPreferenceRepository.findProjectPreference(project.id)).toEqual(preferenceBefore);
      for (const category of before) {
        const stats = fs.statSync(path.join(absPath, category.directory_slug));
        expect({ dev: stats.dev, ino: stats.ino }).toEqual(directoryIdentitiesBefore.get(category.id));
      }
    });

    it('performs no filesystem changes', () => {
      const categories = service.listForReorder(project.id);
      const before = fs.readdirSync(absPath).sort();

      service.reorder(project.id, categories.map((c) => c.id).reverse());

      expect(fs.readdirSync(absPath).sort()).toEqual(before);
    });

    it('rejects a partial or unknown ID sequence and mutates nothing', () => {
      const categories = service.listForReorder(project.id);
      const ids = categories.map((c) => c.id);
      expect(() => service.reorder(project.id, ids.slice(1))).toThrow();
      expect(service.listForReorder(project.id)).toEqual(categories);
    });

    it('rejects empty, extra, and wrong-project sequences as validation errors', () => {
      const categories = service.listForReorder(project.id);
      const ids = categories.map((category) => category.id);
      const otherProject = projectService.create(validProjectInput({ title: 'Other Reorder Project' }));
      const [otherCategory] = service.listForReorder(otherProject.id);

      expect(() => service.reorder(project.id, [])).toThrow(AssetCategoryValidationError);
      expect(() => service.reorder(project.id, [...ids.slice(0, -1), 999999])).toThrow(AssetCategoryValidationError);
      expect(() => service.reorder(project.id, [otherCategory.id, ...ids.slice(1)])).toThrow(AssetCategoryValidationError);
      expect(service.listForReorder(project.id)).toEqual(categories);
    });

    it('rejects unsafe IDs before touching the project category set', () => {
      const categories = service.listForReorder(project.id);
      const ids = categories.map((category) => category.id);

      expect(() => service.reorder(project.id, [Number.MAX_SAFE_INTEGER + 1, ...ids.slice(1)])).toThrow(AssetCategoryValidationError);
      expect(service.listForReorder(project.id)).toEqual(categories);
    });

  });

  // ─── delete ────────────────────────────────────────────────────────

  describe('delete', () => {
    it('rejects deletion when a present asset references the category', () => {
      const [category] = service.listForReorder(project.id);
      assetRepository.upsert(project.id, `${category.directory_slug}/a.png`, {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 1, modifiedAt: null, categoryId: category.id,
      });

      let caught;
      try {
        service.delete(project.id, category.id);
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeInstanceOf(ProjectAssetCategoryError);
      expect(caught.code).toBe('HAS_ASSETS');
    });

    it('rejects deletion when a missing asset references the category', () => {
      const [category] = service.listForReorder(project.id);
      assetRepository.upsert(project.id, `${category.directory_slug}/a.png`, {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 1, modifiedAt: null, categoryId: category.id,
      });
      assetRepository.markAllMissing(project.id);

      expect(() => service.delete(project.id, category.id)).toThrow(ProjectAssetCategoryError);
    });

    it('rejects deletion of a non-empty directory', () => {
      const [category] = service.listForReorder(project.id);
      fs.writeFileSync(path.join(absPath, category.directory_slug, 'leftover.txt'), 'x');

      let caught;
      try {
        service.delete(project.id, category.id);
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeInstanceOf(ProjectAssetCategoryError);
      expect(caught.code).toBe('NOT_EMPTY');
      expect(fs.existsSync(path.join(absPath, category.directory_slug))).toBe(true);
    });

    it('rejects deletion when the category path is a file', () => {
      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: false });
      fs.writeFileSync(path.join(absPath, 'raw'), 'not a dir');

      expect(() => service.delete(project.id, category.id)).toThrow(ProjectAssetCategoryError);
    });

    it('succeeds when the directory is absent', () => {
      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: false });
      expect(fs.existsSync(path.join(absPath, 'raw'))).toBe(false);

      const result = service.delete(project.id, category.id);

      expect(result).toBe(true);
      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id)).toBeUndefined();
    });

    it('resets the selected project preference when deleting that category', async () => {
      const [category] = service.listForReorder(project.id);
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', category.id);

      expect(service.delete(project.id, category.id)).toBe(true);

      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id)).toBeUndefined();
      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode: 'inherit',
        categoryId: null,
      });
    });

    it('leaves a selected preference unchanged when deleting another category', async () => {
      const [selected, target] = service.listForReorder(project.id);
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', selected.id);

      expect(service.delete(project.id, target.id)).toBe(true);

      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode: 'category',
        categoryId: selected.id,
      });
    });

    it.each(['all', 'inherit'])('leaves a %s project preference unchanged when deleting a category', async (mode) => {
      const [category] = service.listForReorder(project.id);
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, mode, null);

      expect(service.delete(project.id, category.id)).toBe(true);

      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode,
        categoryId: null,
      });
    });

    it('retains a disabled selected category and resolves it again after re-enabling', async () => {
      const [category] = service.listForReorder(project.id);
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', category.id);

      service.setEnabled(project.id, category.id, false);
      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode: 'category',
        categoryId: category.id,
      });
      expect(await assetBrowserPreferenceService.resolveEffectiveCategory(project.id)).toMatchObject({
        fallback: true,
        effective: { kind: 'all', category: null },
      });

      service.setEnabled(project.id, category.id, true);
      expect(await assetBrowserPreferenceService.resolveEffectiveCategory(project.id)).toMatchObject({
        fallback: false,
        effective: { kind: 'category', category: { id: category.id } },
      });
    });

    it('leaves the preference unchanged when deletion is blocked by an asset assignment', async () => {
      const [category] = service.listForReorder(project.id);
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', category.id);
      assetRepository.upsert(project.id, `${category.directory_slug}/a.png`, {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 1, modifiedAt: null, categoryId: category.id,
      });

      expect(() => service.delete(project.id, category.id)).toThrow(ProjectAssetCategoryError);
      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode: 'category',
        categoryId: category.id,
      });
      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id)).toBeTruthy();
    });

    it('rolls back the category deletion when preference reset fails', async () => {
      const [category] = service.listForReorder(project.id);
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', category.id);
      const originalReset = assetBrowserPreferenceRepository.resetProjectPreferenceIfCategory.bind(
        assetBrowserPreferenceRepository
      );
      const resetSpy = vi.spyOn(assetBrowserPreferenceRepository, 'resetProjectPreferenceIfCategory')
        .mockImplementation((...args) => {
          originalReset(...args);
          throw new Error('preference reset failed');
        });

      try {
        expect(() => service.delete(project.id, category.id)).toThrow('preference reset failed');
      } finally {
        resetSpy.mockRestore();
      }

      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id)).toBeTruthy();
      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode: 'category',
        categoryId: category.id,
      });
      expect(fs.existsSync(path.join(absPath, category.directory_slug))).toBe(true);
    });

    it('rolls back the preference reset when category deletion fails', async () => {
      const [category] = service.listForReorder(project.id);
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', category.id);
      const originalDelete = assetCategoryRepository.deleteProjectCategoryAndCompact.bind(
        assetCategoryRepository
      );
      const deleteSpy = vi.spyOn(assetCategoryRepository, 'deleteProjectCategoryAndCompact')
        .mockImplementation((...args) => {
          originalDelete(...args);
          throw new Error('category deletion failed');
        });

      try {
        expect(() => service.delete(project.id, category.id)).toThrow('category deletion failed');
      } finally {
        deleteSpy.mockRestore();
      }

      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id)).toBeTruthy();
      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode: 'category',
        categoryId: category.id,
      });
      expect(fs.existsSync(path.join(absPath, category.directory_slug))).toBe(true);
    });

    it('cannot use a category ID from another project to reset this project preference', async () => {
      const [category] = service.listForReorder(project.id);
      const otherProject = projectService.create(validProjectInput({ title: 'Other Project' }));
      const [otherCategory] = assetCategoryRepository.listProjectCategories(otherProject.id);
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', category.id);

      expect(() => service.delete(project.id, otherCategory.id)).toThrow(AssetCategoryNotFoundError);
      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode: 'category',
        categoryId: category.id,
      });
      expect(assetCategoryRepository.findProjectCategoryById(otherProject.id, otherCategory.id)).toBeTruthy();
    });

    it('safely quarantines and removes an empty directory, compacting positions', () => {
      const categoriesBefore = service.listForReorder(project.id);
      const target = categoriesBefore[1];

      const result = service.delete(project.id, target.id);

      expect(result).toBe(true);
      expect(fs.existsSync(path.join(absPath, target.directory_slug))).toBe(false);
      // No leftover quarantine artifact.
      const leftover = fs.readdirSync(absPath).filter((name) => name.startsWith('.cc-cat-'));
      expect(leftover).toEqual([]);

      const after = service.listForReorder(project.id);
      expect(after.find((c) => c.id === target.id)).toBeUndefined();
      expect(after.map((c) => c.display_order)).toEqual(after.map((_, i) => i));
      expectNoManifest();
    });

    it('rejects deletion of a symlinked category path', () => {
      const symlinksSupported = (() => {
        try {
          const probe = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-symlink-probe-'));
          const target = path.join(probe, 't');
          const link = path.join(probe, 'l');
          fs.mkdirSync(target);
          fs.symlinkSync(target, link, 'junction');
          fs.rmSync(probe, { recursive: true, force: true });
          return true;
        } catch {
          return false;
        }
      })();
      if (!symlinksSupported) return;

      const category = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw', enabled: false });
      const realTarget = path.join(tmpDir, 'outside-target');
      fs.mkdirSync(realTarget);
      fs.symlinkSync(realTarget, path.join(absPath, 'raw'), 'junction');

      let caught;
      try {
        service.delete(project.id, category.id);
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeInstanceOf(ProjectAssetCategoryError);
      expect(caught.code).toBe('PATH_UNSAFE');
    });

    // Defect 2: filesystem mutations cannot participate in the SQLite
    // transaction, so the (already-proven-empty) directory is removed
    // BEFORE the category row is deleted. If the database transaction then
    // fails, the row survives but its directory is gone —
    // compensation must recreate that empty directory (or, if that isn't
    // safely possible, report the failure without touching the row).
    it('recreates the empty category directory when the database transaction fails after pre-commit removal', async () => {
      const [category] = service.listForReorder(project.id);
      const slug = category.directory_slug;
      const categoryPath = path.join(absPath, slug);
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', category.id);

      // The directory is proven empty and removed pre-commit; the row
      // deletion inside the database transaction then fails.
      const deleteSpy = vi.spyOn(assetCategoryRepository, 'deleteProjectCategoryAndCompact')
        .mockImplementationOnce(() => {
          expect(fs.existsSync(categoryPath)).toBe(false);
          throw new Error('database delete failed');
        });

      try {
        expect(() => service.delete(project.id, category.id)).toThrow('database delete failed');
      } finally {
        deleteSpy.mockRestore();
      }

      // Category row remains — the transaction rolled back.
      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id)).toBeTruthy();
      // The selected-category reset rolled back with the failed transaction.
      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode: 'category',
        categoryId: category.id,
      });
      expectNoManifest();
      // The empty directory was recreated as compensation.
      expect(fs.existsSync(categoryPath)).toBe(true);
      expect(fs.statSync(categoryPath).isDirectory()).toBe(true);
      expect(fs.readdirSync(categoryPath)).toEqual([]);
      // No leftover quarantine artifact.
      const leftover = fs.readdirSync(absPath).filter((name) => name.startsWith('.cc-cat-quarantine-'));
      expect(leftover).toEqual([]);
    });

    // A real SQLite commit-time failure happening after the category
    // directory was already removed pre-commit.
    it('restores the category row, order, selected preference, and directory when the transaction fails at commit time', async () => {
      const categoriesBefore = service.listForReorder(project.id);
      const target = categoriesBefore[1];
      assetBrowserPreferenceRepository.upsertProjectPreference(project.id, 'category', target.id);

      // Unrelated asset/release state that must be completely undisturbed.
      const otherCategory = categoriesBefore[0];
      const otherAsset = assetRepository.upsert(project.id, `${otherCategory.directory_slug}/kept.png`, {
        filename: 'kept.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 1, modifiedAt: null, categoryId: otherCategory.id,
      });
      const release = insertRelease(project.id, 'Kept Release');
      linkReleaseAsset(release.id, otherAsset.id);
      const releaseAssetsBefore = db.prepare('SELECT * FROM release_assets').all();

      const spy = forceCommitFailureOn(assetCategoryRepository, 'deleteProjectCategoryAndCompact', 1, project.id);
      let caught;
      try {
        try {
          service.delete(project.id, target.id);
        } catch (err) {
          caught = err;
        }
      } finally {
        spy.mockRestore();
      }

      // The original commit failure is what the caller sees.
      expect(caught).toBeInstanceOf(Error);
      expect(caught.message).toMatch(/FOREIGN KEY constraint failed/i);

      // Category row and order remain exactly as before.
      expect(service.listForReorder(project.id)).toEqual(categoriesBefore);
      // The selected-category reset rolled back with the failed transaction.
      expect(await assetBrowserPreferenceService.getProjectPreference(project.id)).toEqual({
        mode: 'category',
        categoryId: target.id,
      });
      expectNoManifest();
      // The category directory was recreated (empty) as compensation.
      const categoryPath = path.join(absPath, target.directory_slug);
      expect(fs.existsSync(categoryPath)).toBe(true);
      expect(fs.readdirSync(categoryPath)).toEqual([]);
      // No quarantine artifact remains after successful compensation.
      const leftover = fs.readdirSync(absPath).filter((name) => name.startsWith('.cc-cat-quarantine-'));
      expect(leftover).toEqual([]);
      // No asset or release association changed.
      expect(assetRepository.findById(otherAsset.id)).toBeTruthy();
      expect(db.prepare('SELECT * FROM release_assets').all()).toEqual(releaseAssetsBefore);
    });

    it('does not overwrite a competing artifact when post-failure recreation is blocked, and reports the compensation failure', () => {
      const errorLogs = [];
      const testLogger = { error: (msg) => errorLogs.push(msg) };
      const spiedService = makeService({ logger: testLogger });

      const [category] = spiedService.listForReorder(project.id);
      const slug = category.directory_slug;
      const categoryPath = path.join(absPath, slug);

      const deleteSpy = vi.spyOn(assetCategoryRepository, 'deleteProjectCategoryAndCompact')
        .mockImplementationOnce(() => {
          // A foreign actor claims the now-empty slug in the window
          // between pre-commit removal and the failed database write.
          fs.mkdirSync(categoryPath);
          fs.writeFileSync(path.join(categoryPath, 'competing.txt'), 'competing');
          throw new Error('database delete failed');
        });

      try {
        expect(() => spiedService.delete(project.id, category.id)).toThrow('database delete failed');
      } finally {
        deleteSpy.mockRestore();
      }

      // The competing artifact was never overwritten by compensation.
      expect(fs.existsSync(path.join(categoryPath, 'competing.txt'))).toBe(true);
      // Category row remains despite the directory being unavailable.
      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id)).toBeTruthy();
      // The compensation failure was logged, not thrown as the primary error.
      expect(errorLogs.some((msg) => msg.includes('could not recreate category directory'))).toBe(true);
    });

    it('never recursively deletes a category directory', () => {
      const rmSyncSpy = vi.spyOn(fs, 'rmSync');
      try {
        const created = service.add(project.id, { displayName: 'Temp', directorySlug: 'temp-cat', enabled: true });
        service.delete(project.id, created.id);
      } finally {
        rmSyncSpy.mockRestore();
      }
      expect(rmSyncSpy).not.toHaveBeenCalled();
    });

    it('throws AssetCategoryNotFoundError for an unknown category', () => {
      expect(() => service.delete(project.id, 999999)).toThrow(AssetCategoryNotFoundError);
    });

    // Defect 3: emptiness must be proven on the quarantined directory
    // (after the atomic move), not just on the original path beforehand.
    describe('race safety — content appearing around quarantine', () => {
      it('a file created after the preflight check but before/at quarantine prevents deletion', () => {
        const [category] = service.listForReorder(project.id);
        const slug = category.directory_slug;
        const categoryDirPath = path.join(absPath, slug);

        // The preflight readdirSync call (on the original path) is the
        // first one delete() makes; fake it reporting "empty", and use that
        // exact moment to drop a file in — simulating a concurrent actor
        // racing the check. The file travels into quarantine with the
        // directory and must still be caught by the post-quarantine check.
        const readdirSpy = vi.spyOn(fs, 'readdirSync').mockImplementationOnce(() => {
          fs.writeFileSync(path.join(categoryDirPath, 'concurrent.txt'), 'concurrent');
          return [];
        });

        let caught;
        try {
          try {
            service.delete(project.id, category.id);
          } catch (err) {
            caught = err;
          }
        } finally {
          readdirSpy.mockRestore();
        }

        expect(caught).toBeInstanceOf(ProjectAssetCategoryError);
        expect(caught.code).toBe('NOT_EMPTY');

        // Category row remains — the database was never touched.
        expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id)).toBeTruthy();

        // Restoration can never safely move content back (no portable
        // no-replace rename), so the file is not lost — it is left inside
        // the quarantined directory rather than silently discarded, and
        // the original slug path is left absent (never overwritten, and
        // never blindly restored either).
        const quarantineEntry = fs.readdirSync(absPath).find((name) => name.startsWith('.cc-cat-quarantine-'));
        expect(quarantineEntry).toBeTruthy();
        expect(fs.existsSync(path.join(absPath, quarantineEntry, 'concurrent.txt'))).toBe(true);
        expect(fs.existsSync(categoryDirPath)).toBe(false);
      });

      it('content appearing between the emptiness proof and pre-commit removal prevents deletion', () => {
        const [category] = service.listForReorder(project.id);
        const slug = category.directory_slug;

        // The authoritative emptiness proof (step 1) and the pre-commit
        // removal's own internal emptiness check (step 2) are two separate
        // readdirSync calls on the quarantine path. Let the first one see
        // genuinely empty (as it truly is), and use that exact moment to
        // drop a file in — so the second call, moments later, discovers it
        // before the database is ever touched.
        const originalReaddirSync = fs.readdirSync.bind(fs);
        let injected = false;
        const readdirSpy = vi.spyOn(fs, 'readdirSync').mockImplementation((p, ...rest) => {
          const result = originalReaddirSync(p, ...rest);
          if (!injected && typeof p === 'string' && p.includes('.cc-cat-quarantine-') && result.length === 0) {
            injected = true;
            fs.writeFileSync(path.join(p, 'late.txt'), 'late');
          }
          return result;
        });

        const rmSyncSpy = vi.spyOn(fs, 'rmSync');

        let caught;
        try {
          try {
            service.delete(project.id, category.id);
          } catch (err) {
            caught = err;
          }
        } finally {
          readdirSpy.mockRestore();
          rmSyncSpy.mockRestore();
        }

        expect(caught).toBeInstanceOf(ProjectAssetCategoryError);
        expect(caught.code).toBe('NOT_EMPTY');

        // Deletion did not commit.
        expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id).directory_slug).toBe(slug);

        // The late file is not lost — it is left inside the quarantine.
        const quarantineEntry = fs.readdirSync(absPath).find((name) => name.startsWith('.cc-cat-quarantine-'));
        expect(quarantineEntry).toBeTruthy();
        expect(fs.existsSync(path.join(absPath, quarantineEntry, 'late.txt'))).toBe(true);
        // Never removed recursively.
        expect(rmSyncSpy).not.toHaveBeenCalled();
      });
    });

    // Defect 2: a structured read failure from the removal helper (not a
    // raw filesystem exception) must prevent the database mutation and
    // surface as a controlled category error.
    it('a read failure during pre-commit quarantine removal prevents deletion and reports a controlled error', () => {
      const errorLogs = [];
      const testLogger = { error: (msg) => errorLogs.push(msg) };
      const spiedService = makeService({ logger: testLogger });

      const [category] = spiedService.listForReorder(project.id);
      const slug = category.directory_slug;

      // First quarantine readdirSync call is the service's own authoritative
      // emptiness proof (let it succeed normally); the second is
      // removeEmptyDirIfIdentityMatches' internal check — fail that one.
      const originalReaddirSync = fs.readdirSync.bind(fs);
      let quarantineReaddirCalls = 0;
      const readdirSpy = vi.spyOn(fs, 'readdirSync').mockImplementation((p, ...rest) => {
        if (typeof p === 'string' && p.includes('.cc-cat-quarantine-')) {
          quarantineReaddirCalls++;
          if (quarantineReaddirCalls === 2) {
            const err = new Error('permission denied');
            err.code = 'EACCES';
            throw err;
          }
        }
        return originalReaddirSync(p, ...rest);
      });

      let caught;
      try {
        try {
          spiedService.delete(project.id, category.id);
        } catch (err) {
          caught = err;
        }
      } finally {
        readdirSpy.mockRestore();
      }

      expect(caught).toBeInstanceOf(ProjectAssetCategoryError);
      expect(caught.code).toBe('NOT_EMPTY');
      // The controlled error never leaks the raw filesystem error or a path.
      expect(caught.message).not.toMatch(/EACCES|permission denied/i);
      expect(caught.message).not.toContain(absPath);

      // Database mutation never happened — category row remains.
      expect(assetCategoryRepository.findProjectCategoryById(project.id, category.id).directory_slug).toBe(slug);
      // Quarantine remains preserved.
      const quarantineEntry = fs.readdirSync(absPath).find((name) => name.startsWith('.cc-cat-quarantine-'));
      expect(quarantineEntry).toBeTruthy();
      // A safe, path-free log entry was emitted with the structured reason.
      expect(errorLogs.some((m) => m.includes('read-failed'))).toBe(true);
      expect(errorLogs.every((m) => !m.includes(absPath))).toBe(true);
    });
  });

  // ─── legacy project.json is not runtime authority ──────────────────

  describe('legacy project.json independence', () => {
    it('metadata-only mutations are database-only and need no project directory', () => {
      const [first, second] = service.listForReorder(project.id);
      fs.rmSync(absPath, { recursive: true, force: true });
      projectRepository.setProjectDir(project.id, null);

      service.editDisplayName(project.id, first.id, { displayName: 'No Dir Name' });
      service.setEnabled(project.id, second.id, false);
      const ids = service.listForReorder(project.id).map((c) => c.id).reverse();
      service.reorder(project.id, ids);

      const after = service.listForReorder(project.id);
      expect(after.map((c) => c.id)).toEqual(ids);
      expect(after.find((c) => c.id === first.id).display_name).toBe('No Dir Name');
      expect(after.find((c) => c.id === second.id).enabled).toBe(0);
      expect(fs.existsSync(absPath)).toBe(false);
    });

    it('never reads, rewrites, or imports an existing stale or corrupt legacy manifest', () => {
      for (const legacyBytes of [
        '{ corrupt',
        JSON.stringify({ schemaVersion: 99, id: project.id + 1, assetCategories: [] }) + String.fromCharCode(10),
      ]) {
        const manifestPath = path.join(absPath, MANIFEST_FILENAME);
        fs.writeFileSync(manifestPath, legacyBytes, 'utf8');
        const idsBefore = service.listForReorder(project.id).map((c) => c.id);

        const added = service.add(project.id, { displayName: 'Legacy Raw', directorySlug: 'legacy-raw' });
        service.editDisplayName(project.id, added.id, { displayName: 'Legacy Raw Renamed' });
        service.setEnabled(project.id, added.id, false);
        service.setEnabled(project.id, added.id, true);
        service.reorder(project.id, service.listForReorder(project.id).map((c) => c.id).reverse());
        service.delete(project.id, added.id);

        expect(fs.readFileSync(manifestPath, 'utf8')).toBe(legacyBytes);
        // SQLite category identities are unchanged by the round trip.
        expect(service.listForReorder(project.id).map((c) => c.id).sort((a, b) => a - b))
          .toEqual([...idsBefore].sort((a, b) => a - b));
        expect(fs.existsSync(path.join(absPath, 'legacy-raw'))).toBe(false);
      }
    });
  });

  // ─── global defaults isolation ─────────────────────────────────────

  it('never mutates global category defaults', () => {
    const defaultsBefore = categoryDefaultsOf(db).listDefaults();

    const added = service.add(project.id, { displayName: 'Raw', directorySlug: 'raw' });
    service.editDisplayName(project.id, added.id, { displayName: 'Renamed' });
    service.setEnabled(project.id, added.id, false);
    service.setEnabled(project.id, added.id, true);
    service.reorder(project.id, service.listForReorder(project.id).map((c) => c.id).reverse());
    service.delete(project.id, added.id);

    expect(categoryDefaultsOf(db).listDefaults()).toEqual(defaultsBefore);
  });
});
