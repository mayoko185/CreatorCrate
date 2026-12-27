import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createTagRepository } from '../src/data/tag-repository.js';
import { catalogueRecords } from './helpers/catalogue-records.js';
import { openTestDatabase } from './helpers/database.js';

describe('tag statements of physical project writes', () => {
  let tmpDir;
  let db;
  let repository;
  let projectId;
  let tags;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-tag-repository-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    repository = createTagRepository(db);
    projectId = Number(db.prepare(`
      INSERT INTO projects (title, slug, status, project_type) VALUES ('Tagged', 'tagged', 'tbd', 'images')
    `).run().lastInsertRowid);
    tags = ['Alpha', 'Beta', 'Gamma'].map((name) => catalogueRecords(db).createTag({ name }));
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const rows = () => db.prepare('SELECT rowid, tag_id, created_at FROM project_tags WHERE project_id = ? ORDER BY tag_id').all(projectId);
  const assigned = () => rows().map((row) => row.tag_id);

  it('offers only what a project write needs', () => {
    expect(Object.keys(repository).sort()).toEqual(['assignToProject', 'findById', 'replaceForProject']);
  });

  it('finds a tag by its id', () => {
    expect(repository.findById(tags[0].id)).toEqual(tags[0]);
    expect(repository.findById(999999)).toBeUndefined();
  });

  it('assigns a tag once and leaves a missing project or tag to the foreign keys', () => {
    expect(repository.assignToProject(projectId, tags[0].id)).toBe(true);
    expect(repository.assignToProject(projectId, tags[0].id)).toBe(false);
    expect(() => repository.assignToProject(projectId, 999999)).toThrow(/FOREIGN KEY/);
    expect(() => repository.assignToProject(999999, tags[0].id)).toThrow(/FOREIGN KEY/);
    expect(assigned()).toEqual([tags[0].id]);
  });

  it('replaces the complete set, rewriting no assignment that remains', () => {
    repository.replaceForProject(projectId, [tags[0].id, tags[1].id]);
    const kept = rows()[1];
    repository.replaceForProject(projectId, [tags[1].id, tags[2].id, tags[2].id]);
    expect(assigned()).toEqual([tags[1].id, tags[2].id]);
    expect(rows()[0]).toEqual(kept);
    repository.replaceForProject(projectId, []);
    expect(assigned()).toEqual([]);
  });

  it('rolls back a replacement naming a missing tag and refuses one that is no set', () => {
    repository.replaceForProject(projectId, [tags[0].id]);
    const before = rows();
    expect(() => repository.replaceForProject(projectId, [tags[1].id, 999999])).toThrow(/FOREIGN KEY/);
    expect(() => repository.replaceForProject(projectId, tags[1].id)).toThrow(TypeError);
    expect(rows()).toEqual(before);
  });

  it('takes part in the transaction that writes the project', () => {
    const write = db.transaction(() => {
      db.prepare("UPDATE projects SET title = 'Renamed' WHERE id = ?").run(projectId);
      repository.replaceForProject(projectId, [tags[0].id]);
      throw new Error('the write failed');
    });
    expect(write).toThrow('the write failed');
    expect(assigned()).toEqual([]);
    expect(db.prepare('SELECT title FROM projects WHERE id = ?').pluck().get(projectId)).toBe('Tagged');
  });
});
