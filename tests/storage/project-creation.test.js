import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../../src/db.js';
import { createProjectRepository } from '../../src/data/project-repository.js';
import { ProjectValidationError } from '../../src/services/project-service.js';
import { projectClientOf } from '../helpers/catalogue-changes-core.js';
import { resolveProjectDir, verifyProjectDirOwnership } from '../../src/storage/project-storage.js';
import { formatProjectDirName } from '../helpers/project-records.js';
import { MANIFEST_FILENAME } from '../helpers/legacy-manifest.js';
import { openTestDatabase } from '../helpers/database.js';

// ─── Helpers ─────────────────────────────────────────────────────────────

function validInput(overrides = {}) {
  return {
    title: 'Creation Test',
    description: 'Test description',
    notes: 'Test notes',
    status: 'tbd',
    plannedDate: null,
    publishedDate: null,
    patreonUrl: null,
    ...overrides,
  };
}

/**
 * Resolve the flat project directory path. Status never participates:
 * the project directory is always a direct child of PROJECTS_ROOT.
 */
function projectDirPath(project, root) {
  const dirName = formatProjectDirName(project.id, project.slug);
  return resolveProjectDir(root, dirName);
}

// ─── Tests ───────────────────────────────────────────────────────────────

describe('project creation integration', () => {
  let tmpDir;
  let db;
  let service;
  let projectsRoot;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-creation-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    const dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);
    service = {
      ...projectClientOf(db, projectsRoot),
      findById: (id) => createProjectRepository(db).findById(id),
      findBySlug: (slug) => db.prepare('SELECT * FROM projects WHERE slug = ?').get(slug),
    };
  });

  afterEach(async () => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // ── Success path ─────────────────────────────────────────────────────

  describe('successful creation', () => {
    it('creates database record with all fields', async () => {
      const project = await service.create(validInput({ title: 'Full Record', description: 'Desc' }));
      expect(project.id).toBeGreaterThan(0);
      expect(project.title).toBe('Full Record');
      expect(project.slug).toBe('full-record');
      expect(project.description).toBe('Desc');
      expect(project.status).toBe('tbd');
      expect(project).not.toHaveProperty('priority');
      expect(project.created_at).toBeTruthy();
      expect(project.updated_at).toBeTruthy();
      expect(project.archived_at).toBeNull();
      expect(db.prepare(`
        SELECT default_category_mode, default_category_id
        FROM project_asset_browser_preferences
        WHERE project_id = ?
      `).get(project.id)).toEqual({ default_category_mode: 'inherit', default_category_id: null });
      expect(db.prepare(`
        SELECT COUNT(*) AS count
        FROM project_asset_browser_preferences
        WHERE project_id = ?
      `).get(project.id).count).toBe(1);
    });

    it('creates the project directory as a direct child of PROJECTS_ROOT regardless of status', async () => {
      for (const status of ['tbd', 'planned', 'in-progress', 'ready']) {
        const project = await service.create(validInput({
          title: `Path Check ${status}`,
          status,
        }));

        const absPath = projectDirPath(project, projectsRoot);
        expect(fs.existsSync(absPath)).toBe(true);
        expect(fs.statSync(absPath).isDirectory()).toBe(true);
        // Status never participates: the directory is always flat at the root.
        expect(path.dirname(absPath)).toBe(path.resolve(projectsRoot));
        expect(project.project_dir).toBe(formatProjectDirName(project.id, project.slug));
        expect(project.project_dir.split(path.sep)).toHaveLength(1);
      }
    });

    it('does not create any status directory', async () => {
      await service.create(validInput({ title: 'No Status Dirs', status: 'in-progress' }));
      const entries = fs.readdirSync(projectsRoot);
      expect(entries).not.toContain('active');
      expect(entries).not.toContain('archived');
      expect(entries).not.toContain('inbox');
      expect(entries).not.toContain('tbd');
    });

    it('uses six-digit zero-padded ID in directory name', async () => {
      const project = await service.create(validInput({ title: 'ID Prefix' }));
      const dirName = formatProjectDirName(project.id, project.slug);
      expect(dirName).toMatch(/^\d{6}-/);
      const prefix = dirName.split('-')[0];
      expect(Number(prefix)).toBe(project.id);
    });

    it('creates exactly the expected category directories', async () => {
      const project = await service.create(validInput({ title: 'Subdir Check' }));
      const absPath = projectDirPath(project, projectsRoot);

      const expected = ['final', 'wip', 'krz', 'wm', 'wm-lq'];

      for (const sub of expected) {
        const subPath = path.join(absPath, sub);
        expect(fs.existsSync(subPath)).toBe(true);
        expect(fs.statSync(subPath).isDirectory()).toBe(true);
      }

      // No legacy exports/full or exports/web nesting.
      expect(fs.existsSync(path.join(absPath, 'exports', 'full'))).toBe(false);
      expect(fs.existsSync(path.join(absPath, 'exports', 'web'))).toBe(false);

      // Exactly the category directories plus the ownership marker: no
      // project.json sidecar.
      const topLevel = fs.readdirSync(absPath);
      expect(topLevel.sort()).toEqual(['.creatorcrate-owner', ...expected].sort());
    });

    it('does not create a project.json manifest; SQLite holds the project metadata', async () => {
      const project = await service.create(validInput({
        title: 'Manifest Free',
        description: 'Desc in SQLite',
        notes: 'Notes in SQLite',
        status: 'planned',
        patreonUrl: 'https://patreon.com/artist',
      }));

      const absPath = projectDirPath(project, projectsRoot);
      expect(fs.existsSync(path.join(absPath, MANIFEST_FILENAME))).toBe(false);
      expect(fs.readdirSync(absPath).some((e) => e.includes('project.json'))).toBe(false);

      const stored = service.findById(project.id);
      expect(stored).toMatchObject({
        title: 'Manifest Free',
        slug: 'manifest-free',
        description: 'Desc in SQLite',
        notes: 'Notes in SQLite',
        status: 'planned',
        patreon_url: 'https://patreon.com/artist',
        project_dir: formatProjectDirName(project.id, 'manifest-free'),
      });
    });

    it('stores the flat relative path and returns the updated project', async () => {
      const project = await service.create(validInput({ title: 'Rel Path Store' }));
      expect(project.project_dir).toBeTruthy();

      const dirName = formatProjectDirName(project.id, project.slug);
      expect(project.project_dir).toBe(dirName);
      expect(project.project_dir.split(path.sep)).toHaveLength(1);

      // Verify via repository lookup
      const found = service.findById(project.id);
      expect(found.project_dir).toBe(dirName);
    });
  });

  // ── Failure injection and compensation ───────────────────────────────

  describe('compensation on failure', () => {
    it('ownership verification correctly identifies matching and non-matching IDs', async () => {
      const project = await service.create(validInput({ title: 'Ownership Check' }));
      const absPath = projectDirPath(project, projectsRoot);

      expect(verifyProjectDirOwnership(absPath, project.id)).toBe(true);
      expect(verifyProjectDirOwnership(absPath, 99999)).toBe(false);
    });
  });

  // ── Concurrent creation ──────────────────────────────────────────────

  describe('concurrent creation safety', () => {
    it('rejects duplicate slugs', async () => {
      await service.create(validInput({ title: 'Unique Title' }));
      await expect(service.create(validInput({ title: 'Unique Title' }))).rejects.toThrow(
        ProjectValidationError
      );
    });

    it('creates multiple projects with different slugs', async () => {
      const p1 = await service.create(validInput({ title: 'Project Alpha' }));
      const p2 = await service.create(validInput({ title: 'Project Beta' }));

      expect(p2.id).not.toBe(p1.id);
      expect(p2.slug).not.toBe(p1.slug);

      for (const p of [p1, p2]) {
        const absPath = projectDirPath(p, projectsRoot);
        expect(fs.existsSync(absPath)).toBe(true);
      }
    });
  });
});
