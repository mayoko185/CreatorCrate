/**
 * Projects with their directories as the qualification programs' starting
 * state. In the application CreatorCrate Core alone creates and changes them;
 * these run where only the application's `src` and this directory are mounted.
 */
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { createProjectRepository as createReader } from '/app/src/data/project-repository.js';

export const formatProjectDirName = (id, slug) => `${String(id).padStart(6, '0')}-${slug}`;
export const generateProjectOwnershipToken = () => crypto.randomBytes(32).toString('hex');

export function createProjectOwnershipMarker(projectDir, token) {
  fs.writeFileSync(path.join(projectDir, '.creatorcrate-owner'), `creatorcrate-owner/1 ${token}\n`, { flag: 'wx' });
}

export function createProjectRepository(db) {
  return {
    ...createReader(db),
    create: ({ title, slug, description = '', notes = '', status, projectType, patreonUrl = null }) => db.prepare(`
      INSERT INTO projects (title, slug, description, notes, status, project_type, patreon_url)
      VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING *`).get(title, slug, description, notes, status, projectType, patreonUrl),
    setProjectDir: (id, directory) => db.prepare('UPDATE projects SET project_dir = ? WHERE id = ? RETURNING *').get(directory, id),
  };
}

/** Records `token` as the project's, established. */
export function bindProject(db, projectId, token) {
  db.prepare("INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?, ?, 'bound')").run(projectId, token);
}

/** A project with its directory in `projectsRoot`, its marker and the enabled default categories. */
export function createProject(db, projectsRoot, { title, slug, status = 'tbd', projectType = 'images' }) {
  const projects = createProjectRepository(db);
  const { id } = projects.create({ title, slug, status, projectType });
  const project = projects.setProjectDir(id, formatProjectDirName(id, slug));
  const dir = path.join(projectsRoot, project.project_dir);
  fs.mkdirSync(dir);
  const token = generateProjectOwnershipToken();
  createProjectOwnershipMarker(dir, token);
  bindProject(db, id, token);
  const insert = db.prepare(`INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
    VALUES (?, ?, ?, ?, 1)`);
  const defaults = db.prepare('SELECT display_name, directory_slug FROM asset_category_defaults WHERE enabled = 1 ORDER BY display_order, id').all();
  for (const [order, category] of defaults.entries()) {
    insert.run(id, category.display_name, category.directory_slug, order);
    fs.mkdirSync(path.join(dir, category.directory_slug));
  }
  db.prepare("INSERT INTO project_asset_browser_preferences (project_id, default_category_mode) VALUES (?, 'inherit')").run(id);
  return project;
}
