import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { pageDefaultsOf } from './helpers/saved-settings.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import { applicationLogsOf } from './helpers/application-logs.js';
import { createPageDefaultsService } from '../src/services/page-defaults-service.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import {
  createProjectService,
  ProjectConflictError,
  ProjectNotFoundError,
  ProjectValidationError,
} from '../src/services/project-service.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { MANIFEST_FILENAME, formatManifestJson, serializeManifest } from './helpers/legacy-manifest.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { resolveProjectDir, verifyProjectDirOwnership } from '../src/storage/project-storage.js';
import { formatProjectDirName } from './helpers/project-records.js';
import { openTestDatabase } from './helpers/database.js';
import { catalogueChangesOf, projectClientOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { catalogueRecords } from './helpers/catalogue-records.js';

const BUILT_IN_PROJECT_TYPES = ['images', 'comic', 'animation', 'wallpaper'];

// The creation, change, deletion and archiving of projects as the application's
// pages use them, each carried out by CreatorCrate Core itself. What a fault of
// storage or of a transaction leads to is tested where the fault can be made
// (native/creatorcrate-native/src/projects/tests.rs and below it).
describe('project service', () => {
  let projectOperationCoordinator;
  let tmpDir;
  let db;
  let service;
  let projectOptionCatalogueService;
  let pageDefaultsService;
  let projectsRoot;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-service-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    const dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);
    projectOptionCatalogueService = createTestProjectOptionCatalogueReader(db);
    pageDefaultsService = createPageDefaultsService({
      settings: createAppMetaRepository(db),
      projectOptionCatalogueService,
    });
    projectOperationCoordinator = createProjectOperationCoordinator();
    service = {
      ...createProjectService({ catalogueReads: catalogueReadsOf(db), catalogueChanges: catalogueChangesOf(db), projectOperationCoordinator }),
      ...projectClientOf(db, projectsRoot, { projectOperationCoordinator }),
      findById: (id) => createProjectRepository(db).findById(id),
    };
  });

  afterEach(async () => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // ─── Dependency injection ───────────────────────────────────────────

  it('rejects a missing title', async () => {
    await expect(service.create(validInput({ title: '' }))).rejects.toThrow(ProjectValidationError);
    try {
      await service.create(validInput({ title: '' }));
    } catch (err) {
      expect(err.errors.title).toBe('Title is required.');
    }
  });

  it('preserves omitted update tags and replaces or clears explicitly supplied tags', async () => {
    const tagRepository = catalogueRecords(db);
    const originalTag = tagRepository.create({
      displayName: 'Original compatible tag',
      normalizedName: 'original compatible tag',
    });
    const replacementTag = tagRepository.create({
      displayName: 'Replacement compatible tag',
      normalizedName: 'replacement compatible tag',
    });
    const project = await service.create(validInput({ title: 'Compatible Tagged Update' }), {
      tagIds: [originalTag.id],
    });

    await service.update(project.id, validInput({
      title: 'Compatible Tagged Update',
      status: 'planned',
    }));
    expect(tagRepository.listProjectTags(project.id).map((tag) => tag.id)).toEqual([originalTag.id]);

    await service.update(project.id, validInput({
      title: 'Compatible Tagged Update',
      status: 'in-progress',
    }), {
      tagIds: [replacementTag.id, replacementTag.id],
    });
    expect(tagRepository.listProjectTags(project.id).map((tag) => tag.id)).toEqual([replacementTag.id]);

    await service.update(project.id, validInput({
      title: 'Compatible Tagged Update',
      status: 'ready',
    }), { tagIds: [] });
    expect(tagRepository.listProjectTags(project.id)).toEqual([]);
  });

  describe('project type', () => {
    it('accepts a newly added catalogue type without reconstructing the service', async () => {
      const { value } = catalogueRecords(db).addOption('projectType', {
        name: 'Interactive Story',
        color: '#123456',
      });

      expect((await service.create(validInput({ projectType: value }))).project_type).toBe(value);
    });

    it('resolves missing and empty create values from the saved Page Defaults', async () => {
      pageDefaultsOf(db).saveDefault('new_project', 'status', 'ready');
      pageDefaultsOf(db).saveDefault('new_project', 'projectType', 'comic');
      const missing = await service.create(validInput({ title: 'Missing Project Type' }));
      const empty = await service.create(validInput({
        title: 'Empty Project Type',
        status: '',
        projectType: '',
      }));

      expect(missing.status).toBe('tbd');
      expect(missing.project_type).toBe('comic');
      expect(empty.status).toBe('ready');
      expect(empty.project_type).toBe('comic');
    });

    it('observes changed Status and Type defaults without reconstructing the service', async () => {
      pageDefaultsOf(db).saveDefault('new_project', 'status', 'planned');
      pageDefaultsOf(db).saveDefault('new_project', 'projectType', 'comic');
      const first = await service.create(validInput({
        title: 'First Dynamic Defaults',
        status: undefined,
        projectType: undefined,
      }));

      pageDefaultsOf(db).saveDefault('new_project', 'status', 'ready');
      pageDefaultsOf(db).saveDefault('new_project', 'projectType', 'animation');
      const second = await service.create(validInput({
        title: 'Second Dynamic Defaults',
        status: undefined,
        projectType: undefined,
      }));

      expect([first.status, first.project_type]).toEqual(['planned', 'comic']);
      expect([second.status, second.project_type]).toEqual(['ready', 'animation']);
    });

    it('keeps explicit valid Status and Type authoritative over configured defaults', async () => {
      pageDefaultsOf(db).saveDefault('new_project', 'status', 'planned');
      pageDefaultsOf(db).saveDefault('new_project', 'projectType', 'comic');

      const project = await service.create(validInput({ status: 'ready', projectType: 'wallpaper' }));

      expect([project.status, project.project_type]).toEqual(['ready', 'wallpaper']);
    });

    it('fails clearly when either configured creation default is missing or stale', async () => {
      db.prepare('UPDATE app_meta SET value = ? WHERE key = ?')
        .run('deleted-status', 'page_defaults.new_project.status');
      await expect(service.create(validInput({
        title: 'Stale Status Default',
        status: undefined,
        projectType: 'images',
      }))).rejects.toThrowError(expect.objectContaining({
        errors: {
          status: 'The configured New Project Status default is missing or unavailable. Choose a valid default in Settings.',
        },
      }));

      db.prepare('UPDATE app_meta SET value = ? WHERE key = ?')
        .run('tbd', 'page_defaults.new_project.status');
      db.prepare('DELETE FROM app_meta WHERE key = ?')
        .run('page_defaults.new_project.project_type');
      await expect(service.create(validInput({
        title: 'Missing Type Default',
        status: 'tbd',
        projectType: undefined,
      }))).rejects.toThrowError(expect.objectContaining({
        errors: {
          projectType: 'The configured New Project Type default is missing or unavailable. Choose a valid default in Settings.',
        },
      }));
      expect(db.prepare('SELECT COUNT(*) FROM projects').pluck().get()).toBe(0);
    });

    it('cannot resolve the system Archived status for ordinary creation', async () => {
      db.prepare('UPDATE app_meta SET value = ? WHERE key = ?')
        .run('archived', 'page_defaults.new_project.status');

      await expect(service.create(validInput({
        status: undefined,
        projectType: 'images',
      }))).rejects.toThrowError(expect.objectContaining({
        errors: expect.objectContaining({ status: expect.stringContaining('missing or unavailable') }),
      }));
    });

    it.each(BUILT_IN_PROJECT_TYPES)('accepts the %s project type on create', async (projectType) => {
      const project = await service.create(validInput({
        title: `Project Type ${projectType}`,
        projectType,
      }));

      expect(project.project_type).toBe(projectType);
    });

    it('rejects an invalid project type on create', async () => {
      await expect(service.create(validInput({ projectType: 'invalid-type' }))).rejects.toThrow(
        ProjectValidationError
      );
    });

    it('rejects a catalogue type after it is deleted', async () => {
      const { value } = catalogueRecords(db).addOption('projectType', {
        name: 'Temporary Type',
        color: '#123456',
      });
      catalogueRecords(db).deleteOption('projectType', value);

      await expect(service.create(validInput({ projectType: value }))).rejects.toThrow(ProjectValidationError);
    });

    it('preserves an existing non-default type when update input omits it', async () => {
      const project = await service.create(validInput({
        title: 'Preserved Project Type',
        projectType: 'comic',
      }));

      const updated = await service.update(project.id, validInput({
        title: 'Preserved Project Type',
        status: 'planned',
      }));

      expect(updated.project_type).toBe('comic');
    });

    it('treats an explicitly empty update type as no type change', async () => {
      const project = await service.create(validInput({
        title: 'Empty Update Project Type',
        projectType: 'comic',
      }));

      const updated = await service.update(project.id, validInput({
        title: 'Empty Update Project Type',
        projectType: '',
      }));

      expect(updated.project_type).toBe('comic');
    });

    it('accepts changing to another valid project type', async () => {
      const project = await service.create(validInput({
        title: 'Changed Project Type',
        projectType: 'comic',
      }));

      const updated = await service.update(project.id, validInput({
        title: 'Changed Project Type',
        projectType: 'animation',
      }));

      expect(updated.project_type).toBe('animation');
    });

    it('rejects an explicitly invalid project type on update', async () => {
      const project = await service.create(validInput({
        title: 'Invalid Update Project Type',
        projectType: 'comic',
      }));

      await expect(service.update(project.id, validInput({
        title: 'Invalid Update Project Type',
        projectType: 'invalid-type',
      }))).rejects.toThrow(ProjectValidationError);
      expect(service.findById(project.id).project_type).toBe('comic');
    });
  });

  it('rejects archived status on create', async () => {
    await expect(service.create(validInput({ status: 'archived' }))).rejects.toThrow(ProjectValidationError);
  });

  it('rejects archived status on update', async () => {
    const created = await service.create(validInput({ title: 'Archive Test' }));
    await expect(service.update(created.id, validInput({ status: 'archived' }))).rejects.toThrow(
      ProjectValidationError
    );
  });

  it('rejects an invalid status', async () => {
    await expect(service.create(validInput({ status: 'banana' }))).rejects.toThrow(ProjectValidationError);
  });

  it('rejects published as a project status', async () => {
    await expect(service.create(validInput({ status: 'published' }))).rejects.toThrow(ProjectValidationError);
    const project = await service.create(validInput({ title: 'Status Update Project' }));
    await expect(service.update(project.id, validInput({ status: 'published' }))).rejects
      .toThrow(ProjectValidationError);
  });

  it('ignores legacy priority input without exposing it in service-owned project shapes', async () => {
    const project = await service.create(validInput({ title: 'Legacy Priority Input', priority: 'urgent' }));
    expect(project).not.toHaveProperty('priority');

    const updated = await service.update(project.id, validInput({
      title: 'Legacy Priority Input',
      status: 'planned',
      priority: 'high',
    }));
    expect(updated).not.toHaveProperty('priority');
    expect(service.findById(project.id)).not.toHaveProperty('priority');
  });

  it('accepts a newly added catalogue status without reconstructing the service', async () => {
    const { value } = catalogueRecords(db).addOption('status', {
      name: 'Awaiting Review',
      color: '#123456',
    });

    expect((await service.create(validInput({ status: value }))).status).toBe(value);
  });

  it('updates an existing project to current custom Status and Type values', async () => {
    const project = await service.create(validInput({ title: 'Custom Option Update' }));
    const status = catalogueRecords(db).addOption('status', {
      name: 'Client Approval',
      color: '#123456',
    });
    const projectType = catalogueRecords(db).addOption('projectType', {
      name: 'Interactive Novel',
      color: '#654321',
    });

    const updated = await service.update(project.id, validInput({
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
  ])('accepts a valid $label', async ({ url }) => {
    const project = await service.create(validInput({ patreonUrl: url }));
    expect(project.patreon_url).toBe(url);
  });

  it.each([
    { url: 'example.com/creator', label: 'URL without a protocol' },
    { url: 'javascript:alert(1)', label: 'unsafe protocol' },
    { url: 'ftp://example.com/creator', label: 'unsupported protocol' },
    { url: 'https://[invalid', label: 'malformed URL' },
  ])('rejects a $label', async ({ url }) => {
    await expect(service.create(validInput({ patreonUrl: url }))).rejects.toThrow(ProjectValidationError);
  });

  it('allows an empty optional project link', async () => {
    const project = await service.create(validInput({ patreonUrl: '' }));
    expect(project.patreon_url).toBeNull();
  });

  it('validates the project link on update', async () => {
    const created = await service.create(validInput());
    const updated = await service.update(created.id, validInput({ patreonUrl: 'http://example.com/edit' }));
    expect(updated.patreon_url).toBe('http://example.com/edit');

    await expect(service.update(created.id, validInput({ patreonUrl: 'file:///tmp/project' }))).rejects.toThrow(
      ProjectValidationError
    );
  });

  it('generates a slug from the title', async () => {
    const project = await service.create(validInput({ title: 'Hello World!' }));
    expect(project.slug).toBe('hello-world');
  });

  it('handles slug collisions by rejecting the title', async () => {
    await service.create(validInput({ title: 'Collision' }));
    await expect(service.create(validInput({ title: 'Collision' }))).rejects.toThrow(
      ProjectValidationError
    );
  });

  it('does not treat the same project as a slug collision on update', async () => {
    const created = await service.create(validInput({ title: 'Unchanged Title' }));
    const updated = await service.update(created.id, validInput({ title: 'Unchanged Title' }));
    expect(updated.id).toBe(created.id);
  });

  it('throws ProjectNotFoundError when updating a missing project', async () => {
    await expect(service.update(999, validInput())).rejects.toThrow(ProjectNotFoundError);
  });

  it('rejects ordinary updates for legacy status-only archived projects before filesystem mutation', async () => {
    const project = await service.create(validInput({ title: 'Legacy Archived Update' }));
    const originalDir = project.project_dir;
    db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?").run(project.id);

    let error;
    try {
      await service.update(project.id, validInput({ title: 'Must Not Rename' }));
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
    const created = await service.create(validInput());
    const archived = await service.archive(created.id);
    expect(archived.status).toBe('archived');
    expect(archived.archived_at).toBeTruthy();
  });

  it('throws ProjectNotFoundError when archiving a missing project', async () => {
    await expect(service.archive(999)).rejects.toThrow(ProjectNotFoundError);
  });

  it('refuses rename, archive and deletion at once while an operation of this process has the project', async () => {
    const project = await service.create(validInput({ title: 'Coordinated' }));
    let finish;
    const active = projectOperationCoordinator.runAsync(project.id, () => new Promise((resolve) => { finish = resolve; }));
    await expect(service.update(project.id, validInput({ title: 'Renamed' }))).rejects.toThrow(ProjectConflictError);
    await expect(service.deleteProject(project.id)).rejects.toMatchObject({ code: 'PROJECT_BUSY', status: 409 });
    await expect(service.archive(project.id)).rejects.toMatchObject({ code: 'PROJECT_OPERATION_IN_PROGRESS' });
    // A change that leaves the folder's name alone needs nothing of its files.
    expect((await service.update(project.id, validInput({ title: 'Coordinated', status: 'in-progress' }))).status).toBe('in-progress');
    const unchanged = service.findById(project.id);
    expect([unchanged.title, unchanged.project_dir, unchanged.archived_at]).toEqual(['Coordinated', project.project_dir, null]);
    expect(fs.existsSync(path.join(projectsRoot, project.project_dir))).toBe(true);

    finish();
    await active;
    await vi.waitFor(() => expect(projectOperationCoordinator.isActive(project.id)).toBe(false));
    expect((await service.update(project.id, validInput({ title: 'Renamed' }))).project_dir).not.toBe(project.project_dir);
    expect((await service.archive(project.id)).archived_at).toBeTruthy();
    expect(await service.deleteProject(project.id)).toEqual({ id: project.id, title: 'Renamed' });
    expect(projectOperationCoordinator.isActive(project.id)).toBe(false);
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

    it('does not add priority to the database', async () => {
      const project = await service.create(validInput({ title: 'No Priority' }));
      expect(project).not.toHaveProperty('priority');
      expect(service.findById(project.id)).not.toHaveProperty('priority');
    });

    it('creates a database record and project directory', async () => {
      const project = await service.create(validInput({ title: 'FS Test' }));
      const { absPath } = getProjectDir(project);
      expect(fs.existsSync(absPath)).toBe(true);
      expect(fs.statSync(absPath).isDirectory()).toBe(true);

      // Verify the record exists
      const found = service.findById(project.id);
      expect(found).toBeTruthy();
      expect(found.slug).toBe('fs-test');
    });

    it('produces the same flat path shape for every status', async () => {
      for (const status of ['tbd', 'planned', 'in-progress', 'ready']) {
        const project = await service.create(validInput({ title: `Status Shape ${status}`, status }));
        const { relPath, absPath } = getProjectDir(project);

        expect(relPath).toBe(formatProjectDirName(project.id, project.slug));
        expect(relPath.split(path.sep)).toHaveLength(1);
        expect(path.dirname(absPath)).toBe(path.resolve(projectsRoot));
        expect(fs.existsSync(absPath)).toBe(true);
        expect(fs.statSync(absPath).isDirectory()).toBe(true);
      }
    });

    it('uses a six-digit ID prefix in the directory name', async () => {
      const project = await service.create(validInput({ title: 'Prefix Test' }));
      const { dirName } = getProjectDir(project);
      expect(dirName).toMatch(/^\d{6}-/);
      expect(dirName.startsWith(String(project.id).padStart(6, '0'))).toBe(true);
    });

    it('creates a category directory for each enabled default', async () => {
      const expectedSubdirs = ['final', 'wip', 'krz', 'wm', 'wm-lq'];
      const project = await service.create(validInput({ title: 'Subdirs Test' }));
      const { absPath } = getProjectDir(project);

      for (const sub of expectedSubdirs) {
        const subPath = path.join(absPath, sub);
        expect(fs.existsSync(subPath)).toBe(true);
        expect(fs.statSync(subPath).isDirectory()).toBe(true);
      }

      expect(fs.existsSync(path.join(absPath, 'exports', 'full'))).toBe(false);
      expect(fs.existsSync(path.join(absPath, 'exports', 'web'))).toBe(false);
    });

    it('creates no project.json; the new project is fully usable from SQLite state alone', async () => {
      const project = await service.create(validInput({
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
      const edited = await service.update(project.id, validInput({
        title: 'Manifest Free Create',
        description: 'Edited',
      }));
      expect(edited.description).toBe('Edited');
      const renamed = await service.update(project.id, validInput({ title: 'Manifest Free Renamed' }));
      const renamedPath = resolveProjectDir(projectsRoot, renamed.project_dir);
      expect(fs.existsSync(renamedPath)).toBe(true);
      expect(fs.existsSync(path.join(renamedPath, MANIFEST_FILENAME))).toBe(false);
    });

    it('stores the relative path in the database', async () => {
      const project = await service.create(validInput({ title: 'Rel Path Test', status: 'tbd' }));
      const { relPath } = getProjectDir(project);
      expect(project.project_dir).toBe(relPath);
      expect(relPath.split(path.sep)).toHaveLength(1);

      // Verify it's stored in the DB
      const found = service.findById(project.id);
      expect(found.project_dir).toBe(relPath);
    });

    it('HTTP creation redirects only after success', async () => {
      // This test verifies the service returns the project with project_dir set
      const project = await service.create(validInput({ title: 'Redirect Check' }));
      expect(project.id).toBeGreaterThan(0);
      expect(project.project_dir).toBeTruthy();
    });

    it('existing Phase 2 validation still works', async () => {
      // Verify that validation errors still prevent creation
      await expect(service.create(validInput({ title: '' }))).rejects.toThrow(ProjectValidationError);
      await expect(service.create(validInput({ status: 'archived' }))).rejects.toThrow(
        ProjectValidationError
      );
      await expect(service.create(validInput({ status: 'banana' }))).rejects.toThrow(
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

    async function createTestProject(overrides = {}) {
      return service.create(validInput(overrides));
    }

    it('pure status-only update is DB-only and writes no manifest', async () => {
      const project = await createTestProject({ title: 'Meta Edit', status: 'tbd' });
      const { absPath: originalPath, relPath: originalRel } = getProjectDir(project);

      // Add a custom file to prove directory identity
      const userFile = path.join(originalPath, 'user-data.txt');
      fs.writeFileSync(userFile, 'custom content');

      const manifestPath = path.join(originalPath, MANIFEST_FILENAME);

      const updated = await service.update(project.id, validInput({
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

    it('type-only update is DB-only and writes no manifest', async () => {
      const project = await createTestProject({
        title: 'Type Only Edit',
        projectType: 'comic',
      });
      const { absPath: originalPath, relPath: originalRel } = getProjectDir(project);
      const manifestPath = path.join(originalPath, MANIFEST_FILENAME);
      const userFile = path.join(originalPath, 'user-data.txt');
      fs.writeFileSync(userFile, 'custom content');

      const updated = await service.update(project.id, validInput({
        title: 'Type Only Edit',
        projectType: 'wallpaper',
      }));

      expect(updated.project_type).toBe('wallpaper');
      expect(updated.project_dir).toBe(originalRel);
      expect(fs.existsSync(userFile)).toBe(true);
      expect(fs.readFileSync(userFile, 'utf8')).toBe('custom content');
      expect(fs.existsSync(manifestPath)).toBe(false);
    });

    it('metadata-only update is DB-only and writes no project.json', async () => {
      const project = await createTestProject({ title: 'Meta Only', description: 'Old desc' });
      const { absPath: originalPath, relPath: originalRel } = getProjectDir(project);

      // Change only description/notes/link — title/slug/status unchanged
      const updated = await service.update(project.id, validInput({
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

    it('metadata-only update neither rewrites nor imports a stale or corrupt legacy manifest', async () => {
      const staleProject = await createTestProject({ title: 'Stale Legacy', description: 'DB desc' });
      const { absPath: stalePath } = getProjectDir(staleProject);
      const staleBytes = formatManifestJson(serializeManifest({
        ...staleProject,
        title: 'Legacy Title',
        description: 'Legacy desc',
        notes: 'Legacy notes',
        patreon_url: 'https://legacy.example/',
      }));
      const staleManifestPath = plantLegacyManifest(stalePath, staleBytes);

      const corruptProject = await createTestProject({ title: 'Corrupt Legacy' });
      const { absPath: corruptPath } = getProjectDir(corruptProject);
      const corruptManifestPath = plantLegacyManifest(corruptPath, '{ not json');

      const updatedStale = await service.update(staleProject.id, validInput({
        title: 'Stale Legacy',
        description: 'Newer DB desc',
      }));
      const updatedCorrupt = await service.update(corruptProject.id, validInput({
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

    it('status-only update succeeds when the project directory is missing', async () => {
      const project = await createTestProject({ title: 'Missing Dir Status', status: 'tbd' });
      const { relPath: originalRel } = getProjectDir(project);

      // Remove the directory entirely
      fs.rmSync(resolveProjectDir(projectsRoot, originalRel), { recursive: true, force: true });

      const updated = await service.update(project.id, validInput({
        title: 'Missing Dir Status',
        status: 'ready',
      }));

      // DB-only transition succeeds without any filesystem inspection
      expect(updated.status).toBe('ready');
      expect(updated.project_dir).toBe(originalRel);
      expect(service.findById(project.id).status).toBe('ready');
      expect(service.findById(project.id).project_dir).toBe(originalRel);
    });

    it('title change renames the directory (slug change)', async () => {
      const project = await createTestProject({ title: 'Old Title' });
      const { absPath: oldPath } = getProjectDir(project);

      // Create a custom file to prove contents survive
      const userFile = path.join(oldPath, 'user-data.txt');
      fs.writeFileSync(userFile, 'surviving content');

      const updated = await service.update(project.id, validInput({ title: 'New Title' }));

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

    it('combined title/status change renames only because of the title', async () => {
      const project = await createTestProject({ title: 'Combined Start', status: 'planned' });
      const { absPath: oldPath } = getProjectDir(project);

      // Custom file
      const userFile = path.join(oldPath, 'final', 'asset.blend');
      fs.writeFileSync(userFile, 'blend file');

      const updated = await service.update(project.id, validInput({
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

    it('existing manually added files survive rename', async () => {
      const project = await createTestProject({ title: 'Files Survive Rename' });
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

      const updated = await service.update(project.id, validInput({ title: 'Renamed With Files' }));
      const { absPath: newPath } = getProjectDir(updated);

      for (const f of extraFiles) {
        const fullPath = path.join(newPath, f);
        expect(fs.existsSync(fullPath)).toBe(true);
        expect(fs.readFileSync(fullPath, 'utf8')).toBe(`content of ${f}`);
      }
    });

    it('existing manually added files survive a combined title/status change', async () => {
      const project = await createTestProject({ title: 'Files Survive Move', status: 'tbd' });
      const { absPath: oldPath } = getProjectDir(project);

      const extraFiles = ['custom.sprite', path.join('exports', 'full', 'render.png')];
      for (const f of extraFiles) {
        const fullPath = path.join(oldPath, f);
        fs.mkdirSync(path.dirname(fullPath), { recursive: true });
        fs.writeFileSync(fullPath, `content`);
      }

      const updated = await service.update(project.id, validInput({
        title: 'Files Survive Move Renamed',
        status: 'ready',
      }));
      const { absPath: newPath } = getProjectDir(updated);

      for (const f of extraFiles) {
        expect(fs.existsSync(path.join(newPath, f))).toBe(true);
      }
    });

    it('destination conflict leaves prior state intact', async () => {
      const project = await createTestProject({ title: 'Conflict Src', status: 'tbd' });
      const { absPath: srcPath } = getProjectDir(project);

      // Create a directory at the target path to simulate a conflict
      // Target: "0000XX-conflict-dst" (flat, direct child of PROJECTS_ROOT)
      const conflictDir = path.join(projectsRoot,
        formatProjectDirName(project.id, 'conflict-dst'));
      fs.mkdirSync(conflictDir, { recursive: true });
      fs.writeFileSync(path.join(conflictDir, 'placeholder'), 'exists');

      // EnsureNoConflict blocks the rename since the target already exists
      await expect(service.update(project.id, validInput({
        title: 'Conflict Dst', // slug change → flat rename into the conflict dir
        status: 'in-progress',
      }))).rejects.toMatchObject({ disposition: 'not_performed' });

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

    it('unchanged status causes no move', async () => {
      const project = await createTestProject({ title: 'No Status Change', status: 'planned' });
      const { absPath } = getProjectDir(project);

      // Add a file
      fs.writeFileSync(path.join(absPath, 'proof.txt'), 'still here');

      const updated = await service.update(project.id, validInput({
        title: 'No Status Change', // same slug
        status: 'planned',         // same status
        description: 'Only desc changed',
      }));

      const { absPath: afterPath } = getProjectDir(updated);
      expect(afterPath).toBe(absPath);
      expect(fs.existsSync(path.join(absPath, 'proof.txt'))).toBe(true);
    });

    it('database is authoritative after a title/status rename', async () => {
      const project = await createTestProject({
        title: 'Agreement Test',
        status: 'tbd',
        description: 'Original desc',
      });

      const updated = await service.update(project.id, validInput({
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

      async function renameWithLegacyManifest(title, manifestContentFor) {
        const project = await createTestProject({ title });
        const { absPath: oldPath } = getProjectDir(project);
        const categoriesBefore = listCategoryIdentity(project.id);
        const bytes = manifestContentFor(project);
        plantLegacyManifest(oldPath, bytes);

        const updated = await service.update(project.id, validInput({ title: `${title} Renamed` }));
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

      it('renames when the legacy manifest is malformed JSON', async () => {
        await renameWithLegacyManifest('Malformed Legacy', () => '{"schemaVersion": 3, "id": ');
      });

      it('renames when the legacy manifest has an unsupported schema version', async () => {
        await renameWithLegacyManifest('Unsupported Legacy', (project) => formatManifestJson({
          ...serializeManifest(project),
          schemaVersion: 1,
        }));
      });

      it('renames when the legacy manifest is structurally invalid', async () => {
        await renameWithLegacyManifest('Invalid Legacy', (project) => {
          const manifest = serializeManifest(project);
          delete manifest.assetCategories;
          return formatManifestJson(manifest);
        });
      });

      it('renames when the legacy manifest carries stale business fields', async () => {
        await renameWithLegacyManifest('Stale Fields Legacy', (project) => formatManifestJson(serializeManifest({
          ...project,
          title: 'Ancient Title',
          slug: 'ancient-title',
          description: 'Ancient',
        })));
      });

      it('renames when the legacy manifest names a different project ID', async () => {
        await renameWithLegacyManifest('Mismatched Legacy', (project) => formatManifestJson(serializeManifest({
          ...project,
          id: project.id + 9999,
        })));
      });
    });

    describe('rename ownership protections without any manifest', () => {
      it('refuses a source that is a file rather than a directory', async () => {
        const project = await createTestProject({ title: 'File Source' });
        const { absPath } = getProjectDir(project);
        fs.rmSync(absPath, { recursive: true, force: true });
        fs.writeFileSync(absPath, 'not a directory');

        await expect(service.update(project.id, validInput({ title: 'File Source Renamed' }))).rejects
          .toThrow('Project directory is not a safe directory');
        expect(fs.readFileSync(absPath, 'utf8')).toBe('not a directory');
        expect(service.findById(project.id).title).toBe('File Source');
      });
    });

    it('missing source directory is reported safely when a rename is required', async () => {
      const project = await createTestProject({ title: 'Missing Dir' });
      const { absPath } = getProjectDir(project);

      // Remove the directory
      fs.rmSync(absPath, { recursive: true, force: true });

      await expect(service.update(project.id, validInput({
        title: 'Missing Dir Renamed', // triggers the flat rename
        status: 'in-progress',
      }))).rejects.toThrow('Project directory not found');
    });

    it('existing Phase 2 validation and PRG behavior remain correct', async () => {
      const project = await createTestProject({ title: 'Phase 2 Check' });

      // Reject archived status on update
      await expect(service.update(project.id, validInput({
        title: 'Phase 2 Check',
        status: 'archived',
      }))).rejects.toThrow(ProjectValidationError);

      // Reject duplicate slug
      const other = await createTestProject({ title: 'Other Project' });
      await expect(service.update(other.id, validInput({
        title: 'Phase 2 Check', // same as first project
      }))).rejects.toThrow(ProjectValidationError);

      // Own slug is allowed
      const sameSlug = await service.update(project.id, validInput({
        title: 'Phase 2 Check', // same slug as before
      }));
      expect(sameSlug.slug).toBe('phase-2-check');

      // Missing project throws not found
      await expect(service.update(99999, validInput())).rejects.toThrow(ProjectNotFoundError);
    });

    it('absolute paths are not rendered in error messages', async () => {
      const project = await createTestProject({ title: 'Path Safety', status: 'tbd' });
      const { absPath } = getProjectDir(project);

      // Remove directory to cause a pre-flight failure
      fs.rmSync(absPath, { recursive: true, force: true });

      try {
        await service.update(project.id, validInput({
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

    async function createTestProject(overrides = {}) {
      return service.create(validInput(overrides));
    }

    it('archive is a database transition that preserves the flat project directory', async () => {
      const project = await createTestProject({ title: 'Dir Preserve Archive' });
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
      const project = await createTestProject({ title: 'Missing Dir Archive' });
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
      const project = await createTestProject({ title: 'Status Check' });
      const archived = await service.archive(project.id);
      expect(archived.status).toBe('archived');
    });

    it('archived_at is populated', async () => {
      const project = await createTestProject({ title: 'Archived At' });
      const archived = await service.archive(project.id);
      expect(archived.archived_at).toBeTruthy();
    });

    it('already-archived project is rejected', async () => {
      const project = await createTestProject({ title: 'Double Archive' });
      await service.archive(project.id);

      await expect(service.archive(project.id)).rejects.toThrow('already archived');
    });

    it('legacy status-only archived project is already archived without rewriting its marker', async () => {
      const project = await createTestProject({ title: 'Legacy Double Archive' });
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

    it('deletes a project and its owned directory', async () => {
      const project = await service.create(validInput({ title: 'Delete Me' }));
      const projectDir = getProjectDir(project);
      fs.writeFileSync(path.join(projectDir, 'owned-file.txt'), 'content');

      expect(await service.deleteProject(project.id)).toEqual({ id: project.id, title: 'Delete Me' });
      expect(service.findById(project.id)).toBeUndefined();
      expect(fs.existsSync(projectDir)).toBe(false);
    });

    it('deletes releases first and cascades all project-owned database data', async () => {
      const project = await service.create(validInput({ title: 'Delete With Data' }));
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

      expect(await service.deleteProject(project.id)).toEqual({ id: project.id, title: 'Delete With Data' });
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
      const project = await service.create(validInput({ title: 'Archived Delete' }));
      db.prepare(`
        INSERT INTO releases (
          project_id, title, description, notes,
          planned_date, planned_time, patreon_url, published_date
        ) VALUES (?, 'Archived Release', '', '', NULL, NULL, NULL, NULL)
      `).run(project.id);
      await service.archive(project.id);

      expect(await service.deleteProject(project.id)).toEqual({ id: project.id, title: 'Archived Delete' });
      expect(service.findById(project.id)).toBeUndefined();
      expect(db.prepare('SELECT COUNT(*) AS c FROM releases WHERE project_id = ?').get(project.id).c).toBe(0);
      expect(fs.existsSync(getProjectDir(project))).toBe(false);
    });

    it('fails closed when a bound project directory is missing (share may be unavailable)', async () => {
      const project = await service.create(validInput({ title: 'Missing Delete Directory' }));
      const projectDir = getProjectDir(project);
      const categoryCount = db.prepare('SELECT COUNT(*) AS c FROM project_asset_categories WHERE project_id = ?')
        .get(project.id).c;
      fs.rmSync(projectDir, { recursive: true, force: true });

      await expect(service.deleteProject(project.id)).rejects.toThrowError(expect.objectContaining({
        name: 'ProjectOwnershipError',
        code: 'PROJECT_DIRECTORY_MISSING',
      }));
      expect(service.findById(project.id)).toBeTruthy();
      expect(db.prepare('SELECT state FROM project_directory_ownership WHERE project_id = ?').get(project.id))
        .toEqual({ state: 'bound' });
      expect(db.prepare('SELECT COUNT(*) AS c FROM project_asset_categories WHERE project_id = ?')
        .get(project.id).c).toBe(categoryCount);
    });

    it('throws ProjectNotFoundError without changing anything for a missing project', async () => {
      await expect(service.deleteProject(99999)).rejects.toThrow(ProjectNotFoundError);
    });
  });
  describe('what the application log tells', () => {
    const records = (kind) => applicationLogsOf(db).findPage({ kind })
      .map((record) => ({ ...record, context: JSON.parse(record.context_json) })).reverse();

    it('tells each committed change once, no change without a difference, and nothing private', async () => {
      const title = 'Private C:\\project-name';
      const { id } = await service.create(validInput({ title }));
      await service.update(id, validInput({ title }));
      await service.update(id, validInput({ title, status: 'in-progress' }));
      await service.deleteProject(id);

      const told = records('activity');
      expect(told.map(({ event, context }) => [event, context])).toEqual([
        ['project.created', { status: 'tbd', projectType: 'images' }],
        ['project.updated', { previousStatus: 'tbd', status: 'in-progress', previousProjectType: 'images', projectType: 'images' }],
        ['project.deleted', {}],
      ]);
      expect(told.every((record) => record.project_id === id && record.level === 'info' && record.subsystem === 'projects'
        && record.message === 'Project activity completed.')).toBe(true);
      expect(JSON.stringify(told)).not.toContain('project-name');
      expect(JSON.stringify(told)).not.toContain(projectsRoot);
    });

    it('tells an archiving through the application, whose failure to log changes nothing', async () => {
      const info = vi.fn(() => { throw new Error('log unavailable'); });
      const logged = createProjectService({
        catalogueReads: catalogueReadsOf(db), catalogueChanges: catalogueChangesOf(db), applicationLogger: { info },
      });
      const { id } = await service.create(validInput({ title: 'Archived' }));
      await expect(logged.archive(99999)).rejects.toThrow(ProjectNotFoundError);
      expect(info).not.toHaveBeenCalled();
      expect((await logged.archive(id)).archived_at).toBeTruthy();
      expect(info).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        event: 'project.archived', kind: 'activity', projectId: id, context: { status: 'archived', projectType: 'images' },
      }));
    });

    it('tells of a rename that was refused, with where the folder is and no path', async () => {
      const project = await service.create(validInput({ title: 'Before' }));
      fs.rmSync(path.join(projectsRoot, project.project_dir, '.creatorcrate-owner'));
      await expect(service.update(project.id, validInput({ title: 'After' }))).rejects.toMatchObject({ code: 'MARKER_MISSING', status: 409 });
      await expect(service.update(project.id, validInput({ title: '' }))).rejects.toThrow(ProjectValidationError);
      const told = records('diagnostic').filter(({ event }) => event.startsWith('project.'));
      expect(told).toHaveLength(1);
      expect(told[0]).toMatchObject({
        event: 'project.update.failed',
        level: 'warn',
        project_id: project.id,
        context: {
          phase: 'preflight.verify_source',
          slugChanged: true,
          projectDir: project.project_dir,
          targetProjectDir: formatProjectDirName(project.id, 'after'),
          errorCode: 'MARKER_MISSING',
          compensation: { attempted: false },
        },
      });
      expect(JSON.stringify(told)).not.toContain(tmpDir);
    });
  });
});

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
