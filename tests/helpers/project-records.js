/**
 * Projects with their directories as fixtures: a test's starting state, made at
 * once in the test's own process and database. In the application CreatorCrate
 * Core alone creates, changes and deletes them
 * (native/creatorcrate-native/src/projects.rs); its behavior is never what a
 * test using these checks (tests/project-service.test.js runs the real one).
 *
 * Under the production modules' names, with what this process no longer has
 * beside what it still has, so that a fixture reads as it always did.
 */
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import slugify from '@sindresorhus/slugify';
import { createProjectRepository as createReader } from '../../src/data/project-repository.js';
import { createProjectDirectoryOwnershipRepository as createOwnershipReader } from '../../src/data/project-directory-ownership-repository.js';
import { PROJECT_OWNERSHIP_MARKER_FILENAME } from '../../src/storage/project-ownership-marker.js';
import { ProjectNotFoundError, ProjectValidationError, createProjectService as createProductionService } from '../../src/services/project-service.js';

export * from '../../src/data/project-repository.js';
export * from '../../src/data/project-directory-ownership-repository.js';
export * from '../../src/storage/project-ownership-marker.js';
export * from '../../src/services/project-service.js';

export const formatProjectDirName = (id, slug) => `${String(id).padStart(6, '0')}-${slug}`;
export const generateProjectOwnershipToken = () => crypto.randomBytes(32).toString('hex');
export const serializeProjectOwnershipMarker = (token) => `creatorcrate-owner/1 ${token}\n`;

/** Writes the marker of `token`, never over one that is there. */
export function createProjectOwnershipMarker(projectDir, token) {
  try {
    fs.writeFileSync(path.join(projectDir, PROJECT_OWNERSHIP_MARKER_FILENAME), serializeProjectOwnershipMarker(token), { flag: 'wx' });
  } catch (err) {
    if (err.code === 'EEXIST') return { status: 'exists' };
    throw err;
  }
  return { status: 'created' };
}

export function createProjectRepository(db) {
  return {
    ...createReader(db),
    slugExists: (slug, { excludeId = null } = {}) => db.prepare('SELECT 1 FROM projects WHERE slug = ? AND id IS NOT ?').get(slug, excludeId) !== undefined,
    create: (input) => db.prepare(`INSERT INTO projects (title, slug, description, notes, status, project_type, patreon_url)
      VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING *`).get(
      input.title, input.slug, input.description ?? '', input.notes ?? '', input.status ?? 'tbd', input.projectType ?? 'images', input.patreonUrl ?? null,
    ),
    update: (id, input) => db.prepare(`UPDATE projects SET title = ?, slug = ?, description = ?, notes = ?, status = ?,
      project_type = COALESCE(?, project_type), patreon_url = ?, updated_at = datetime('now')
      WHERE id = ? AND archived_at IS NULL AND status <> 'archived' RETURNING *`).get(
      input.title, input.slug, input.description ?? '', input.notes ?? '', input.status, input.projectType ?? null, input.patreonUrl ?? null, id,
    ),
    setProjectDir: (id, directory) => db.prepare("UPDATE projects SET project_dir = ?, updated_at = datetime('now') WHERE id = ? RETURNING *").get(directory, id),
    deleteById: (id) => db.prepare('DELETE FROM projects WHERE id = ?').run(id).changes > 0,
  };
}

export function createProjectDirectoryOwnershipRepository(db) {
  const reader = createOwnershipReader(db);
  return {
    ...reader,
    createPending(projectId, token) {
      const { changes } = db.prepare(`INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?, ?, 'pending')
        ON CONFLICT(project_id) DO NOTHING`).run(projectId, token);
      return changes === 1 ? reader.findByProjectId(projectId) : null;
    },
    markBound: (projectId, token) => db.prepare(`UPDATE project_directory_ownership SET state = 'bound'
      WHERE project_id = ? AND token = ? AND state = 'pending'`).run(projectId, token).changes === 1,
  };
}

/** Gives the project the default categories that are enabled, without a directory. */
export function copyEnabledDefaultsForProject(db, projectId) {
  const defaults = db.prepare('SELECT display_name, directory_slug FROM asset_category_defaults WHERE enabled = 1 ORDER BY display_order, id').all();
  const insert = db.prepare(`INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
    VALUES (?, ?, ?, ?, 1) RETURNING *`);
  return defaults.map((category, order) => insert.get(projectId, category.display_name, category.directory_slug, order));
}

export function ensureProjectPreference(db, projectId) {
  db.prepare(`INSERT INTO project_asset_browser_preferences (project_id, default_category_mode, default_category_id)
    VALUES (?, 'inherit', NULL) ON CONFLICT(project_id) DO NOTHING`).run(projectId);
}

/** `create`, `update` and `deleteProject`, each done when it returns, and the lookups of one project. */
export function createProjectRecords(db, projectsRoot) {
  const repository = createProjectRepository(db);
  const ownership = createProjectDirectoryOwnershipRepository(db);
  const root = (project) => path.join(projectsRoot, project.project_dir);
  const saved = (option) => db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(`page_defaults.new_project.${option}`);

  function normalized(input, existing) {
    const title = typeof input.title === 'string' ? input.title.trim() : '';
    if (title === '') throw new ProjectValidationError({ title: 'Title is required.' });
    const slug = slugify(title);
    if (repository.slugExists(slug, { excludeId: existing?.id })) {
      throw new ProjectValidationError({ title: 'A project with this title already exists.' });
    }
    return {
      title,
      slug,
      description: input.description ?? '',
      notes: input.notes ?? '',
      status: input.status || existing?.status || saved('status'),
      projectType: input.projectType || existing?.project_type || saved('project_type'),
      patreonUrl: input.patreonUrl || null,
    };
  }

  const tag = (id, tagIds) => {
    db.prepare('DELETE FROM project_tags WHERE project_id = ?').run(id);
    for (const tagId of new Set(tagIds)) db.prepare('INSERT INTO project_tags (project_id, tag_id) VALUES (?, ?)').run(id, tagId);
  };

  return {
    repository,
    findById: (id) => repository.findById(id),
    findBySlug: (slug) => db.prepare('SELECT * FROM projects WHERE slug = ?').get(slug),

    create: db.transaction((input, { tagIds = [] } = {}) => {
      const { id, slug } = repository.create(normalized(input));
      tag(id, tagIds);
      const categories = copyEnabledDefaultsForProject(db, id);
      ensureProjectPreference(db, id);
      const token = generateProjectOwnershipToken();
      ownership.createPending(id, token);
      const project = repository.setProjectDir(id, formatProjectDirName(id, slug));
      fs.mkdirSync(root(project));
      for (const { directory_slug: directory } of categories) fs.mkdirSync(path.join(root(project), directory));
      createProjectOwnershipMarker(root(project), token);
      ownership.markBound(id, token);
      return project;
    }),

    update: db.transaction((id, input, { tagIds } = {}) => {
      const before = repository.findById(id);
      if (!before) throw new ProjectNotFoundError(id);
      const after = repository.update(id, normalized(input, before));
      if (tagIds) tag(id, tagIds);
      if (after.slug === before.slug) return after;
      const moved = repository.setProjectDir(id, formatProjectDirName(id, after.slug));
      fs.renameSync(root(before), root(moved));
      return moved;
    }),

    deleteProject: db.transaction((id) => {
      const project = repository.findById(id);
      if (!project) throw new ProjectNotFoundError(id);
      db.prepare('DELETE FROM releases WHERE project_id = ?').run(id);
      repository.deleteById(id);
      if (project.project_dir) fs.rmSync(root(project), { recursive: true, force: true });
      return true;
    }),
  };
}

/** The production service, if it is given what that takes, beside the records above. */
export function createProjectService(db, projectsRoot, { catalogueReads, catalogueChanges, ...deps } = {}) {
  const service = catalogueReads && catalogueChanges ? createProductionService({ catalogueReads, catalogueChanges, ...deps }) : {};
  return { ...service, ...createProjectRecords(db, projectsRoot) };
}
