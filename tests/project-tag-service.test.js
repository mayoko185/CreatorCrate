import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import {
  createProjectTagService, ProjectNotFoundError, ProjectTagsArchivedError, ProjectTagValidationError, TagNotFoundError,
} from '../src/services/project-tag-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { archiveProjectRecord, catalogueRecords } from './helpers/catalogue-records.js';
import { openTestDatabase } from './helpers/database.js';

describe('project tag service over CreatorCrate Core', () => {
  // A tag as Core gives it, of its stored row.
  const given = ({ id, display_name, normalized_name }) => ({ id, display_name, normalized_name });
  let tmpDir;
  let db;
  let records;
  let applicationLogger;
  let service;
  let tags;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-project-tag-service-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    records = catalogueRecords(db);
    applicationLogger = { info: vi.fn() };
    service = createProjectTagService({ tags: catalogueReadsOf(db).tags, changes: catalogueChangesOf(db), applicationLogger });
    const insert = db.prepare("INSERT INTO projects (id, title, slug, status, project_type) VALUES (?, ?, ?, 'tbd', 'images')");
    for (const id of [1, 2]) insert.run(id, `Project ${id}`, `project-${id}`);
    tags = ['zeta', 'Alpha', 'beta'].map((name) => records.createTag({ name }));
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const idsOf = (projectId) => records.listProjectTags(projectId).map(({ id }) => id);
  const logged = () => applicationLogger.info.mock.calls.map(([entry]) => [entry.event, entry.projectId, entry.context.assignmentCount]);

  it('requires its reads and changes', () => {
    expect(() => createProjectTagService({ tags: {} })).toThrow('createProjectTagService requires its tags and changes');
  });

  it('lists the tags of one project and of several in catalogue order', async () => {
    const [zeta, alpha, beta] = tags;
    records.replaceProjectTags(1, tags.map(({ id }) => id));
    records.replaceProjectTags(2, [beta.id]);
    expect(await service.listProjectTags(1)).toEqual([alpha, beta, zeta].map(given));
    const byProjectId = await service.listTagsOfProjects([1, 2]);
    expect(byProjectId.get(1).map(({ id }) => id)).toEqual([alpha.id, beta.id, zeta.id]);
    expect(byProjectId.get(2).map(({ id }) => id)).toEqual([beta.id]);
    await expect(service.listProjectTags(999)).rejects.toThrow(ProjectNotFoundError);
  });

  it('gives the project exactly the requested set and records what changed', async () => {
    const [zeta, alpha, beta] = tags;
    await service.replaceProjectTags(1, [zeta.id, alpha.id, zeta.id]);
    expect(idsOf(1)).toEqual([alpha.id, zeta.id]);
    await service.replaceProjectTags(1, [zeta.id, beta.id]);
    expect(idsOf(1)).toEqual([beta.id, zeta.id]);
    await service.replaceProjectTags(1, [zeta.id, beta.id]);
    await service.replaceProjectTags(1, []);
    expect(idsOf(1)).toEqual([]);
    expect(logged()).toEqual([
      ['project.tags.assigned', 1, 2], ['project.tags.assigned', 1, 1], ['project.tags.removed', 1, 1], ['project.tags.removed', 1, 2],
    ]);
  });

  it('refuses what is no set of tag ids before asking Core', async () => {
    const replaceProjectTags = vi.fn();
    const refusing = createProjectTagService({ tags: {}, changes: { replaceProjectTags } });
    for (const [projectId, tagIds] of [
      [0, []], ['1', []], [NaN, []], [1, undefined], [1, '1'], [1, { 0: 1 }], [1, [1, '2']], [1, [-1]], [1, [1.5]],
    ]) {
      await expect(refusing.replaceProjectTags(projectId, tagIds)).rejects.toThrow(ProjectTagValidationError);
    }
    expect(replaceProjectTags).not.toHaveBeenCalled();
  });

  it('changes nothing for a missing project, a missing tag or an archived project', async () => {
    const [zeta, alpha] = tags;
    records.replaceProjectTags(1, [zeta.id]);
    records.replaceProjectTags(2, [zeta.id]);
    archiveProjectRecord(db, 2);
    await expect(service.replaceProjectTags(999, [alpha.id])).rejects.toThrow(ProjectNotFoundError);
    await expect(service.replaceProjectTags(1, [alpha.id, 999])).rejects.toThrow(TagNotFoundError);
    await expect(service.replaceProjectTags(2, [alpha.id])).rejects.toThrow(ProjectTagsArchivedError);
    expect([idsOf(1), idsOf(2)]).toEqual([[zeta.id], [zeta.id]]);
    expect(logged()).toEqual([]);
  });
});
