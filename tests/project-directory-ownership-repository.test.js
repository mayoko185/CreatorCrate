import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import {
  createProjectDirectoryOwnershipRepository, InvalidProjectOwnershipError,
} from '../src/data/project-directory-ownership-repository.js';
import { openTestDatabase } from './helpers/database.js';

const TOKEN_X = '0'.repeat(63) + '1';

describe('project directory ownership repository', () => {
  let tmpDir;
  let db;
  let repo;
  let projectA;

  function insertProject(slug) {
    return Number(db.prepare(`
      INSERT INTO projects (title, slug, status, project_type) VALUES (?, ?, 'tbd', 'images')
    `).run(slug, slug).lastInsertRowid);
  }

  const bind = (projectId, state) => db.prepare('INSERT INTO project_directory_ownership (project_id, token, state) VALUES (?, ?, ?)')
    .run(projectId, TOKEN_X, state);

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-ownership-repo-'));
    db = openTestDatabase(path.join(tmpDir, 'test.sqlite'));
    repo = createProjectDirectoryOwnershipRepository(db);
    projectA = insertProject('project-a');
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('finds nothing for an unbound project', () => {
    expect(repo.findByProjectId(projectA)).toBeNull();
    for (const invalid of [0, -1, 1.5, '1', null]) expect(() => repo.findByProjectId(invalid)).toThrow(InvalidProjectOwnershipError);
  });

  it.each(['pending', 'bound'])('tells a %s binding with its token, until the project is gone', (state) => {
    bind(projectA, state);
    expect(repo.findByProjectId(projectA)).toEqual({ projectId: projectA, token: TOKEN_X, state });
    db.prepare('DELETE FROM projects WHERE id = ?').run(projectA);
    expect(repo.findByProjectId(projectA)).toBeNull();
  });
});
