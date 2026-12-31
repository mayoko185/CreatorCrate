/**
 * PM-1B: new-project ownership binding and ownership-gated project-root
 * filesystem mutations: rename and deletion, which CreatorCrate Core itself
 * carries out here, and category directories.
 *
 * Filesystem-backed: substitution scenarios physically move real project
 * directories rather than mocking a mismatch.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetCategoryRepository } from './helpers/category-records.js';
import {
  createProjectRepository,
  createProjectDirectoryOwnershipRepository,
  PROJECT_OWNERSHIP_MARKER_FILENAME,
  generateProjectOwnershipToken,
  serializeProjectOwnershipMarker,
  formatProjectDirName,
} from './helpers/project-records.js';
import { projectClientOf, categoryCatalogueOf, categoryDirectoriesOf } from './helpers/catalogue-changes-core.js';
import { ProjectOwnershipError } from '../src/services/project-directory-ownership.js';
import { MANIFEST_FILENAME } from './helpers/legacy-manifest.js';
import { openTestDatabase } from './helpers/database.js';
import { archiveProjectRecord } from './helpers/catalogue-records.js';
import { categoryRecords } from './helpers/category-records.js';

const DEFAULT_CATEGORY_SLUGS = ['final', 'krz', 'wip', 'wm', 'wm-lq'];

function input(title, overrides = {}) {
  return { title, description: '', notes: '', status: 'tbd', patreonUrl: null, ...overrides };
}

function ownershipError(code) {
  return expect.objectContaining({ name: 'ProjectOwnershipError', code });
}

describe('project directory ownership (PM-1B)', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let projectRepository;
  let assetCategoryRepository;
  let ownershipRepository;
  let projectService;
  let directories;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-pm1b-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(tmpDir, 'test.db'));

    projectRepository = createProjectRepository(db);
    assetCategoryRepository = createAssetCategoryRepository(db);
    ownershipRepository = createProjectDirectoryOwnershipRepository(db);
    projectService = {
      ...projectClientOf(db, projectsRoot),
      findById: (id) => projectRepository.findById(id),
    };
    directories = categoryDirectoriesOf(db, projectsRoot);
    vi.spyOn(console, 'error').mockImplementation(() => {});
  });

  afterEach(async () => {
    vi.restoreAllMocks();
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // ─── helpers ──────────────────────────────────────────────────────────

  // What Core made of a change of a category's directory: refused, or done.
  const busy = () => new Error('busy');
  const recorded = (id) => projectRepository.findById(id);
  const add = (id, slug) => directories.add(recorded(id), { displayName: slug, slug }, busy);
  const enable = (id, categoryId, slug) => directories.enable(recorded(id), { categoryId, slug }, busy);
  const remove = (id, categoryId, slug) => directories.remove(recorded(id), { categoryId, slug }, busy);
  const NOT_ITS_OWN = { outcome: 'refused', refusal: 'changed' };

  function dirOf(project) {
    return path.join(projectsRoot, project.project_dir);
  }

  function markerOf(dir) {
    return path.join(dir, PROJECT_OWNERSHIP_MARKER_FILENAME);
  }

  function writeMarker(dir, token) {
    fs.writeFileSync(markerOf(dir), serializeProjectOwnershipMarker(token));
  }

  function tokenOf(project) {
    return ownershipRepository.findByProjectId(project.id).token;
  }

  function ownershipRows() {
    return db.prepare('SELECT project_id, token, state FROM project_directory_ownership ORDER BY project_id').all();
  }

  function categoryRows(projectId) {
    return db.prepare('SELECT id, directory_slug, display_order, enabled FROM project_asset_categories WHERE project_id = ? ORDER BY display_order').all(projectId);
  }

  function rootEntries() {
    return fs.readdirSync(projectsRoot).sort();
  }

  function quarantineEntries() {
    return fs.readdirSync(projectsRoot).filter((name) => name.startsWith('.cc-quarantine-'));
  }

  function categoryId(projectId, slug) {
    return db.prepare('SELECT id FROM project_asset_categories WHERE project_id = ? AND directory_slug = ?')
      .get(projectId, slug).id;
  }

  /**
   * Put B's real directory (with B's marker and content) at A's stored
   * pathname. A's original directory is parked outside PROJECTS_ROOT; no DB
   * state changes.
   */
  function substituteBIntoA(a, b) {
    const aDir = dirOf(a);
    const parked = path.join(tmpDir, 'parked-a');
    fs.renameSync(aDir, parked);
    fs.renameSync(dirOf(b), aDir);
    return { aDir, parked };
  }

  function makeLegacyUnbound(project) {
    // The shape of an installation at the end of PM-1A: no ownership row and
    // no marker, but a legacy project.json naming this project.
    db.prepare('DELETE FROM project_directory_ownership WHERE project_id = ?').run(project.id);
    fs.rmSync(markerOf(dirOf(project)));
    fs.writeFileSync(path.join(dirOf(project), MANIFEST_FILENAME), JSON.stringify({ schemaVersion: 3, id: project.id }));
  }

  // ─── New-project binding ──────────────────────────────────────────────

  describe('new project binding', () => {
    it('creates a project row, a bound ownership row, a matching marker, and the category tree', async () => {
      const project = await projectService.create(input('Alpha'));
      const dir = dirOf(project);

      expect(project.project_dir).toBe(formatProjectDirName(project.id, 'alpha'));
      const binding = ownershipRepository.findByProjectId(project.id);
      expect(binding).toMatchObject({ projectId: project.id, state: 'bound' });
      expect(fs.readFileSync(markerOf(dir), 'ascii')).toBe(serializeProjectOwnershipMarker(binding.token));
      expect(fs.readdirSync(dir).sort()).toEqual([PROJECT_OWNERSHIP_MARKER_FILENAME, ...DEFAULT_CATEGORY_SLUGS]);
      expect(fs.existsSync(path.join(dir, MANIFEST_FILENAME))).toBe(false);
    });

    it('gives every project a distinct token', async () => {
      const a = await projectService.create(input('Alpha'));
      const b = await projectService.create(input('Beta'));
      expect(tokenOf(a)).not.toBe(tokenOf(b));
    });

    it('never adopts or overwrites a pre-existing directory that already carries a marker', async () => {
      const foreignDir = path.join(projectsRoot, formatProjectDirName(1, 'alpha'));
      fs.mkdirSync(foreignDir);
      const foreignToken = generateProjectOwnershipToken();
      writeMarker(foreignDir, foreignToken);
      fs.writeFileSync(path.join(foreignDir, 'keep.txt'), 'foreign');

      await expect(projectService.create(input('Alpha'))).rejects.toMatchObject({ disposition: 'not_performed' });
      expect(db.prepare('SELECT COUNT(*) AS c FROM projects').get().c).toBe(0);
      expect(ownershipRows()).toEqual([]);
      expect(fs.readFileSync(markerOf(foreignDir), 'ascii')).toBe(serializeProjectOwnershipMarker(foreignToken));
      expect(fs.readdirSync(foreignDir).sort()).toEqual([PROJECT_OWNERSHIP_MARKER_FILENAME, 'keep.txt']);
    });

    it('performs metadata-only edits without needing or writing the marker', async () => {
      const project = await projectService.create(input('Alpha'));
      fs.rmSync(markerOf(dirOf(project)));

      const edited = await projectService.update(project.id, input('Alpha', { description: 'Edited', status: 'ready' }));
      expect(edited).toMatchObject({ description: 'Edited', status: 'ready' });
      expect(archiveProjectRecord(db, project.id).status).toBe('archived');

      expect(fs.existsSync(markerOf(dirOf(project)))).toBe(false);
    });
  });

  // ─── Substituted directory ───────────────────────────────────────────

  describe('substituted directory (B moved into A\'s stored pathname)', () => {
    let a;
    let b;
    let aDir;

    beforeEach(async () => {
      a = await projectService.create(input('Alpha'));
      b = await projectService.create(input('Beta'));
      fs.writeFileSync(path.join(dirOf(b), 'b-content.txt'), 'belongs to B');
      ({ aDir } = substituteBIntoA(a, b));
    });

    function expectBIntactAtAPath() {
      expect(fs.readFileSync(path.join(aDir, 'b-content.txt'), 'utf8')).toBe('belongs to B');
      expect(fs.readFileSync(markerOf(aDir), 'ascii')).toBe(serializeProjectOwnershipMarker(tokenOf(b)));
      expect(fs.readdirSync(aDir).sort()).toEqual([PROJECT_OWNERSHIP_MARKER_FILENAME, 'b-content.txt', ...DEFAULT_CATEGORY_SLUGS].sort());
    }

    it('rejects renaming A before any filesystem rename', async () => {
      await expect(projectService.update(a.id, input('Alpha Renamed'))).rejects.toThrowError(ownershipError('MARKER_MISMATCH'));

      expectBIntactAtAPath();
      expect(fs.existsSync(path.join(projectsRoot, formatProjectDirName(a.id, 'alpha-renamed')))).toBe(false);
      expect(projectRepository.findById(a.id)).toMatchObject({ title: 'Alpha', project_dir: a.project_dir });
    });

    it('rejects deleting A before quarantine; B content and A relationships survive', async () => {
      const categoriesBefore = categoryRows(a.id);

      await expect(projectService.deleteProject(a.id)).rejects.toThrowError(ownershipError('MARKER_MISMATCH'));

      expect(quarantineEntries()).toEqual([]);
      expectBIntactAtAPath();
      expect(projectRepository.findById(a.id)).toBeTruthy();
      expect(categoryRows(a.id)).toEqual(categoriesBefore);
      expect(ownershipRepository.findByProjectId(a.id).state).toBe('bound');
    });

    it('rejects category directory creation, enable, and deletion inside B', async () => {
      expect(await add(a.id, 'extra')).toMatchObject(NOT_ITS_OWN);
      expect(fs.existsSync(path.join(aDir, 'extra'))).toBe(false);

      const finalId = categoryId(a.id, 'final');
      categoryRecords(db).disable(finalId);
      expect(await enable(a.id, finalId, 'final')).toMatchObject(NOT_ITS_OWN);
      expect(categoryRecords(db).find(finalId).enabled).toBe(0);

      const wipId = categoryId(a.id, 'wip');
      expect(await remove(a.id, wipId, 'wip')).toMatchObject(NOT_ITS_OWN);
      expect(assetCategoryRepository.findProjectCategoryById(a.id, wipId)).toBeTruthy();

      expectBIntactAtAPath();
    });

  });

  // ─── Removed / recreated directory at the same path ───────────────────

  describe('unrelated directory recreated at a bound project\'s path', () => {
    const cases = [
      ['no marker', () => {}, 'MARKER_MISSING'],
      ['another project token', (dir) => writeMarker(dir, generateProjectOwnershipToken()), 'MARKER_MISMATCH'],
      ['a malformed marker', (dir) => fs.writeFileSync(markerOf(dir), 'not a marker\n'), 'MARKER_MALFORMED'],
      ['a directory at the marker name', (dir) => fs.mkdirSync(markerOf(dir)), 'MARKER_UNSAFE'],
    ];

    for (const [label, plant, code] of cases) {
      it(`fails closed with ${label}`, async () => {
        const project = await projectService.create(input('Alpha'));
        const dir = dirOf(project);
        fs.rmSync(dir, { recursive: true, force: true });
        fs.mkdirSync(dir);
        fs.mkdirSync(path.join(dir, 'wip'));
        fs.writeFileSync(path.join(dir, 'unrelated.txt'), 'unrelated');
        plant(dir);
        const before = fs.readdirSync(dir).sort();

        await expect(projectService.update(project.id, input('Alpha Renamed'))).rejects.toThrowError(ownershipError(code));
        await expect(projectService.deleteProject(project.id)).rejects.toThrowError(ownershipError(code));
        const wip = categoryId(project.id, 'wip');
        for (const told of [await add(project.id, 'extra'), await remove(project.id, wip, 'wip')]) {
          expect(['refused', 'failed']).toContain(told.outcome);
          expect(told).toMatchObject({ directory: null });
        }
        expect(categoryId(project.id, 'wip')).toBe(wip);

        expect(fs.readdirSync(dir).sort()).toEqual(before);
        expect(fs.readFileSync(path.join(dir, 'unrelated.txt'), 'utf8')).toBe('unrelated');
        expect(projectRepository.findById(project.id)).toMatchObject({ title: 'Alpha', project_dir: project.project_dir });
        expect(ownershipRepository.findByProjectId(project.id).state).toBe('bound');
        expect(quarantineEntries()).toEqual([]);
      });
    }
  });

  // ─── Legacy unbound projects (before PM-1C) ───────────────────────────

  describe('legacy unbound project', () => {
    let project;
    let dir;

    beforeEach(async () => {
      project = await projectService.create(input('Legacy'));
      dir = dirOf(project);
      makeLegacyUnbound(project);
    });

    function expectStillUnbound() {
      expect(ownershipRepository.findByProjectId(project.id)).toBeNull();
      expect(fs.existsSync(markerOf(dir))).toBe(false);
    }

    it('keeps metadata-only project and category operations working', async () => {
      expect((await projectService.update(project.id, input('Legacy', { notes: 'n', status: 'ready' }))).notes).toBe('n');
      const finalId = categoryId(project.id, 'final');
      const core = categoryCatalogueOf(db);
      const ids = categoryRows(project.id).map((row) => row.id).reverse();
      for (const [operation, members] of [
        ['rename', { category: finalId, display_name: 'Finals' }], ['disable', { category: finalId }], ['reorder', { ordered_category_ids: ids }],
      ]) {
        // eslint-disable-next-line no-await-in-loop
        expect(await core.decide(project.id, operation, members)).toMatchObject({ outcome: 'committed', changed: true });
      }
      expect(archiveProjectRecord(db, project.id).status).toBe('archived');
      expectStillUnbound();
    });

    it('blocks ownership-sensitive filesystem mutations without binding or reading project.json', async () => {
      const manifestBytes = fs.readFileSync(path.join(dir, MANIFEST_FILENAME));

      await expect(projectService.update(project.id, input('Legacy Renamed'))).rejects.toThrowError(ownershipError('UNBOUND'));
      await expect(projectService.deleteProject(project.id)).rejects.toThrowError(ownershipError('UNBOUND'));
      expect(await add(project.id, 'extra')).toMatchObject(NOT_ITS_OWN);
      const finalId = categoryId(project.id, 'final');
      categoryRecords(db).disable(finalId);
      expect(await enable(project.id, finalId, 'final')).toMatchObject(NOT_ITS_OWN);
      expect(await remove(project.id, categoryId(project.id, 'wip'), 'wip')).toMatchObject(NOT_ITS_OWN);

      expectStillUnbound();
      expect(fs.readFileSync(path.join(dir, MANIFEST_FILENAME)).equals(manifestBytes)).toBe(true);
      expect(fs.existsSync(path.join(dir, 'extra'))).toBe(false);
      expect(fs.existsSync(path.join(dir, 'wip'))).toBe(true);
      expect(projectRepository.findById(project.id)).toMatchObject({ title: 'Legacy', project_dir: project.project_dir });
    });
  });

  // ─── Legitimate rename ────────────────────────────────────────────────

  describe('legitimate rename', () => {
    it('moves the marker with the directory and keeps the binding unchanged', async () => {
      const project = await projectService.create(input('Alpha'));
      const token = tokenOf(project);
      const categoriesBefore = categoryRows(project.id);
      const oldDir = dirOf(project);

      const renamed = await projectService.update(project.id, input('New Slug'));

      expect(renamed.id).toBe(project.id);
      expect(renamed.project_dir).toBe(formatProjectDirName(project.id, 'new-slug'));
      expect(fs.existsSync(oldDir)).toBe(false);
      expect(fs.readFileSync(markerOf(dirOf(renamed)), 'ascii')).toBe(serializeProjectOwnershipMarker(token));
      expect(ownershipRepository.findByProjectId(project.id)).toEqual({ projectId: project.id, token, state: 'bound' });
      expect(categoryRows(project.id)).toEqual(categoriesBefore);
      expect(fs.existsSync(path.join(dirOf(renamed), MANIFEST_FILENAME))).toBe(false);
      expect(ownershipRows()).toHaveLength(1);
    });
  });

  // ─── Deletion ─────────────────────────────────────────────────────────

  describe('deletion', () => {
    it('deletes a correctly bound project, its directory, and its binding', async () => {
      const project = await projectService.create(input('Alpha'));
      fs.writeFileSync(path.join(dirOf(project), 'owned.txt'), 'x');

      expect(await projectService.deleteProject(project.id)).toEqual({ id: project.id, title: 'Alpha' });
      expect(projectRepository.findById(project.id)).toBeUndefined();
      expect(ownershipRows()).toEqual([]);
      expect(rootEntries()).toEqual([]);
    });

    it('rejects a missing marker before quarantine', async () => {
      const project = await projectService.create(input('Alpha'));
      fs.rmSync(markerOf(dirOf(project)));

      await expect(projectService.deleteProject(project.id)).rejects.toThrowError(ownershipError('MARKER_MISSING'));
      expect(fs.existsSync(dirOf(project))).toBe(true);
      expect(quarantineEntries()).toEqual([]);
      expect(projectRepository.findById(project.id)).toBeTruthy();
    });

    it('fails closed when the projects root is empty, as that of a share that is not mounted', async () => {
      const project = await projectService.create(input('Alpha'));
      fs.renameSync(projectsRoot, path.join(tmpDir, 'offline-share'));
      fs.mkdirSync(projectsRoot);

      await expect(projectService.deleteProject(project.id)).rejects.toThrowError(expect.objectContaining({
        name: 'ProjectOwnershipError',
      }));
      expect(projectRepository.findById(project.id)).toBeTruthy();
      expect(categoryRows(project.id).length).toBeGreaterThan(0);
    });
  });

  // ─── Category filesystem operations ───────────────────────────────────

  describe('category operations', () => {
    it('keeps what concerns the database alone independent of the project directory', async () => {
      const project = await projectService.create(input('Alpha'));
      db.prepare('UPDATE projects SET project_dir = NULL WHERE id = ?').run(project.id);
      const finalId = categoryId(project.id, 'final');
      const ids = categoryRows(project.id).map((row) => row.id).reverse();
      const core = categoryCatalogueOf(db);
      expect(await core.decide(project.id, 'rename', { category: finalId, display_name: 'Finals' })).toMatchObject({ outcome: 'committed' });
      expect(await core.decide(project.id, 'disable', { category: finalId })).toMatchObject({ outcome: 'committed' });
      expect(await core.decide(project.id, 'reorder', { ordered_category_ids: ids })).toMatchObject({ outcome: 'committed' });
      expect(categoryRows(project.id).map((row) => row.id)).toEqual(ids);
      expect(categoryRecords(db).find(finalId)).toMatchObject({ display_name: 'Finals', enabled: 0 });
    });

    it('creates an enabled category directory in a verified project', async () => {
      const project = await projectService.create(input('Alpha'));
      expect(await add(project.id, 'extra')).toMatchObject({ outcome: 'created' });
      expect(fs.statSync(path.join(dirOf(project), 'extra')).isDirectory()).toBe(true);
    });

    it('re-enables and deletes category directories in a verified project', async () => {
      const project = await projectService.create(input('Alpha'));
      const wipId = categoryId(project.id, 'wip');
      categoryRecords(db).disable(wipId);
      fs.rmdirSync(path.join(dirOf(project), 'wip'));
      expect(await enable(project.id, wipId, 'wip')).toMatchObject({ outcome: 'enabled', directory: 'created' });
      expect(fs.statSync(path.join(dirOf(project), 'wip')).isDirectory()).toBe(true);

      expect(await remove(project.id, wipId, 'wip')).toMatchObject({ outcome: 'deleted' });
      expect(fs.existsSync(path.join(dirOf(project), 'wip'))).toBe(false);
      expect(fs.existsSync(markerOf(dirOf(project)))).toBe(true);
    });
  });

  it('exposes ownership failures as 4xx errors without absolute paths', async () => {
    const project = await projectService.create(input('Alpha'));
    fs.rmSync(markerOf(dirOf(project)));
    try {
      await projectService.update(project.id, input('Alpha Renamed'));
      expect.unreachable();
    } catch (err) {
      expect(err).toBeInstanceOf(ProjectOwnershipError);
      expect(err.status).toBe(409);
      expect(err.message).not.toContain(tmpDir);
    }
  });
});
