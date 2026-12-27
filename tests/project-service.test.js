import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { pageDefaultsOf } from './helpers/saved-settings.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createAssetBrowserPreferenceRepository } from '../src/data/asset-browser-preference-repository.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { createApplicationLogger } from '../src/services/application-logger.js';
import { applicationLogsOf, loggerOver } from './helpers/application-logs.js';
import { createPageDefaultsService } from '../src/services/page-defaults-service.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import {
  createProjectService,
  ProjectValidationError,
  ProjectNotFoundError,
} from '../src/services/project-service.js';
import { MANIFEST_FILENAME, formatManifestJson, serializeManifest } from '../src/storage/manifest.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import {
  formatProjectDirName,
  resolveProjectDir,
  renameProjectDirSync,
  ensureNoConflict,
  createProjectCategoryDirs,
  verifyProjectDirOwnership,
} from '../src/storage/project-storage.js';
import { openTestDatabase } from './helpers/database.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { archiveProjectRecord, catalogueRecords } from './helpers/catalogue-records.js';

const BUILT_IN_PROJECT_TYPES = ['images', 'comic', 'animation', 'wallpaper'];

describe('project service', () => {
  let tmpDir;
  let db;
  let service;
  let projectOptionCatalogueService;
  let pageDefaultsService;
  let assetBrowserPreferenceRepository;
  let projectsRoot;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-service-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    const dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);
    const assetCategoryService = createAssetCategoryService(createAssetCategoryRepository(db));
    assetBrowserPreferenceRepository = createAssetBrowserPreferenceRepository(db);
    projectOptionCatalogueService = createTestProjectOptionCatalogueReader(db);
    pageDefaultsService = createPageDefaultsService({
      settings: createAppMetaRepository(db),
      projectOptionCatalogueService,
    });
    service = createProjectService(db, projectsRoot, {
      assetCategoryService,
      assetBrowserPreferenceRepository,
      pageDefaultsService,
      projectOptionCatalogueService,
      catalogueChanges: catalogueChangesOf(db),
    });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // ─── Dependency injection ───────────────────────────────────────────

  describe('asset-category dependency injection', () => {
    it('requires an assetCategoryService dependency', () => {
      expect(() => createProjectService(db, projectsRoot)).toThrow(
        'createProjectService requires an assetCategoryService dependency.'
      );
      expect(() => createProjectService(db, projectsRoot, {})).toThrow(
        'createProjectService requires an assetCategoryService dependency.'
      );
    });

    it('requires an assetBrowserPreferenceRepository dependency', () => {
      expect(() => createProjectService(db, projectsRoot, { assetCategoryService: {} })).toThrow(
        'createProjectService requires an assetBrowserPreferenceRepository dependency.'
      );
    });

    it('uses the exact injected assetCategoryService (a focused fake), not one it constructs itself', () => {
      let copyCallCount = 0;
      let listCallCount = 0;
      const fake = {
        copyDefaultsForProject(projectId) {
          copyCallCount++;
          return [{ display_name: 'Fake', directory_slug: 'fake', display_order: 0, enabled: 1, project_id: projectId }];
        },
        listProjectCategories() {
          listCallCount++;
          return [];
        },
      };
      const fakeService = createProjectService(db, projectsRoot, {
        assetCategoryService: fake,
        assetBrowserPreferenceRepository,
        pageDefaultsService,
        projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
      });

      const project = fakeService.create(validInput({ title: 'Fake DI Project' }));
      expect(copyCallCount).toBe(1);
      // The fake's categories drove directory creation.
      expect(fs.existsSync(path.join(projectsRoot, project.project_dir, 'fake'))).toBe(true);

      // A rename is a directory move plus SQLite update: it no longer
      // re-reads categories to publish a manifest.
      const renamed = fakeService.update(project.id, validInput({ title: 'Fake DI Project Renamed' }));
      expect(fs.existsSync(path.join(projectsRoot, renamed.project_dir, 'fake'))).toBe(true);
      expect(listCallCount).toBe(0);
    });
  });

  it('rejects a missing title', () => {
    expect(() => service.create(validInput({ title: '' }))).toThrow(ProjectValidationError);
    try {
      service.create(validInput({ title: '' }));
    } catch (err) {
      expect(err.errors.title).toBe('Title is required.');
    }
  });

  it('atomically rejects a missing requested tag before creating project state', () => {
    const tagRepository = catalogueRecords(db);
    const staleTag = tagRepository.create({
      displayName: 'Stale creation tag',
      normalizedName: 'stale creation tag',
    });
    tagRepository.deleteTag(staleTag.id);
    const expectedRoot = path.join(projectsRoot, formatProjectDirName(1, 'missing-requested-tag'));

    expect(() => service.create(validInput({ title: 'Missing Requested Tag' }), {
      tagIds: [staleTag.id],
    })).toThrow(ProjectValidationError);

    expect(service.repository.findBySlug('missing-requested-tag')).toBeUndefined();
    expect(db.prepare('SELECT COUNT(*) AS count FROM project_tags').get().count).toBe(0);
    expect(fs.existsSync(expectedRoot)).toBe(false);
  });

  it('atomically rejects update fields and tag replacement when a requested tag is missing', () => {
    const tagRepository = catalogueRecords(db);
    const originalTag = tagRepository.create({
      displayName: 'Original update tag',
      normalizedName: 'original update tag',
    });
    const staleTag = tagRepository.create({
      displayName: 'Stale update tag',
      normalizedName: 'stale update tag',
    });
    const retainedTag = tagRepository.create({
      displayName: 'Retained update tag',
      normalizedName: 'retained update tag',
    });
    const project = service.create(validInput({ title: 'Atomic Tagged Update' }), {
      tagIds: [originalTag.id],
    });
    tagRepository.deleteTag(staleTag.id);

    expect(() => service.update(project.id, validInput({
      title: 'Atomic Tagged Update',
      status: 'planned',
      projectType: 'comic',
    }), {
      tagIds: [staleTag.id, retainedTag.id],
    })).toThrow(ProjectValidationError);

    expect(service.repository.findById(project.id)).toEqual(expect.objectContaining({
      title: 'Atomic Tagged Update',
      status: 'tbd',
      project_type: 'images',
    }));
    expect(tagRepository.listProjectTags(project.id).map((tag) => tag.id)).toEqual([originalTag.id]);
  });

  it('preserves omitted update tags and replaces or clears explicitly supplied tags', () => {
    const tagRepository = catalogueRecords(db);
    const originalTag = tagRepository.create({
      displayName: 'Original compatible tag',
      normalizedName: 'original compatible tag',
    });
    const replacementTag = tagRepository.create({
      displayName: 'Replacement compatible tag',
      normalizedName: 'replacement compatible tag',
    });
    const project = service.create(validInput({ title: 'Compatible Tagged Update' }), {
      tagIds: [originalTag.id],
    });

    service.update(project.id, validInput({
      title: 'Compatible Tagged Update',
      status: 'planned',
    }));
    expect(tagRepository.listProjectTags(project.id).map((tag) => tag.id)).toEqual([originalTag.id]);

    service.update(project.id, validInput({
      title: 'Compatible Tagged Update',
      status: 'in-progress',
    }), {
      tagIds: [replacementTag.id, replacementTag.id],
    });
    expect(tagRepository.listProjectTags(project.id).map((tag) => tag.id)).toEqual([replacementTag.id]);

    service.update(project.id, validInput({
      title: 'Compatible Tagged Update',
      status: 'ready',
    }), { tagIds: [] });
    expect(tagRepository.listProjectTags(project.id)).toEqual([]);
  });

  describe('project type', () => {
    it('accepts a newly added catalogue type without reconstructing the service', () => {
      const { value } = catalogueRecords(db).addOption('projectType', {
        name: 'Interactive Story',
        color: '#123456',
      });

      expect(service.create(validInput({ projectType: value })).project_type).toBe(value);
    });

    it('resolves missing and empty create values from the saved Page Defaults', () => {
      pageDefaultsOf(db).saveDefault('new_project', 'status', 'ready');
      pageDefaultsOf(db).saveDefault('new_project', 'projectType', 'comic');
      const missing = service.create(validInput({ title: 'Missing Project Type' }));
      const empty = service.create(validInput({
        title: 'Empty Project Type',
        status: '',
        projectType: '',
      }));

      expect(missing.status).toBe('tbd');
      expect(missing.project_type).toBe('comic');
      expect(empty.status).toBe('ready');
      expect(empty.project_type).toBe('comic');
    });

    it('observes changed Status and Type defaults without reconstructing the service', () => {
      pageDefaultsOf(db).saveDefault('new_project', 'status', 'planned');
      pageDefaultsOf(db).saveDefault('new_project', 'projectType', 'comic');
      const first = service.create(validInput({
        title: 'First Dynamic Defaults',
        status: undefined,
        projectType: undefined,
      }));

      pageDefaultsOf(db).saveDefault('new_project', 'status', 'ready');
      pageDefaultsOf(db).saveDefault('new_project', 'projectType', 'animation');
      const second = service.create(validInput({
        title: 'Second Dynamic Defaults',
        status: undefined,
        projectType: undefined,
      }));

      expect([first.status, first.project_type]).toEqual(['planned', 'comic']);
      expect([second.status, second.project_type]).toEqual(['ready', 'animation']);
    });

    it('keeps explicit valid Status and Type authoritative over configured defaults', () => {
      pageDefaultsOf(db).saveDefault('new_project', 'status', 'planned');
      pageDefaultsOf(db).saveDefault('new_project', 'projectType', 'comic');

      const project = service.create(validInput({ status: 'ready', projectType: 'wallpaper' }));

      expect([project.status, project.project_type]).toEqual(['ready', 'wallpaper']);
    });

    it('fails clearly when either configured creation default is missing or stale', () => {
      db.prepare('UPDATE app_meta SET value = ? WHERE key = ?')
        .run('deleted-status', 'page_defaults.new_project.status');
      expect(() => service.create(validInput({
        title: 'Stale Status Default',
        status: undefined,
        projectType: 'images',
      }))).toThrowError(expect.objectContaining({
        errors: {
          status: 'The configured New Project Status default is missing or unavailable. Choose a valid default in Settings.',
        },
      }));

      db.prepare('UPDATE app_meta SET value = ? WHERE key = ?')
        .run('tbd', 'page_defaults.new_project.status');
      db.prepare('DELETE FROM app_meta WHERE key = ?')
        .run('page_defaults.new_project.project_type');
      expect(() => service.create(validInput({
        title: 'Missing Type Default',
        status: 'tbd',
        projectType: undefined,
      }))).toThrowError(expect.objectContaining({
        errors: {
          projectType: 'The configured New Project Type default is missing or unavailable. Choose a valid default in Settings.',
        },
      }));
      expect(db.prepare('SELECT COUNT(*) FROM projects').pluck().get()).toBe(0);
    });

    it('cannot resolve the system Archived status for ordinary creation', () => {
      db.prepare('UPDATE app_meta SET value = ? WHERE key = ?')
        .run('archived', 'page_defaults.new_project.status');

      expect(() => service.create(validInput({
        status: undefined,
        projectType: 'images',
      }))).toThrowError(expect.objectContaining({
        errors: expect.objectContaining({ status: expect.stringContaining('missing or unavailable') }),
      }));
    });

    it.each(BUILT_IN_PROJECT_TYPES)('accepts the %s project type on create', (projectType) => {
      const project = service.create(validInput({
        title: `Project Type ${projectType}`,
        projectType,
      }));

      expect(project.project_type).toBe(projectType);
    });

    it('rejects an invalid project type on create', () => {
      expect(() => service.create(validInput({ projectType: 'invalid-type' }))).toThrow(
        ProjectValidationError
      );
    });

    it('requires a Project option catalogue service dependency', () => {
      expect(() => createProjectService(db, projectsRoot, {
        assetCategoryService: {},
        assetBrowserPreferenceRepository,
      })).toThrow('createProjectService requires a projectOptionCatalogueService dependency.');
    });

    it('rejects an invalid injected Page Defaults service', () => {
      expect(() => createProjectService(db, projectsRoot, {
        assetCategoryService: {},
        assetBrowserPreferenceRepository,
        pageDefaultsService: {},
        projectOptionCatalogueService,
      })).toThrow('createProjectService received an invalid pageDefaultsService dependency.');
    });

    it('uses the same persisted Page Defaults service for direct callers', () => {
      const directService = createProjectService(db, projectsRoot, {
        assetCategoryService: createAssetCategoryService(createAssetCategoryRepository(db)),
        assetBrowserPreferenceRepository,
        projectOptionCatalogueService,
      });

      const project = directService.create(validInput({
        title: 'Direct Caller Defaults',
        status: undefined,
        projectType: undefined,
      }));
      expect([project.status, project.project_type]).toEqual(['tbd', 'images']);
    });

    it('rejects a catalogue type after it is deleted', () => {
      const { value } = catalogueRecords(db).addOption('projectType', {
        name: 'Temporary Type',
        color: '#123456',
      });
      catalogueRecords(db).deleteOption('projectType', value);

      expect(() => service.create(validInput({ projectType: value }))).toThrow(ProjectValidationError);
    });

    it('preserves an existing non-default type when update input omits it', () => {
      const project = service.create(validInput({
        title: 'Preserved Project Type',
        projectType: 'comic',
      }));

      const updated = service.update(project.id, validInput({
        title: 'Preserved Project Type',
        status: 'planned',
      }));

      expect(updated.project_type).toBe('comic');
    });

    it('treats an explicitly empty update type as no type change', () => {
      const project = service.create(validInput({
        title: 'Empty Update Project Type',
        projectType: 'comic',
      }));

      const updated = service.update(project.id, validInput({
        title: 'Empty Update Project Type',
        projectType: '',
      }));

      expect(updated.project_type).toBe('comic');
    });

    it('accepts changing to another valid project type', () => {
      const project = service.create(validInput({
        title: 'Changed Project Type',
        projectType: 'comic',
      }));

      const updated = service.update(project.id, validInput({
        title: 'Changed Project Type',
        projectType: 'animation',
      }));

      expect(updated.project_type).toBe('animation');
    });

    it('rejects an explicitly invalid project type on update', () => {
      const project = service.create(validInput({
        title: 'Invalid Update Project Type',
        projectType: 'comic',
      }));

      expect(() => service.update(project.id, validInput({
        title: 'Invalid Update Project Type',
        projectType: 'invalid-type',
      }))).toThrow(ProjectValidationError);
      expect(service.findById(project.id).project_type).toBe('comic');
    });
  });

  it('lists scan-eligible projects through the canonical active-project query', () => {
    const active = service.create(validInput({ title: 'Scan Active' }));
    const archived = service.create(validInput({ title: 'Scan Archived' }));
    archiveProjectRecord(db, archived.id);

    expect(service.listScanEligibleProjects()).toEqual([
      { id: active.id, title: 'Scan Active' },
    ]);
  });

  it('rejects archived status on create', () => {
    expect(() => service.create(validInput({ status: 'archived' }))).toThrow(ProjectValidationError);
  });

  it('rejects archived status on update', () => {
    const created = service.create(validInput({ title: 'Archive Test' }));
    expect(() => service.update(created.id, validInput({ status: 'archived' }))).toThrow(
      ProjectValidationError
    );
  });

  it('rejects an invalid status', () => {
    expect(() => service.create(validInput({ status: 'banana' }))).toThrow(ProjectValidationError);
  });

  it('rejects published as a project status', () => {
    expect(() => service.create(validInput({ status: 'published' }))).toThrow(ProjectValidationError);
    const project = service.create(validInput({ title: 'Status Update Project' }));
    expect(() => service.update(project.id, validInput({ status: 'published' })))
      .toThrow(ProjectValidationError);
  });

  it('ignores legacy priority input without exposing it in service-owned project shapes', () => {
    const project = service.create(validInput({ title: 'Legacy Priority Input', priority: 'urgent' }));
    expect(project).not.toHaveProperty('priority');

    const updated = service.update(project.id, validInput({
      title: 'Legacy Priority Input',
      status: 'planned',
      priority: 'high',
    }));
    expect(updated).not.toHaveProperty('priority');
    expect(service.findById(project.id)).not.toHaveProperty('priority');
  });

  it('ignores obsolete project scheduling input without validating or persisting it', () => {
    const createSpy = vi.spyOn(service.repository, 'create');
    const project = service.create(validInput({
      title: 'Legacy Scheduling Input',
      plannedDate: 'not-a-date',
      publishedDate: 'also-not-a-date',
      planned_date: '2026-08-15',
      published_date: '2026-09-01',
    }));

    const repositoryInput = createSpy.mock.calls[0][0];
    expect(repositoryInput).not.toHaveProperty('plannedDate');
    expect(repositoryInput).not.toHaveProperty('publishedDate');
    expect(repositoryInput).not.toHaveProperty('planned_date');
    expect(repositoryInput).not.toHaveProperty('published_date');
    expect(project).not.toHaveProperty('planned_date');
    expect(project).not.toHaveProperty('published_date');
    expect(service.findById(project.id)).not.toHaveProperty('planned_date');
    expect(service.findById(project.id)).not.toHaveProperty('published_date');
  });

  it('accepts a newly added catalogue status without reconstructing the service', () => {
    const { value } = catalogueRecords(db).addOption('status', {
      name: 'Awaiting Review',
      color: '#123456',
    });

    expect(service.create(validInput({ status: value })).status).toBe(value);
  });

  it('updates an existing project to current custom Status and Type values', () => {
    const project = service.create(validInput({ title: 'Custom Option Update' }));
    const status = catalogueRecords(db).addOption('status', {
      name: 'Client Approval',
      color: '#123456',
    });
    const projectType = catalogueRecords(db).addOption('projectType', {
      name: 'Interactive Novel',
      color: '#654321',
    });

    const updated = service.update(project.id, validInput({
      title: project.title,
      status: status.value,
      projectType: projectType.value,
    }));
    expect(updated).toEqual(expect.objectContaining({
      status: status.value,
      project_type: projectType.value,
    }));
  });

  it.each([
    { url: 'https://example.com/creator', label: 'non-Patreon HTTPS URL' },
    { url: 'http://example.com/creator', label: 'HTTP URL' },
    { url: 'https://patreon.com/creator', label: 'Patreon URL' },
    { url: 'https://mysite.patreon.com/creator', label: 'Patreon subdomain URL' },
  ])('accepts a valid $label', ({ url }) => {
    const project = service.create(validInput({ patreonUrl: url }));
    expect(project.patreon_url).toBe(url);
  });

  it.each([
    { url: 'example.com/creator', label: 'URL without a protocol' },
    { url: 'javascript:alert(1)', label: 'unsafe protocol' },
    { url: 'ftp://example.com/creator', label: 'unsupported protocol' },
    { url: 'https://[invalid', label: 'malformed URL' },
  ])('rejects a $label', ({ url }) => {
    expect(() => service.create(validInput({ patreonUrl: url }))).toThrow(ProjectValidationError);
  });

  it('allows an empty optional project link', () => {
    const project = service.create(validInput({ patreonUrl: '' }));
    expect(project.patreon_url).toBeNull();
  });

  it('validates the project link on update', () => {
    const created = service.create(validInput());
    const updated = service.update(created.id, validInput({ patreonUrl: 'http://example.com/edit' }));
    expect(updated.patreon_url).toBe('http://example.com/edit');

    expect(() => service.update(created.id, validInput({ patreonUrl: 'file:///tmp/project' }))).toThrow(
      ProjectValidationError
    );
  });

  it('generates a slug from the title', () => {
    const project = service.create(validInput({ title: 'Hello World!' }));
    expect(project.slug).toBe('hello-world');
  });

  it('handles slug collisions by rejecting the title', () => {
    service.create(validInput({ title: 'Collision' }));
    expect(() => service.create(validInput({ title: 'Collision' }))).toThrow(
      ProjectValidationError
    );
  });

  it('translates a database slug unique-constraint error into a validation error', () => {
    service.create(validInput({ title: 'Collision' }));
    const realSlugExists = service.repository.slugExists;
    service.repository.slugExists = () => false;
    try {
      expect(() => service.create(validInput({ title: 'Collision' }))).toThrow(
        ProjectValidationError
      );
      try {
        service.create(validInput({ title: 'Collision' }));
      } catch (err) {
        expect(err.errors.title).toBe('A project with this title already exists.');
      }
    } finally {
      service.repository.slugExists = realSlugExists;
    }
  });

  it('does not treat the same project as a slug collision on update', () => {
    const created = service.create(validInput({ title: 'Unchanged Title' }));
    const updated = service.update(created.id, validInput({ title: 'Unchanged Title' }));
    expect(updated.id).toBe(created.id);
  });

  it('throws ProjectNotFoundError when updating a missing project', () => {
    expect(() => service.update(999, validInput())).toThrow(ProjectNotFoundError);
  });

  it('rejects ordinary updates for legacy status-only archived projects before filesystem mutation', () => {
    const project = service.create(validInput({ title: 'Legacy Archived Update' }));
    const originalDir = project.project_dir;
    db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?").run(project.id);

    let error;
    try {
      service.update(project.id, validInput({ title: 'Must Not Rename' }));
    } catch (caught) {
      error = caught;
    }
    expect(error).toBeInstanceOf(ProjectValidationError);
    expect(error.errors).toEqual({ general: 'Archived projects cannot be edited.' });

    const unchanged = service.findById(project.id);
    expect(unchanged.title).toBe('Legacy Archived Update');
    expect(unchanged.status).toBe('archived');
    expect(unchanged.archived_at).toBeNull();
    expect(unchanged.project_dir).toBe(originalDir);
    expect(fs.existsSync(resolveProjectDir(projectsRoot, originalDir))).toBe(true);
  });

  it('archives an existing project', async () => {
    expect(projectOptionCatalogueService.getStatusCatalogue().map(({ value }) => value))
      .not.toContain('archived');
    const created = service.create(validInput());
    const archived = await service.archive(created.id);
    expect(archived.status).toBe('archived');
    expect(archived.archived_at).toBeTruthy();
  });

  it('throws ProjectNotFoundError when archiving a missing project', async () => {
    await expect(service.archive(999)).rejects.toThrow(ProjectNotFoundError);
  });

  it('refuses rename, archive and deletion while a coordinated operation of the project is active', async () => {
    const projectOperationCoordinator = createProjectOperationCoordinator();
    const coordinated = createProjectService(db, projectsRoot, {
      assetCategoryService: createAssetCategoryService(createAssetCategoryRepository(db)),
      assetBrowserPreferenceRepository,
      pageDefaultsService,
      projectOptionCatalogueService,
      projectOperationCoordinator,
      catalogueChanges: catalogueChangesOf(db),
    });
    const project = coordinated.create(validInput({ title: 'Coordinated' }));
    let finish;
    const active = projectOperationCoordinator.runAsync(project.id, () => new Promise((resolve) => { finish = resolve; }));
    for (const attempt of [
      async () => coordinated.update(project.id, validInput({ title: 'Renamed' })),
      () => coordinated.archive(project.id),
      async () => coordinated.deleteProject(project.id),
    ]) {
      await expect(attempt()).rejects.toThrow(expect.objectContaining({ code: 'PROJECT_OPERATION_IN_PROGRESS' }));
    }
    const unchanged = coordinated.findById(project.id);
    expect([unchanged.title, unchanged.project_dir, unchanged.archived_at])
      .toEqual(['Coordinated', project.project_dir, null]);
    expect(fs.existsSync(resolveProjectDir(projectsRoot, project.project_dir))).toBe(true);

    finish();
    await active;
    await vi.waitFor(() => expect(projectOperationCoordinator.isActive(project.id)).toBe(false));
    expect(coordinated.update(project.id, validInput({ title: 'Renamed' })).project_dir).not.toBe(project.project_dir);
    expect((await coordinated.archive(project.id)).archived_at).toBeTruthy();
    expect(coordinated.deleteProject(project.id)).toBeTruthy();
  });

  // ─── Filesystem creation flow ────────────────────────────────────────

  describe('filesystem creation', () => {
    function getProjectDir(project) {
      const dirName = formatProjectDirName(project.id, project.slug);
      // Status never participates — the project directory is a direct
      // child of PROJECTS_ROOT.
      const relPath = dirName;
      return { dirName, relPath, absPath: resolveProjectDir(projectsRoot, relPath) };
    }

    it('does not add priority to the database', () => {
      const project = service.create(validInput({ title: 'No Priority' }));
      expect(project).not.toHaveProperty('priority');
      expect(service.findById(project.id)).not.toHaveProperty('priority');
    });

    it('creates a database record and project directory', () => {
      const project = service.create(validInput({ title: 'FS Test' }));
      const { absPath } = getProjectDir(project);
      expect(fs.existsSync(absPath)).toBe(true);
      expect(fs.statSync(absPath).isDirectory()).toBe(true);

      // Verify the record exists
      const found = service.findById(project.id);
      expect(found).toBeTruthy();
      expect(found.slug).toBe('fs-test');
    });

    it('produces the same flat path shape for every status', () => {
      for (const status of ['tbd', 'planned', 'in-progress', 'ready']) {
        const project = service.create(validInput({ title: `Status Shape ${status}`, status }));
        const { relPath, absPath } = getProjectDir(project);

        expect(relPath).toBe(formatProjectDirName(project.id, project.slug));
        expect(relPath.split(path.sep)).toHaveLength(1);
        expect(path.dirname(absPath)).toBe(path.resolve(projectsRoot));
        expect(fs.existsSync(absPath)).toBe(true);
        expect(fs.statSync(absPath).isDirectory()).toBe(true);
      }
    });

    it('uses a six-digit ID prefix in the directory name', () => {
      const project = service.create(validInput({ title: 'Prefix Test' }));
      const { dirName } = getProjectDir(project);
      expect(dirName).toMatch(/^\d{6}-/);
      expect(dirName.startsWith(String(project.id).padStart(6, '0'))).toBe(true);
    });

    it('creates a category directory for each enabled default', () => {
      const expectedSubdirs = ['final', 'wip', 'krz', 'wm', 'wm-lq'];
      const project = service.create(validInput({ title: 'Subdirs Test' }));
      const { absPath } = getProjectDir(project);

      for (const sub of expectedSubdirs) {
        const subPath = path.join(absPath, sub);
        expect(fs.existsSync(subPath)).toBe(true);
        expect(fs.statSync(subPath).isDirectory()).toBe(true);
      }

      expect(fs.existsSync(path.join(absPath, 'exports', 'full'))).toBe(false);
      expect(fs.existsSync(path.join(absPath, 'exports', 'web'))).toBe(false);
    });

    it('creates no project.json; the new project is fully usable from SQLite state alone', () => {
      const project = service.create(validInput({
        title: 'Manifest Free Create',
        description: 'Desc content',
        notes: 'Note content',
        status: 'planned',
        patreonUrl: 'https://patreon.com/creator',
      }));
      const { absPath } = getProjectDir(project);

      expect(fs.existsSync(path.join(absPath, MANIFEST_FILENAME))).toBe(false);
      expect(fs.readdirSync(absPath).sort()).toEqual(['.creatorcrate-owner', 'final', 'krz', 'wip', 'wm', 'wm-lq']);
      expect(service.findById(project.id)).toMatchObject({
        title: 'Manifest Free Create',
        slug: 'manifest-free-create',
        description: 'Desc content',
        notes: 'Note content',
        status: 'planned',
        patreon_url: 'https://patreon.com/creator',
        project_dir: formatProjectDirName(project.id, 'manifest-free-create'),
      });

      // Ordinary follow-up operations work without any manifest.
      const edited = service.update(project.id, validInput({
        title: 'Manifest Free Create',
        description: 'Edited',
      }));
      expect(edited.description).toBe('Edited');
      const renamed = service.update(project.id, validInput({ title: 'Manifest Free Renamed' }));
      const renamedPath = resolveProjectDir(projectsRoot, renamed.project_dir);
      expect(fs.existsSync(renamedPath)).toBe(true);
      expect(fs.existsSync(path.join(renamedPath, MANIFEST_FILENAME))).toBe(false);
    });

    it('stores the relative path in the database', () => {
      const project = service.create(validInput({ title: 'Rel Path Test', status: 'tbd' }));
      const { relPath } = getProjectDir(project);
      expect(project.project_dir).toBe(relPath);
      expect(relPath.split(path.sep)).toHaveLength(1);

      // Verify it's stored in the DB
      const found = service.findById(project.id);
      expect(found.project_dir).toBe(relPath);
    });

    it('removes the database record when filesystem directory creation fails', () => {
      // Inject mkdirSync failure
      const mkdirSpy = vi.spyOn(fs, 'mkdirSync').mockImplementation(() => {
        throw new Error('disk full');
      });

      expect(() => service.create(validInput({ title: 'Mkdir Fail' }))).toThrow(
        'Project creation failed'
      );

      mkdirSpy.mockRestore();

      // Verify no DB record was left
      const project = service.repository.findBySlug('mkdir-fail');
      expect(project).toBeUndefined();
    });

    it('removes the directory and database record when setProjectDir fails', () => {
      // Spy on setProjectDir to inject failure
      const setDirSpy = vi.spyOn(service.repository, 'setProjectDir').mockImplementation(() => {
        throw new Error('DB update failed');
      });

      expect(() => service.create(validInput({ title: 'SetDir Fail' }))).toThrow(
        'Project creation failed'
      );

      setDirSpy.mockRestore();

      // Verify DB record was removed
      const project = service.repository.findBySlug('setdir-fail');
      expect(project).toBeUndefined();

      // Verify no directory exists for this slug
      const entries = fs.readdirSync(projectsRoot);
      const matching = entries.filter((e) => e.endsWith('-setdir-fail'));
      expect(matching).toHaveLength(0);
    });

    it('does not delete unrelated directories during rollback', () => {
      // Create a legitimate project first
      const legit = service.create(validInput({ title: 'Keep Me' }));

      // Now try to create a project that fails after its directory exists
      const setDirSpy = vi.spyOn(service.repository, 'setProjectDir').mockImplementation(() => {
        throw new Error('DB update failed');
      });

      expect(() => service.create(validInput({ title: 'Remove Fail' }))).toThrow(
        'Project creation failed'
      );

      setDirSpy.mockRestore();
      expect(fs.readdirSync(projectsRoot).filter((e) => e.endsWith('-remove-fail'))).toHaveLength(0);

      // Verify legitimate project still exists
      const found = service.findBySlug('keep-me');
      expect(found).toBeTruthy();
      const { absPath: legitPath } = getProjectDir(found);
      expect(fs.existsSync(legitPath)).toBe(true);
    });

    it('HTTP creation redirects only after success', () => {
      // This test verifies the service returns the project with project_dir set
      const project = service.create(validInput({ title: 'Redirect Check' }));
      expect(project.id).toBeGreaterThan(0);
      expect(project.project_dir).toBeTruthy();
    });

    it('existing Phase 2 validation still works', () => {
      // Verify that validation errors still prevent creation
      expect(() => service.create(validInput({ title: '' }))).toThrow(ProjectValidationError);
      expect(() => service.create(validInput({ status: 'archived' }))).toThrow(
        ProjectValidationError
      );
      expect(() => service.create(validInput({ status: 'banana' }))).toThrow(
        ProjectValidationError
      );
    });
  });

  // ─── Filesystem update flow ────────────────────────────────────────

  describe('filesystem update', () => {
    function getProjectDir(project) {
      const dirName = formatProjectDirName(project.id, project.slug);
      const relPath = dirName;
      return { dirName, relPath, absPath: resolveProjectDir(projectsRoot, relPath) };
    }

    function createTestProject(overrides = {}) {
      return service.create(validInput(overrides));
    }

    it('pure status-only update is DB-only and writes no manifest', () => {
      const project = createTestProject({ title: 'Meta Edit', status: 'tbd' });
      const { absPath: originalPath, relPath: originalRel } = getProjectDir(project);

      // Add a custom file to prove directory identity
      const userFile = path.join(originalPath, 'user-data.txt');
      fs.writeFileSync(userFile, 'custom content');

      const manifestPath = path.join(originalPath, MANIFEST_FILENAME);

      const updated = service.update(project.id, validInput({
        title: 'Meta Edit',
        status: 'in-progress',
      }));

      // Directory was NOT moved or touched
      const { absPath, relPath } = getProjectDir(updated);
      expect(absPath).toBe(originalPath);
      expect(relPath).toBe(originalRel);
      expect(updated.project_dir).toBe(originalRel);
      expect(fs.existsSync(originalPath)).toBe(true);
      expect(fs.existsSync(userFile)).toBe(true);
      expect(fs.readFileSync(userFile, 'utf8')).toBe('custom content');

      // Status lives only in the database — no manifest is written
      expect(updated.status).toBe('in-progress');
      expect(service.findById(project.id).status).toBe('in-progress');
      expect(fs.existsSync(manifestPath)).toBe(false);
    });

    it('type-only update is DB-only and writes no manifest', () => {
      const project = createTestProject({
        title: 'Type Only Edit',
        projectType: 'comic',
      });
      const { absPath: originalPath, relPath: originalRel } = getProjectDir(project);
      const manifestPath = path.join(originalPath, MANIFEST_FILENAME);
      const userFile = path.join(originalPath, 'user-data.txt');
      fs.writeFileSync(userFile, 'custom content');

      const updated = service.update(project.id, validInput({
        title: 'Type Only Edit',
        projectType: 'wallpaper',
      }));

      expect(updated.project_type).toBe('wallpaper');
      expect(updated.project_dir).toBe(originalRel);
      expect(fs.existsSync(userFile)).toBe(true);
      expect(fs.readFileSync(userFile, 'utf8')).toBe('custom content');
      expect(fs.existsSync(manifestPath)).toBe(false);
    });

    it('metadata-only update is DB-only and writes no project.json', () => {
      const project = createTestProject({ title: 'Meta Only', description: 'Old desc' });
      const { absPath: originalPath, relPath: originalRel } = getProjectDir(project);

      // Change only description/notes/link — title/slug/status unchanged
      const updated = service.update(project.id, validInput({
        title: 'Meta Only',
        description: 'New description',
        notes: 'New notes',
        patreonUrl: 'https://patreon.com/new',
      }));

      // No rename — directory and project_dir unchanged
      const { absPath, relPath } = getProjectDir(updated);
      expect(absPath).toBe(originalPath);
      expect(relPath).toBe(originalRel);
      expect(updated.project_dir).toBe(originalRel);

      // SQLite holds the new values; no manifest appears
      expect(service.findById(project.id)).toMatchObject({
        description: 'New description',
        notes: 'New notes',
        patreon_url: 'https://patreon.com/new',
        status: 'tbd',
      });
      expect(fs.existsSync(path.join(originalPath, MANIFEST_FILENAME))).toBe(false);
    });

    it('metadata-only update neither rewrites nor imports a stale or corrupt legacy manifest', () => {
      const staleProject = createTestProject({ title: 'Stale Legacy', description: 'DB desc' });
      const { absPath: stalePath } = getProjectDir(staleProject);
      const staleBytes = formatManifestJson(serializeManifest({
        ...staleProject,
        title: 'Legacy Title',
        description: 'Legacy desc',
        notes: 'Legacy notes',
        patreon_url: 'https://legacy.example/',
      }));
      const staleManifestPath = plantLegacyManifest(stalePath, staleBytes);

      const corruptProject = createTestProject({ title: 'Corrupt Legacy' });
      const { absPath: corruptPath } = getProjectDir(corruptProject);
      const corruptManifestPath = plantLegacyManifest(corruptPath, '{ not json');

      const updatedStale = service.update(staleProject.id, validInput({
        title: 'Stale Legacy',
        description: 'Newer DB desc',
      }));
      const updatedCorrupt = service.update(corruptProject.id, validInput({
        title: 'Corrupt Legacy',
        notes: 'Edited notes',
      }));

      // SQLite wins; nothing was imported from the legacy sidecar
      expect(updatedStale).toMatchObject({
        title: 'Stale Legacy',
        description: 'Newer DB desc',
        notes: 'Some notes',
        patreon_url: null,
      });
      expect(updatedCorrupt.notes).toBe('Edited notes');

      // Legacy files are left byte-identical
      expect(fs.readFileSync(staleManifestPath, 'utf8')).toBe(staleBytes);
      expect(fs.readFileSync(corruptManifestPath, 'utf8')).toBe('{ not json');
    });

    it('status-only update succeeds when the project directory is missing', () => {
      const project = createTestProject({ title: 'Missing Dir Status', status: 'tbd' });
      const { relPath: originalRel } = getProjectDir(project);

      // Remove the directory entirely
      fs.rmSync(resolveProjectDir(projectsRoot, originalRel), { recursive: true, force: true });

      const updated = service.update(project.id, validInput({
        title: 'Missing Dir Status',
        status: 'ready',
      }));

      // DB-only transition succeeds without any filesystem inspection
      expect(updated.status).toBe('ready');
      expect(updated.project_dir).toBe(originalRel);
      expect(service.findById(project.id).status).toBe('ready');
      expect(service.findById(project.id).project_dir).toBe(originalRel);
    });

    it('title change renames the directory (slug change)', () => {
      const project = createTestProject({ title: 'Old Title' });
      const { absPath: oldPath } = getProjectDir(project);

      // Create a custom file to prove contents survive
      const userFile = path.join(oldPath, 'user-data.txt');
      fs.writeFileSync(userFile, 'surviving content');

      const updated = service.update(project.id, validInput({ title: 'New Title' }));

      // Directory was renamed
      const { absPath: newPath } = getProjectDir(updated);
      expect(newPath).not.toBe(oldPath);
      expect(fs.existsSync(oldPath)).toBe(false);
      expect(fs.existsSync(newPath)).toBe(true);

      // Custom file survived the rename
      expect(fs.existsSync(path.join(newPath, 'user-data.txt'))).toBe(true);
      expect(fs.readFileSync(path.join(newPath, 'user-data.txt'), 'utf8')).toBe('surviving content');

      // No manifest is created by a rename
      expect(fs.existsSync(path.join(newPath, MANIFEST_FILENAME))).toBe(false);

      // DB has updated project_dir
      expect(updated.project_dir).toBeTruthy();
      const found = service.findById(updated.id);
      expect(found.project_dir).toBe(updated.project_dir);
    });

    it('combined title/status change renames only because of the title', () => {
      const project = createTestProject({ title: 'Combined Start', status: 'planned' });
      const { absPath: oldPath } = getProjectDir(project);

      // Custom file
      const userFile = path.join(oldPath, 'final', 'asset.blend');
      fs.writeFileSync(userFile, 'blend file');

      const updated = service.update(project.id, validInput({
        title: 'Combined Final',
        status: 'ready',
      }));

      const { absPath: newPath, relPath: newRel } = getProjectDir(updated);
      expect(fs.existsSync(oldPath)).toBe(false);
      expect(fs.existsSync(newPath)).toBe(true);
      // Flat rename: the new directory name is the formatted ID + new slug
      expect(newRel).toBe(formatProjectDirName(project.id, 'combined-final'));
      expect(newRel.split(path.sep)).toHaveLength(1);
      expect(updated.project_dir).toBe(newRel);

      // Custom file in subdirectory survived
      expect(fs.existsSync(path.join(newPath, 'final', 'asset.blend'))).toBe(true);
      expect(fs.readFileSync(path.join(newPath, 'final', 'asset.blend'), 'utf8')).toBe('blend file');

      // No manifest is created at the new location
      expect(fs.existsSync(path.join(newPath, MANIFEST_FILENAME))).toBe(false);

      // Status is DB-only
      expect(updated.status).toBe('ready');
      expect(service.findById(project.id).status).toBe('ready');
    });

    it('existing manually added files survive rename', () => {
      const project = createTestProject({ title: 'Files Survive Rename' });
      const { absPath: oldPath } = getProjectDir(project);

      const extraFiles = [
        'extra-file.txt',
        path.join('source', 'custom-asset.fbx'),
        path.join('references', 'concept.jpg'),
        path.join('extras', 'notes.md'),
      ];
      for (const f of extraFiles) {
        const fullPath = path.join(oldPath, f);
        fs.mkdirSync(path.dirname(fullPath), { recursive: true });
        fs.writeFileSync(fullPath, `content of ${f}`);
      }

      const updated = service.update(project.id, validInput({ title: 'Renamed With Files' }));
      const { absPath: newPath } = getProjectDir(updated);

      for (const f of extraFiles) {
        const fullPath = path.join(newPath, f);
        expect(fs.existsSync(fullPath)).toBe(true);
        expect(fs.readFileSync(fullPath, 'utf8')).toBe(`content of ${f}`);
      }
    });

    it('existing manually added files survive a combined title/status change', () => {
      const project = createTestProject({ title: 'Files Survive Move', status: 'tbd' });
      const { absPath: oldPath } = getProjectDir(project);

      const extraFiles = ['custom.sprite', path.join('exports', 'full', 'render.png')];
      for (const f of extraFiles) {
        const fullPath = path.join(oldPath, f);
        fs.mkdirSync(path.dirname(fullPath), { recursive: true });
        fs.writeFileSync(fullPath, `content`);
      }

      const updated = service.update(project.id, validInput({
        title: 'Files Survive Move Renamed',
        status: 'ready',
      }));
      const { absPath: newPath } = getProjectDir(updated);

      for (const f of extraFiles) {
        expect(fs.existsSync(path.join(newPath, f))).toBe(true);
      }
    });

    it('destination conflict leaves prior state intact', () => {
      const project = createTestProject({ title: 'Conflict Src', status: 'tbd' });
      const { absPath: srcPath } = getProjectDir(project);

      // Create a directory at the target path to simulate a conflict
      // Target: "0000XX-conflict-dst" (flat, direct child of PROJECTS_ROOT)
      const conflictDir = path.join(projectsRoot,
        formatProjectDirName(project.id, 'conflict-dst'));
      fs.mkdirSync(conflictDir, { recursive: true });
      fs.writeFileSync(path.join(conflictDir, 'placeholder'), 'exists');

      // EnsureNoConflict blocks the rename since the target already exists
      expect(() => service.update(project.id, validInput({
        title: 'Conflict Dst', // slug change → flat rename into the conflict dir
        status: 'in-progress',
      }))).toThrow(/exists|conflict|failed/i);

      // Original directory is untouched
      expect(fs.existsSync(srcPath)).toBe(true);
      expect(fs.readdirSync(srcPath).length).toBeGreaterThan(0);

      // DB still has original values
      const found = service.findById(project.id);
      expect(found.title).toBe('Conflict Src');
      expect(found.status).toBe('tbd');
      expect(found.project_dir).toBeTruthy();

      // The conflicting directory is untouched
      expect(fs.readdirSync(conflictDir)).toEqual(['placeholder']);
      expect(fs.readFileSync(path.join(conflictDir, 'placeholder'), 'utf8')).toBe('exists');
    });

    it('legacy priority and scheduling input are not treated as metadata changes', () => {
      const project = createTestProject({ title: 'No Slug Change' });
      const { absPath: originalPath, relPath: originalRel } = getProjectDir(project);
      const updateSpy = vi.spyOn(service.repository, 'update');

      const updated = service.update(project.id, validInput({
        title: 'No Slug Change', // same title = same slug
        status: 'tbd',           // same status
        priority: 'high',        // legacy input is ignored
        plannedDate: 'not-a-date',
        publishedDate: 'also-not-a-date',
        planned_date: '2026-08-15',
        published_date: '2026-09-01',
      }));

      const repositoryInput = updateSpy.mock.calls[0][1];
      expect(repositoryInput).not.toHaveProperty('plannedDate');
      expect(repositoryInput).not.toHaveProperty('publishedDate');
      expect(repositoryInput).not.toHaveProperty('planned_date');
      expect(repositoryInput).not.toHaveProperty('published_date');
      const { absPath } = getProjectDir(updated);
      expect(absPath).toBe(originalPath);
      expect(fs.existsSync(originalPath)).toBe(true);
      // No rename happened — original path still valid
      expect(fs.statSync(originalPath).isDirectory()).toBe(true);

      // Project_dir unchanged
      expect(updated.project_dir).toBe(originalRel);
      expect(fs.existsSync(path.join(originalPath, MANIFEST_FILENAME))).toBe(false);
    });

    it('unchanged status causes no move', () => {
      const project = createTestProject({ title: 'No Status Change', status: 'planned' });
      const { absPath } = getProjectDir(project);

      // Add a file
      fs.writeFileSync(path.join(absPath, 'proof.txt'), 'still here');

      const updated = service.update(project.id, validInput({
        title: 'No Status Change', // same slug
        status: 'planned',         // same status
        description: 'Only desc changed',
      }));

      const { absPath: afterPath } = getProjectDir(updated);
      expect(afterPath).toBe(absPath);
      expect(fs.existsSync(path.join(absPath, 'proof.txt'))).toBe(true);
    });

    it('database is authoritative after a title/status rename', () => {
      const project = createTestProject({
        title: 'Agreement Test',
        status: 'tbd',
        description: 'Original desc',
      });

      const updated = service.update(project.id, validInput({
        title: 'Agreement Test Renamed',
        status: 'ready',
        description: 'New desc',
        plannedDate: 'ignored-legacy-value',
      }));

      expect(service.findById(project.id)).toMatchObject({
        id: project.id,
        title: 'Agreement Test Renamed',
        slug: 'agreement-test-renamed',
        status: 'ready',
        description: 'New desc',
        project_dir: formatProjectDirName(project.id, 'agreement-test-renamed'),
      });
      expect(updated).not.toHaveProperty('priority');
      expect(updated).not.toHaveProperty('planned_date');
      expect(updated).not.toHaveProperty('published_date');

      const { absPath } = getProjectDir(updated);
      expect(fs.existsSync(path.join(absPath, MANIFEST_FILENAME))).toBe(false);
    });

    describe('rename with a legacy project.json present', () => {
      function listCategoryIdentity(projectId) {
        return db.prepare(`
          SELECT id, directory_slug, display_order, enabled
          FROM project_asset_categories
          WHERE project_id = ?
          ORDER BY display_order
        `).all(projectId);
      }

      function renameWithLegacyManifest(title, manifestContentFor) {
        const project = createTestProject({ title });
        const { absPath: oldPath } = getProjectDir(project);
        const categoriesBefore = listCategoryIdentity(project.id);
        const bytes = manifestContentFor(project);
        plantLegacyManifest(oldPath, bytes);

        const updated = service.update(project.id, validInput({ title: `${title} Renamed` }));
        const { absPath: newPath } = getProjectDir(updated);

        expect(updated.id).toBe(project.id);
        expect(updated.project_dir).toBe(formatProjectDirName(project.id, updated.slug));
        expect(fs.existsSync(oldPath)).toBe(false);
        expect(fs.statSync(newPath).isDirectory()).toBe(true);
        // The legacy file moved with its directory, byte-identical; it was
        // neither validated, rewritten, nor imported.
        expect(fs.readFileSync(path.join(newPath, MANIFEST_FILENAME), 'utf8')).toBe(bytes);
        expect(service.findById(project.id).title).toBe(`${title} Renamed`);
        // Category identities/order are unchanged by the rename.
        expect(listCategoryIdentity(project.id)).toEqual(categoriesBefore);
      }

      it('renames when the legacy manifest is malformed JSON', () => {
        renameWithLegacyManifest('Malformed Legacy', () => '{"schemaVersion": 3, "id": ');
      });

      it('renames when the legacy manifest has an unsupported schema version', () => {
        renameWithLegacyManifest('Unsupported Legacy', (project) => formatManifestJson({
          ...serializeManifest(project),
          schemaVersion: 1,
        }));
      });

      it('renames when the legacy manifest is structurally invalid', () => {
        renameWithLegacyManifest('Invalid Legacy', (project) => {
          const manifest = serializeManifest(project);
          delete manifest.assetCategories;
          return formatManifestJson(manifest);
        });
      });

      it('renames when the legacy manifest carries stale business fields', () => {
        renameWithLegacyManifest('Stale Fields Legacy', (project) => formatManifestJson(serializeManifest({
          ...project,
          title: 'Ancient Title',
          slug: 'ancient-title',
          description: 'Ancient',
        })));
      });

      it('renames when the legacy manifest names a different project ID', () => {
        renameWithLegacyManifest('Mismatched Legacy', (project) => formatManifestJson(serializeManifest({
          ...project,
          id: project.id + 9999,
        })));
      });
    });

    describe('rename ownership protections without any manifest', () => {
      it('refuses a stored directory whose name does not carry the project ID', () => {
        const project = createTestProject({ title: 'Foreign Stored Dir' });
        const foreignDir = path.join(projectsRoot, '000999-foreign');
        fs.mkdirSync(foreignDir);
        fs.writeFileSync(path.join(foreignDir, 'keep.txt'), 'foreign');
        service.repository.setProjectDir(project.id, '000999-foreign');

        expect(() => service.update(project.id, validInput({ title: 'Foreign Stored Dir Renamed' })))
          .toThrow('Project directory ownership verification failed');

        expect(fs.readFileSync(path.join(foreignDir, 'keep.txt'), 'utf8')).toBe('foreign');
        expect(service.findById(project.id)).toMatchObject({
          title: 'Foreign Stored Dir',
          project_dir: '000999-foreign',
        });
      });

      it('refuses a stored directory path that escapes or nests below PROJECTS_ROOT', () => {
        const project = createTestProject({ title: 'Escaping Stored Dir' });
        const original = project.project_dir;
        for (const unsafe of [`../${original}`, `nested/${original}`]) {
          service.repository.setProjectDir(project.id, unsafe);
          expect(() => service.update(project.id, validInput({ title: 'Escaping Stored Dir Renamed' })))
            .toThrow(/PROJECTS_ROOT/);
          expect(service.findById(project.id).title).toBe('Escaping Stored Dir');
        }
        expect(fs.existsSync(path.join(projectsRoot, original))).toBe(true);
      });

      it('refuses a source that is a file rather than a directory', () => {
        const project = createTestProject({ title: 'File Source' });
        const { absPath } = getProjectDir(project);
        fs.rmSync(absPath, { recursive: true, force: true });
        fs.writeFileSync(absPath, 'not a directory');

        expect(() => service.update(project.id, validInput({ title: 'File Source Renamed' })))
          .toThrow('Project directory is not a safe directory');
        expect(fs.readFileSync(absPath, 'utf8')).toBe('not a directory');
        expect(service.findById(project.id).title).toBe('File Source');
      });
    });

    it('missing source directory is reported safely when a rename is required', () => {
      const project = createTestProject({ title: 'Missing Dir' });
      const { absPath } = getProjectDir(project);

      // Remove the directory
      fs.rmSync(absPath, { recursive: true, force: true });

      expect(() => service.update(project.id, validInput({
        title: 'Missing Dir Renamed', // triggers the flat rename
        status: 'in-progress',
      }))).toThrow('Project directory not found');
    });

    it('injected rename failure triggers compensation', () => {
      const project = createTestProject({ title: 'Rename Fail', projectType: 'comic' });
      const { absPath: originalPath, relPath: originalRel } = getProjectDir(project);

      // Spy on renameSync to inject failure
      const renameSpy = vi.spyOn(fs, 'renameSync').mockImplementationOnce(() => {
        throw new Error('rename failed');
      });

      try {
        service.update(project.id, validInput({
          title: 'Rename Fail New', // triggers slug change
          status: 'in-progress',
          projectType: 'wallpaper',
        }));
        expect(true).toBe(false);
      } catch (err) {
        expect(err.message).toContain('failed');
      } finally {
        renameSpy.mockRestore();
      }

      // DB was restored to original values
      const found = service.findById(project.id);
      expect(found.title).toBe('Rename Fail');
      expect(found.slug).toBe('rename-fail');
      expect(found.status).toBe('tbd');
      expect(found.project_type).toBe('comic');
      expect(found.project_dir).toBe(originalRel);

      // Directory still at original location
      expect(fs.existsSync(originalPath)).toBe(true);
      expect(fs.statSync(originalPath).isDirectory()).toBe(true);
    });

    it('injected setProjectDir failure triggers compensation', () => {
      const project = createTestProject({ title: 'Set Dir Fail Update' });
      const { absPath: originalPath, relPath: originalRel } = getProjectDir(project);
      fs.writeFileSync(path.join(originalPath, 'extra.bin'), 'original content');
      const legacyBytes = '{"legacy": true}' + String.fromCharCode(10);
      plantLegacyManifest(originalPath, legacyBytes);
      const renamedPath = path.join(projectsRoot, formatProjectDirName(project.id, 'set-dir-fail-update-renamed'));
      let movedBeforeFailure = false;

      // Spy on setProjectDir
      const setDirSpy = vi.spyOn(service.repository, 'setProjectDir').mockImplementation(() => {
        // The directory has already been moved when the DB write fails.
        movedBeforeFailure = fs.existsSync(renamedPath) && !fs.existsSync(originalPath);
        throw new Error('DB update failed');
      });

      try {
        service.update(project.id, validInput({
          title: 'Set Dir Fail Update Renamed', // triggers slug change
          status: 'ready',
        }));
        expect(true).toBe(false);
      } catch (err) {
        expect(err.message).toContain('failed');
      } finally {
        setDirSpy.mockRestore();
      }

      // Directory moved back with its contents (legacy sidecar included)
      expect(movedBeforeFailure).toBe(true);
      expect(fs.existsSync(originalPath)).toBe(true);
      expect(fs.existsSync(renamedPath)).toBe(false);
      expect(fs.readFileSync(path.join(originalPath, 'extra.bin'), 'utf8')).toBe('original content');
      expect(fs.readFileSync(path.join(originalPath, MANIFEST_FILENAME), 'utf8')).toBe(legacyBytes);

      // DB restored
      const found = service.findById(project.id);
      expect(found.title).toBe('Set Dir Fail Update');
      expect(found.status).toBe('tbd');
      expect(found.project_dir).toBe(originalRel);
    });

    it('failed compensation is logged clearly', () => {
      const project = createTestProject({ title: 'Comp Log' });
      const { absPath: originalPath } = getProjectDir(project);

      const consoleSpy = vi.spyOn(console, 'error').mockImplementation(() => {});

      // Make every rename fail, including any compensation attempt
      const renameSpy = vi.spyOn(fs, 'renameSync').mockImplementation(() => {
        throw new Error('all renames fail');
      });

      try {
        service.update(project.id, validInput({
          title: 'Comp Log New', // triggers slug change
          status: 'in-progress',
        }));
        expect(true).toBe(false);
      } catch (err) {
        expect(err.message).toContain('failed');
      } finally {
        renameSpy.mockRestore();
      }

      // Compensation was attempted (at least log was written)
      expect(consoleSpy).toHaveBeenCalled();

      // Even though compensation failed, user still sees generic error
      // DB was restored (the rename failure prevented the directory move,
      // but the DB update happened first — compensation should restore it)
      const found = service.findById(project.id);
      expect(found).toBeTruthy();

      consoleSpy.mockRestore();
    });

    it('existing Phase 2 validation and PRG behavior remain correct', () => {
      const project = createTestProject({ title: 'Phase 2 Check' });

      // Reject archived status on update
      expect(() => service.update(project.id, validInput({
        title: 'Phase 2 Check',
        status: 'archived',
      }))).toThrow(ProjectValidationError);

      // Reject duplicate slug
      const other = createTestProject({ title: 'Other Project' });
      expect(() => service.update(other.id, validInput({
        title: 'Phase 2 Check', // same as first project
      }))).toThrow(ProjectValidationError);

      // Own slug is allowed
      const sameSlug = service.update(project.id, validInput({
        title: 'Phase 2 Check', // same slug as before
      }));
      expect(sameSlug.slug).toBe('phase-2-check');

      // Missing project throws not found
      expect(() => service.update(99999, validInput())).toThrow(ProjectNotFoundError);
    });

    it('absolute paths are not rendered in error messages', () => {
      const project = createTestProject({ title: 'Path Safety', status: 'tbd' });
      const { absPath } = getProjectDir(project);

      // Remove directory to cause a pre-flight failure
      fs.rmSync(absPath, { recursive: true, force: true });

      try {
        service.update(project.id, validInput({
          title: 'Path Safety Renamed', // triggers the flat rename
          status: 'in-progress',
        }));
        expect(true).toBe(false);
      } catch (err) {
        expect(err.message).not.toMatch(/[A-Z]:\\/);
        expect(err.message).not.toMatch(/\/\w+/);
      }
    });
  });

  // ─── Filesystem archive flow ─────────────────────────────────────────

  describe('filesystem archive', () => {
    function getProjectDir(project) {
      const dirName = formatProjectDirName(project.id, project.slug);
      const relPath = dirName;
      return { dirName, relPath, absPath: resolveProjectDir(projectsRoot, relPath) };
    }

    function createTestProject(overrides = {}) {
      return service.create(validInput(overrides));
    }

    it('archive is a database transition that preserves the flat project directory', async () => {
      const project = createTestProject({ title: 'Dir Preserve Archive' });
      const { absPath, relPath } = getProjectDir(project);

      // Custom files to prove nothing moves
      const userFile = path.join(absPath, 'custom.txt');
      fs.writeFileSync(userFile, 'still here');

      const archived = await service.archive(project.id);

      // DB transition happened
      expect(archived.status).toBe('archived');
      expect(archived.archived_at).toBeTruthy();

      // project_dir preserved � no archived/ move, no rename
      expect(archived).not.toHaveProperty('project_dir');
      expect(service.findById(project.id).project_dir).toBe(relPath);
      expect(relPath.split(path.sep)).toHaveLength(1);
      expect(path.dirname(absPath)).toBe(path.resolve(projectsRoot));

      // Directory still at the same flat location with all contents
      expect(fs.existsSync(absPath)).toBe(true);
      expect(fs.statSync(absPath).isDirectory()).toBe(true);
      expect(fs.existsSync(userFile)).toBe(true);
      expect(fs.readFileSync(userFile, 'utf8')).toBe('still here');
      // Archiving writes no manifest
      expect(fs.existsSync(path.join(absPath, MANIFEST_FILENAME))).toBe(false);
      // No archived/ directory was created
      expect(fs.existsSync(path.join(projectsRoot, 'archived'))).toBe(false);
    });

    it('archive succeeds when the project directory is missing', async () => {
      const project = createTestProject({ title: 'Missing Dir Archive' });
      const { relPath } = getProjectDir(project);

      // Remove the directory entirely
      fs.rmSync(resolveProjectDir(projectsRoot, relPath), { recursive: true, force: true });

      const archived = await service.archive(project.id);

      expect(archived.status).toBe('archived');
      expect(archived.archived_at).toBeTruthy();
      expect(archived).not.toHaveProperty('project_dir');
      expect(service.findById(project.id).archived_at).toBeTruthy();
    });

    it('status becomes archived', async () => {
      const project = createTestProject({ title: 'Status Check' });
      const archived = await service.archive(project.id);
      expect(archived.status).toBe('archived');
    });

    it('archived_at is populated', async () => {
      const project = createTestProject({ title: 'Archived At' });
      const archived = await service.archive(project.id);
      expect(archived.archived_at).toBeTruthy();
    });

    it('already-archived project is rejected', async () => {
      const project = createTestProject({ title: 'Double Archive' });
      await service.archive(project.id);

      await expect(service.archive(project.id)).rejects.toThrow('already archived');
    });

    it('legacy status-only archived project is already archived without rewriting its marker', async () => {
      const project = createTestProject({ title: 'Legacy Double Archive' });
      db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?").run(project.id);

      await expect(service.archive(project.id)).rejects.toThrow('already archived');
      expect(service.findById(project.id)).toMatchObject({
        status: 'archived',
        archived_at: null,
      });
    });

    it('missing project throws ProjectNotFoundError', async () => {
      await expect(service.archive(99999)).rejects.toThrow(ProjectNotFoundError);
    });
  });

  // ─── Permanent deletion flow ─────────────────────────────────────────

  describe('permanent deletion', () => {
    function getProjectDir(project) {
      return resolveProjectDir(
        projectsRoot,
        formatProjectDirName(project.id, project.slug),
      );
    }

    it('deletes a project and its owned directory', () => {
      const project = service.create(validInput({ title: 'Delete Me' }));
      const projectDir = getProjectDir(project);
      fs.writeFileSync(path.join(projectDir, 'owned-file.txt'), 'content');

      expect(service.deleteProject(project.id)).toBe(true);
      expect(service.findById(project.id)).toBeUndefined();
      expect(fs.existsSync(projectDir)).toBe(false);
    });

    it('deletes releases first and cascades all project-owned database data', () => {
      const project = service.create(validInput({ title: 'Delete With Data' }));
      const categoryId = db.prepare(`
        SELECT id FROM project_asset_categories
        WHERE project_id = ? AND directory_slug = 'final'
      `).get(project.id).id;
      const assetId = Number(db.prepare(`
        INSERT INTO assets (
          project_id, category_id, relative_path, filename, extension,
          mime_type, size_bytes, modified_at
        ) VALUES (?, ?, 'final/asset.png', 'asset.png', 'png', 'image/png', 10, ?)
      `).run(project.id, categoryId, '2026-08-13T00:00:00.000Z').lastInsertRowid);
      const releaseId = Number(db.prepare(`
        INSERT INTO releases (
          project_id, title, description, notes,
          planned_date, planned_time, patreon_url, published_date
        ) VALUES (?, 'Release', '', '', NULL, NULL, NULL, NULL)
      `).run(project.id).lastInsertRowid);
      db.prepare(`
        INSERT INTO release_assets (release_id, asset_id, role, sort_order)
        VALUES (?, ?, 'attachment', 0)
      `).run(releaseId, assetId);

      const tagId = Number(db.prepare(`
        INSERT INTO tags (display_name, normalized_name) VALUES ('Owned Tag', 'owned-tag')
      `).run().lastInsertRowid);
      db.prepare('INSERT INTO project_tags (project_id, tag_id) VALUES (?, ?)').run(project.id, tagId);
      db.prepare('INSERT INTO asset_tags (asset_id, tag_id) VALUES (?, ?)').run(assetId, tagId);
      db.prepare('INSERT INTO project_primary_images (project_id, asset_id) VALUES (?, ?)')
        .run(project.id, assetId);

      const bookId = Number(db.prepare(`
        INSERT INTO books (title, sort_order) VALUES ('Notes', 0)
      `).run().lastInsertRowid);
      const noteId = Number(db.prepare(`
        INSERT INTO notes (book_id, chapter_id, title, content, sort_order)
        VALUES (?, NULL, 'Note', 'Content', 0)
      `).run(bookId).lastInsertRowid);
      db.prepare('INSERT INTO note_projects (note_id, project_id) VALUES (?, ?)').run(noteId, project.id);
      db.prepare('INSERT INTO note_assets (note_id, asset_id) VALUES (?, ?)').run(noteId, assetId);

      expect(service.deleteProject(project.id)).toBe(true);
      expect(db.prepare('SELECT COUNT(*) AS c FROM projects WHERE id = ?').get(project.id).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM releases WHERE project_id = ?').get(project.id).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM release_assets WHERE release_id = ?').get(releaseId).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM assets WHERE project_id = ?').get(project.id).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM project_asset_categories WHERE project_id = ?').get(project.id).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM project_tags WHERE project_id = ?').get(project.id).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM asset_tags WHERE asset_id = ?').get(assetId).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM project_primary_images WHERE project_id = ?').get(project.id).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM project_asset_browser_preferences WHERE project_id = ?').get(project.id).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM note_projects WHERE project_id = ?').get(project.id).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM note_assets WHERE asset_id = ?').get(assetId).c).toBe(0);
      expect(db.prepare('SELECT COUNT(*) AS c FROM tags WHERE id = ?').get(tagId).c).toBe(1);
      expect(db.prepare('SELECT COUNT(*) AS c FROM notes WHERE id = ?').get(noteId).c).toBe(1);
      expect(db.pragma('foreign_key_check')).toEqual([]);
    });

    it('deletes an archived project and its releases', async () => {
      const project = service.create(validInput({ title: 'Archived Delete' }));
      db.prepare(`
        INSERT INTO releases (
          project_id, title, description, notes,
          planned_date, planned_time, patreon_url, published_date
        ) VALUES (?, 'Archived Release', '', '', NULL, NULL, NULL, NULL)
      `).run(project.id);
      await service.archive(project.id);

      expect(service.deleteProject(project.id)).toBe(true);
      expect(service.findById(project.id)).toBeUndefined();
      expect(db.prepare('SELECT COUNT(*) AS c FROM releases WHERE project_id = ?').get(project.id).c).toBe(0);
      expect(fs.existsSync(getProjectDir(project))).toBe(false);
    });

    it('fails closed when a bound project directory is missing (share may be unavailable)', () => {
      const project = service.create(validInput({ title: 'Missing Delete Directory' }));
      const projectDir = getProjectDir(project);
      const categoryCount = db.prepare('SELECT COUNT(*) AS c FROM project_asset_categories WHERE project_id = ?')
        .get(project.id).c;
      fs.rmSync(projectDir, { recursive: true, force: true });

      expect(() => service.deleteProject(project.id)).toThrowError(expect.objectContaining({
        name: 'ProjectOwnershipError',
        code: 'PROJECT_DIRECTORY_MISSING',
      }));
      expect(service.findById(project.id)).toBeTruthy();
      expect(db.prepare('SELECT state FROM project_directory_ownership WHERE project_id = ?').get(project.id))
        .toEqual({ state: 'bound' });
      expect(db.prepare('SELECT COUNT(*) AS c FROM project_asset_categories WHERE project_id = ?')
        .get(project.id).c).toBe(categoryCount);
    });

    it('rolls back database deletion and restores the directory when the transaction fails', () => {
      const project = service.create(validInput({ title: 'Rollback Delete' }));
      const projectDir = getProjectDir(project);
      const releaseId = Number(db.prepare(`
        INSERT INTO releases (
          project_id, title, description, notes,
          planned_date, planned_time, patreon_url, published_date
        ) VALUES (?, 'Rollback Release', '', '', NULL, NULL, NULL, NULL)
      `).run(project.id).lastInsertRowid);
      const deleteSpy = vi.spyOn(service.repository, 'deleteById').mockImplementation(() => {
        throw new Error('database failure');
      });

      try {
        expect(() => service.deleteProject(project.id)).toThrow(/deletion failed/i);
      } finally {
        deleteSpy.mockRestore();
      }

      expect(service.findById(project.id)).toBeTruthy();
      expect(db.prepare('SELECT COUNT(*) AS c FROM releases WHERE id = ?').get(releaseId).c).toBe(1);
      expect(fs.existsSync(projectDir)).toBe(true);
      expect(fs.readdirSync(projectsRoot).some((entry) => entry.startsWith('.cc-quarantine-'))).toBe(false);
    });

    it('requires filesystem recovery when database deletion and quarantine restoration both fail', () => {
      const project = service.create(validInput({ title: 'Failed Delete Recovery' }));
      const projectDir = getProjectDir(project);
      fs.writeFileSync(path.join(projectDir, 'owned-file.txt'), 'content');
      const originalIdentity = fs.lstatSync(projectDir);
      const applicationLogger = { info: vi.fn() };
      const loggedService = createProjectService(db, projectsRoot, {
        assetCategoryService: createAssetCategoryService(createAssetCategoryRepository(db)),
        assetBrowserPreferenceRepository,
        applicationLogger,
        pageDefaultsService,
        projectOptionCatalogueService,
        projectRepository: service.repository,
      });
      const actualRename = fs.renameSync;
      let quarantinePath;
      const renameSpy = vi.spyOn(fs, 'renameSync').mockImplementation((source, destination) => {
        if (source === projectDir && path.basename(destination).startsWith('.cc-quarantine-')) {
          actualRename(source, destination);
          quarantinePath = destination;
          return;
        }
        if (source === quarantinePath && destination === projectDir) {
          throw new Error('restore failed');
        }
        return actualRename(source, destination);
      });
      const deleteSpy = vi.spyOn(service.repository, 'deleteById').mockImplementation(() => {
        throw new Error('database failed');
      });
      const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
      let failure;

      try {
        try {
          loggedService.deleteProject(project.id);
        } catch (err) {
          failure = err;
        }

        expect(failure).toBeInstanceOf(Error);
        expect(failure.message).toBe('Project deletion failed and filesystem recovery is required.');
        expect(deleteSpy).toHaveBeenCalledWith(project.id);
        expect(renameSpy).toHaveBeenCalledWith(quarantinePath, projectDir);
        expect(errorSpy).toHaveBeenCalledWith(expect.stringContaining(
          'project directory could not be restored after deletion failure'
        ));
      } finally {
        errorSpy.mockRestore();
        deleteSpy.mockRestore();
        renameSpy.mockRestore();
      }

      expect(quarantinePath).toBeTypeOf('string');
      expect(loggedService.findById(project.id)).toBeTruthy();
      expect(fs.existsSync(projectDir)).toBe(false);
      expect(fs.readFileSync(path.join(quarantinePath, 'owned-file.txt'), 'utf8')).toBe('content');
      const quarantinedIdentity = fs.lstatSync(quarantinePath);
      expect([quarantinedIdentity.dev, quarantinedIdentity.ino]).toEqual([
        originalIdentity.dev, originalIdentity.ino,
      ]);
      expect(applicationLogger.info).not.toHaveBeenCalled();
    });

    it('throws ProjectNotFoundError without changing anything for a missing project', () => {
      expect(() => service.deleteProject(99999)).toThrow(ProjectNotFoundError);
    });

    it('refuses a directory whose ownership cannot be verified', () => {
      const project = service.create(validInput({ title: 'Unsafe Delete Directory' }));
      const foreignDir = path.join(projectsRoot, '000999-foreign');
      fs.mkdirSync(foreignDir);
      service.repository.setProjectDir(project.id, '000999-foreign');

      expect(() => service.deleteProject(project.id)).toThrow(/ownership verification failed/i);
      expect(service.findById(project.id)).toBeTruthy();
      expect(fs.existsSync(foreignDir)).toBe(true);
    });

    it('reports an unremovable directory instead of silently succeeding', () => {
      const project = service.create(validInput({ title: 'Unremovable Delete Directory' }));
      const projectDir = getProjectDir(project);
      const rmSpy = vi.spyOn(fs, 'rmSync').mockImplementationOnce(() => {
        const error = new Error('permission denied');
        error.code = 'EACCES';
        throw error;
      });

      try {
        expect(() => service.deleteProject(project.id)).toThrow(/recovery|cleanup/i);
      } finally {
        rmSpy.mockRestore();
      }

      expect(service.findById(project.id)).toBeUndefined();
      expect(fs.existsSync(projectDir)).toBe(false);
      expect(fs.readdirSync(projectsRoot).some((entry) => entry.startsWith('.cc-quarantine-'))).toBe(true);
    });
  });
  describe('application activity logging', () => {
    function makeLoggedService(applicationLogger) {
      return createProjectService(db, projectsRoot, {
        assetCategoryService: createAssetCategoryService(createAssetCategoryRepository(db)),
        assetBrowserPreferenceRepository,
        applicationLogger,
        pageDefaultsService,
        projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
        catalogueChanges: catalogueChangesOf(db),
      });
    }

    it('logs committed lifecycle changes once, skips semantic update no-ops, and keeps context safe', async () => {
      const applicationLogger = { info: vi.fn() };
      const loggedService = makeLoggedService(applicationLogger);
      const created = loggedService.create(validInput({ title: 'Private C:\\project-name' }));

      loggedService.update(created.id, validInput({ title: 'Private C:\\project-name' }));
      loggedService.update(created.id, validInput({
        title: 'Private C:\\project-name',
        status: 'in-progress',
      }));
      await loggedService.archive(created.id);
      loggedService.deleteProject(created.id);

      expect(applicationLogger.info).toHaveBeenCalledTimes(4);
      const records = applicationLogger.info.mock.calls.map(([record]) => record);
      expect(records.map(({ event }) => event)).toEqual([
        'project.created',
        'project.updated',
        'project.archived',
        'project.deleted',
      ]);
      expect(records.every((record) => record.kind === 'activity'
        && record.subsystem === 'projects'
        && record.projectId === created.id)).toBe(true);
      expect(JSON.stringify(records)).not.toContain('C:\\project-name');
      expect(JSON.stringify(records)).not.toContain(projectsRoot);
    });

    it('does not emit successful activity for a failed mutation and ignores logger failures', () => {
      const applicationLogger = { info: vi.fn(() => { throw new Error('log unavailable'); }) };
      const loggedService = makeLoggedService(applicationLogger);

      expect(() => loggedService.update(99999, validInput())).toThrow(ProjectNotFoundError);
      expect(applicationLogger.info).not.toHaveBeenCalled();

      const created = loggedService.create(validInput({ title: 'Logger Failure Project' }));
      expect(created.id).toBeTypeOf('number');
      expect(applicationLogger.info).toHaveBeenCalledOnce();
    });

    it('persists safe project lifecycle context through the real logger and SQLite repository', async () => {
      const applicationLogs = applicationLogsOf(db);
      const applicationLogger = loggerOver(db, { now: () => 1 });
      const loggedService = makeLoggedService(applicationLogger);
      const created = loggedService.create(validInput({ title: 'C:\\private\\project' }));
      loggedService.update(created.id, validInput({
        title: 'C:\\private\\project',
        status: 'in-progress',
      }));
      await loggedService.archive(created.id);
      loggedService.deleteProject(created.id);

      const records = applicationLogs.findPage({ kind: 'activity' });
      expect(records.map(({ event }) => event).sort()).toEqual([
        'project.archived',
        'project.created',
        'project.deleted',
        'project.updated',
      ]);
      const record = records.find(({ event }) => event === 'project.created');
      expect(record).toMatchObject({
        event: 'project.created',
        project_id: created.id,
        level: 'info',
        kind: 'activity',
        subsystem: 'projects',
      });
      expect(record.context_json).toBe(JSON.stringify({
        status: 'tbd',
        projectType: 'images',
      }));
      expect(String(record.message) + String(record.context_json)).not.toContain('C:\\private');
      expect(String(record.message) + String(record.context_json)).not.toContain(projectsRoot);
      expect(loggedService.findById(created.id)).toBeUndefined();
    });
  });

  describe('project update failure diagnostics', () => {
    let applicationLogs;
    let loggedService;
    let consoleSpy;

    function makeService(applicationLogger) {
      return createProjectService(db, projectsRoot, {
        assetCategoryService: createAssetCategoryService(createAssetCategoryRepository(db)),
        assetBrowserPreferenceRepository,
        applicationLogger,
        pageDefaultsService,
        projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
      });
    }

    function fsError(code, syscall, ...paths) {
      return Object.assign(new Error(`${code}: operation failed, ${syscall} '${paths.join("' -> '")}'`), {
        code, syscall, path: paths[0], dest: paths[1],
      });
    }

    function diagnostics(event) {
      return applicationLogs.findPage({ kind: 'diagnostic' })
        .filter((record) => record.event === event)
        .map((record) => ({ ...record, context: JSON.parse(record.context_json) }));
    }

    function expectPathFree(records) {
      const persisted = JSON.stringify(records);
      expect(persisted).not.toContain(tmpDir);
      expect(persisted).not.toContain(tmpDir.replace(/\\/g, '\\\\'));
      expect(persisted).not.toMatch(/\bat\s+\S+:\d+:\d+/);
    }

    function dirOf(project, slug = project.slug) {
      const relPath = formatProjectDirName(project.id, slug);
      return { relPath, absPath: resolveProjectDir(projectsRoot, relPath) };
    }

    beforeEach(() => {
      applicationLogs = applicationLogsOf(db);
      loggedService = makeService(loggerOver(db, { now: () => 1 }));
      consoleSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    });

    afterEach(() => {
      vi.restoreAllMocks();
    });

    it.each(['EACCES', 'EPERM'])('records a %s rename refusal with phase and errno, leaving dir and binding unchanged', (code) => {
      const project = loggedService.create(validInput({ title: `Smb Refusal ${code}` }));
      const original = dirOf(project);
      const target = dirOf(project, `smb-refusal-${code.toLowerCase()}-renamed`);
      const renameSpy = vi.spyOn(fs, 'renameSync').mockImplementationOnce((from, to) => {
        throw fsError(code, 'rename', from, to);
      });

      expect(() => loggedService.update(project.id, validInput({
        title: `Smb Refusal ${code} Renamed`,
      }))).toThrow('Project update failed. Please try again.');

      expect(renameSpy).toHaveBeenCalledTimes(1);
      expect(fs.statSync(original.absPath).isDirectory()).toBe(true);
      expect(fs.existsSync(target.absPath)).toBe(false);
      const found = loggedService.findById(project.id);
      expect(found.project_dir).toBe(original.relPath);
      expect(found.title).toBe(`Smb Refusal ${code}`);

      const [record, ...rest] = diagnostics('project.update.failed');
      expect(rest).toEqual([]);
      expect(record).toMatchObject({ level: 'error', subsystem: 'projects', project_id: project.id });
      expect(record.context).toMatchObject({
        phase: 'directory.rename',
        slugChanged: true,
        projectDir: original.relPath,
        targetProjectDir: target.relPath,
        errorName: 'StorageError',
        errorCode: 'PROJECT_DIR_RENAME_FAILED',
        errno: code,
        syscall: 'rename',
        compensation: { attempted: false },
      });
      expect(diagnostics('project.update.rollback_failed')).toEqual([]);
      expectPathFree(applicationLogs.findPage({}));
    });

    it('records DESTINATION_EXISTS without touching the destination or moving the project directory', () => {
      const project = loggedService.create(validInput({ title: 'Dest Conflict' }));
      const original = dirOf(project);
      const target = dirOf(project, 'dest-conflict-renamed');
      fs.mkdirSync(target.absPath);
      fs.writeFileSync(path.join(target.absPath, 'keep.txt'), 'pre-existing');
      const renameSpy = vi.spyOn(fs, 'renameSync');

      expect(() => loggedService.update(project.id, validInput({
        title: 'Dest Conflict Renamed',
      }))).toThrow(/already exists/);

      expect(renameSpy).not.toHaveBeenCalled();
      expect(fs.readFileSync(path.join(target.absPath, 'keep.txt'), 'utf8')).toBe('pre-existing');
      expect(fs.readdirSync(target.absPath)).toEqual(['keep.txt']);
      expect(fs.statSync(original.absPath).isDirectory()).toBe(true);
      expect(loggedService.findById(project.id).project_dir).toBe(original.relPath);

      const [record, ...rest] = diagnostics('project.update.failed');
      expect(rest).toEqual([]);
      expect(record.level).toBe('error');
      expect(record.context).toMatchObject({
        phase: 'preflight.destination_check',
        slugChanged: true,
        targetProjectDir: target.relPath,
        errorCode: 'DESTINATION_EXISTS',
        errno: null,
        compensation: { attempted: false },
      });
      expectPathFree(applicationLogs.findPage({}));
    });

    it('records rollback_failed when compensation fails, without changing compensation behavior', () => {
      const project = loggedService.create(validInput({ title: 'Comp Fails' }));
      const original = dirOf(project);
      const target = dirOf(project, 'comp-fails-renamed');
      const realRename = fs.renameSync.bind(fs);
      const renameSpy = vi.spyOn(fs, 'renameSync')
        .mockImplementation((from, to) => { throw fsError('EPERM', 'rename', from, to); })
        .mockImplementationOnce((from, to) => realRename(from, to));
      vi.spyOn(loggedService.repository, 'setProjectDir').mockImplementation(() => {
        throw new Error('binding write failed');
      });

      expect(() => loggedService.update(project.id, validInput({
        title: 'Comp Fails Renamed',
      }))).toThrow('Project update failed. Please try again.');

      // Exactly the original move plus one move-back attempt; no retries.
      expect(renameSpy).toHaveBeenCalledTimes(2);
      // Existing behavior: the failed move-back leaves the directory moved,
      // the DB rollback restores the stored path, and stdout still reports it.
      expect(fs.existsSync(target.absPath)).toBe(true);
      expect(fs.existsSync(original.absPath)).toBe(false);
      expect(loggedService.findById(project.id).project_dir).toBe(original.relPath);
      expect(consoleSpy.mock.calls.some(([line]) => /Update rollback — failed/.test(line))).toBe(true);

      const [rollback, ...moreRollbacks] = diagnostics('project.update.rollback_failed');
      expect(moreRollbacks).toEqual([]);
      expect(rollback).toMatchObject({ level: 'error', project_id: project.id });
      expect(rollback.context).toMatchObject({
        step: 'move_back',
        projectDir: original.relPath,
        targetProjectDir: target.relPath,
        errorCode: 'PROJECT_DIR_RENAME_FAILED',
        errno: 'EPERM',
      });

      const [failed, ...moreFailed] = diagnostics('project.update.failed');
      expect(moreFailed).toEqual([]);
      expect(failed.context).toMatchObject({
        phase: 'database.persist_binding',
        errorCode: null,
        errno: null,
        compensation: { attempted: true, outcome: 'failed' },
      });
      expectPathFree(applicationLogs.findPage({}));
    });

    it('keeps the diagnostic after the update transaction rolls back and records a restored compensation', () => {
      const project = loggedService.create(validInput({ title: 'Binding Fails' }));
      const original = dirOf(project);
      vi.spyOn(loggedService.repository, 'setProjectDir').mockImplementation(() => {
        throw Object.assign(new Error('database is locked'), { code: 'SQLITE_BUSY' });
      });

      expect(() => loggedService.update(project.id, validInput({
        title: 'Binding Fails Renamed',
        status: 'in-progress',
      }))).toThrow('Project update failed. Please try again.');

      const found = loggedService.findById(project.id);
      expect(found.status).toBe('tbd');
      expect(found.project_dir).toBe(original.relPath);
      expect(fs.statSync(original.absPath).isDirectory()).toBe(true);

      const [record] = diagnostics('project.update.failed');
      expect(record.context).toMatchObject({
        phase: 'database.persist_binding',
        errorCode: 'SQLITE_BUSY',
        compensation: { attempted: true, outcome: 'restored' },
      });
    });

    it.each([['the same', 'g1', 1], ['another', 'g2', 0]])('records a deferred diagnostic only while %s database is served', async (_name, served, recorded) => {
      const append = vi.fn(async () => {});
      const logger = createApplicationLogger({ client: { append, prune: async () => 0 }, console: { error() {} } });
      logger.bind('g1');
      const service = makeService(logger);
      const project = service.create(validInput({ title: 'Deferred' }));
      await logger.waitForIdle();
      append.mockClear();
      vi.spyOn(service.repository, 'update').mockImplementation(() => {
        throw Object.assign(new Error('database is locked'), { code: 'SQLITE_BUSY' });
      });
      expect(() => db.transaction(() => {
        service.update(project.id, validInput({ title: 'Deferred', status: 'ready' }));
      })()).toThrow('Project update failed. Please try again.');
      // As a Restore does between the event and the turn it is recorded in.
      logger.bind(served);
      await new Promise((resolve) => { setImmediate(resolve); });
      await logger.waitForIdle();
      expect(append.mock.calls.map(([generation, { event }]) => [generation, event])).toEqual(
        Array.from({ length: recorded }, () => ['g1', 'project.update.failed']),
      );
    });

    it('keeps the diagnostic when a caller-owned outer transaction also rolls back', async () => {
      const project = loggedService.create(validInput({ title: 'Outer Rollback' }));
      vi.spyOn(loggedService.repository, 'update').mockImplementation(() => {
        throw Object.assign(new Error('database is locked'), { code: 'SQLITE_BUSY' });
      });

      expect(() => db.transaction(() => {
        loggedService.update(project.id, validInput({ title: 'Outer Rollback', status: 'ready' }));
      })()).toThrow('Project update failed. Please try again.');
      expect(db.inTransaction).toBe(false);

      await new Promise((resolve) => setImmediate(resolve));
      const [record, ...rest] = diagnostics('project.update.failed');
      expect(rest).toEqual([]);
      expect(record.context).toMatchObject({
        phase: 'database.update',
        slugChanged: false,
        errorCode: 'SQLITE_BUSY',
        compensation: { attempted: false },
      });
    });

    it('records a SQLITE_IOERR during duplicate-title validation as a preflight failure', () => {
      const project = loggedService.create(validInput({ title: 'Preflight Io' }));
      const original = dirOf(project);
      loggedService.create(validInput({ title: 'Preflight Taken' }));
      const renameSpy = vi.spyOn(fs, 'renameSync');

      // Ordinary duplicate-title validation stays unlogged.
      expect(() => loggedService.update(project.id, validInput({
        title: 'Preflight Taken',
      }))).toThrow(ProjectValidationError);
      expect(diagnostics('project.update.failed')).toEqual([]);

      const ioErr = Object.assign(new Error('disk I/O error'), { code: 'SQLITE_IOERR' });
      vi.spyOn(loggedService.repository, 'slugExists').mockImplementationOnce(() => { throw ioErr; });

      let thrown;
      try {
        loggedService.update(project.id, validInput({ title: 'Preflight Io Renamed', status: 'ready' }));
      } catch (err) {
        thrown = err;
      }
      expect(thrown).toBe(ioErr);

      expect(renameSpy).not.toHaveBeenCalled();
      expect(fs.statSync(original.absPath).isDirectory()).toBe(true);
      const found = loggedService.findById(project.id);
      expect(found).toMatchObject({ title: 'Preflight Io', status: 'tbd', project_dir: original.relPath });

      const [record, ...rest] = diagnostics('project.update.failed');
      expect(rest).toEqual([]);
      expect(record).toMatchObject({ level: 'error', subsystem: 'projects', project_id: project.id });
      expect(record.context).toMatchObject({
        phase: 'preflight.validate',
        errorName: 'Error',
        errorCode: 'SQLITE_IOERR',
        compensation: { attempted: false },
      });
      expectPathFree(applicationLogs.findPage({}));
    });

    it('preserves the original failure and rollback when diagnostic logging throws', () => {
      const throwingLogger = {
        info: vi.fn(),
        warn: vi.fn(() => { throw new Error('log unavailable'); }),
        error: vi.fn(() => { throw new Error('log unavailable'); }),
      };
      const brokenLogService = makeService(throwingLogger);
      const project = brokenLogService.create(validInput({ title: 'Broken Log' }));
      const original = dirOf(project);
      const target = dirOf(project, 'broken-log-renamed');

      vi.spyOn(fs, 'renameSync').mockImplementationOnce((from, to) => {
        throw fsError('EACCES', 'rename', from, to);
      });
      expect(() => brokenLogService.update(project.id, validInput({
        title: 'Broken Log Renamed',
      }))).toThrow('Project update failed. Please try again.');
      expect(throwingLogger.error).toHaveBeenCalledTimes(1);

      // Compensation still runs and restores the directory when logging fails.
      vi.spyOn(brokenLogService.repository, 'setProjectDir').mockImplementation(() => {
        throw new Error('binding write failed');
      });
      expect(() => brokenLogService.update(project.id, validInput({
        title: 'Broken Log Renamed',
      }))).toThrow('Project update failed. Please try again.');
      expect(throwingLogger.error).toHaveBeenCalledTimes(2);

      expect(db.inTransaction).toBe(false);
      expect(fs.statSync(original.absPath).isDirectory()).toBe(true);
      expect(fs.existsSync(target.absPath)).toBe(false);
      const found = brokenLogService.findById(project.id);
      expect(found.title).toBe('Broken Log');
      expect(found.project_dir).toBe(original.relPath);
    });
  });
});

/**
 * Plant a legacy project.json directly on disk. CreatorCrate no longer
 * writes manifests; these represent sidecars left by earlier versions.
 */
function plantLegacyManifest(absPath, content) {
  const manifestPath = path.join(absPath, MANIFEST_FILENAME);
  fs.writeFileSync(manifestPath, content, 'utf8');
  return manifestPath;
}

function validInput(overrides = {}) {
  return {
    title: 'Valid Project',
    description: 'A description',
    notes: 'Some notes',
    status: 'tbd',
    plannedDate: null,
    publishedDate: null,
    patreonUrl: null,
    ...overrides,
  };
}
