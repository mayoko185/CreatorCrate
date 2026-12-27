import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { ReleaseParentArchivedError } from '../src/services/release-service.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { releaseServiceOf } from './helpers/release-core.js';
import { openTestDatabase } from './helpers/database.js';
import { withCatalogueReads } from './helpers/catalogue-reads.js';
import { releaseRecords } from './helpers/release-records.js';

function projectInput(title) {
  return {
    title,
    slug: title.toLowerCase().replaceAll(' ', '-'),
    description: '',
    notes: '',
    status: 'tbd',
    projectType: 'images',
    priority: 'normal',
    plannedDate: null,
    publishedDate: null,
    patreonUrl: null,
  };
}

function releaseInput(title, plannedDate = null) {
  return {
    title,
    description: '',
    notes: '',
    plannedDate,
    plannedTime: null,
    publishedDate: null,
    patreonUrl: null,
  };
}

function assetInput(projectId, filename) {
  return {
    projectId,
    relativePath: filename,
    filename,
    extension: 'txt',
    mimeType: 'text/plain',
    sizeBytes: 1,
    modifiedAt: '2026-09-09T00:00:00Z',
  };
}

describe('legacy status-only Archived release boundaries', () => {
  let tmpDir;
  let db;
  let projectRepository;
  let releaseRepository;
  let assetRepository;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-archived-release-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    projectRepository = createProjectRepository(db);
    releaseRepository = releaseRecords(db);
    assetRepository = withCatalogueReads(createAssetRepository(db), db);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('rejects service mutation for a status-only archived parent and preserves active mutation', async () => {
    const service = releaseServiceOf(db);
    const archivedProject = projectRepository.create(projectInput('Legacy Archived Service'));
    const archivedRelease = releaseRepository.create(archivedProject.id, releaseInput('Before'));
    db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?").run(archivedProject.id);

    await expect(service.updateRelease(archivedRelease.id, releaseInput('Must Not Change')))
      .rejects.toThrow(ReleaseParentArchivedError);
    expect((await service.findRelease(archivedRelease.id)).title).toBe('Before');

    const activeProject = projectRepository.create(projectInput('Active Service Control'));
    const activeRelease = releaseRepository.create(activeProject.id, releaseInput('Active Before'));
    expect((await service.updateRelease(activeRelease.id, releaseInput('Active After'))).title).toBe('Active After');
  });

  it('excludes a status-only archived parent from what is overdue', async () => {
    const archivedProject = projectRepository.create(projectInput('Legacy Archived SQL'));
    const activeProject = projectRepository.create(projectInput('Active SQL Control'));
    const archivedRelease = releaseRepository.create({
      projectId: archivedProject.id,
      ...releaseInput('Hidden Overdue', '2020-01-01'),
    });
    const activeRelease = releaseRepository.create({
      projectId: activeProject.id,
      ...releaseInput('Visible Overdue', '2020-01-01'),
    });
    const archivedMissing = assetRepository.upsert(
      archivedProject.id,
      'archived-missing.txt',
      assetInput(archivedProject.id, 'archived-missing.txt'),
    );
    const activeMissing = assetRepository.upsert(
      activeProject.id,
      'active-missing.txt',
      assetInput(activeProject.id, 'active-missing.txt'),
    );
    db.prepare("UPDATE assets SET is_present = 0, missing_since = datetime('now') WHERE id IN (?, ?)")
      .run(archivedMissing.id, activeMissing.id);
    releaseRepository.addReleaseAsset(archivedRelease.id, archivedMissing.id, 'attachment', 0);
    releaseRepository.addReleaseAsset(activeRelease.id, activeMissing.id, 'attachment', 0);
    db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?").run(archivedProject.id);

    const { rows } = await catalogueReadsOf(db).releases.list({
      today: '2025-06-15', schedule: 'overdue', includeArchived: true, sortBy: 'updated', order: 'desc', page: 1, pageSize: 25,
    });
    expect(rows.map((release) => [release.id, release.missing_asset_count])).toEqual([[activeRelease.id, 1]]);
  });

  it('excludes a status-only archived parent from every Dashboard projection', async () => {
    const archivedProject = projectRepository.create(projectInput('Legacy Archived Dashboard'));
    const activeProject = projectRepository.create(projectInput('Active Dashboard Control'));
    for (const project of [archivedProject, activeProject]) {
      releaseRepository.create({ projectId: project.id, ...releaseInput('Overdue', '2025-06-10') });
      releaseRepository.create({ projectId: project.id, ...releaseInput('Undated') });
      releaseRepository.create({
        projectId: project.id,
        ...releaseInput('Published'),
        publishedDate: '2025-06-16',
      });
      const missing = assetRepository.upsert(project.id, 'missing.txt', assetInput(project.id, 'missing.txt'));
      db.prepare("UPDATE assets SET is_present = 0, missing_since = datetime('now') WHERE id = ?").run(missing.id);
      const release = releaseRepository.create({ projectId: project.id, ...releaseInput('Missing', '2025-06-17') });
      releaseRepository.addReleaseAsset(release.id, missing.id, 'attachment', 0);
    }
    db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?").run(archivedProject.id);

    const told = await catalogueReadsOf(db).releases.dashboard({
      today: '2025-06-15', weekEnd: '2025-06-22', tomorrow: '2025-06-16', stripStart: '2025-06-09', stripEnd: '2025-06-23',
      limits: { later: 5, undated: 10, published: 5, openDays: 3, projects: 8 }, retained: [],
    });
    expect(told.totals).toEqual({ overdue: 1, today: 0, next7: 1, later: 0, undated: 1 });
    expect(Object.keys(told.groups).sort()).toEqual(['next7', 'overdue', 'published', 'undated']);
    for (const rows of Object.values(told.groups)) expect(rows.map((row) => row.project_id)).toEqual([activeProject.id]);
    expect(told.days).toEqual([
      { date: '2025-06-10', published: 0, scheduled: 0, overdue: 1 },
      { date: '2025-06-16', published: 1, scheduled: 0, overdue: 0 },
      { date: '2025-06-17', published: 0, scheduled: 1, overdue: 0 },
    ]);
    expect([...told.next.keys()]).toEqual([activeProject.id]);
    expect(await assetRepository.countMissingInActiveProjects()).toBe(1);
  });
});
