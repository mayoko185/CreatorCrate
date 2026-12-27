import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import Database from 'better-sqlite3';
import slugify from '@sindresorhus/slugify';
import { closeDatabase } from '../src/db.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { openTestDatabase } from './helpers/database.js';
import { observeCatalogueReads } from './helpers/catalogue-core.js';
import { withCatalogueReads } from './helpers/catalogue-reads.js';
import { archiveProjectRecord, catalogueRecords } from './helpers/catalogue-records.js';

describe('project repository', () => {
  let tmpDir;
  let dbPath;
  let db;
  let repository;
  let tagRepository;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-projects-'));
    dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);
    repository = withCatalogueReads(createProjectRepository(db), db);
    tagRepository = catalogueRecords(db);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('creates a project without obsolete date fields', () => {
    const project = repository.create(sampleProject({ title: 'Sunset Sketch' }));
    expect(project.title).toBe('Sunset Sketch');
    expect(project.status).toBe('tbd');
    expect(project.project_type).toBe('images');
    expect(project).not.toHaveProperty('priority');
    expect(project).not.toHaveProperty('planned_date');
    expect(project).not.toHaveProperty('published_date');
    expect(project.slug).toBe('sunset-sketch');
    expect(project.archived_at).toBeNull();
  });

  it('finds a project by id', () => {
    const created = repository.create(sampleProject({ title: 'Portrait Study' }));
    const found = repository.findById(created.id);
    expect(found).toBeTruthy();
    expect(found.id).toBe(created.id);
    expect(found.project_type).toBe('images');
  });

  it('requires explicit Status and Project Type values at the create boundary', () => {
    expect(() => repository.create(sampleProject({ status: undefined })))
      .toThrow('Project creation requires an explicit status.');
    expect(() => repository.create(sampleProject({ projectType: undefined })))
      .toThrow('Project creation requires an explicit projectType.');
  });

  it('updates a project without obsolete date fields', () => {
    const created = repository.create(sampleProject({ title: 'Landscape', projectType: 'comic' }));
    const unchangedType = repository.update(created.id, {
      ...sampleProject({ title: 'Landscape', projectType: undefined }),
      status: 'in-progress',
    });
    expect(unchangedType.project_type).toBe('comic');

    const updated = repository.update(created.id, {
      ...sampleProject({ title: 'Mountain Landscape' }),
      status: 'in-progress',
      projectType: 'animation',
    });
    expect(updated.title).toBe('Mountain Landscape');
    expect(updated.status).toBe('in-progress');
    expect(updated.project_type).toBe('animation');
    expect(updated).not.toHaveProperty('priority');
    expect(updated).not.toHaveProperty('planned_date');
    expect(updated).not.toHaveProperty('published_date');
  });

  it('updates only active projects at the repository boundary', () => {
    const active = repository.create(sampleProject({ title: 'Active Project' }));
    const timestampArchived = repository.create(sampleProject({ title: 'Timestamp Archived' }));
    const legacyStatusArchived = repository.create(sampleProject({ title: 'Legacy Status Archived' }));
    archiveProjectRecord(db, timestampArchived.id);
    db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?")
      .run(legacyStatusArchived.id);

    const activeResult = repository.update(active.id, sampleProject({ title: 'Active Updated' }));
    const timestampArchivedResult = repository.update(
      timestampArchived.id,
      sampleProject({ title: 'Timestamp Archived Updated' }),
    );
    const legacyStatusArchivedResult = repository.update(
      legacyStatusArchived.id,
      sampleProject({ title: 'Legacy Status Archived Updated' }),
    );

    expect(activeResult.title).toBe('Active Updated');
    expect(repository.findById(active.id).title).toBe('Active Updated');
    expect(timestampArchivedResult).toBeUndefined();
    expect(repository.findById(timestampArchived.id).title).toBe('Timestamp Archived');
    expect(legacyStatusArchivedResult).toBeUndefined();
    expect(repository.findById(legacyStatusArchived.id)).toMatchObject({
      title: 'Legacy Status Archived',
      status: 'archived',
      archived_at: null,
    });
  });

  it('archives a project and preserves the record', () => {
    const created = repository.create(sampleProject({ title: 'Old Work' }));
    const archived = archiveProjectRecord(db, created.id);
    expect(archived.status).toBe('archived');
    expect(archived.archived_at).toBeTruthy();
    const found = repository.findById(created.id);
    expect(found.archived_at).toBeTruthy();
  });

  it('creates and updates a project with the completed status', () => {
    const created = repository.create(sampleProject({ title: 'Finished Piece', status: 'completed' }));
    expect(created.status).toBe('completed');
    const found = repository.findById(created.id);
    expect(found.status).toBe('completed');

    const other = repository.create(sampleProject({ title: 'Transitioning' }));
    const updated = repository.update(other.id, {
      ...sampleProject({ title: 'Transitioning' }),
      status: 'completed',
    });
    expect(updated.status).toBe('completed');
  });

  it('detects slug conflicts', () => {
    repository.create(sampleProject({ title: 'Conflict Test' }));
    expect(repository.slugExists('conflict-test')).toBe(true);
    expect(repository.slugExists('conflict-test', { excludeId: 1 })).toBe(false);
    expect(repository.slugExists('unused')).toBe(false);
  });

  it('filters by status', async () => {
    repository.create(sampleProject({ title: 'A', status: 'planned' }));
    repository.create(sampleProject({ title: 'B', status: 'ready' }));
    repository.create(sampleProject({ title: 'C', status: 'tbd' }));
    repository.create(sampleProject({ title: 'D', status: 'completed' }));

    const planned = await repository.list({ status: 'planned' });
    expect(planned.rows).toHaveLength(1);
    expect(planned.rows[0].title).toBe('A');

    const completed = await repository.list({ status: 'completed' });
    expect(completed.rows).toHaveLength(1);
    expect(completed.rows[0].title).toBe('D');

    const all = await repository.list();
    expect(all.rows).toHaveLength(4);
  });

  it('filters by multiple statuses while retaining archived selection semantics', async () => {
    const planned = repository.create(sampleProject({ title: 'Planned', status: 'planned' }));
    const ready = repository.create(sampleProject({ title: 'Ready', status: 'ready' }));
    repository.create(sampleProject({ title: 'TBD', status: 'tbd' }));
    const archived = repository.create(sampleProject({ title: 'Archived' }));
    archiveProjectRecord(db, archived.id);

    const active = await repository.list({
      statuses: ['ready', 'planned', 'ready'],
      sortBy: 'title',
      order: 'asc',
    });
    expect(active.rows.map((project) => project.id)).toEqual([planned.id, ready.id]);

    const combined = await repository.list({
      statuses: ['archived', 'planned'],
      includeArchived: true,
      sortBy: 'title',
      order: 'asc',
    });
    expect(combined.rows.map((project) => project.title)).toEqual(['Archived', 'Planned']);
  });

  it('filters by Project Type with OR semantics and composes it with status', async () => {
    const images = repository.create(sampleProject({ title: 'Images', status: 'planned', projectType: 'images' }));
    const comic = repository.create(sampleProject({ title: 'Comic', status: 'planned', projectType: 'comic' }));
    const animation = repository.create(sampleProject({ title: 'Animation', status: 'ready', projectType: 'animation' }));
    const wallpaper = repository.create(sampleProject({ title: 'Wallpaper', status: 'ready', projectType: 'wallpaper' }));

    for (const [projectType, expected] of [
      ['images', images],
      ['comic', comic],
      ['animation', animation],
      ['wallpaper', wallpaper],
    ]) {
      expect((await repository.list({ projectType })).rows.map((project) => project.id)).toEqual([expected.id]);
    }

    const multiple = await repository.list({ projectTypes: ['wallpaper', 'comic', 'invalid'], sortBy: 'title', order: 'asc' });
    expect(multiple.rows.map((project) => project.id)).toEqual([comic.id, wallpaper.id]);

    const combined = await repository.list({ projectTypes: ['images', 'comic'], status: 'planned', sortBy: 'title', order: 'asc' });
    expect(combined.rows.map((project) => project.id)).toEqual([comic.id, images.id]);

    const tag = tagRepository.create({ displayName: 'Project Type', normalizedName: 'project-type' });
    db.prepare('UPDATE projects SET description = ? WHERE id = ?').run('type search', images.id);
    tagRepository.assignToProject(images.id, tag.id);
    const composed = await repository.list({
      projectTypes: ['images', 'comic'],
      status: 'planned',
      search: 'type search',
      tagId: tag.id,
    });
    expect(composed.rows.map((project) => project.id)).toEqual([images.id]);
  });

  it('searches title, description, and notes', async () => {
    repository.create(sampleProject({ title: 'Alpha', description: 'first project', notes: '' }));
    repository.create(sampleProject({ title: 'Beta', description: '', notes: 'alpha notes here' }));
    repository.create(sampleProject({ title: 'Gamma', description: 'unrelated', notes: '' }));

    const result = await repository.list({ search: 'alpha' });
    expect(result.rows.map((p) => p.title)).toEqual(['Alpha', 'Beta']);
  });

  it('filters by project tag without duplicate rows or asset-only matches', async () => {
    const shared = tagRepository.create({ displayName: 'Shared', normalizedName: 'shared' });
    const additional = tagRepository.create({ displayName: 'Additional', normalizedName: 'additional' });
    const first = repository.create(sampleProject({ title: 'First Tagged' }));
    const second = repository.create(sampleProject({ title: 'Second Tagged' }));
    const assetOnlyProject = repository.create(sampleProject({ title: 'Asset Only Tag' }));
    const assetId = Number(db.prepare(`
      INSERT INTO assets (project_id, relative_path, filename)
      VALUES (?, ?, ?)
    `).run(assetOnlyProject.id, 'source/asset-only.png', 'asset-only.png').lastInsertRowid);

    tagRepository.assignToProject(first.id, shared.id);
    tagRepository.assignToProject(first.id, additional.id);
    tagRepository.assignToProject(second.id, shared.id);
    tagRepository.assignToAsset(assetId, shared.id);

    const result = await repository.list({ tagId: shared.id, sortBy: 'title', order: 'asc' });

    expect(result.total).toBe(2);
    expect(result.rows.map((project) => project.title)).toEqual(['First Tagged', 'Second Tagged']);
    expect(new Set(result.rows.map((project) => project.id)).size).toBe(result.rows.length);
  });

  it('filters by any selected project tag without matching asset-only assignments', async () => {
    const shared = tagRepository.create({ displayName: 'Shared', normalizedName: 'shared' });
    const additional = tagRepository.create({ displayName: 'Additional', normalizedName: 'additional' });
    const sharedProject = repository.create(sampleProject({ title: 'Shared Project' }));
    const additionalProject = repository.create(sampleProject({ title: 'Additional Project' }));
    const assetOnlyProject = repository.create(sampleProject({ title: 'Asset Only Project' }));
    const assetId = Number(db.prepare(`
      INSERT INTO assets (project_id, relative_path, filename)
      VALUES (?, ?, ?)
    `).run(assetOnlyProject.id, 'source/asset-only.png', 'asset-only.png').lastInsertRowid);

    tagRepository.assignToProject(sharedProject.id, shared.id);
    tagRepository.assignToProject(additionalProject.id, additional.id);
    tagRepository.assignToAsset(assetId, shared.id);

    const result = await repository.list({ tagIds: [additional.id, shared.id], sortBy: 'title', order: 'asc' });

    expect(result.total).toBe(2);
    expect(result.rows.map((project) => project.title)).toEqual(['Additional Project', 'Shared Project']);
    expect(result.rows.map((project) => project.id)).not.toContain(assetOnlyProject.id);
  });

  it('filters by a single project id while excluding other projects', async () => {
    const first = repository.create(sampleProject({ title: 'Project Filter First' }));
    const second = repository.create(sampleProject({ title: 'Project Filter Second' }));
    const third = repository.create(sampleProject({ title: 'Project Filter Third' }));

    const result = await repository.list({ projectId: second.id, sortBy: 'title', order: 'asc' });

    expect(result.total).toBe(1);
    expect(result.rows.map((project) => project.id)).toEqual([second.id]);
    expect(result.rows.map((project) => project.id)).not.toContain(first.id);
    expect(result.rows.map((project) => project.id)).not.toContain(third.id);
  });

  it('composes project id filter with status, search, and tag predicates', async () => {
    const tag = tagRepository.create({ displayName: 'Composed', normalizedName: 'composed' });
    const match = repository.create(sampleProject({
      title: 'Composed Match',
      status: 'planned',
      description: 'find me',
    }));
    const sameProjectWrongStatus = repository.create(sampleProject({
      title: 'Same Project Wrong Status',
      status: 'ready',
    }));
    const wrongProjectRightStatus = repository.create(sampleProject({
      title: 'Wrong Project Right Status',
      status: 'planned',
      description: 'find me',
    }));

    tagRepository.assignToProject(match.id, tag.id);
    tagRepository.assignToProject(sameProjectWrongStatus.id, tag.id);
    tagRepository.assignToProject(wrongProjectRightStatus.id, tag.id);

    const composed = await repository.list({
      projectId: match.id,
      status: 'planned',
      search: 'find me',
      tagId: tag.id,
    });

    expect(composed.total).toBe(1);
    expect(composed.rows[0].id).toBe(match.id);
  });

  describe('WP10a multiple project ids', () => {
    const ids = (result) => result.rows.map((project) => project.id);

    it('ORs selected project ids in both count and rows', async () => {
      const first = repository.create(sampleProject({ title: 'Multi A' }));
      const second = repository.create(sampleProject({ title: 'Multi B' }));
      const third = repository.create(sampleProject({ title: 'Multi C' }));
      const prepareSpy = vi.spyOn(db, 'prepare');

      const result = await repository.list({
        projectIds: [third.id, first.id, third.id], sortBy: 'title', order: 'asc', limit: 25, offset: 0,
      });

      expect(result.total).toBe(2);
      expect(await ids(result)).toEqual([first.id, third.id]);
      expect(await ids(result)).not.toContain(second.id);
    });

    it('lets projectIds be the authority over the legacy projectId alias', async () => {
      const first = repository.create(sampleProject({ title: 'Alias A' }));
      const second = repository.create(sampleProject({ title: 'Alias B' }));

      expect(await ids(await repository.list({ projectId: first.id }))).toEqual([first.id]);
      expect(await ids(await repository.list({ projectId: first.id, projectIds: [second.id] }))).toEqual([second.id]);
      expect((await repository.list({ projectId: first.id, projectIds: [] })).total).toBe(2);
      expect((await repository.list({ projectIds: [] })).total).toBe(2);
      expect((await repository.list({ projectId: null })).total).toBe(2);
    });

    it('fails closed for a supplied selection with no usable ids', async () => {
      repository.create(sampleProject({ title: 'Closed A' }));
      for (const projectIds of [[0], [-1], [1.5], ['1'], [Number.MAX_SAFE_INTEGER + 2]]) {
        expect((await repository.list({ projectIds })).total).toBe(0);
      }
      expect((await repository.list({ projectId: '1' })).total).toBe(0);
    });

    it('keeps unknown ids restrictive and composes archived ids with the archived-status rules', async () => {
      const active = repository.create(sampleProject({ title: 'Eligible Active', status: 'planned' }));
      const archived = repository.create(sampleProject({ title: 'Eligible Archived', status: 'planned' }));
      repository.create(sampleProject({ title: 'Eligible Other', status: 'planned' }));
      archiveProjectRecord(db, archived.id);

      expect((await repository.list({ projectIds: [999999] })).total).toBe(0);
      expect(await ids(await repository.list({ projectIds: [active.id, 999999] }))).toEqual([active.id]);
      expect((await repository.list({ projectIds: [archived.id] })).total).toBe(0);
      expect(await ids(await repository.list({ projectIds: [active.id, archived.id] }))).toEqual([active.id]);
      expect(await ids(await repository.list({
        projectIds: [active.id, archived.id], statuses: ['archived'], includeArchived: true,
      }))).toEqual([archived.id]);
      expect(await ids(await repository.list({
        projectIds: [active.id, archived.id], statuses: ['archived', 'planned'], includeArchived: true,
        sortBy: 'title', order: 'asc',
      }))).toEqual([active.id, archived.id]);
    });

    it('ANDs the project selection with Status, Project Type, Tag and Search without duplicate rows', async () => {
      const red = tagRepository.create({ displayName: 'Red', normalizedName: 'red' });
      const blue = tagRepository.create({ displayName: 'Blue', normalizedName: 'blue' });
      const comicReady = repository.create(sampleProject({
        title: 'Comic Ready', status: 'ready', projectType: 'comic', description: 'needle',
      }));
      const comicPlanned = repository.create(sampleProject({ title: 'Comic Planned', status: 'planned', projectType: 'comic' }));
      const imagesReady = repository.create(sampleProject({
        title: 'Images Ready', status: 'ready', projectType: 'images', description: 'needle',
      }));
      const outside = repository.create(sampleProject({ title: 'Outside Comic Ready', status: 'ready', projectType: 'comic' }));
      for (const project of [comicReady, comicPlanned, imagesReady, outside]) {
        tagRepository.assignToProject(project.id, red.id);
      }
      tagRepository.assignToProject(comicReady.id, blue.id);
      tagRepository.assignToProject(imagesReady.id, blue.id);
      const projectIds = [comicReady.id, comicPlanned.id, imagesReady.id];
      const list = async (options) => await ids(await repository.list({ projectIds, sortBy: 'title', order: 'asc', ...options }));

      expect(await list({})).toEqual([comicPlanned.id, comicReady.id, imagesReady.id]);
      expect(await list({ statuses: ['ready'] })).toEqual([comicReady.id, imagesReady.id]);
      expect(await list({ projectTypes: ['comic'] })).toEqual([comicPlanned.id, comicReady.id]);
      expect(await list({ statuses: ['ready', 'planned'], projectTypes: ['comic'] })).toEqual([comicPlanned.id, comicReady.id]);
      expect(await list({ tagIds: [red.id, blue.id] })).toEqual([comicPlanned.id, comicReady.id, imagesReady.id]);
      expect((await repository.list({ projectIds, tagIds: [red.id, blue.id] })).total).toBe(3);
      expect(await list({ tagIds: [blue.id], projectTypes: ['comic'] })).toEqual([comicReady.id]);
      expect(await list({ search: 'needle' })).toEqual([comicReady.id, imagesReady.id]);
      expect(await list({ search: 'needle', statuses: ['ready'], projectTypes: ['images'], tagIds: [blue.id] }))
        .toEqual([imagesReady.id]);
      expect(await list({ statuses: ['tbd'] })).toEqual([]);
      expect((await repository.list({ projectIds, statuses: ['tbd'] })).total).toBe(0);
    });

    it('counts and paginates a large selection in fixed pages with stable ordering', async () => {
      const created = [];
      for (let i = 0; i < 30; i += 1) {
        created.push(repository.create(sampleProject({ title: `Paged ${String(i).padStart(2, '0')}` })));
      }
      const selected = created.slice(0, 28).map((project) => project.id);
      const options = { projectIds: [...selected].reverse(), sortBy: 'title', order: 'asc', tieBreakById: true };

      const count = await repository.list({ ...options, limit: 0 });
      const page1 = await repository.list({ ...options, limit: 25, offset: 0, knownTotal: count.total });
      const page2 = await repository.list({ ...options, limit: 25, offset: 25 });

      expect(count.total).toBe(28);
      expect(page2.total).toBe(28);
      expect(await ids(page1)).toEqual(selected.slice(0, 25));
      expect(await ids(page2)).toEqual(selected.slice(25));
      expect(new Set([...await ids(page1), ...await ids(page2)]).size).toBe(28);
      expect(await ids(await repository.list({ ...options, limit: 25, offset: 50 }))).toEqual([]);
    });
  });

  it('supports the retained Project sorts and falls back from obsolete date sort keys', async () => {
    const older = repository.create(sampleProject({ title: 'Zulu' }));
    const newer = repository.create(sampleProject({ title: 'Alpha' }));
    db.prepare('UPDATE projects SET updated_at = ? WHERE id = ?').run('2025-01-01 00:00:00', older.id);
    db.prepare('UPDATE projects SET updated_at = ? WHERE id = ?').run('2025-02-01 00:00:00', newer.id);

    expect((await repository.list({ sortBy: 'title', order: 'asc' })).rows.map((project) => project.id))
      .toEqual([newer.id, older.id]);
    for (const obsoleteSort of ['planned', 'published']) {
      expect((await repository.list({ sortBy: obsoleteSort, order: 'asc' })).rows.map((project) => project.id))
        .toEqual([older.id, newer.id]);
    }
  });

  it('breaks equal sort keys by id in the sort direction when requested', async () => {
    const first = repository.create(sampleProject({ title: 'Same Moment A' }));
    const second = repository.create(sampleProject({ title: 'Same Moment B' }));
    const third = repository.create(sampleProject({ title: 'Same Moment C' }));
    const newest = repository.create(sampleProject({ title: 'Newest' }));
    const archived = repository.create(sampleProject({ title: 'Archived Same Moment' }));
    db.prepare('UPDATE projects SET updated_at = ? WHERE id IN (?, ?, ?)')
      .run('2026-10-01 00:00:00', first.id, second.id, third.id);
    db.prepare('UPDATE projects SET updated_at = ? WHERE id = ?').run('2026-10-02 00:00:00', newest.id);
    archiveProjectRecord(db, archived.id);
    db.prepare('UPDATE projects SET updated_at = ? WHERE id = ?').run('2026-10-01 00:00:00', archived.id);

    const stable = { sortBy: 'updated', order: 'desc', includeArchived: false, tieBreakById: true };
    const descending = await repository.list(stable);
    expect(descending.rows.map((project) => project.id)).toEqual([newest.id, third.id, second.id, first.id]);
    expect(descending.total).toBe(4);

    const pageOne = await repository.list({ ...stable, limit: 2, offset: 0 });
    const pageTwo = await repository.list({ ...stable, limit: 2, offset: 2 });
    expect([...pageOne.rows, ...pageTwo.rows].map((project) => project.id))
      .toEqual([newest.id, third.id, second.id, first.id]);

    expect((await repository.list({ ...stable, order: 'asc' })).rows.map((project) => project.id))
      .toEqual([first.id, second.id, third.id, newest.id]);
  });

  it('composes tag, search, status, and archived predicates and stops matching after tag deletion', async () => {
    const tag = tagRepository.create({ displayName: 'Needle', normalizedName: 'needle' });
    const planned = repository.create(sampleProject({ title: 'Needle Planned', status: 'planned' }));
    const ready = repository.create(sampleProject({ title: 'Needle Ready', status: 'ready' }));
    repository.create(sampleProject({ title: 'Other Planned', status: 'planned' }));
    const archived = repository.create(sampleProject({ title: 'Needle Archived' }));
    archiveProjectRecord(db, archived.id);

    for (const project of [planned, ready, archived]) {
      tagRepository.assignToProject(project.id, tag.id);
    }

    const composed = await repository.list({ tagId: tag.id, search: 'needle', status: 'planned' });
    expect(composed.total).toBe(1);
    expect(composed.rows.map((project) => project.id)).toEqual([planned.id]);

    const defaultList = await repository.list({ tagId: tag.id });
    expect(defaultList.total).toBe(2);
    expect(defaultList.rows.map((project) => project.id)).not.toContain(archived.id);

    const archivedList = await repository.list({ tagId: tag.id, status: 'archived', includeArchived: true });
    expect(archivedList.total).toBe(1);
    expect(archivedList.rows.map((project) => project.id)).toEqual([archived.id]);

    tagRepository.deleteTag(tag.id);
    expect((await repository.list({ tagId: tag.id })).total).toBe(0);
  });

  it('treats search wildcards as literal characters', async () => {
    repository.create(sampleProject({ title: '100% Done', description: '', notes: '' }));
    repository.create(sampleProject({ title: 'A_B Test', description: '', notes: '' }));
    repository.create(sampleProject({ title: 'Path \\ Name', description: '', notes: '' }));
    repository.create(sampleProject({ title: 'Alpha', description: '', notes: '' }));

    const percent = await repository.list({ search: '%' });
    expect(percent.rows).toHaveLength(1);
    expect(percent.rows[0].title).toBe('100% Done');

    const underscore = await repository.list({ search: '_' });
    expect(underscore.rows).toHaveLength(1);
    expect(underscore.rows[0].title).toBe('A_B Test');

    const backslash = await repository.list({ search: '\\' });
    expect(backslash.rows).toHaveLength(1);
    expect(backslash.rows[0].title).toBe('Path \\ Name');
  });

  it('answers only the total for an explicit zero-row request', async () => {
    repository.create(sampleProject({ title: 'Matching', status: 'planned' }));
    repository.create(sampleProject({ title: 'Not matching', status: 'tbd' }));

    const { result, reads } = await observeCatalogueReads(async () => await repository.list({ status: 'planned', limit: 0 }));

    expect(result).toEqual({ rows: [], total: 1 });
    // One read, delivering its head alone.
    expect(reads.map((read) => read.kinds)).toEqual([{ 1: 1 }]);
  });

  it('retains count, row, filtering, ordering, and metadata behavior for normal row requests', async () => {
    repository.create(sampleProject({ title: 'Planned B', status: 'planned' }));
    repository.create(sampleProject({ title: 'Planned A', status: 'planned' }));
    repository.create(sampleProject({ title: 'Other', status: 'tbd' }));

    const result = await repository.list({
      status: 'planned',
      sortBy: 'title',
      order: 'asc',
      limit: 1,
      offset: 0,
    });

    expect(result.total).toBe(2);
    expect(result.rows.map((project) => project.title)).toEqual(['Planned A']);
  });

  it('paginates results', async () => {
    for (let i = 1; i <= 30; i += 1) {
      repository.create(sampleProject({ title: `Project ${String(i).padStart(2, '0')}` }));
    }
    const page1 = await repository.list({ limit: 25, offset: 0 });
    expect(page1.rows).toHaveLength(25);
    expect(page1.total).toBe(30);

    const page2 = await repository.list({ limit: 25, offset: 25 });
    expect(page2.rows).toHaveLength(5);
  });

  it('paginates after applying the tag predicate', async () => {
    const tag = tagRepository.create({ displayName: 'Paged', normalizedName: 'paged' });
    const matching = [1, 2, 3].map((number) => repository.create(
      sampleProject({ title: `Tagged ${String(number).padStart(2, '0')}` })
    ));
    repository.create(sampleProject({ title: 'Tagged 02.5 Unmatched' }));
    for (const project of matching) tagRepository.assignToProject(project.id, tag.id);

    const page1 = await repository.list({ tagId: tag.id, sortBy: 'title', order: 'asc', limit: 2, offset: 0 });
    const page2 = await repository.list({ tagId: tag.id, sortBy: 'title', order: 'asc', limit: 2, offset: 2 });

    expect(page1.total).toBe(3);
    expect(page1.rows.map((project) => project.title)).toEqual(['Tagged 01', 'Tagged 02']);
    expect(page2.total).toBe(3);
    expect(page2.rows.map((project) => project.title)).toEqual(['Tagged 03']);
  });

  it('counts projects by status', async () => {
    repository.create(sampleProject({ title: 'TBD 1' }));
    repository.create(sampleProject({ title: 'TBD 2' }));
    repository.create(sampleProject({ title: 'Planned', status: 'planned' }));
    const archived = repository.create(sampleProject({ title: 'Archived' }));
    repository.create(sampleProject({ title: 'Legacy Status Archived', status: 'archived' }));
    archiveProjectRecord(db, archived.id);

    const counts = await repository.countByStatus();
    expect(counts.tbd).toBe(2);
    expect(counts.planned).toBe(1);
    // Archived projects, by either mark, are no status of an active one.
    expect(counts).not.toHaveProperty('archived');
  });

  it('offers archived parent projects to the Calendar without changing active asset options', async () => {
    const active = repository.create(sampleProject({ title: 'Active' }));
    const archived = repository.create(sampleProject({ title: 'Archived' }));
    archiveProjectRecord(db, archived.id);

    expect((await repository.listCalendarFilterOptions()).map(({ id }) => id)).toEqual([
      active.id, archived.id,
    ]);
    expect(repository.listActiveAssetFilterOptions().map(({ id }) => id)).toEqual([active.id]);
  });

  it('does not include archived projects in default list', async () => {
    const active = repository.create(sampleProject({ title: 'Active' }));
    const archived = repository.create(sampleProject({ title: 'Archived' }));
    archiveProjectRecord(db, archived.id);

    const list = await repository.list();
    expect(list.rows.map((p) => p.id)).toContain(active.id);
    expect(list.rows.map((p) => p.id)).not.toContain(archived.id);
  });

  it('returns archived projects only when requested', async () => {
    const active = repository.create(sampleProject({ title: 'Active' }));
    const archived = repository.create(sampleProject({ title: 'Archived' }));
    const statusOnlyArchived = repository.create(sampleProject({
      title: 'Status Only Archived', status: 'archived',
    }));
    archiveProjectRecord(db, archived.id);

    const list = await repository.list({ status: 'archived', includeArchived: true });
    expect(list.rows.map((p) => p.id)).toContain(archived.id);
    expect(list.rows.map((p) => p.id)).toContain(statusOnlyArchived.id);
    expect(list.rows.map((p) => p.id)).not.toContain(active.id);
    expect((await repository.list()).rows.map((p) => p.id)).not.toContain(statusOnlyArchived.id);
  });

  it('lists complete active asset-filter options with only ID and title', () => {
    const beta = repository.create(sampleProject({ title: 'Beta Option' }));
    const alpha = repository.create(sampleProject({ title: 'Alpha Option' }));
    const archived = repository.create(sampleProject({ title: 'Archived Option' }));
    const statusOnlyArchived = repository.create(sampleProject({
      title: 'Status Only Archived Option',
      status: 'archived',
    }));
    archiveProjectRecord(db, archived.id);

    const options = repository.listActiveAssetFilterOptions();
    expect(options).toEqual([
      { id: alpha.id, title: 'Alpha Option' },
      { id: beta.id, title: 'Beta Option' },
    ]);
    expect(options.map((option) => option.id)).not.toContain(statusOnlyArchived.id);
  });

  describe('searchAssetPickerProjects', () => {
    it('returns bounded, title-only matches including archived projects with deterministic continuation', async () => {
      const titles = [
        'Alpha 01', 'Alpha 02', 'Alpha 03', 'Alpha 04', 'Alpha 05', 'Alpha 06',
      ];
      const projects = titles.map((title) => repository.create(sampleProject({ title })));
      const archived = repository.create(sampleProject({ title: 'Alpha Archived' }));
      archiveProjectRecord(db, archived.id);
      repository.create(sampleProject({ title: 'Beta Excluded' }));

      const first = await repository.searchAssetPickerProjects({ query: 'ALPHA', limit: 3 });
      const second = await repository.searchAssetPickerProjects({
        query: 'ALPHA', limit: 3, cursor: first.nextCursor,
      });
      const third = await repository.searchAssetPickerProjects({
        query: 'ALPHA', limit: 3, cursor: second.nextCursor,
      });

      expect(first.rows).toHaveLength(3);
      expect(first.rows.map((project) => Object.keys(project).sort())).toEqual([
        ['id', 'is_archived', 'title'],
        ['id', 'is_archived', 'title'],
        ['id', 'is_archived', 'title'],
      ]);
      expect([...first.rows, ...second.rows, ...third.rows].map((project) => project.id)).toEqual([
        ...projects.map((project) => project.id), archived.id,
      ]);
      expect([...first.rows, ...second.rows, ...third.rows].find((project) => project.id === archived.id))
        .toMatchObject({ is_archived: 1 });
      expect(first.nextCursor).toEqual(expect.any(String));
      expect(second.nextCursor).toEqual(expect.any(String));
      expect(third.nextCursor).toBeNull();
    });

    it('treats title LIKE metacharacters literally and rejects malformed or query-mismatched cursors', async () => {
      const percent = repository.create(sampleProject({ title: '100% Complete' }));
      const underscore = repository.create(sampleProject({ title: 'A_B Project' }));
      repository.create(sampleProject({ title: 'Plain Project' }));

      expect((await repository.searchAssetPickerProjects({ query: '%', limit: 10 })).rows.map((project) => project.id))
        .toEqual([percent.id]);
      expect((await repository.searchAssetPickerProjects({ query: '_', limit: 10 })).rows.map((project) => project.id))
        .toEqual([underscore.id]);
      await expect((async () => await repository.searchAssetPickerProjects({ cursor: 'not-a-cursor' }))())
        .rejects.toThrow(/Invalid asset picker cursor/);

      const page = await repository.searchAssetPickerProjects({ query: 'project', limit: 1 });
      await expect((async () => await repository.searchAssetPickerProjects({
        query: 'plain', limit: 1, cursor: page.nextCursor,
      }))()).rejects.toThrow(/Invalid asset picker cursor/);
    });
  });

  describe('project_dir', () => {
    it('defaults to null for new projects', () => {
      const project = repository.create(sampleProject({ title: 'Dir Test' }));
      expect(project.project_dir).toBeNull();
    });

    it('can set and retrieve project_dir', () => {
      const project = repository.create(sampleProject({ title: 'Dir Update' }));
      const updated = repository.setProjectDir(project.id, '000001-dir-update');
      expect(updated.project_dir).toBe('000001-dir-update');

      const found = repository.findById(project.id);
      expect(found.project_dir).toBe('000001-dir-update');
    });

    it('can set project_dir to null', () => {
      const project = repository.create(sampleProject({ title: 'Dir Nullable' }));
      repository.setProjectDir(project.id, '000001-dir-nullable');
      const cleared = repository.setProjectDir(project.id, null);
      expect(cleared.project_dir).toBeNull();
    });

    it('preserves project_dir across an archive', () => {
      const project = repository.create(sampleProject({ title: 'Dir Archive' }));
      repository.setProjectDir(project.id, '000001-dir-archive');

      const archived = archiveProjectRecord(db, project.id);

      expect(archived.project_dir).toBe('000001-dir-archive');
      expect(repository.findById(project.id).project_dir).toBe('000001-dir-archive');
    });
  });
});

function sampleProject(overrides = {}) {
  const title = overrides.title ?? 'Untitled';
  return {
    title,
    slug: slugify(title, { lowercase: true }),
    description: '',
    notes: '',
    status: 'tbd',
    projectType: 'images',
    patreonUrl: null,
    ...overrides,
  };
}
