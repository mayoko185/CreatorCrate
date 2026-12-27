import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import slugify from '@sindresorhus/slugify';
import { closeDatabase } from '../src/db.js';
import { ReleaseValidationError, ReleaseNotFoundError, ReleaseArchivedError, ReleaseParentArchivedError, ReleasePublishedError, AssetNotFoundError } from '../src/services/release-service.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { AssetCategoryNotFoundError } from '../src/services/asset-category-service.js';
import { AssetCategoryValidationError } from '../src/services/asset-category-validation.js';
import { getLocalTodayIso } from '../src/util/date.js';
import { applicationLogsOf, loggerOver } from './helpers/application-logs.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import { createProjectImageSettingsService } from '../src/services/project-image-settings-service.js';
import { projectImagePresentationPolicy } from '../src/services/project-image-policy.js';
import { buildReleaseAssetPagePresentation } from '../src/services/release-asset-presenter.js';
import { openTestDatabase } from './helpers/database.js';
import { catalogueReadsOf, observeCatalogueReads } from './helpers/catalogue-core.js';
import { archiveProjectRecord } from './helpers/catalogue-records.js';
import { releaseServiceOf } from './helpers/release-core.js';
import { releaseRecords } from './helpers/release-records.js';
import { socialPrepRecords } from './helpers/social-prep-records.js';

function sampleProject(overrides = {}) {
  const title = overrides.title ?? 'Test Project';
  return {
    title,
    slug: slugify(title, { lowercase: true }),
    description: '',
    notes: '',
    status: 'tbd',
    projectType: 'images',
    priority: 'normal',
    plannedDate: null,
    publishedDate: null,
    patreonUrl: null,
    ...overrides,
  };
}

function validInput(overrides = {}) {
  return {
    title: 'Test Release',
    description: '',
    notes: '',
    plannedDate: null,
    patreonUrl: null,
    ...overrides,
  };
}

function sampleAsset(projectId, overrides = {}) {
  return {
    projectId,
    relativePath: overrides.relativePath ?? 'test.txt',
    filename: overrides.filename ?? 'test.txt',
    extension: overrides.extension ?? 'txt',
    mimeType: overrides.mimeType ?? 'text/plain',
    sizeBytes: overrides.sizeBytes ?? 100,
    modifiedAt: overrides.modifiedAt ?? '2025-01-01T00:00:00Z',
  };
}

/**
 * Create a release with a selected present asset. Returns { release, asset }.
 */
async function createPublishableRelease(service, releases, assetRepo, projectId, inputOverrides = {}) {
  const release = releases.create(projectId, validInput(inputOverrides));
  const asset = assetRepo.upsert(projectId, 'pub-asset.txt', sampleAsset(projectId, { relativePath: 'pub-asset.txt' }));
  await service.selectAssets(release.id, [{ assetId: asset.id, role: 'primary', sortOrder: 0 }]);
  return { release, asset };
}

function snapshotReleaseRow(db, releaseId) {
  return db.prepare('SELECT * FROM releases WHERE id = ?').get(releaseId);
}

const publishedBy = async (service, ...args) => (await service.publishRelease(...args)).release;

describe('release service', () => {
  let tmpDir;
  let dbPath;
  let db;
  let service;
  let releases;
  let projectRepo;
  let assetRepo;
  let categoryRepo;
  let projectId;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-release-svc-'));
    dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);
    service = releaseServiceOf(db);
    releases = releaseRecords(db);
    projectRepo = createProjectRepository(db);
    assetRepo = createAssetRepository(db);
    categoryRepo = createAssetCategoryRepository(db);
    const project = projectRepo.create(sampleProject({ title: 'Parent Project' }));
    projectId = project.id;
    db.prepare("UPDATE projects SET status = 'ready' WHERE id = ?").run(projectId);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('updateRelease', () => {
    const chosen = (id) => releases.platforms(id).filter((row) => row.is_selected).map((row) => row.platform);
    const refused = (errors) => expect.objectContaining({ errors });

    it('retains or removes a saved unconfigured platform without allowing new unconfigured selections', async () => {
      const invalid = refused({ selectedPlatforms: 'Select valid configured platforms.' });
      const first = releases.create(projectId, validInput({ title: 'First', platforms: ['x'] }));
      const second = releases.create(projectId, validInput({ title: 'Second' }));
      releases.savePreparation({ platforms: ['bluesky'] });

      await service.updateRelease(first.id, validInput({ title: 'Edited', selectedPlatforms: ['x'] }));
      expect(releases.findById(first.id).title).toBe('Edited');
      expect(chosen(first.id)).toEqual(['x']);
      for (const [releaseId, selection] of [[first.id, ['x', 'bogus']], [second.id, ['x']]]) {
        await expect(service.updateRelease(releaseId, validInput({ title: 'Rejected', selectedPlatforms: selection }))).rejects.toThrow(invalid);
      }
      expect(releases.findById(first.id).title).toBe('Edited');
      expect(releases.findById(second.id).title).toBe('Second');

      await service.updateRelease(first.id, validInput({ selectedPlatforms: [] }));
      expect(releases.platform(first.id, 'x').is_selected).toBe(0);
      await expect(service.updateRelease(first.id, validInput({ selectedPlatforms: ['x'] }))).rejects.toThrow(invalid);
    });

    it('saves exact configured platform selections with release metadata and preserves them when omitted', async () => {
      releases.savePreparation({ platforms: ['patreon', 'x', 'bluesky'] });
      const release = releases.create(projectId, validInput({ platforms: ['patreon', 'x'] }));

      await service.updateRelease(release.id, validInput({ title: 'Edited', selectedPlatforms: ['x', 'bluesky'] }));
      expect(chosen(release.id)).toEqual(['bluesky', 'x']);
      await service.updateRelease(release.id, validInput({ title: 'Omitted' }));
      expect(chosen(release.id)).toEqual(['bluesky', 'x']);
      await service.updateRelease(release.id, validInput({ selectedPlatforms: [] }));
      expect(chosen(release.id)).toEqual([]);
      expect(releases.platform(release.id, 'patreon').is_selected).toBe(0);
    });

    it('rolls metadata back when an active session blocks platform deselection', async () => {
      releases.savePreparation({ platforms: ['x', 'bluesky'] });
      const release = releases.create(projectId, validInput({ title: 'Before', platforms: ['x'] }));
      const platforms = socialPrepRecords(db);
      platforms.insertSession({ id: 'active', releaseId: release.id, kind: 'initial', expiresAt: new Date('2030-01-01') });
      platforms.reassignPlatformsToSession('active', ['x']);
      await expect(service.updateRelease(release.id, validInput({ title: 'After', selectedPlatforms: ['bluesky'] })))
        .rejects.toThrow(refused({ selectedPlatforms: 'Cannot deselect a platform while its preparation session is active.' }));
      expect(releases.findById(release.id).title).toBe('Before');
      expect(chosen(release.id)).toEqual(['x']);
    });

    it('updates a release', async () => {
      const created = releases.create(projectId, validInput({ title: 'Original' }));
      const updated = await service.updateRelease(created.id, validInput({ title: 'Updated' }));
      expect(updated.title).toBe('Updated');
    });

    it('updates metadata when status is omitted and ignores an obsolete submitted status', async () => {
      const created = releases.create(projectId, validInput({
        title: 'Original',
        plannedDate: '2026-08-01',
        plannedTime: '08:00',
      }));
      const input = validInput({
        title: 'Updated',
        status: 'obsolete',
        plannedDate: '2026-08-15',
        plannedTime: '09:45',
      });

      const updated = await service.updateRelease(created.id, input);

      expect(updated).not.toHaveProperty('status');
      expect(updated.planned_date).toBe('2026-08-15');
      expect(updated.planned_time).toBe('09:45');
      expect(snapshotReleaseRow(db, created.id)).not.toHaveProperty('status');
    });

    it('throws ReleaseNotFoundError for non-existent id', async () => {
      await expect(service.updateRelease(99999, validInput())).rejects.toThrow(ReleaseNotFoundError);
    });

    it('throws ReleaseParentArchivedError if project was archived after release creation', async () => {
      const created = releases.create(projectId, validInput());
      archiveProjectRecord(db, projectId);
      await expect(service.updateRelease(created.id, validInput({ title: 'Should Fail' }))).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('throws ReleaseArchivedError when updating an archived release', async () => {
      const created = releases.create(projectId, validInput({ title: 'Original' }));
      await service.archiveRelease(created.id);
      await expect(service.updateRelease(created.id, validInput({ title: 'Should Not Update' }))).rejects.toThrow(ReleaseArchivedError);
    });
  });

  describe('publishRelease', () => {
    async function selectAssetForRelease(releaseId) {
      const asset = assetRepo.upsert(projectId, 'publish-test.txt', sampleAsset(projectId, { relativePath: 'publish-test.txt' }));
      await service.selectAssets(releaseId, [{ assetId: asset.id, role: 'primary', sortOrder: 0 }]);
      return asset;
    }

    it('publishes a release with default date (today)', async () => {
      const created = releases.create(projectId, validInput());
      selectAssetForRelease(created.id);
      const published = await publishedBy(service, created.id);
      expect(published).not.toHaveProperty('status');
      expect(published.published_date).toBeTruthy();
    });

    it('publishes a release with specified date', async () => {
      const created = releases.create(projectId, validInput());
      selectAssetForRelease(created.id);
      const published = await publishedBy(service, created.id, '2025-06-15');
      expect(published).not.toHaveProperty('status');
      expect(published.published_date).toBe('2025-06-15');
    });

    it('throws ReleaseNotFoundError for non-existent id', async () => {
      await expect(service.publishRelease(99999)).rejects.toThrow(ReleaseNotFoundError);
    });

    it('throws if release is already published', async () => {
      const created = releases.create(projectId, validInput());
      selectAssetForRelease(created.id);
      await service.publishRelease(created.id);
      const before = snapshotReleaseRow(db, created.id);
      await expect(service.publishRelease(created.id)).rejects.toThrow(ReleaseValidationError);
      expect(snapshotReleaseRow(db, created.id)).toEqual(before);
    });

    it('publishes when the owning project is not ready', async () => {
      db.prepare("UPDATE projects SET status = 'tbd' WHERE id = ?").run(projectId);
      const created = releases.create(projectId, validInput());
      selectAssetForRelease(created.id);

      const published = await publishedBy(service, created.id, '2025-06-15');

      expect(published.published_date).toBe('2025-06-15');
    });

    it('throws if release is archived', async () => {
      const created = releases.create(projectId, validInput());
      await service.archiveRelease(created.id);
      await expect(service.publishRelease(created.id)).rejects.toThrow(ReleaseArchivedError);
    });

    it('keeps ordinary published-date validation free of readiness payloads', async () => {
      const created = releases.create(projectId, validInput());
      selectAssetForRelease(created.id);

      for (const date of ['invalid', '2025-13-01']) {
        try {
          await service.publishRelease(created.id, date);
          expect.fail('Expected invalid published date to be rejected');
        } catch (err) {
          expect(err).toBeInstanceOf(ReleaseValidationError);
          expect(err.errors).toEqual({
            publishedDate: 'Published date must be a valid date (YYYY-MM-DD).',
          });
          expect(err.errors).not.toHaveProperty('readiness');
        }
      }
    });

    it('publishes with zero selected assets without a readiness restriction', async () => {
      const created = releases.create(projectId, validInput({
        title: 'Zero Asset Release',
      }));

      const published = await publishedBy(service, created.id, '2025-06-15');

      expect(published.published_date).toBe('2025-06-15');
    });

    it('publishes with a selected asset that later becomes missing', async () => {
      const { release } = await createPublishableRelease(service, releases, assetRepo, projectId, {
        title: 'Missing Asset Release',
      });
      // Mark the selected asset as missing
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);

      const published = await publishedBy(service, release.id, '2025-06-15');

      expect(published.published_date).toBe('2025-06-15');
    });

    it('rejects publish when release is archived without changing the complete release row', async () => {
      const { release } = await createPublishableRelease(service, releases, assetRepo, projectId, {
        title: 'Archived Release',
        description: 'Description before archived rejection',
        notes: 'Notes before archived rejection',
        plannedDate: '2025-06-15',
        patreonUrl: 'https://patreon.com/creator',
      });
      await service.archiveRelease(release.id);
      const before = snapshotReleaseRow(db, release.id);

      await expect(service.publishRelease(release.id)).rejects.toThrow(ReleaseArchivedError);

      expect(snapshotReleaseRow(db, release.id)).toEqual(before);
    });

    it('rejects publish when parent project is archived without changing the complete release row', async () => {
      const { release } = await createPublishableRelease(service, releases, assetRepo, projectId, {
        title: 'Archived Parent Release',
        description: 'Description before archived parent rejection',
        notes: 'Notes before archived parent rejection',
        plannedDate: '2025-06-15',
        patreonUrl: 'https://patreon.com/creator',
      });
      archiveProjectRecord(db, projectId);
      const before = snapshotReleaseRow(db, release.id);

      await expect(service.publishRelease(release.id)).rejects.toThrow(ReleaseParentArchivedError);

      expect(snapshotReleaseRow(db, release.id)).toEqual(before);
    });

    it('publishes without Readiness machinery', async () => {
      const created = releases.create(projectId, validInput({
        title: 'No Readiness Dependency Release',
      }));

      const published = await publishedBy(service, created.id, '2025-06-15');

      expect(published.published_date).toBe('2025-06-15');
      expect(published).not.toHaveProperty('publishable');
      expect(published).not.toHaveProperty('checks');
      expect(published).not.toHaveProperty('readiness');
    });
  });

  describe('archiveRelease', () => {
    it('archives a release', async () => {
      const created = releases.create(projectId, validInput());
      const archived = await service.archiveRelease(created.id);
      expect(archived.archived_at).toBeTruthy();
    });

    it('throws ReleaseNotFoundError for non-existent id', async () => {
      await expect(service.archiveRelease(99999)).rejects.toThrow(ReleaseNotFoundError);
    });

    it('throws if release is already archived', async () => {
      const created = releases.create(projectId, validInput());
      await service.archiveRelease(created.id);
      await expect(service.archiveRelease(created.id)).rejects.toThrow(ReleaseArchivedError);
    });

    it('archives without exposing a release-owned status field', async () => {
      const created = releases.create(projectId, validInput());
      const archived = await service.archiveRelease(created.id);
      expect(archived).not.toHaveProperty('status');
      expect(archived.archived_at).toBeTruthy();
    });
  });

  describe('deleteRelease', () => {
    it('permanently deletes a release', async () => {
      const created = releases.create(projectId, validInput());
      expect(await service.deleteRelease(created.id)).toMatchObject({ id: created.id });
      expect(await service.findRelease(created.id)).toBeNull();
    });

    it('throws ReleaseNotFoundError for non-existent id', async () => {
      await expect(service.deleteRelease(99999)).rejects.toThrow(ReleaseNotFoundError);
    });

    it('throws ReleaseArchivedError when release is already archived', async () => {
      const created = releases.create(projectId, validInput());
      await service.archiveRelease(created.id);
      await expect(service.deleteRelease(created.id)).rejects.toThrow(ReleaseArchivedError);
    });

    it('throws ReleaseParentArchivedError when parent project is archived', async () => {
      const created = releases.create(projectId, validInput());
      db.prepare('UPDATE projects SET archived_at = datetime(\'now\') WHERE id = ?').run(projectId);
      await expect(service.deleteRelease(created.id)).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('removes release_assets rows while leaving project assets intact', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId, { relativePath: 'file.txt' }));
      await service.selectAssets(release.id, [{ assetId: asset.id, role: 'primary', sortOrder: 0 }]);

      await service.deleteRelease(release.id);

      expect(db.prepare('SELECT COUNT(*) AS c FROM release_assets WHERE release_id = ?').get(release.id).c).toBe(0);
      expect(assetRepo.findById(asset.id)).toBeDefined();
    });

    it('allows deleting a published release', async () => {
      const { release, asset } = await createPublishableRelease(service, releases, assetRepo, projectId, { title: 'Published To Delete' });
      await service.publishRelease(release.id);

      expect(await service.deleteRelease(release.id)).toMatchObject({ id: release.id });
      expect(await service.findRelease(release.id)).toBeNull();
      expect(assetRepo.findById(asset.id)).toBeDefined();
    });
  });

  describe('findRelease', () => {
    it('returns a release by id', async () => {
      const created = releases.create(projectId, validInput({ title: 'Find Me' }));
      const found = await service.findRelease(created.id);
      expect(found.title).toBe('Find Me');
    });

    it('returns null for non-existent id', async () => {
      expect(await service.findRelease(99999)).toBeNull();
    });
  });

  describe('validation error format', () => {
    it('throws ReleaseValidationError with errors object', async () => {
      const { id } = releases.create(projectId, validInput());
      const refused = service.updateRelease(id, validInput({ title: '' }));
      await expect(refused).rejects.toBeInstanceOf(ReleaseValidationError);
      await expect(refused).rejects.toMatchObject({ errors: { title: expect.any(String) } });
    });
  });

  // ─── Release Asset Selection ────────────────────────────────────────────────

  describe('selectAssets', () => {
    it('selects assets for a release', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      await service.selectAssets(release.id, [{ assetId: asset.id, role: 'primary', sortOrder: 0 }]);
      const result = releases.listReleaseAssets(release.id);
      expect(result).toHaveLength(1);
      expect(result[0].asset_id).toBe(asset.id);
      expect(result[0].role).toBe('primary');
    });

    it('throws ReleaseNotFoundError for non-existent release', async () => {
      await expect(service.selectAssets(99999, [])).rejects.toThrow(ReleaseNotFoundError);
    });

    it('throws ReleaseValidationError when asset belongs to different project', async () => {
      const release = releases.create(projectId, validInput());
      const otherProject = projectRepo.create(sampleProject({ title: 'Other' }));
      const otherAsset = assetRepo.upsert(otherProject.id, 'other.txt', sampleAsset(otherProject.id));

      await expect(service.selectAssets(release.id, [{ assetId: otherAsset.id }])).rejects.toThrow(ReleaseValidationError);
    });

    it('throws AssetNotFoundError when asset does not exist', async () => {
      const release = releases.create(projectId, validInput());

      await expect(service.selectAssets(release.id, [{ assetId: 99999 }])).rejects.toThrow(AssetNotFoundError);
    });

    it('throws ReleaseValidationError for invalid role', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      await expect(service.selectAssets(release.id, [{ assetId: asset.id, role: 'invalid' }])).rejects.toThrow(ReleaseValidationError);
    });

    it('throws ReleaseValidationError for negative sortOrder', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      await expect(service.selectAssets(release.id, [{ assetId: asset.id, sortOrder: -1 }])).rejects.toThrow(ReleaseValidationError);
    });

    it('selects multiple assets', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
      ]);
      const result = releases.listReleaseAssets(release.id);
      expect(result).toHaveLength(2);
    });

    it('replaces existing selections when calling selectAssets again', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      await service.selectAssets(release.id, [{ assetId: asset1.id }]);
      await service.selectAssets(release.id, [{ assetId: asset2.id }]);

      const result = releases.listReleaseAssets(release.id);
      expect(result).toHaveLength(1);
      expect(result[0].asset_id).toBe(asset2.id);
    });

    it('allows empty selection to clear all assets', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      await service.selectAssets(release.id, [{ assetId: asset.id }]);
      await service.selectAssets(release.id, []);

      const result = releases.listReleaseAssets(release.id);
      expect(result).toHaveLength(0);
    });

    it('rejects duplicate asset IDs with ReleaseValidationError', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      await expect(service.selectAssets(release.id, [
          { assetId: asset.id, role: 'primary', sortOrder: 0 },
          { assetId: asset.id, role: 'attachment', sortOrder: 1 },
        ])).rejects.toThrow(ReleaseValidationError);

      // No junction rows must remain after rejection
      const rows = releases.listReleaseAssets(release.id);
      expect(rows).toHaveLength(0);
    });

    it('rejects duplicate numeric IDs after normalization', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      await expect(service.selectAssets(release.id, [
          { assetId: asset.id, role: 'attachment', sortOrder: 0 },
          { assetId: asset.id, role: 'attachment', sortOrder: 1 },
        ])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects selections with non-integer assetId', async () => {
      const release = releases.create(projectId, validInput());

      await expect(service.selectAssets(release.id, [
          { assetId: 1.5, role: 'attachment' },
        ])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects selections with zero assetId', async () => {
      const release = releases.create(projectId, validInput());

      await expect(service.selectAssets(release.id, [
          { assetId: 0, role: 'attachment' },
        ])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects selections with negative assetId', async () => {
      const release = releases.create(projectId, validInput());

      await expect(service.selectAssets(release.id, [
          { assetId: -1, role: 'attachment' },
        ])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects selections with non-array input', async () => {
      const release = releases.create(projectId, validInput());

      await expect(service.selectAssets(release.id, 'not-an-array')).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects selections with object entries', async () => {
      const release = releases.create(projectId, validInput());

      await expect(service.selectAssets(release.id, [{ assetId: {}, role: 'attachment' }])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects selections with nested arrays', async () => {
      const release = releases.create(projectId, validInput());

      await expect(service.selectAssets(release.id, [{ assetId: [1], role: 'attachment' }])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects selections with blank/null assetId', async () => {
      const release = releases.create(projectId, validInput());

      await expect(service.selectAssets(release.id, [{ assetId: null, role: 'attachment' }])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects selections with undefined assetId', async () => {
      const release = releases.create(projectId, validInput());

      await expect(service.selectAssets(release.id, [{ role: 'attachment' }])).rejects.toThrow(ReleaseValidationError);
    });
  });

  describe('removeAssetFromRelease', () => {
    it('removes a selected asset from a release', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      releases.addAsset(release.id, asset.id);
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);
      await service.removeAssetFromRelease(release.id, asset.id);
      expect(releases.listReleaseAssets(release.id)).toHaveLength(0);
    });

    it('removes only the requested row, leaving other selections unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
      ]);

      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['b.txt']);

      await service.removeAssetFromRelease(release.id, asset1.id);

      const remaining = releases.listReleaseAssets(release.id);
      expect(remaining).toHaveLength(1);
      expect(remaining.map(({ asset_id, role, sort_order }) => ({ asset_id, role, sort_order }))).toEqual([
        { asset_id: asset2.id, role: 'attachment', sort_order: 1 },
      ]);
    });

    it('throws ReleaseNotFoundError for non-existent release', async () => {
      await expect(service.removeAssetFromRelease(99999, 1)).rejects.toThrow(ReleaseNotFoundError);
    });

    it('throws AssetNotFoundError for non-existent asset', async () => {
      const release = releases.create(projectId, validInput());
      await expect(service.removeAssetFromRelease(release.id, 99999)).rejects.toThrow(AssetNotFoundError);
    });

    it('throws ReleaseValidationError when asset is not selected for the release', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      await expect(service.removeAssetFromRelease(release.id, asset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('throws ReleaseValidationError for cross-project asset', async () => {
      const release = releases.create(projectId, validInput());
      const otherProject = projectRepo.create(sampleProject({ title: 'Other' }));
      const otherAsset = assetRepo.upsert(otherProject.id, 'other.txt', sampleAsset(otherProject.id));

      await expect(service.removeAssetFromRelease(release.id, otherAsset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('throws ReleaseArchivedError for archived release', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));
      releases.addAsset(release.id, asset.id);
      await service.archiveRelease(release.id);

      await expect(service.removeAssetFromRelease(release.id, asset.id)).rejects.toThrow(ReleaseArchivedError);
    });

    it('throws ReleaseParentArchivedError when parent project is archived', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));
      releases.addAsset(release.id, asset.id);
      archiveProjectRecord(db, projectId);

      await expect(service.removeAssetFromRelease(release.id, asset.id)).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('exact junction-table rows after successful removal', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
      ]);

      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['b.txt']);

      await service.removeAssetFromRelease(release.id, asset1.id);

      const rows = db.prepare('SELECT release_id, asset_id, role, sort_order, created_at FROM release_assets WHERE release_id = ? ORDER BY sort_order ASC, asset_id ASC').all(release.id);
      expect(rows).toHaveLength(1);
      expect(rows[0]).toMatchObject({ asset_id: asset2.id, role: 'attachment', sort_order: 1 });
    });

    it('rejects removal of a selected present asset without changing the selection', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));
      releases.addAsset(release.id, asset.id);

      const beforeRows = releases.listReleaseAssets(release.id);
      const beforeAsset = assetRepo.findById(asset.id);

      await expect(service.removeAssetFromRelease(release.id, asset.id)).rejects.toThrow(ReleaseValidationError);

      expect(releases.listReleaseAssets(release.id)).toEqual(beforeRows);
      expect(assetRepo.findById(asset.id)).toEqual(beforeAsset);
    });

    it('exact junction-table rows unchanged after rejection (unselected asset)', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      // No selection exists — rejection must not mutate the table
      await expect(service.removeAssetFromRelease(release.id, asset.id)).rejects.toThrow(ReleaseValidationError);

      const rows = db.prepare('SELECT COUNT(*) AS c FROM release_assets WHERE release_id = ?').get(release.id);
      expect(rows.c).toBe(0);
    });
  });

  describe('getReleaseAssetManagementPage category filtering', () => {
    function addCategory(project, displayName, directorySlug, displayOrder = 0) {
      return categoryRepo.addProjectCategory({
        projectId: project,
        displayName,
        directorySlug,
        displayOrder,
        enabled: true,
      });
    }

    function addAsset(filename, categoryId = null) {
      const data = sampleAsset(projectId, {
        relativePath: filename,
        filename,
      });
      data.categoryId = categoryId;
      return assetRepo.upsert(projectId, filename, data);
    }

    it('keeps the existing all-assets behavior and returns categories with explicit all selection', async () => {
      const source = addCategory(projectId, 'Source', 'source');
      const categorized = addAsset('source.txt', source.id);
      const uncategorized = addAsset('uncategorized.txt');
      const release = releases.create(projectId, validInput());

      const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all' });

      // Package B: no whole-project asset array; project-wide totals come from
      // the category aggregates instead.
      expect(page).not.toHaveProperty('assets');
      expect(page.categoryNavigation).toEqual({
        totalCount: 2, uncategorizedCount: 1, byCategoryId: { [source.id]: 1 },
      });
      expect(page.categories.map((category) => category.id)).toEqual([source.id]);
      expect(page.activeCategoryId).toBeNull();
      expect(page.assetPage.map((asset) => asset.id)).toEqual([categorized.id, uncategorized.id]);
      expect(page.assetTotal).toBe(2);
      expect(page.candidateTotal).toBe(2);
    });

    it('filters the merged project asset page while preserving selection state and release order', async () => {
      const source = addCategory(projectId, 'Source', 'source');
      const other = addCategory(projectId, 'Other', 'other', 1);
      const first = addAsset('a-first.txt', source.id);
      const second = addAsset('b-second.txt', source.id);
      const unselectedSource = addAsset('c-unselected.txt', source.id);
      const otherAsset = addAsset('other.txt', other.id);
      const firstRelease = releases.create(projectId, validInput({ title: 'First Release' }));
      const secondRelease = releases.create(projectId, validInput({ title: 'Second Release' }));

      await service.selectAssets(firstRelease.id, [
        { assetId: second.id, role: 'preview', sortOrder: 0 },
        { assetId: first.id, role: 'primary', sortOrder: 1 },
      ]);
      await service.selectAssets(secondRelease.id, [
        { assetId: first.id, role: 'attachment', sortOrder: 0 },
      ]);

      const firstPage = await service.getReleaseAssetManagementPage(firstRelease.id, { categoryId: String(source.id), selection: 'all' });
      const secondPage = await service.getReleaseAssetManagementPage(secondRelease.id, { category: source.id, selection: 'all' });

      expect(firstPage.activeCategoryId).toBe(source.id);
      expect(firstPage).not.toHaveProperty('assets');
      expect(firstPage.categoryNavigation.totalCount).toBe(4);
      expect(firstPage.assetPage.map((asset) => asset.id)).toEqual([first.id, second.id, unselectedSource.id]);
      expect(firstPage.assetTotal).toBe(3);
      expect(firstPage.candidates.map((asset) => asset.id)).toEqual([unselectedSource.id]);
      expect(firstPage.candidateTotal).toBe(1);
      expect(firstPage.releaseAssets.map((asset) => asset.asset_id)).toEqual([second.id, first.id]);
      expect(firstPage.releaseAssets.map((asset) => asset.sort_order)).toEqual([0, 1]);
      expect(firstPage.releaseAssets.map((asset) => asset.role)).toEqual(['preview', 'primary']);
      expect(firstPage.assetPresentation.selected.map((asset) => asset.id)).toEqual([second.id, first.id]);
      expect(firstPage.assetPresentation.selected.map((asset) => asset.releaseContext)).toEqual([
        { selected: true, role: 'preview', sortOrder: 0 },
        { selected: true, role: 'primary', sortOrder: 1 },
      ]);
      expect(firstPage.assetPresentation.candidates.map((asset) => asset.id)).toEqual([unselectedSource.id]);
      expect(firstPage.assetPresentation.candidates[0].releaseContext).toEqual({
        selected: false,
        role: null,
        sortOrder: null,
      });
      expect(firstPage.assetPresentation.selected[0]).toMatchObject({
        categoryLabel: 'Source',
        categoryDisabled: false,
        category: { id: source.id, displayName: 'Source', enabled: true },
      });
      expect(firstPage.assetPresentation.candidates[0].categoryLabel).toBe('Source');
      expect(firstPage.assetPresentation.assets.map((asset) => asset.id)).toEqual([
        first.id,
        second.id,
        unselectedSource.id,
      ]);
      expect(firstPage.assetPresentation.assets.map((asset) => asset.releaseContext.selected)).toEqual([
        true,
        true,
        false,
      ]);

      expect(secondPage).not.toHaveProperty('assets');
      expect(secondPage.categoryNavigation.byCategoryId).toEqual({ [source.id]: 3, [other.id]: 1 });
      expect(secondPage.releaseAssets.map((asset) => asset.asset_id)).toEqual([first.id]);
      expect(secondPage.assetPage.map((asset) => asset.id)).toEqual([
        first.id,
        second.id,
        unselectedSource.id,
      ]);
      expect(firstPage.assetPage.map((asset) => asset.id)).not.toContain(otherAsset.id);
      expect(firstPage.categories.map((category) => category.id)).toEqual([source.id, other.id]);
    });

    it('returns project-wide counts and an empty merged page for a valid empty category', async () => {
      const empty = addCategory(projectId, 'Empty', 'empty');
      const release = releases.create(projectId, validInput());
      const uncategorized = addAsset('uncategorized.txt');

      const page = await service.getReleaseAssetManagementPage(release.id, { category: String(empty.id) });

      expect(page.activeCategoryId).toBe(empty.id);
      expect(page).not.toHaveProperty('assets');
      expect(page.categoryNavigation).toEqual({ totalCount: 1, uncategorizedCount: 1, byCategoryId: {} });
      expect(page.assetPage).toEqual([]);
      expect(page.assetTotal).toBe(0);
      expect(page.assetPresentation.assets).toEqual([]);
      expect(page.candidates).toEqual([]);
      expect(page.candidateTotal).toBe(0);
    });

    it('does not slice release assets for explicit all and keeps single-page metadata', async () => {
      const assets = [];
      for (let index = 0; index < 30; index++) {
        assets.push(addAsset(`asset-${String(index).padStart(2, '0')}.txt`));
      }
      const release = releases.create(projectId, validInput());
      await service.selectAssets(release.id, [{ assetId: assets[0].id, role: 'primary', sortOrder: 0 }]);

      const page = await service.getReleaseAssetManagementPage(release.id, { page: '99', pageSize: 'all', selection: 'all' });

      expect(page.assetPage).toHaveLength(30);
      expect(page.assetPageNumber).toBe(1);
      expect(page.assetPageSize).toBe('all');
      expect(page.assetPageCount).toBe(1);
      expect(page.assetTotal).toBe(30);
      expect(page.assetPresentation.selected.map((asset) => asset.id)).toEqual([assets[0].id]);
      expect(page.candidates).toHaveLength(29);
    });

    it('keeps valid empty metadata for explicit all', async () => {
      const release = releases.create(projectId, validInput());
      const page = await service.getReleaseAssetManagementPage(release.id, { page: '99', pageSize: 'all' });

      expect(page.assetPage).toEqual([]);
      expect(page.assetTotal).toBe(0);
      expect(page.assetPageNumber).toBe(1);
      expect(page.assetPageSize).toBe('all');
      expect(page.assetPageCount).toBe(1);
    });

    it('preserves finite slicing and malformed page-size fallback behavior', async () => {
      for (let index = 0; index < 30; index++) {
        addAsset(`asset-${String(index).padStart(2, '0')}.txt`);
      }
      const release = releases.create(projectId, validInput());

      const finite = await service.getReleaseAssetManagementPage(release.id, { page: '2', pageSize: '10', selection: 'all' });
      expect(finite.assetPage).toHaveLength(10);
      expect(finite.assetPageNumber).toBe(2);
      expect(finite.assetPageSize).toBe(10);
      expect(finite.assetPageCount).toBe(3);

      const malformed = await service.getReleaseAssetManagementPage(release.id, { pageSize: '1junk', selection: 'all' });
      expect(malformed.assetPage).toHaveLength(25);
      expect(malformed.assetPageSize).toBe(25);
      expect(malformed.assetPageCount).toBe(2);
    });

    it('normalizes requested release-asset page sizes to the supported catalogue (P3-C4)', () => {
      const supported = [['10', 10], ['25', 25], ['50', 50], ['100', 100], ['150', 150], ['200', 200], ['all', 'all']];
      for (const [pageSize, expected] of supported) {
        expect(service.normalizeCandidateQuery({ pageSize }).pageSize).toBe(expected);
      }

      // Any value neither control offers is the default 25: never kept as a
      // custom size, never rounded to a neighbour, never View All.
      const unsupported = [
        '7', '11', '15', '24', '26', '37', '201', '999999', '0', '-1', 'abc', '1.5', '010',
        '1junk', '2.5', '1e2', '+2', '-2', '', ' 25', '25 ', 'ALL', 'All', ' all',
      ];
      for (const pageSize of unsupported) {
        expect(service.normalizeCandidateQuery({ pageSize }).pageSize).toBe(25);
      }
      for (const pageSize of [undefined, null, 50, ['50'], ['50', '10'], ['all', 'all'], ['10', 'abc'], { all: '1' }]) {
        expect(service.normalizeCandidateQuery({ pageSize }).pageSize).toBe(25);
      }
      expect(service.normalizeCandidateQuery({}).pageSize).toBe(25);
    });

    it('queries, slices and paginates an unsupported page size at the effective 25 (P3-C4)', async () => {
      const ids = [];
      for (let index = 0; index < 60; index++) {
        ids.push(addAsset(`asset-${String(index).padStart(2, '0')}.txt`).id);
      }
      const release = releases.create(projectId, validInput());
      const reference = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize: 'all' });
      const ordered = reference.assetPage.map((asset) => asset.id);
      expect(ordered).toHaveLength(60);
      expect([...ordered].sort((a, b) => a - b)).toEqual([...ids].sort((a, b) => a - b));

      for (const pageSize of ['7', '15', '11', '24', '26', '201', '999999', '0', '-1', 'abc', '1.5', '010', 'ALL', ['50', '10']]) {
        const first = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize });
        expect(first.assetPageSize).toBe(25);
        expect(first.candidatePageSize).toBe(25);
        expect(first.assetPageCount).toBe(3);
        expect(first.assetTotal).toBe(60);
        expect(first.assetPage.map((asset) => asset.id)).toEqual(ordered.slice(0, 25));

        const third = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize, page: '3' });
        expect(third.assetPageNumber).toBe(3);
        expect(third.assetPage.map((asset) => asset.id)).toEqual(ordered.slice(50, 60));

        // A page past the end clamps against the effective size, not the raw one.
        const clamped = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize, page: '9' });
        expect(clamped.assetPageNumber).toBe(3);
        expect(clamped.assetPage.map((asset) => asset.id)).toEqual(ordered.slice(50, 60));
      }

      for (const [pageSize, size, pages] of [['10', 10, 6], ['25', 25, 3], ['50', 50, 2], ['100', 100, 1], ['150', 150, 1], ['200', 200, 1]]) {
        const sized = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize, page: '2' });
        expect(sized.assetPageSize).toBe(size);
        expect(sized.assetPageCount).toBe(pages);
        const page = Math.min(2, pages);
        expect(sized.assetPageNumber).toBe(page);
        expect(sized.assetPage.map((asset) => asset.id)).toEqual(ordered.slice((page - 1) * size, page * size));
      }
      const all = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize: 'all', page: '2' });
      expect(all.assetPageSize).toBe('all');
      expect(all.assetPageCount).toBe(1);
      expect(all.assetPage.map((asset) => asset.id)).toEqual(ordered);
    });

    it('uses category validation for malformed IDs and not-found for missing or cross-project IDs', async () => {
      const release = releases.create(projectId, validInput());
      const otherProject = projectRepo.create(sampleProject({ title: 'Other Category Project' }));
      const foreignCategory = addCategory(otherProject.id, 'Foreign', 'foreign');

      await expect((async () => await service.getReleaseAssetManagementPage(release.id, { categoryId: 'not-an-id' }))())
        .rejects.toThrow(AssetCategoryValidationError);
      await expect((async () => await service.getReleaseAssetManagementPage(release.id, { categoryId: 999999 }))())
        .rejects.toThrow(AssetCategoryNotFoundError);
      await expect((async () => await service.getReleaseAssetManagementPage(release.id, { categoryId: foreignCategory.id }))())
        .rejects.toThrow(AssetCategoryNotFoundError);
    });

    describe('selection filter', () => {
      it('defaults absent or invalid selection to saved selected assets and honors explicit all', async () => {
        const a = addAsset('a.txt');
        const b = addAsset('b.txt');
        const c = addAsset('c.txt');
        const release = releases.create(projectId, validInput());
        await service.selectAssets(release.id, [
          { assetId: c.id, role: 'primary', sortOrder: 0 },
          { assetId: a.id, role: 'preview', sortOrder: 1 },
        ]);

        for (const query of [{}, { selection: 'bogus' }, { selection: ['all'] }, { selection: 'selected' }]) {
          const page = await service.getReleaseAssetManagementPage(release.id, query);
          expect(page.assetFilters.selection).toBe('selected');
          expect(page.assetPage.map((asset) => asset.id)).toEqual([a.id, c.id]);
          expect(page.assetTotal).toBe(2);
          expect(page.candidateTotal).toBe(0);
        }

        const all = await service.getReleaseAssetManagementPage(release.id, { selection: 'all' });
        expect(all.assetFilters.selection).toBe('all');
        expect(all.assetPage.map((asset) => asset.id)).toEqual([a.id, b.id, c.id]);
        expect(all.assetTotal).toBe(3);
        // Release membership, roles and order are loaded completely either way.
        expect(all.releaseAssets.map((asset) => [asset.asset_id, asset.role, asset.sort_order]))
          .toEqual([[c.id, 'primary', 0], [a.id, 'preview', 1]]);
      });

      it('intersects saved membership with search, extension and category before pagination', async () => {
        const addAsset = (filename, categoryId = null) => assetRepo.upsert(projectId, filename, {
          ...sampleAsset(projectId, { relativePath: filename, filename, extension: filename.split('.').pop() }),
          categoryId,
        });
        const source = addCategory(projectId, 'Source', 'source');
        const assets = [];
        // P3-C4: enough shots to paginate at the supported size 10.
        for (let index = 0; index < 32; index++) {
          assets.push(addAsset(`shot-${String(index).padStart(2, '0')}.png`, index % 2 === 0 ? source.id : null));
        }
        const doc = addAsset('shot-doc.txt', source.id);
        addAsset('other.png', source.id);
        const release = releases.create(projectId, validInput());
        // Saved: even (Source) shots 0..30 plus the doc; odd shots unselected.
        await service.selectAssets(release.id, [
          ...assets.filter((_, index) => index % 2 === 0).map((asset) => ({ assetId: asset.id })),
          { assetId: doc.id },
        ], { membershipOnly: true });

        const page2 = await service.getReleaseAssetManagementPage(release.id, {
          search: 'shot', extension: 'png', category: String(source.id), pageSize: '10', page: '2',
        });
        expect(page2.assetTotal).toBe(16);
        expect(page2.assetPageCount).toBe(2);
        expect(page2.assetPageNumber).toBe(2);
        expect(page2.assetPage.map((asset) => asset.filename))
          .toEqual(['shot-20.png', 'shot-22.png', 'shot-24.png', 'shot-26.png', 'shot-28.png', 'shot-30.png']);

        const allMode = await service.getReleaseAssetManagementPage(release.id, {
          search: 'shot', extension: 'png', selection: 'all', pageSize: '10',
        });
        expect(allMode.assetTotal).toBe(32);
        expect(allMode.assetPageCount).toBe(4);

        // Extension options and category counts stay whole-project.
        expect(page2.assetExtensions).toEqual(allMode.assetExtensions);
        expect(page2.categoryNavigation).toEqual(allMode.categoryNavigation);
      });

      it('keeps selected missing assets visible despite filters and excludes unselected missing assets', async () => {
        const present = addAsset('present.png');
        const missing = addAsset('missing.png');
        const unselectedMissing = addAsset('gone.png');
        const release = releases.create(projectId, validInput());
        await service.selectAssets(release.id, [{ assetId: present.id }, { assetId: missing.id }], { membershipOnly: true });
        db.prepare('UPDATE assets SET is_present = 0 WHERE id IN (?, ?)').run(missing.id, unselectedMissing.id);

        const selected = await service.getReleaseAssetManagementPage(release.id, { search: 'present' });
        expect(selected.assetPage.map((asset) => asset.id)).toEqual([missing.id, present.id]);

        const all = await service.getReleaseAssetManagementPage(release.id, { search: 'nothing-matches', selection: 'all' });
        expect(all.assetPage.map((asset) => asset.id)).toEqual([missing.id]);
      });

      it('returns an empty selected page with complete metadata when nothing is saved', async () => {
        addAsset('a.txt');
        const release = releases.create(projectId, validInput());

        const page = await service.getReleaseAssetManagementPage(release.id, {});
        expect(page.assetPage).toEqual([]);
        expect(page.assetTotal).toBe(0);
        expect(page.assetPageCount).toBe(1);
        expect(page.releaseAssets).toEqual([]);
        expect(page.eligibleAssetCount).toBe(1);
      });
    });
  });

  describe('existing missing asset behavior', () => {
    it('rejects selection of a missing asset', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      // Mark asset as missing
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);

      await expect(service.selectAssets(release.id, [{ assetId: asset.id }])).rejects.toThrow(ReleaseValidationError);
    });

    it('allows selecting an asset that was previously missing but is now present', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      // Mark as missing then restore
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);
      assetRepo.restorePresent(projectId, ['file.txt']);

      // Should not throw
      await service.selectAssets(release.id, [{ assetId: asset.id }]);
      const result = releases.listReleaseAssets(release.id);
      expect(result).toHaveLength(1);
    });
  });

  describe('archived release guards', () => {
    it('selectAssets throws ReleaseArchivedError for archived release', async () => {
      const release = releases.create(projectId, validInput());
      await service.archiveRelease(release.id);
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      await expect(service.selectAssets(release.id, [{ assetId: asset.id }])).rejects.toThrow(ReleaseArchivedError);
    });

    it('removeAssetFromRelease throws ReleaseArchivedError for archived release', async () => {
      const release = releases.create(projectId, validInput());
      await service.archiveRelease(release.id);
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));

      await expect(service.removeAssetFromRelease(release.id, asset.id)).rejects.toThrow(ReleaseArchivedError);
    });
  });

  // ─── Phase 6B regression: archived parent project guard ────────────
  //
  // Archived projects must make their releases immutable. Every release
  // mutation (update, publish, archive, asset selection) must reject when
  // the parent project has been archived. Read operations remain available
  // so the project workspace can still display historical information.

  describe('archived parent project guard', () => {
    function archiveProject() {
      archiveProjectRecord(db, projectId);
    }

    it('updateRelease throws ReleaseParentArchivedError when parent project is archived', async () => {
      const release = releases.create(projectId, validInput());
      archiveProject();

      await expect(service.updateRelease(release.id, validInput({ title: 'New Title' }))).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('publishRelease throws ReleaseParentArchivedError when parent project is archived', async () => {
      const { release } = await createPublishableRelease(service, releases, assetRepo, projectId);
      archiveProject();

      await expect(service.publishRelease(release.id)).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('archiveRelease throws ReleaseParentArchivedError when parent project is archived', async () => {
      const release = releases.create(projectId, validInput());
      archiveProject();

      await expect(service.archiveRelease(release.id)).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('selectAssets throws ReleaseParentArchivedError when parent project is archived', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));
      archiveProject();

      await expect(service.selectAssets(release.id, [{ assetId: asset.id }])).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('removeAssetFromRelease throws ReleaseParentArchivedError when parent project is archived', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));
      releases.addAsset(release.id, asset.id);
      archiveProject();

      await expect(service.removeAssetFromRelease(release.id, asset.id)).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('does not mutate the release when an archived-parent guard rejects', async () => {
      // The guard must short-circuit BEFORE any write so a failed update
      // does not change the title, status, or other persisted fields.
      const release = releases.create(projectId, validInput({ title: 'Before' }));
      const originalUpdatedAt = release.updated_at;
      archiveProject();

      try {
        await service.updateRelease(release.id, validInput({ title: 'After' }));
      } catch (_) {
        // expected
      }
      const after = await service.findRelease(release.id);
      expect(after.title).toBe('Before');
      // The repository uses a WHERE id = AND archived_at IS NULL guard for
      // update; a non-archived release in an archived project must not be
      // touched by the failed call.
    });

    it('read operations remain available when parent project is archived', async () => {
      // Archived projects do not lose their historical data. Reads through
      // findRelease, listReleaseAssets, listReleases, and findReleasesByAsset
      // must still work so the project workspace can render history.
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'file.txt', sampleAsset(projectId));
      releases.addAsset(release.id, asset.id);
      archiveProject();

      expect((await service.findRelease(release.id))).toBeTruthy();
      expect((await service.findRelease(release.id)).title).toBe(release.title);
      expect(releases.listReleaseAssets(release.id)).toHaveLength(1);
      expect(releases.findByProjectId(projectId)).toHaveLength(1);
    });

    it('preserves the failed call message so the route can render a useful error', async () => {
      const release = releases.create(projectId, validInput());
      archiveProject();

      try {
        await service.updateRelease(release.id, validInput());
        expect.fail('Should have thrown');
      } catch (err) {
        expect(err).toBeInstanceOf(ReleaseParentArchivedError);
        expect(err.status).toBe(422);
        expect(err.message).toMatch(/archived/i);
      }
    });
  });

  // ─── Phase 8-1: Published release asset-selection lock ──────────────
  //
  // Once a release has status "published", its release_assets junction rows
  // must be immutable. The guard must reject every mutation path before any
  // write, and the junction rows must remain exactly unchanged after every
  // rejection. Scans may still update asset presence/metadata on the assets
  // table — that is tested separately in the HTTP scan-regression test.

  describe('published release asset-selection lock', () => {
    async function createPublishedRelease() {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'pub-lock.txt', sampleAsset(projectId, { relativePath: 'pub-lock.txt' }));
      await service.selectAssets(release.id, [{ assetId: asset.id, role: 'primary', sortOrder: 0 }]);
      const published = await publishedBy(service, release.id, '2025-06-15');
      return { release: published, asset };
    }

    function snapshotReleaseAssets(releaseId) {
      return db.prepare('SELECT release_id, asset_id, role, sort_order, created_at FROM release_assets WHERE release_id = ? ORDER BY sort_order ASC, asset_id ASC').all(releaseId);
    }

    it('rejects bulk replacement of selected assets for a published release', async () => {
      const { release, asset } = await createPublishedRelease();
      const asset2 = assetRepo.upsert(projectId, 'another.txt', sampleAsset(projectId, { relativePath: 'another.txt' }));
      const before = snapshotReleaseAssets(release.id);

      await expect(service.selectAssets(release.id, [{ assetId: asset2.id, role: 'attachment', sortOrder: 0 }])).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('rejects adding an asset to a published release', async () => {
      const { release } = await createPublishedRelease();
      const newAsset = assetRepo.upsert(projectId, 'new.txt', sampleAsset(projectId, { relativePath: 'new.txt' }));
      const before = snapshotReleaseAssets(release.id);

      await expect(service.addAssetsToRelease(release.id, projectId, [newAsset.id])).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('rejects removing an asset from a published release', async () => {
      const { release, asset } = await createPublishedRelease();
      const before = snapshotReleaseAssets(release.id);

      await expect(service.removeAssetFromRelease(release.id, asset.id)).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('rejects missing-asset corrective removal from a published release', async () => {
      const { release, asset } = await createPublishedRelease();
      // Mark the asset as missing
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);
      const before = snapshotReleaseAssets(release.id);

      await expect(service.removeAssetFromRelease(release.id, asset.id)).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('rejects role-only update for a published release', async () => {
      const { release, asset } = await createPublishedRelease();
      const before = snapshotReleaseAssets(release.id);

      await expect(service.selectAssets(release.id, [{ assetId: asset.id, role: 'attachment', sortOrder: 0 }])).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('rejects sort-order-only update for a published release', async () => {
      const { release, asset } = await createPublishedRelease();
      const before = snapshotReleaseAssets(release.id);

      await expect(service.selectAssets(release.id, [{ assetId: asset.id, role: 'primary', sortOrder: 5 }])).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('rejects combined role/order update for a published release', async () => {
      const { release, asset } = await createPublishedRelease();
      const before = snapshotReleaseAssets(release.id);

      await expect(service.selectAssets(release.id, [{ assetId: asset.id, role: 'attachment', sortOrder: 9 }])).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('preserves current behavior for non-published releases (ready)', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'ready-asset.txt', sampleAsset(projectId, { relativePath: 'ready-asset.txt' }));
      await service.selectAssets(release.id, [{ assetId: asset.id, role: 'primary', sortOrder: 0 }]);

      // Should not throw — ready releases are not locked
      const asset2 = assetRepo.upsert(projectId, 'ready-asset2.txt', sampleAsset(projectId, { relativePath: 'ready-asset2.txt' }));
      releases.addAsset(release.id, asset2.id, 'attachment', 1);
      const rows = snapshotReleaseAssets(release.id);
      expect(rows).toHaveLength(2);
    });

    it('preserves current behavior for unpublished releases', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'unpublished-asset.txt', sampleAsset(projectId, { relativePath: 'unpublished-asset.txt' }));

      // Should not throw — unpublished releases are not locked by this guard
      await service.selectAssets(release.id, [{ assetId: asset.id, role: 'primary', sortOrder: 0 }]);
      const rows = snapshotReleaseAssets(release.id);
      expect(rows).toHaveLength(1);
    });
  });

  describe('preserve missing asset selections', () => {
    it('preserves existing selections for missing assets when replacing selections', async () => {
      const release = releases.create(projectId, validInput());
      const presentAsset = assetRepo.upsert(projectId, 'present.txt', sampleAsset(projectId, { relativePath: 'present.txt' }));
      const missingAsset = assetRepo.upsert(projectId, 'missing.txt', sampleAsset(projectId, { relativePath: 'missing.txt' }));

      // Select both assets
      await service.selectAssets(release.id, [
        { assetId: presentAsset.id, role: 'primary', sortOrder: 0 },
        { assetId: missingAsset.id, role: 'attachment', sortOrder: 1 },
      ]);

      // Mark missing asset as missing
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['present.txt']);

      // Replace selection — only select the present asset
      await service.selectAssets(release.id, [{ assetId: presentAsset.id, role: 'primary', sortOrder: 0 }]);

      // Both should still be selected (missing asset preserved)
      const result = releases.listReleaseAssets(release.id);
      expect(result).toHaveLength(2);
      const assetIds = result.map((r) => r.asset_id).sort();
      expect(assetIds).toContain(presentAsset.id);
      expect(assetIds).toContain(missingAsset.id);
    });

    it('does not preserve missing asset if it is explicitly re-selected', async () => {
      const release = releases.create(projectId, validInput());
      const presentAsset = assetRepo.upsert(projectId, 'present.txt', sampleAsset(projectId, { relativePath: 'present.txt' }));
      const missingAsset = assetRepo.upsert(projectId, 'missing.txt', sampleAsset(projectId, { relativePath: 'missing.txt' }));

      // Select both assets
      await service.selectAssets(release.id, [
        { assetId: presentAsset.id, role: 'primary', sortOrder: 0 },
        { assetId: missingAsset.id, role: 'attachment', sortOrder: 1 },
      ]);

      // Mark missing asset as missing
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['present.txt']);

      // Re-select both (including missing asset) — preserves existing missing
      await service.selectAssets(release.id, [
        { assetId: presentAsset.id, role: 'primary', sortOrder: 0 },
        { assetId: missingAsset.id, role: 'attachment', sortOrder: 1 },
      ]);

      const result = releases.listReleaseAssets(release.id);
      expect(result).toHaveLength(2);
    });

    it('cannot add a NEW selection of a missing asset', async () => {
      const release = releases.create(projectId, validInput());
      const presentAsset = assetRepo.upsert(projectId, 'present.txt', sampleAsset(projectId, { relativePath: 'present.txt' }));
      const missingAsset = assetRepo.upsert(projectId, 'missing.txt', sampleAsset(projectId, { relativePath: 'missing.txt' }));

      // First select only the present asset
      await service.selectAssets(release.id, [{ assetId: presentAsset.id, role: 'primary', sortOrder: 0 }]);

      // Mark missing asset as missing
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['present.txt']);

      // Try to add the missing asset as a NEW selection — should fail
      await expect(service.selectAssets(release.id, [
          { assetId: presentAsset.id, role: 'primary', sortOrder: 0 },
          { assetId: missingAsset.id, role: 'attachment', sortOrder: 1 },
        ])).rejects.toThrow(ReleaseValidationError);
    });
  });

  describe('membership-only asset selection', () => {
    it('retains persisted role/order and appends newly selected IDs', async () => {
      const release = releases.create(projectId, validInput());
      const first = assetRepo.upsert(projectId, 'first.txt', sampleAsset(projectId, { relativePath: 'first.txt' }));
      const second = assetRepo.upsert(projectId, 'second.txt', sampleAsset(projectId, { relativePath: 'second.txt' }));
      const third = assetRepo.upsert(projectId, 'third.txt', sampleAsset(projectId, { relativePath: 'third.txt' }));

      await service.selectAssets(release.id, [
        { assetId: first.id, role: 'primary', sortOrder: 5 },
        { assetId: second.id, role: 'attachment', sortOrder: 9 },
      ]);

      await service.selectAssets(release.id, [
        { assetId: third.id },
        { assetId: first.id },
        { assetId: second.id },
      ], { membershipOnly: true });

      expect(releases.listReleaseAssets(release.id).map(({ asset_id, role, sort_order }) => ({ asset_id, role, sort_order }))).toEqual([
        { asset_id: first.id, role: 'primary', sort_order: 0 },
        { asset_id: second.id, role: 'attachment', sort_order: 1 },
        { asset_id: third.id, role: 'attachment', sort_order: 2 },
      ]);
    });

    it('preserves a checked missing asset and removes it only when omitted', async () => {
      const release = releases.create(projectId, validInput());
      const present = assetRepo.upsert(projectId, 'present.txt', sampleAsset(projectId, { relativePath: 'present.txt' }));
      const missing = assetRepo.upsert(projectId, 'missing.txt', sampleAsset(projectId, { relativePath: 'missing.txt' }));
      const added = assetRepo.upsert(projectId, 'added.txt', sampleAsset(projectId, { relativePath: 'added.txt' }));

      await service.selectAssets(release.id, [
        { assetId: present.id, role: 'primary', sortOrder: 0 },
        { assetId: missing.id, role: 'preview', sortOrder: 1 },
      ]);
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['present.txt', 'added.txt']);

      await service.selectAssets(release.id, [
        { assetId: added.id },
        { assetId: missing.id },
        { assetId: present.id },
      ], { membershipOnly: true });

      expect(releases.listReleaseAssets(release.id).map(({ asset_id, role, sort_order }) => ({ asset_id, role, sort_order }))).toEqual([
        { asset_id: present.id, role: 'primary', sort_order: 0 },
        { asset_id: missing.id, role: 'preview', sort_order: 1 },
        { asset_id: added.id, role: 'attachment', sort_order: 2 },
      ]);

      await service.selectAssets(release.id, [
        { assetId: present.id },
        { assetId: added.id },
      ], { membershipOnly: true });

      expect(releases.listReleaseAssets(release.id).map(({ asset_id }) => asset_id)).toEqual([present.id, added.id]);
    });

    it('rejects a newly selected missing asset in membership-only mode', async () => {
      const release = releases.create(projectId, validInput());
      const missing = assetRepo.upsert(projectId, 'missing-new.txt', sampleAsset(projectId, { relativePath: 'missing-new.txt' }));
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);

      await expect(service.selectAssets(
        release.id,
        [{ assetId: missing.id }],
        { membershipOnly: true },
      )).rejects.toThrow(ReleaseValidationError);
    });
  });

  // ─── Published release metadata behavior ────────────────────────────────

  describe('published release metadata', () => {
    it('allows updating the title of a published release', async () => {
      const { release: created } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, created.id, '2025-06-15');

      const updated = await service.updateRelease(published.id, validInput({
        title: 'Edited Title',
        publishedDate: '2025-06-15',
      }));
      expect(updated).not.toHaveProperty('status');
      expect(updated.title).toBe('Edited Title');
      expect(updated.published_date).toBe('2025-06-15');
    });

    it('allows updating the description of a published release', async () => {
      const { release: created } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, created.id, '2025-06-15');

      const updated = await service.updateRelease(published.id, validInput({
        description: 'Updated description after publish',
        publishedDate: '2025-06-15',
      }));
      expect(updated).not.toHaveProperty('status');
      expect(releases.findById(published.id).description).toBe('Updated description after publish');
    });

    it('archiving a published release preserves its publication date', async () => {
      const { release: created } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, created.id, '2025-06-15');

      const archived = await service.archiveRelease(published.id);
      expect(archived).not.toHaveProperty('status');
      expect(archived.published_date).toBe('2025-06-15');
      expect(archived.archived_at).toBeTruthy();
    });
  });

  // ─── publishRelease: explicit date handling ─────────────────────────────
  //
  // The service accepts an optional date argument. The route is responsible
  // for resolving the date from the form, the persisted record, or today.
  // These tests pin the service's contract: an explicit date is preserved,
  // null/empty falls back to today, and an invalid date is rejected.

  describe('publishRelease date handling', () => {
    it('uses the explicit date when one is provided', async () => {
      const { release: created } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, created.id, '2025-12-15');
      expect(published.published_date).toBe('2025-12-15');
    });

    it('treats a previously-set published_date as already published', async () => {
      const { release: created } = await createPublishableRelease(service, releases, assetRepo, projectId);
      await service.updateRelease(created.id, validInput({
        publishedDate: '2025-08-20',
      }));

      await expect(service.publishRelease(created.id, '2025-09-30')).rejects.toThrow(ReleaseValidationError);
      expect(snapshotReleaseRow(db, created.id).published_date).toBe('2025-08-20');
    });

    it('falls back to the application-local today when no date is provided', async () => {
      const { release: created } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, created.id);
      expect(published.published_date).toBe(getLocalTodayIso());
    });

    it('rejects an empty string and falls back to local today', async () => {
      const { release: created } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, created.id, '');
      expect(published.published_date).toBe(getLocalTodayIso());
    });
  });

  // ─── Phase 9-2: Explicit Release Asset Curation Mutations ─────────────

  describe('addCandidateAsset', () => {
    it('adds a candidate asset with default role attachment and appended contiguous order', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      // Add first asset
      await service.addCandidateAsset(release.id, asset1.id);
      const result1 = releases.listReleaseAssets(release.id).find((row) => row.asset_id === asset1.id);
      expect(result1.asset_id).toBe(asset1.id);
      expect(result1.role).toBe('attachment');
      expect(result1.sort_order).toBe(0);

      // Add second asset — appended after first
      await service.addCandidateAsset(release.id, asset2.id);
      const result2 = releases.listReleaseAssets(release.id).find((row) => row.asset_id === asset2.id);
      expect(result2.asset_id).toBe(asset2.id);
      expect(result2.role).toBe('attachment');
      expect(result2.sort_order).toBe(1);

      // Verify both in deterministic order
      const all = releases.listReleaseAssets(release.id);
      expect(all).toHaveLength(2);
      expect(all[0].asset_id).toBe(asset1.id);
      expect(all[0].sort_order).toBe(0);
      expect(all[1].asset_id).toBe(asset2.id);
      expect(all[1].sort_order).toBe(1);
    });

    it('rejects missing asset', async () => {
      const release = releases.create(projectId, validInput());
      await expect(service.addCandidateAsset(release.id, 99999)).rejects.toThrow(AssetNotFoundError);
    });

    it('rejects already-selected asset', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'dup.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      await expect(service.addCandidateAsset(release.id, asset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects cross-project asset', async () => {
      const release = releases.create(projectId, validInput());
      const otherProject = projectRepo.create(sampleProject({ title: 'Other' }));
      const otherAsset = assetRepo.upsert(otherProject.id, 'other.txt', sampleAsset(otherProject.id));

      await expect(service.addCandidateAsset(release.id, otherAsset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects missing (is_present=0) asset', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'missing.txt', sampleAsset(projectId));
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);

      await expect(service.addCandidateAsset(release.id, asset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('throws ReleaseNotFoundError for non-existent release', async () => {
      await expect(service.addCandidateAsset(99999, 1)).rejects.toThrow(ReleaseNotFoundError);
    });

    it('throws ReleaseArchivedError for archived release', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'arch.txt', sampleAsset(projectId));
      await service.archiveRelease(release.id);
      await expect(service.addCandidateAsset(release.id, asset.id)).rejects.toThrow(ReleaseArchivedError);
    });

    it('throws ReleaseParentArchivedError when parent project is archived', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'parent-arch.txt', sampleAsset(projectId));
      archiveProjectRecord(db, projectId);
      await expect(service.addCandidateAsset(release.id, asset.id)).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('throws ReleasePublishedError for published release', async () => {
      const { release } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, release.id, '2025-06-15');
      const newAsset = assetRepo.upsert(projectId, 'new.txt', sampleAsset(projectId, { relativePath: 'new.txt' }));
      await expect(service.addCandidateAsset(published.id, newAsset.id)).rejects.toThrow(ReleasePublishedError);
    });
  });

  describe('removeSelectedAsset', () => {
    it('removes exactly one selected asset and closes order gaps', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 2 },
      ]);

      await service.removeSelectedAsset(release.id, asset2.id);

      const remaining = releases.listReleaseAssets(release.id);
      expect(remaining).toHaveLength(2);
      // Order must be contiguous 0, 1
      expect(remaining[0].asset_id).toBe(asset1.id);
      expect(remaining[0].sort_order).toBe(0);
      expect(remaining[1].asset_id).toBe(asset3.id);
      expect(remaining[1].sort_order).toBe(1);
    });

    it('rejects unselected asset', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'unsel.txt', sampleAsset(projectId));
      await expect(service.removeSelectedAsset(release.id, asset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects cross-project asset', async () => {
      const release = releases.create(projectId, validInput());
      const otherProject = projectRepo.create(sampleProject({ title: 'Other' }));
      const otherAsset = assetRepo.upsert(otherProject.id, 'other.txt', sampleAsset(otherProject.id));
      await expect(service.removeSelectedAsset(release.id, otherAsset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('leaves asset record and filesystem untouched', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'keep.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);

      const beforeAsset = assetRepo.findById(asset.id);
      await service.removeSelectedAsset(release.id, asset.id);

      const afterAsset = assetRepo.findById(asset.id);
      expect(afterAsset).toEqual(beforeAsset);
    });

    it('throws ReleaseArchivedError for archived release', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'arch-rem.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      await service.archiveRelease(release.id);
      await expect(service.removeSelectedAsset(release.id, asset.id)).rejects.toThrow(ReleaseArchivedError);
    });

    it('throws ReleaseParentArchivedError when parent project is archived', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'parent-arch-rem.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      archiveProjectRecord(db, projectId);
      await expect(service.removeSelectedAsset(release.id, asset.id)).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('throws ReleasePublishedError for published release', async () => {
      const { release, asset } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, release.id, '2025-06-15');
      await expect(service.removeSelectedAsset(published.id, asset.id)).rejects.toThrow(ReleasePublishedError);
    });
  });

  describe('updateAssetRole', () => {
    it('updates role to primary', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'role.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);

      await service.updateAssetRole(release.id, asset.id, 'primary');
      const rows = releases.listReleaseAssets(release.id);
      expect(rows[0].role).toBe('primary');
    });

    it('updates role to preview', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'role-prev.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);

      await service.updateAssetRole(release.id, asset.id, 'preview');
      const rows = releases.listReleaseAssets(release.id);
      expect(rows[0].role).toBe('preview');
    });

    it('rejects the obsolete source role', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'role-src.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);

      await expect(service.updateAssetRole(release.id, asset.id, 'source')).rejects.toThrow(ReleaseValidationError);
      expect(releases.listReleaseAssets(release.id)[0].role).toBe('attachment');
    });

    it('rejects invalid role', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'bad-role.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);

      await expect(service.updateAssetRole(release.id, asset.id, 'invalid-role')).rejects.toThrow(ReleaseValidationError);
    });

    it('only target row changes, other rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
      ]);

      await service.updateAssetRole(release.id, asset1.id, 'preview');

      const rows = releases.listReleaseAssets(release.id);
      expect(rows).toHaveLength(2);
      expect(rows[0].asset_id).toBe(asset1.id);
      expect(rows[0].role).toBe('preview');
      expect(rows[0].sort_order).toBe(0);
      expect(rows[1].asset_id).toBe(asset2.id);
      expect(rows[1].role).toBe('attachment');
      expect(rows[1].sort_order).toBe(1);
    });

    it('order remains unchanged after role update', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 5 },
      ]);

      await service.updateAssetRole(release.id, asset1.id, 'preview');

      const rows = releases.listReleaseAssets(release.id);
      expect(rows[0].sort_order).toBe(0);
      expect(rows[1].sort_order).toBe(5);
    });

    it('throws ReleasePublishedError for published release', async () => {
      const { release, asset } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, release.id, '2025-06-15');
      await expect(service.updateAssetRole(published.id, asset.id, 'attachment')).rejects.toThrow(ReleasePublishedError);
    });
  });

  describe('moveAssetUp', () => {
    it('moves middle asset up', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 2 },
      ]);

      const moved = await service.moveAssetUp(release.id, asset2.id);
      expect(moved).toBe(true);

      const rows = releases.listReleaseAssets(release.id);
      expect(rows).toHaveLength(3);
      // asset2 should now be first (sort_order 0)
      expect(rows[0].asset_id).toBe(asset2.id);
      expect(rows[0].sort_order).toBe(0);
      expect(rows[1].asset_id).toBe(asset1.id);
      expect(rows[1].sort_order).toBe(1);
      expect(rows[2].asset_id).toBe(asset3.id);
      expect(rows[2].sort_order).toBe(2);
    });

    it('first-item move up is a no-op', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
      ]);

      const moved = await service.moveAssetUp(release.id, asset1.id);
      expect(moved).toBe(false);

      const rows = releases.listReleaseAssets(release.id);
      expect(rows).toHaveLength(2);
      expect(rows[0].asset_id).toBe(asset1.id);
      expect(rows[1].asset_id).toBe(asset2.id);
    });

    it('handles equal legacy orders deterministically', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      // Insert with equal sort_order — deterministic tie-break is asset_id ASC
      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 0 },
      ]);

      // asset2 has higher asset_id, so it comes second in sort_order ASC, asset_id ASC
      // Moving asset2 up should swap with asset1
      const moved = await service.moveAssetUp(release.id, asset2.id);
      expect(moved).toBe(true);

      const rows = releases.listReleaseAssets(release.id);
      expect(rows).toHaveLength(2);
      // After reindex: contiguous 0, 1
      expect(rows[0].sort_order).toBe(0);
      expect(rows[1].sort_order).toBe(1);
    });

    it('throws ReleasePublishedError for published release', async () => {
      const { release, asset } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, release.id, '2025-06-15');
      await expect(service.moveAssetUp(published.id, asset.id)).rejects.toThrow(ReleasePublishedError);
    });
  });

  describe('moveAssetDown', () => {
    it('moves middle asset down', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 2 },
      ]);

      const moved = await service.moveAssetDown(release.id, asset2.id);
      expect(moved).toBe(true);

      const rows = releases.listReleaseAssets(release.id);
      expect(rows).toHaveLength(3);
      // asset2 should now be last (sort_order 2)
      expect(rows[0].asset_id).toBe(asset1.id);
      expect(rows[0].sort_order).toBe(0);
      expect(rows[1].asset_id).toBe(asset3.id);
      expect(rows[1].sort_order).toBe(1);
      expect(rows[2].asset_id).toBe(asset2.id);
      expect(rows[2].sort_order).toBe(2);
    });

    it('last-item move down is a no-op', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
      ]);

      const moved = await service.moveAssetDown(release.id, asset2.id);
      expect(moved).toBe(false);

      const rows = releases.listReleaseAssets(release.id);
      expect(rows).toHaveLength(2);
      expect(rows[0].asset_id).toBe(asset1.id);
      expect(rows[1].asset_id).toBe(asset2.id);
    });

    it('order persisted contiguously after move', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 2 },
      ]);

      await service.moveAssetDown(release.id, asset1.id);

      const rows = releases.listReleaseAssets(release.id);
      expect(rows[0].sort_order).toBe(0);
      expect(rows[1].sort_order).toBe(1);
      expect(rows[2].sort_order).toBe(2);
    });

    it('throws ReleasePublishedError for published release', async () => {
      const { release, asset } = await createPublishableRelease(service, releases, assetRepo, projectId);
      const published = await publishedBy(service, release.id, '2025-06-15');
      await expect(service.moveAssetDown(published.id, asset.id)).rejects.toThrow(ReleasePublishedError);
    });
  });

  // ─── Phase 9-2: Mutation guard coverage for all new mutations ──────

  describe('Phase 9-2 mutation guards', () => {
    function snapshotReleaseAssets(releaseId) {
      return db.prepare('SELECT release_id, asset_id, role, sort_order, created_at FROM release_assets WHERE release_id = ? ORDER BY sort_order ASC, asset_id ASC').all(releaseId);
    }

    async function createPublishedRelease() {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'pub-lifecycle.txt', sampleAsset(projectId, { relativePath: 'pub-lifecycle.txt' }));
      await service.selectAssets(release.id, [{ assetId: asset.id, role: 'primary', sortOrder: 0 }]);
      const published = await publishedBy(service, release.id, '2025-06-15');
      return { release: published, asset };
    }

    it('addCandidateAsset rejects published release and leaves rows unchanged', async () => {
      const { release } = await createPublishedRelease();
      const newAsset = assetRepo.upsert(projectId, 'new-pub.txt', sampleAsset(projectId, { relativePath: 'new-pub.txt' }));
      const before = snapshotReleaseAssets(release.id);

      await expect(service.addCandidateAsset(release.id, newAsset.id)).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('addCandidateAsset rejects archived release and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'arch-add.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      await service.archiveRelease(release.id);
      const before = snapshotReleaseAssets(release.id);

      const newAsset = assetRepo.upsert(projectId, 'new-arch.txt', sampleAsset(projectId, { relativePath: 'new-arch.txt' }));
      await expect(service.addCandidateAsset(release.id, newAsset.id)).rejects.toThrow(ReleaseArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('addCandidateAsset rejects archived parent and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'parent-arch-add.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      archiveProjectRecord(db, projectId);
      const before = snapshotReleaseAssets(release.id);

      const newAsset = assetRepo.upsert(projectId, 'new-parent-arch.txt', sampleAsset(projectId, { relativePath: 'new-parent-arch.txt' }));
      await expect(service.addCandidateAsset(release.id, newAsset.id)).rejects.toThrow(ReleaseParentArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('removeSelectedAsset rejects published release and leaves rows unchanged', async () => {
      const { release, asset } = await createPublishedRelease();
      const before = snapshotReleaseAssets(release.id);

      await expect(service.removeSelectedAsset(release.id, asset.id)).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('removeSelectedAsset rejects archived release and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'arch-rem2.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      await service.archiveRelease(release.id);
      const before = snapshotReleaseAssets(release.id);

      await expect(service.removeSelectedAsset(release.id, asset.id)).rejects.toThrow(ReleaseArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('removeSelectedAsset rejects archived parent and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'parent-arch-rem2.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      archiveProjectRecord(db, projectId);
      const before = snapshotReleaseAssets(release.id);

      await expect(service.removeSelectedAsset(release.id, asset.id)).rejects.toThrow(ReleaseParentArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('updateAssetRole rejects published release and leaves rows unchanged', async () => {
      const { release, asset } = await createPublishedRelease();
      const before = snapshotReleaseAssets(release.id);

      await expect(service.updateAssetRole(release.id, asset.id, 'attachment')).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('updateAssetRole rejects archived release and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'arch-role.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      await service.archiveRelease(release.id);
      const before = snapshotReleaseAssets(release.id);

      await expect(service.updateAssetRole(release.id, asset.id, 'preview')).rejects.toThrow(ReleaseArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('updateAssetRole rejects archived parent and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'parent-arch-role.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      archiveProjectRecord(db, projectId);
      const before = snapshotReleaseAssets(release.id);

      await expect(service.updateAssetRole(release.id, asset.id, 'preview')).rejects.toThrow(ReleaseParentArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('moveAssetUp rejects published release and leaves rows unchanged', async () => {
      const { release, asset } = await createPublishedRelease();
      const before = snapshotReleaseAssets(release.id);

      await expect(service.moveAssetUp(release.id, asset.id)).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('moveAssetDown rejects published release and leaves rows unchanged', async () => {
      const { release, asset } = await createPublishedRelease();
      const before = snapshotReleaseAssets(release.id);

      await expect(service.moveAssetDown(release.id, asset.id)).rejects.toThrow(ReleasePublishedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('addCandidateAsset rejects archived parent and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'parent-arch-add.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      archiveProjectRecord(db, projectId);
      const before = snapshotReleaseAssets(release.id);

      const newAsset = assetRepo.upsert(projectId, 'new-parent-arch.txt', sampleAsset(projectId, { relativePath: 'new-parent-arch.txt' }));
      await expect(service.addCandidateAsset(release.id, newAsset.id)).rejects.toThrow(ReleaseParentArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('removeSelectedAsset rejects archived parent and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'parent-arch-rem2.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      archiveProjectRecord(db, projectId);
      const before = snapshotReleaseAssets(release.id);

      await expect(service.removeSelectedAsset(release.id, asset.id)).rejects.toThrow(ReleaseParentArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('updateAssetRole rejects archived parent and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'parent-arch-role.txt', sampleAsset(projectId));
      await service.addCandidateAsset(release.id, asset.id);
      archiveProjectRecord(db, projectId);
      const before = snapshotReleaseAssets(release.id);

      await expect(service.updateAssetRole(release.id, asset.id, 'preview')).rejects.toThrow(ReleaseParentArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('moveAssetUp rejects archived parent and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      await service.addCandidateAsset(release.id, asset1.id);
      await service.addCandidateAsset(release.id, asset2.id);
      archiveProjectRecord(db, projectId);
      const before = snapshotReleaseAssets(release.id);

      await expect(service.moveAssetUp(release.id, asset2.id)).rejects.toThrow(ReleaseParentArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('moveAssetDown rejects archived parent and leaves rows unchanged', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      await service.addCandidateAsset(release.id, asset1.id);
      await service.addCandidateAsset(release.id, asset2.id);
      archiveProjectRecord(db, projectId);
      const before = snapshotReleaseAssets(release.id);

      await expect(service.moveAssetDown(release.id, asset1.id)).rejects.toThrow(ReleaseParentArchivedError);

      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });
  });

  // ─── Phase 9-3: Cross-project write rejection ─────────────────────────

  describe('cross-project write rejection', () => {
    let otherProjectId;
    let otherAsset;

    beforeEach(() => {
      const otherProject = projectRepo.create(sampleProject({ title: 'Other Project' }));
      otherProjectId = otherProject.id;
      otherAsset = assetRepo.upsert(otherProjectId, 'other.txt', sampleAsset(otherProjectId, { relativePath: 'other.txt' }));
    });

    it('addCandidateAsset rejects cross-project asset', async () => {
      const release = releases.create(projectId, validInput());
      await expect(service.addCandidateAsset(release.id, otherAsset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('removeSelectedAsset rejects cross-project asset', async () => {
      const release = releases.create(projectId, validInput());
      await expect(service.removeSelectedAsset(release.id, otherAsset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('updateAssetRole rejects cross-project asset', async () => {
      const release = releases.create(projectId, validInput());
      await expect(service.updateAssetRole(release.id, otherAsset.id, 'preview')).rejects.toThrow(ReleaseValidationError);
    });

    it('moveAssetUp rejects cross-project asset', async () => {
      const release = releases.create(projectId, validInput());
      await expect(service.moveAssetUp(release.id, otherAsset.id)).rejects.toThrow(ReleaseValidationError);
    });

    it('moveAssetDown rejects cross-project asset', async () => {
      const release = releases.create(projectId, validInput());
      await expect(service.moveAssetDown(release.id, otherAsset.id)).rejects.toThrow(ReleaseValidationError);
    });
  });

  // ─── Phase 9-3: Scan-presence regression ──────────────────────────────

  describe('scan-presence regression', () => {
    it('scanning can change asset presence without changing selections', async () => {
      const release = releases.create(projectId, validInput());
      const asset = assetRepo.upsert(projectId, 'scan-test.txt', sampleAsset(projectId, { relativePath: 'scan-test.txt' }));
      await service.addCandidateAsset(release.id, asset.id);

      // Mark as missing (simulating scan removal)
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);
      let selections = releases.listReleaseAssets(release.id);
      expect(selections).toHaveLength(1);
      expect(selections[0].is_present).toBe(0);

      // Restore (simulating scan re-discovery)
      assetRepo.restorePresent(projectId, ['scan-test.txt']);
      selections = releases.listReleaseAssets(release.id);
      expect(selections).toHaveLength(1);
      expect(selections[0].is_present).toBe(1);
    });
  });

  // ─── Phase 9: Mutation-Transaction Atomicity ──────────────────────────

  describe('Phase 9 mutation-transaction atomicity', () => {
    function snapshotReleaseAssets(releaseId) {
      return db.prepare(
        'SELECT release_id, asset_id, role, sort_order, created_at FROM release_assets WHERE release_id = ? ORDER BY sort_order ASC, asset_id ASC'
      ).all(releaseId);
    }

    it('remove + reindex succeeds atomically', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 2 },
      ]);

      await service.removeSelectedAsset(release.id, asset2.id);

      const remaining = snapshotReleaseAssets(release.id);
      expect(remaining).toHaveLength(2);
      expect(remaining[0].asset_id).toBe(asset1.id);
      expect(remaining[0].sort_order).toBe(0);
      expect(remaining[1].asset_id).toBe(asset3.id);
      expect(remaining[1].sort_order).toBe(1);
    });

    it('Move Up succeeds with equal legacy sort_order values', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      // All three with equal sort_order — tie-break is asset_id ASC
      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 0 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 0 },
      ]);

      // Order is asset1, asset2, asset3 (asset_id ASC tie-break)
      // Move asset3 up — should become second
      const moved = await service.moveAssetUp(release.id, asset3.id);
      expect(moved).toBe(true);

      const rows = snapshotReleaseAssets(release.id);
      expect(rows).toHaveLength(3);
      // After reindex: asset1(0), asset3(1), asset2(2)
      expect(rows[0].asset_id).toBe(asset1.id);
      expect(rows[0].sort_order).toBe(0);
      expect(rows[1].asset_id).toBe(asset3.id);
      expect(rows[1].sort_order).toBe(1);
      expect(rows[2].asset_id).toBe(asset2.id);
      expect(rows[2].sort_order).toBe(2);
    });

    it('Move Down succeeds with equal legacy sort_order values', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      // All three with equal sort_order — tie-break is asset_id ASC
      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 0 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 0 },
      ]);

      // Order is asset1, asset2, asset3 (asset_id ASC tie-break)
      // Move asset1 down — should become second
      const moved = await service.moveAssetDown(release.id, asset1.id);
      expect(moved).toBe(true);

      const rows = snapshotReleaseAssets(release.id);
      expect(rows).toHaveLength(3);
      // After reindex: asset2(0), asset1(1), asset3(2)
      expect(rows[0].asset_id).toBe(asset2.id);
      expect(rows[0].sort_order).toBe(0);
      expect(rows[1].asset_id).toBe(asset1.id);
      expect(rows[1].sort_order).toBe(1);
      expect(rows[2].asset_id).toBe(asset3.id);
      expect(rows[2].sort_order).toBe(2);
    });

    it('requested asset actually changes position on move up', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 2 },
      ]);

      await service.moveAssetUp(release.id, asset3.id);

      const rows = snapshotReleaseAssets(release.id);
      // asset3 moved from position 2 to position 1
      expect(rows[1].asset_id).toBe(asset3.id);
    });

    it('requested asset actually changes position on move down', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 2 },
      ]);

      await service.moveAssetDown(release.id, asset1.id);

      const rows = snapshotReleaseAssets(release.id);
      // asset1 moved from position 0 to position 1
      expect(rows[1].asset_id).toBe(asset1.id);
    });

    it('final ordering is contiguous after remove', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 5 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 9 },
      ]);

      await service.removeSelectedAsset(release.id, asset2.id);

      const rows = snapshotReleaseAssets(release.id);
      expect(rows).toHaveLength(2);
      expect(rows[0].sort_order).toBe(0);
      expect(rows[1].sort_order).toBe(1);
    });

    it('final ordering is contiguous after move', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 5 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 9 },
      ]);

      await service.moveAssetUp(release.id, asset3.id);

      const rows = snapshotReleaseAssets(release.id);
      expect(rows.map((r) => r.sort_order)).toEqual([0, 1, 2]);
    });

    it('boundary no-op preserves complete junction rows', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
      ]);

      const before = snapshotReleaseAssets(release.id);

      // First-item Move Up — no-op
      const upResult = await service.moveAssetUp(release.id, asset1.id);
      expect(upResult).toBe(false);
      expect(snapshotReleaseAssets(release.id)).toEqual(before);

      // Last-item Move Down — no-op
      const downResult = await service.moveAssetDown(release.id, asset2.id);
      expect(downResult).toBe(false);
      expect(snapshotReleaseAssets(release.id)).toEqual(before);
    });

    it('existing created_at values remain unchanged during reorder', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 2 },
      ]);

      const before = snapshotReleaseAssets(release.id);

      // Move asset3 up — triggers reorder
      await service.moveAssetUp(release.id, asset3.id);

      const after = snapshotReleaseAssets(release.id);
      // created_at must be preserved for every row
      for (const row of after) {
        const original = before.find((b) => b.asset_id === row.asset_id);
        expect(row.created_at).toBe(original.created_at);
      }
    });

    it('existing created_at values remain unchanged during remove and reindex', async () => {
      const release = releases.create(projectId, validInput());
      const asset1 = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt' }));
      const asset2 = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt' }));
      const asset3 = assetRepo.upsert(projectId, 'c.txt', sampleAsset(projectId, { relativePath: 'c.txt' }));

      await service.selectAssets(release.id, [
        { assetId: asset1.id, role: 'primary', sortOrder: 0 },
        { assetId: asset2.id, role: 'attachment', sortOrder: 1 },
        { assetId: asset3.id, role: 'attachment', sortOrder: 2 },
      ]);

      const before = snapshotReleaseAssets(release.id);

      await service.removeSelectedAsset(release.id, asset2.id);

      const after = snapshotReleaseAssets(release.id);
      // created_at must be preserved for remaining rows
      for (const row of after) {
        const original = before.find((b) => b.asset_id === row.asset_id);
        expect(row.created_at).toBe(original.created_at);
      }
    });

  });

  // ─── Phase 9-5: N+1 query instrumentation ────────────────────────────
  //
  // The service calls db.prepare at construction time. To count every
  // statement execution — not just preparations — we patch db.prepare
  // BEFORE creating the service so that every .all() / .get() / .run()
  // on every prepared statement (including the repository's internal
  // pre-prepared statements) is counted.
  // The counter resets between measurements. Data setup is done with
  // raw repositories (created before instrumentation) so that the
  // service itself is the only measured component.

  // ─── Phase 3 chunk 3: addAssetsToRelease (bulk browser association) ─────

  describe('addAssetsToRelease', () => {
    function presentAsset(overrides = {}) {
      return assetRepo.upsert(projectId, overrides.relativePath ?? 'present.txt', sampleAsset(projectId, overrides));
    }

    function missingAsset(overrides = {}) {
      const asset = presentAsset({ relativePath: 'missing.txt', ...overrides });
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);
      return assetRepo.findById(asset.id);
    }

    it('adds multiple present assets and returns added/alreadyAssociated counts', async () => {
      const release = releases.create(projectId, validInput({ title: 'Bulk' }));
      const a1 = presentAsset({ relativePath: 'a.txt' });
      const a2 = presentAsset({ relativePath: 'b.txt' });

      const result = await service.addAssetsToRelease(release.id, projectId, [a1.id, a2.id]);

      expect(result).toEqual({ added: 2, alreadyAssociated: 0 });
      const rows = releases.listReleaseAssets(release.id);
      expect(rows.map((r) => r.asset_id).sort((x, y) => x - y)).toEqual([a1.id, a2.id].sort((x, y) => x - y));
      expect(rows.every((r) => r.role === 'attachment')).toBe(true);
    });

    it('mixed already-associated and new input returns correct counts and only inserts the new ones', async () => {
      const release = releases.create(projectId, validInput({ title: 'Mixed' }));
      const already = presentAsset({ relativePath: 'already.txt' });
      await service.addCandidateAsset(release.id, already.id);
      const fresh = presentAsset({ relativePath: 'fresh.txt' });

      const result = await service.addAssetsToRelease(release.id, projectId, [already.id, fresh.id]);

      expect(result).toEqual({ added: 1, alreadyAssociated: 1 });
      const rows = releases.listReleaseAssets(release.id);
      expect(rows).toHaveLength(2);
    });

    it('rejects an empty array', async () => {
      const release = releases.create(projectId, validInput({ title: 'Empty' }));
      await expect(service.addAssetsToRelease(release.id, projectId, [])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects a non-array assetIds argument', async () => {
      const release = releases.create(projectId, validInput({ title: 'NotArray' }));
      await expect(service.addAssetsToRelease(release.id, projectId, 'not-an-array')).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects malformed asset IDs', async () => {
      const release = releases.create(projectId, validInput({ title: 'Malformed' }));
      await expect(service.addAssetsToRelease(release.id, projectId, ['abc'])).rejects.toThrow(ReleaseValidationError);
      await expect(service.addAssetsToRelease(release.id, projectId, ['1.5'])).rejects.toThrow(ReleaseValidationError);
      await expect(service.addAssetsToRelease(release.id, projectId, ['0'])).rejects.toThrow(ReleaseValidationError);
      await expect(service.addAssetsToRelease(release.id, projectId, ['-1'])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects duplicate asset IDs in the submitted array', async () => {
      const release = releases.create(projectId, validInput({ title: 'Dup' }));
      const a1 = presentAsset({ relativePath: 'a.txt' });
      await expect(service.addAssetsToRelease(release.id, projectId, [a1.id, a1.id])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects a malformed projectId or releaseId before touching the database', async () => {
      const release = releases.create(projectId, validInput({ title: 'BadIds' }));
      const a1 = presentAsset({ relativePath: 'a.txt' });

      await expect(service.addAssetsToRelease(release.id, 'not-a-number', [a1.id])).rejects.toThrow(ReleaseValidationError);
      await expect(service.addAssetsToRelease('not-a-number', projectId, [a1.id])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects a release that belongs to a different project (does not leak existence)', async () => {
      const otherProject = projectRepo.create(sampleProject({ title: 'Other' }));
      const release = releases.create(otherProject.id, validInput({ title: 'Theirs' }));
      const a1 = presentAsset({ relativePath: 'a.txt' });

      await expect(service.addAssetsToRelease(release.id, projectId, [a1.id])).rejects.toThrow(ReleaseNotFoundError);
    });

    it('rejects an unknown release ID', async () => {
      await expect(service.addAssetsToRelease(999999, projectId, [1])).rejects.toThrow(ReleaseNotFoundError);
    });

    it('rejects a cross-project asset', async () => {
      const release = releases.create(projectId, validInput({ title: 'CrossAsset' }));
      const otherProject = projectRepo.create(sampleProject({ title: 'Other' }));
      const theirAsset = assetRepo.upsert(otherProject.id, 'theirs.txt', sampleAsset(otherProject.id, { relativePath: 'theirs.txt' }));

      await expect(service.addAssetsToRelease(release.id, projectId, [theirAsset.id])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects a missing (not present) asset', async () => {
      const release = releases.create(projectId, validInput({ title: 'MissingAsset' }));
      const gone = missingAsset();

      await expect(service.addAssetsToRelease(release.id, projectId, [gone.id])).rejects.toThrow(ReleaseValidationError);
    });

    it('rejects an unknown asset ID', async () => {
      const release = releases.create(projectId, validInput({ title: 'UnknownAsset' }));
      await expect(service.addAssetsToRelease(release.id, projectId, [999999])).rejects.toThrow(AssetNotFoundError);
    });

    it('rejects mutation on an archived project', async () => {
      const release = releases.create(projectId, validInput({ title: 'ArchivedProject' }));
      const a1 = presentAsset({ relativePath: 'a.txt' });
      archiveProjectRecord(db, projectId);

      await expect(service.addAssetsToRelease(release.id, projectId, [a1.id])).rejects.toThrow(ReleaseParentArchivedError);
    });

    it('rejects mutation on an archived release', async () => {
      const release = releases.create(projectId, validInput({ title: 'ArchivedRelease' }));
      const a1 = presentAsset({ relativePath: 'a.txt' });
      await service.archiveRelease(release.id);

      await expect(service.addAssetsToRelease(release.id, projectId, [a1.id])).rejects.toThrow(ReleaseArchivedError);
    });

    it('rejects mutation on a published release', async () => {
      const { release, asset } = await createPublishableRelease(service, releases, assetRepo, projectId, { title: 'Published' });
      await service.publishRelease(release.id);
      const a1 = presentAsset({ relativePath: 'extra.txt' });

      await expect(service.addAssetsToRelease(release.id, projectId, [a1.id])).rejects.toThrow(ReleasePublishedError);
      expect(asset.id).toBeGreaterThan(0);
    });

    it('permits mutation on an unpublished release', async () => {
      const release = releases.create(projectId, validInput({ title: 'Unpublished' }));
      const a1 = presentAsset({ relativePath: 'a.txt' });

      const result = await service.addAssetsToRelease(release.id, projectId, [a1.id]);
      expect(result.added).toBe(1);
    });

    it('validates all input before any repository access — an invalid submission never mutates state', async () => {
      const release = releases.create(projectId, validInput({ title: 'ValidateFirst' }));
      const a1 = presentAsset({ relativePath: 'a.txt' });

      // Trailing malformed ID should reject the whole call — a1 must not
      // have been added despite appearing earlier in the array.
      await expect(service.addAssetsToRelease(release.id, projectId, [a1.id, 'not-a-number'])).rejects.toThrow(ReleaseValidationError);
      expect(releases.listReleaseAssets(release.id)).toHaveLength(0);
    });

  });
});

describe('release activity logging', () => {
  let tmpDir;
  let db;
  let projectId;
  let assetRepo;
  let applicationLogs;
  let service;
  let releases;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-release-activity-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    const project = createProjectRepository(db).create(sampleProject({ title: 'Release Activity Project' }));
    projectId = project.id;
    assetRepo = createAssetRepository(db);
    applicationLogs = applicationLogsOf(db);
    releases = releaseRecords(db);
    service = releaseServiceOf(db, {
      applicationLogger: loggerOver(db, { now: () => 1 }),
    });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function activityRecords(event) {
    return applicationLogs.findPage({ kind: 'activity' })
      .filter((record) => !event || record.event === event);
  }

  it('persists lifecycle activity only after effective successful mutations', async () => {
    const created = releases.create(projectId, validInput({ title: 'C:\\private\\release' }));
    await service.updateRelease(created.id, validInput({ title: 'Updated Release' }));
    await service.updateRelease(created.id, validInput({ title: 'Updated Release' }));
    await service.publishRelease(created.id, '2025-06-15');
    await expect(service.publishRelease(created.id, '2025-06-15')).rejects.toThrow(ReleaseValidationError);

    const archived = releases.create(projectId, validInput({ title: 'Archive Release' }));
    await service.archiveRelease(archived.id);
    await expect(service.archiveRelease(archived.id)).rejects.toThrow(ReleaseArchivedError);

    const deleted = releases.create(projectId, validInput({ title: 'Delete Release' }));
    await service.deleteRelease(deleted.id);

    // A creation is recorded for its keyed delivery (release-creation-operations-http.test.js).
    service.recordReleaseCreatedActivity({ id: created.id, projectId });
    expect(activityRecords().map(({ event }) => event).sort()).toEqual([
      'release.archived',
      'release.created',
      'release.deleted',
      'release.published',
      'release.updated',
    ]);
    expect(activityRecords('release.updated')).toHaveLength(1);
    expect(activityRecords('release.published')).toHaveLength(1);
    expect(activityRecords('release.archived')).toHaveLength(1);
    expect(activityRecords('release.deleted')).toHaveLength(1);

    const createdRecord = activityRecords('release.created').find((record) => record.context_json.includes(`\"releaseId\":${created.id}`));
    expect(createdRecord).toMatchObject({
      level: 'info',
      kind: 'activity',
      subsystem: 'releases',
      project_id: projectId,
    });
    expect(JSON.parse(createdRecord.context_json)).toEqual({ releaseId: created.id, assetCount: 0 });
    expect(String(createdRecord.message) + createdRecord.context_json).not.toContain('C:\\private');
  });

  it('logs committed membership deltas and role changes without asset IDs or raw mappings', async () => {
    const release = releases.create(projectId, validInput());
    const first = assetRepo.upsert(projectId, 'first.txt', sampleAsset(projectId, { relativePath: 'first.txt' }));
    const second = assetRepo.upsert(projectId, 'second.txt', sampleAsset(projectId, { relativePath: 'second.txt' }));

    await service.selectAssets(release.id, [{ assetId: first.id, role: 'attachment', sortOrder: 0 }]);
    await service.selectAssets(release.id, [{ assetId: first.id, role: 'attachment', sortOrder: 0 }]);
    await service.updateAssetRole(release.id, first.id, 'primary');
    await service.updateAssetRole(release.id, first.id, 'primary');
    await service.selectAssets(release.id, [{ assetId: second.id, role: 'preview', sortOrder: 0 }]);

    expect(activityRecords('release.assets.added')).toHaveLength(2);
    expect(activityRecords('release.assets.removed')).toHaveLength(1);
    expect(activityRecords('release.asset_role.changed')).toHaveLength(1);

    const records = activityRecords().filter((record) => record.event.startsWith('release.'));
    for (const record of records) {
      const context = JSON.parse(record.context_json);
      expect(context).not.toHaveProperty('assetIds');
      expect(context).not.toHaveProperty('assets');
      expect(context).not.toHaveProperty('mapping');
    }
    expect(activityRecords('release.assets.added').map((record) => JSON.parse(record.context_json))).toEqual([
      { releaseId: release.id, affectedCount: 1 },
      { releaseId: release.id, affectedCount: 1 },
    ]);
    expect(JSON.parse(activityRecords('release.assets.removed')[0].context_json)).toEqual({ releaseId: release.id, affectedCount: 1 });
    expect(JSON.parse(activityRecords('release.asset_role.changed')[0].context_json)).toEqual({
      releaseId: release.id,
      role: 'primary',
      affectedCount: 1,
    });
  });


  it('logs direct candidate membership changes exactly once after commit', async () => {
    const release = releases.create(projectId, validInput());
    const asset = assetRepo.upsert(projectId, 'candidate.txt', sampleAsset(projectId, { relativePath: 'candidate.txt' }));

    await service.addCandidateAsset(release.id, asset.id);
    await expect(service.addCandidateAsset(release.id, asset.id)).rejects.toThrow(ReleaseValidationError);
    expect(activityRecords('release.assets.added')).toHaveLength(1);

    await service.removeSelectedAsset(release.id, asset.id);
    await expect(service.removeSelectedAsset(release.id, asset.id)).rejects.toThrow(ReleaseValidationError);
    expect(activityRecords('release.assets.removed')).toHaveLength(1);
  });

  it('publishes and deletes with one event each, telling how many assets there were', async () => {
    const release = releases.create(projectId, validInput());
    const asset = assetRepo.upsert(projectId, 'counted.txt', sampleAsset(projectId, { relativePath: 'counted.txt' }));
    releases.addAsset(release.id, asset.id);

    expect((await service.publishRelease(release.id, '2025-06-15')).release).toMatchObject({ id: release.id, published_date: '2025-06-15' });
    await service.deleteRelease(release.id);
    expect(releases.findById(release.id)).toBeUndefined();
    for (const event of ['release.published', 'release.deleted']) {
      expect(activityRecords(event).map((record) => JSON.parse(record.context_json))).toEqual([{ releaseId: release.id, assetCount: 1 }]);
    }
  });

  it('does not emit publish or delete success events when their mutations fail', async () => {
    const publishable = releases.create(projectId, validInput());
    db.exec(`CREATE TRIGGER fail_activity_publish
      BEFORE UPDATE OF published_date ON releases
      WHEN NEW.id = ${publishable.id}
      BEGIN SELECT RAISE(ABORT, 'publish unavailable'); END;`);

    await expect(service.publishRelease(publishable.id, '2025-06-15')).rejects.toMatchObject({ disposition: 'not_performed', cause: expect.objectContaining({ message: expect.stringContaining('publish unavailable') }) });
    expect(activityRecords('release.published')).toHaveLength(0);

    const deletable = releases.create(projectId, validInput());
    db.exec(`CREATE TRIGGER fail_activity_delete
      BEFORE DELETE ON releases
      WHEN OLD.id = ${deletable.id}
      BEGIN SELECT RAISE(ABORT, 'delete unavailable'); END;`);

    await expect(service.deleteRelease(deletable.id)).rejects.toMatchObject({ disposition: 'not_performed', cause: expect.objectContaining({ message: expect.stringContaining('delete unavailable') }) });
    expect(activityRecords('release.deleted')).toHaveLength(0);
  });

  it('does not emit success for failures and isolates logger failures', async () => {
    const failingLogger = { info: vi.fn(() => { throw new Error('log persistence unavailable'); }) };
    const isolatedService = releaseServiceOf(db, { applicationLogger: failingLogger });

    await expect(isolatedService.updateRelease(99999, validInput())).rejects.toThrow(ReleaseNotFoundError);
    expect(failingLogger.info).not.toHaveBeenCalled();

    const publishable = releases.create(projectId, validInput());
    expect((await isolatedService.publishRelease(publishable.id, '2025-06-15')).release).toMatchObject({ id: publishable.id });
    const deletable = releases.create(projectId, validInput());
    expect(await isolatedService.deleteRelease(deletable.id)).toMatchObject({ id: deletable.id });
    expect(failingLogger.info).toHaveBeenCalledTimes(2);
  });
});

describe('scheduleRelease', () => {
  let tmpDir;
  let db;
  let projectRepo;
  let assetRepo;
  let socialPrepRepo;
  let logger;
  let service;
  let releases;
  let projectId;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-release-schedule-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    projectRepo = createProjectRepository(db);
    assetRepo = createAssetRepository(db);
    socialPrepRepo = socialPrepRecords(db);
    logger = { info: vi.fn() };
    service = releaseServiceOf(db, {
      applicationLogger: logger,
    });
    projectId = projectRepo.create(sampleProject({ title: 'Schedule Project' })).id;
    releases = releaseRecords(db);
    releases.savePreparation({ platforms: ['x', 'bluesky'] });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function createRelease(overrides = {}) {
    const release = releases.create(projectId, validInput(overrides));
    logger.info.mockClear();
    return release;
  }

  function backdate(releaseId) {
    db.prepare("UPDATE releases SET updated_at = '2000-01-01 00:00:00' WHERE id = ?").run(releaseId);
  }

  function schedule(id, plannedDate, expectedPlannedDate = null, expectedPlannedTime = null, extra = {}) {
    return service.scheduleRelease(id, { plannedDate, expectedPlannedDate, expectedPlannedTime, ...extra });
  }

  function updatedActivityCount() {
    return logger.info.mock.calls.filter(([entry]) => entry.event === 'release.updated').length;
  }

  function snapshotAll(releaseId) {
    const release = db.prepare('SELECT * FROM releases WHERE id = ?').get(releaseId);
    const { planned_date: _date, planned_time: _time, updated_at: _updated, ...rest } = release;
    return {
      release: rest,
      project: db.prepare('SELECT * FROM projects WHERE id = ?').get(release.project_id),
      assets: db.prepare('SELECT * FROM release_assets WHERE release_id = ? ORDER BY asset_id').all(releaseId),
      platforms: db.prepare('SELECT * FROM release_social_platforms WHERE release_id = ? ORDER BY platform').all(releaseId),
      sessions: db.prepare('SELECT * FROM social_prep_sessions WHERE release_id = ? ORDER BY id').all(releaseId),
    };
  }

  it('schedules an undated release date-only and returns both schedule pairs', async () => {
    const release = createRelease();
    backdate(release.id);

    const result = await schedule(release.id, '2026-10-13');

    expect(result.changed).toBe(true);
    expect(result.previousSchedule).toEqual({ plannedDate: null, plannedTime: null });
    expect(result.schedule).toEqual({ plannedDate: '2026-10-13', plannedTime: null });
    const row = db.prepare('SELECT planned_date, planned_time, updated_at FROM releases WHERE id = ?').get(release.id);
    expect(row.planned_date).toBe('2026-10-13');
    expect(row.planned_time).toBeNull();
    expect(row.updated_at).not.toBe('2000-01-01 00:00:00');
  });

  it('undoes back to an undated schedule', async () => {
    const release = createRelease();
    await schedule(release.id, '2026-10-13');

    const result = await schedule(release.id, null, '2026-10-13', null);

    expect(result.previousSchedule).toEqual({ plannedDate: '2026-10-13', plannedTime: null });
    expect(result.schedule).toEqual({ plannedDate: null, plannedTime: null });
    expect((await service.findRelease(release.id)).planned_date).toBeNull();
  });

  it('accepts a blank target date as Undo', async () => {
    const release = createRelease({ plannedDate: '2026-10-13' });
    expect((await schedule(release.id, '  ', '2026-10-13', '')).schedule).toEqual({ plannedDate: null, plannedTime: null });
  });

  it('clears an existing planned time when rescheduling date-only', async () => {
    const release = createRelease({ plannedDate: '2026-10-13', plannedTime: '09:30' });

    const result = await schedule(release.id, '2026-10-20', '2026-10-13', '09:30');

    expect(result.previousSchedule).toEqual({ plannedDate: '2026-10-13', plannedTime: '09:30' });
    expect(result.schedule).toEqual({ plannedDate: '2026-10-20', plannedTime: null });
    expect(db.prepare('SELECT planned_time FROM releases WHERE id = ?').get(release.id).planned_time).toBeNull();
  });

  it('treats a blank stored planned time as date-only', async () => {
    const release = createRelease({ plannedDate: '2026-10-13' });
    db.prepare("UPDATE releases SET planned_time = '' WHERE id = ?").run(release.id);

    expect((await schedule(release.id, '2026-10-14', '2026-10-13', null)).changed).toBe(true);
  });

  it('requires every schedule field except plannedTime to be explicitly supplied', async () => {
    const release = createRelease();
    for (const field of ['plannedDate', 'expectedPlannedDate', 'expectedPlannedTime']) {
      const input = { plannedDate: '2026-10-13', expectedPlannedDate: null, expectedPlannedTime: null };
      delete input[field];
      await expect(service.scheduleRelease(release.id, input)).rejects.toThrow(expect.objectContaining({ name: 'ReleaseValidationError', errors: { [field]: expect.any(String) } }));
    }
    await expect(service.scheduleRelease(release.id, undefined)).rejects.toThrow(ReleaseValidationError);
    expect((await service.findRelease(release.id)).planned_date).toBeNull();
  });

  it.each([
    ['2026-02-30'],
    ['2026-13-01'],
    ['2026-1-01'],
    ['20261013'],
    ['not-a-date'],
    [20261013],
    [true],
    [{}],
    [['2026-10-13']],
  ])('rejects invalid target date %j', async (plannedDate) => {
    const release = createRelease();
    await expect(schedule(release.id, plannedDate)).rejects.toThrow(expect.objectContaining({ errors: { plannedDate: expect.any(String) } }));
  });

  it('accepts a real leap day and rejects a non-leap one', async () => {
    const release = createRelease();
    expect((await schedule(release.id, '2028-02-29')).schedule.plannedDate).toBe('2028-02-29');
    await expect(schedule(release.id, '2027-02-29', '2028-02-29')).rejects.toThrow(ReleaseValidationError);
  });

  it('rejects invalid expected values', async () => {
    const release = createRelease();
    await expect(schedule(release.id, '2026-10-13', '2026-02-31')).rejects.toThrow(expect.objectContaining({ errors: { expectedPlannedDate: expect.any(String) } }));
    await expect(schedule(release.id, '2026-10-13', null, '25:00')).rejects.toThrow(expect.objectContaining({ errors: { expectedPlannedTime: expect.any(String) } }));
    await expect(schedule(release.id, '2026-10-13', null, 930)).rejects.toThrow(expect.objectContaining({ errors: { expectedPlannedTime: expect.any(String) } }));
  });

  it('rejects a nonempty target time and accepts a blank or null one', async () => {
    const release = createRelease();
    await expect(schedule(release.id, '2026-10-13', null, null, { plannedTime: '10:00' })).rejects.toThrow(expect.objectContaining({ errors: { plannedTime: expect.any(String) } }));
    await expect(schedule(release.id, '2026-10-13', null, null, { plannedTime: 0 })).rejects.toThrow(ReleaseValidationError);
    expect((await service.findRelease(release.id)).planned_date).toBeNull();

    expect((await schedule(release.id, '2026-10-13', null, null, { plannedTime: '' })).changed).toBe(true);
    expect((await schedule(release.id, '2026-10-14', '2026-10-13', null, { plannedTime: null })).changed).toBe(true);
  });

  it('throws ReleaseNotFoundError for an unknown release', async () => {
    await expect(schedule(999999, '2026-10-13')).rejects.toThrow(ReleaseNotFoundError);
  });

  it('rejects releases of an archived project', async () => {
    const release = createRelease();
    archiveProjectRecord(db, projectId);
    await expect(schedule(release.id, '2026-10-13')).rejects.toThrow(ReleaseParentArchivedError);
  });

  it('rejects releases of a project with legacy archived status', async () => {
    const release = createRelease();
    db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?").run(projectId);
    await expect(schedule(release.id, '2026-10-13')).rejects.toThrow(ReleaseParentArchivedError);
    expect((await service.findRelease(release.id)).planned_date).toBeNull();
  });

  it('rejects an archived release', async () => {
    const release = createRelease();
    await service.archiveRelease(release.id);
    await expect(schedule(release.id, '2026-10-13')).rejects.toThrow(ReleaseArchivedError);
  });

  it('rejects an already-published release without changing it', async () => {
    const release = createRelease();
    await service.publishRelease(release.id, '2026-10-01');
    const before = db.prepare('SELECT * FROM releases WHERE id = ?').get(release.id);

    await expect(schedule(release.id, '2026-10-13')).rejects.toThrow(expect.objectContaining({ name: 'ReleaseValidationError', errors: { plannedDate: expect.any(String) } }));
    expect(db.prepare('SELECT * FROM releases WHERE id = ?').get(release.id)).toEqual(before);
  });

  it('rejects a stale expected date or time with the current schedule', async () => {
    const release = createRelease({ plannedDate: '2026-10-13', plannedTime: '09:30' });

    await expect(schedule(release.id, '2026-10-20', '2026-10-12', '09:30')).rejects.toThrow(expect.objectContaining({
        name: 'ReleaseScheduleConflictError',
        status: 409,
        currentSchedule: { plannedDate: '2026-10-13', plannedTime: '09:30' },
      }));
    await expect(schedule(release.id, '2026-10-20', '2026-10-13', null)).rejects.toThrow(expect.objectContaining({ name: 'ReleaseScheduleConflictError' }));
    expect((await service.findRelease(release.id)).planned_date).toBe('2026-10-13');
  });

  it('does not treat a matching target as a no-op when the expected schedule is stale', async () => {
    const release = createRelease({ plannedDate: '2026-10-13' });
    await expect(schedule(release.id, '2026-10-13', null, null)).rejects.toThrow(expect.objectContaining({ name: 'ReleaseScheduleConflictError' }));
  });

  it('refuses Undo after a full edit changed the schedule in between', async () => {
    const release = createRelease();
    await schedule(release.id, '2026-10-13');
    await service.updateRelease(release.id, validInput({ plannedDate: '2026-11-01', plannedTime: '18:00' }));

    await expect(schedule(release.id, null, '2026-10-13', null)).rejects.toThrow(expect.objectContaining({
        name: 'ReleaseScheduleConflictError',
        currentSchedule: { plannedDate: '2026-11-01', plannedTime: '18:00' },
      }));
    const row = await service.findRelease(release.id);
    expect([row.planned_date, row.planned_time]).toEqual(['2026-11-01', '18:00']);
  });

  describe('compare-and-update atomicity', () => {
    // Another writer commits after the schedule was read for the page and
    // before Core decides about the change.
    const interleave = (change) => change();

    it('does not overwrite a schedule changed after the service read', async () => {
      const release = createRelease();
      interleave(() => db.prepare("UPDATE releases SET planned_date = '2026-12-24', planned_time = '08:00' WHERE id = ?").run(release.id));

      await expect(schedule(release.id, '2026-10-13')).rejects.toThrow(expect.objectContaining({
          name: 'ReleaseScheduleConflictError',
          currentSchedule: { plannedDate: '2026-12-24', plannedTime: '08:00' },
        }));
      expect((await service.findRelease(release.id)).planned_date).toBe('2026-12-24');
      expect(updatedActivityCount()).toBe(0);
    });

    it('reports a publication that lands after the service read as a lifecycle rejection', async () => {
      const release = createRelease();
      interleave(() => db.prepare("UPDATE releases SET published_date = '2026-10-10' WHERE id = ?").run(release.id));
      await expect(schedule(release.id, '2026-10-13')).rejects.toThrow(ReleaseValidationError);
      expect((await service.findRelease(release.id)).planned_date).toBeNull();
    });

    it('reports an archive that lands after the service read', async () => {
      const release = createRelease();
      interleave(() => db.prepare("UPDATE releases SET archived_at = datetime('now') WHERE id = ?").run(release.id));
      await expect(schedule(release.id, '2026-10-13')).rejects.toThrow(ReleaseArchivedError);
    });

    it('reports a parent project archive that lands after the service read', async () => {
      const release = createRelease();
      interleave(() => db.prepare("UPDATE projects SET status = 'archived' WHERE id = ?").run(projectId));
      await expect(schedule(release.id, '2026-10-13')).rejects.toThrow(ReleaseParentArchivedError);
      expect((await service.findRelease(release.id)).planned_date).toBeNull();
    });

    it('reports a deletion that lands after the service read', async () => {
      const release = createRelease();
      interleave(() => db.prepare('DELETE FROM releases WHERE id = ?').run(release.id));
      await expect(schedule(release.id, '2026-10-13')).rejects.toThrow(ReleaseNotFoundError);
    });

  });

  it('preserves every unrelated release field and associated record', async () => {
    const release = createRelease({
      title: 'Keep Title',
      description: 'Keep description',
      notes: 'Keep notes',
      patreonUrl: 'https://example.com/post',
      platforms: ['x', 'bluesky'],
    });
    const first = assetRepo.upsert(projectId, 'a.txt', sampleAsset(projectId, { relativePath: 'a.txt', filename: 'a.txt' }));
    const second = assetRepo.upsert(projectId, 'b.txt', sampleAsset(projectId, { relativePath: 'b.txt', filename: 'b.txt' }));
    await service.selectAssets(release.id, [
      { assetId: second.id, role: 'primary', sortOrder: 0 },
      { assetId: first.id, role: 'preview', sortOrder: 1 },
    ]);
    socialPrepRepo.insertSession({ id: 'prep', releaseId: release.id, kind: 'initial', expiresAt: new Date('2030-01-01') });
    socialPrepRepo.reassignPlatformsToSession('prep', ['x']);
    const before = snapshotAll(release.id);

    await schedule(release.id, '2026-10-13');
    await schedule(release.id, null, '2026-10-13', null);

    expect(snapshotAll(release.id)).toEqual(before);
    expect(before.release).toMatchObject({ title: 'Keep Title', notes: 'Keep notes', patreon_url: 'https://example.com/post' });
    expect(before.assets).toHaveLength(2);
    expect(before.platforms.filter((row) => row.is_selected)).toHaveLength(2);
    expect(before.sessions).toHaveLength(1);
  });

  it('does not write or log a no-op schedule', async () => {
    const release = createRelease({ plannedDate: '2026-10-13' });
    backdate(release.id);
    const before = db.prepare('SELECT * FROM releases WHERE id = ?').get(release.id);

    const result = await schedule(release.id, '2026-10-13', '2026-10-13', null);

    expect(result).toMatchObject({
      changed: false,
      previousSchedule: { plannedDate: '2026-10-13', plannedTime: null },
      schedule: { plannedDate: '2026-10-13', plannedTime: null },
    });
    expect(db.prepare('SELECT * FROM releases WHERE id = ?').get(release.id)).toEqual(before);
    expect(logger.info).not.toHaveBeenCalled();

    const undated = createRelease();
    expect((await schedule(undated.id, null, null, null)).changed).toBe(false);
  });

  it('logs release.updated once after a changed schedule is committed', async () => {
    const release = createRelease();

    await schedule(release.id, '2026-10-13');

    expect(logger.info).toHaveBeenCalledTimes(1);
    expect(logger.info.mock.calls[0][0]).toMatchObject({
      event: 'release.updated', kind: 'activity', projectId, context: { releaseId: release.id },
    });
  });

  it('keeps the committed schedule when logging fails', async () => {
    const release = createRelease();
    logger.info.mockImplementation(() => { throw new Error('log down'); });

    expect((await schedule(release.id, '2026-10-13')).changed).toBe(true);
    expect((await service.findRelease(release.id)).planned_date).toBe('2026-10-13');
  });
});

// ─── Manage Assets bounded SQL pagination — Package B service integration ──
//
// Expected IDs and counts are computed independently in JavaScript from the
// rows each test creates (filenames are unique, zero-padded ASCII so the
// canonical filename-then-ID order is plain string order), never from the
// Package A repository APIs under test.

describe('Manage Assets bounded SQL integration (Package B)', () => {
  let tmpDir;
  let dbPath;
  let db;
  let service;
  let releases;
  let projectRepo;
  let assetRepo;
  let categoryRepo;
  let projectId;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-release-pkgb-'));
    dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);
    service = releaseServiceOf(db);
    projectRepo = createProjectRepository(db);
    assetRepo = createAssetRepository(db);
    categoryRepo = createAssetCategoryRepository(db);
    projectId = projectRepo.create(sampleProject({ title: 'Package B Project' })).id;
    releases = releaseRecords(db);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function addAssets(count, {
    prefix = 'asset', extension = 'txt', categoryId = null, project = projectId, start = 0,
  } = {}) {
    const rows = [];
    db.transaction(() => {
      for (let i = start; i < start + count; i++) {
        const filename = `${prefix}-${String(i).padStart(5, '0')}.${extension}`;
        const data = sampleAsset(project, { relativePath: filename, filename, extension });
        data.categoryId = categoryId;
        rows.push(assetRepo.upsert(project, filename, data));
      }
    })();
    return rows;
  }

  function addCategory(displayName, directorySlug, project = projectId) {
    return categoryRepo.addProjectCategory({
      projectId: project, displayName, directorySlug, displayOrder: 0, enabled: true,
    });
  }

  function markMissing(ids) {
    const stmt = db.prepare("UPDATE assets SET is_present = 0, missing_since = '2025-02-01T00:00:00Z' WHERE id = ?");
    for (const id of ids) stmt.run(id);
  }

  // Persist membership directly (it may include missing assets, which Save
  // would refuse to newly select). entries: [{ id, role, sortOrder }].
  function persistMembership(releaseId, entries) {
    db.prepare('DELETE FROM release_assets WHERE release_id = ?').run(releaseId);
    const insert = db.prepare('INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?, ?, ?, ?)');
    for (const entry of entries) insert.run(releaseId, entry.id, entry.role ?? 'attachment', entry.sortOrder);
  }

  function byFilename(rows) {
    return [...rows].sort((a, b) => (a.filename < b.filename ? -1 : a.filename > b.filename ? 1 : a.id - b.id));
  }

  function ids(rows) {
    return rows.map((row) => row.id);
  }

  /**
   * Patch db.prepare (BEFORE the measured service is created, so repository
   * statements prepared at construction are included) to record every
   * execution: SQL, bound args, rows returned, whether rows carried asset
   * metadata, and whether the connection was inside a transaction.
   */
  function instrumentStatements(targetDb, { onExecute = null } = {}) {
    const log = [];
    const original = targetDb.prepare;
    targetDb.prepare = function prepare(sql) {
      const stmt = original.call(this, sql);
      const text = sql.replace(/\s+/g, ' ').trim();
      for (const method of ['all', 'get', 'run', 'iterate']) {
        const fn = stmt[method];
        stmt[method] = function execute(...args) {
          const entry = { sql: text, method, args, inTransaction: targetDb.inTransaction };
          onExecute?.(entry, 'before');
          const result = fn.apply(this, args);
          const rows = method === 'all' ? result : (method === 'get' && result ? [result] : []);
          entry.rows = rows.length;
          entry.metadataRows = rows.filter((row) => row && typeof row === 'object' && 'filename' in row).length;
          log.push(entry);
          onExecute?.(entry, 'after');
          return result;
        };
      }
      return stmt;
    };
    return { log, restore: () => { targetDb.prepare = original; } };
  }

  // Records one asset-management read delivers, by kind (persistence/browsing.rs).
  const RECORDS = Object.freeze({ asset: 6, member: 18, aggregate: 19, described: 20 });
  // Everything a page model took from the catalogue: one read, so one snapshot.
  async function managedRead(fn) {
    const { result, reads } = await observeCatalogueReads(fn);
    expect(reads.map(({ type, read }) => [type, read])).toEqual([['catalogue_release', 'assets']]);
    const delivered = Object.fromEntries(Object.entries(RECORDS).map(([name, kind]) => [name, reads[0].kinds[kind] ?? 0]));
    return { result, delivered };
  }

  function buildScaleFixture(assetCount, project = projectId) {
    const category = addCategory('Scale', 'scale', project);
    const assets = addAssets(assetCount, { categoryId: category.id, project });
    const release = releases.create(project, validInput({ title: `Scale ${assetCount}` }));
    // 40 saved members spread across the project, stored order reversed
    // relative to filename so saved order and browse order differ.
    const step = Math.floor(assetCount / 40);
    const members = Array.from({ length: 40 }, (_, i) => assets[i * step]);
    persistMembership(release.id, members.map((asset, index) => ({
      id: asset.id,
      role: index === 0 ? 'primary' : index === 1 ? 'preview' : 'attachment',
      sortOrder: members.length - 1 - index,
    })));
    // Two saved members and three non-members go missing.
    const missingSaved = [members[3], members[7]];
    const missingNonMembers = [assets[1], assets[2], assets[3]];
    markMissing([...missingSaved, ...missingNonMembers].map((asset) => asset.id));
    return { category, assets, release, members, missingSaved, missingNonMembers };
  }

  describe('real integration at scale', () => {
    const SCALES = [250, 2000, 10000];

    // Build one deterministic scale fixture in `project`, measure a single
    // Manage Assets page read with a freshly constructed (instrumented)
    // service, verify the page and its statement shape, and return this
    // scale's statement counts. Returns a fresh value per call; nothing is
    // shared between tests.
    async function measureScale(assetCount, project = projectId) {
      const fixture = buildScaleFixture(assetCount, project);
      const missingIds = new Set([...fixture.missingSaved, ...fixture.missingNonMembers].map((a) => a.id));
      const memberIds = new Set(fixture.members.map((a) => a.id));

      const { result: page, delivered } = await managedRead(async () => await service.getReleaseAssetManagementPage(
        fixture.release.id, { selection: 'all', page: '3', pageSize: '25' },
      ));

      // Independent expectation: present assets plus saved-missing ones,
      // filename order, page 3 of 25.
      const eligible = byFilename(fixture.assets.filter((a) => !missingIds.has(a.id) || memberIds.has(a.id)));
      expect(page.assetTotal).toBe(assetCount - 3);
      expect(eligible).toHaveLength(assetCount - 3);
      expect(ids(page.assetPage)).toEqual(ids(eligible.slice(50, 75)));
      expect(page.assetPageNumber).toBe(3);
      expect(page.assetPageSize).toBe(25);
      expect(page.assetPageCount).toBe(Math.ceil((assetCount - 3) / 25));
      expect(page.candidateTotal).toBe(assetCount - 3 - 40);
      expect(page.eligibleAssetCount).toBe(assetCount - 5);
      expect(page.eligibleCandidateCount).toBe(assetCount - 5 - 38);
      expect(page.categoryNavigation).toEqual({
        totalCount: assetCount, uncategorizedCount: 0, byCategoryId: { [fixture.category.id]: assetCount },
      });

      // Complete saved membership independently of the page.
      const expectedSaved = [...fixture.members].reverse();
      expect(page.releaseAssets.map((m) => m.asset_id)).toEqual(ids(expectedSaved));
      expect(page.releaseAssets[page.releaseAssets.length - 1].role).toBe('primary');
      expect(page.releaseAssets[page.releaseAssets.length - 2].role).toBe('preview');

      // One page, the lightweight membership and one row per category: nothing
      // that grows with the project.
      expect(delivered).toEqual({
        asset: 25, member: 40, aggregate: 1, described: 0,
      });
      return delivered;
    }

    for (const assetCount of SCALES) {
      it(`reads one bounded page for pageSize=25 with ${assetCount} assets and no whole-project read`, async () => {
        await measureScale(assetCount);
      }, 120000);
    }

    it('delivers the same records across 250, 2,000 and 10,000 assets', async () => {
      const results = [];
      for (const [index, assetCount] of SCALES.entries()) {
        const project = index === 0 ? projectId : projectRepo.create(sampleProject({ title: `Scale ${assetCount} Project` })).id;
        results.push(await measureScale(assetCount, project));
      }
      expect(new Set(results.map((delivered) => JSON.stringify(delivered))).size).toBe(1);
    }, 120000);

    it('writes nothing and leaves this connection usable when the read fails', async () => {
      const fixture = buildScaleFixture(250);
      const changesBefore = db.prepare('SELECT total_changes() AS c').get().c;
      const failure = Object.assign(new Error('simulated read failure'), { status: 503 });
      const failing = releaseServiceOf(db, { catalogueReads: { releases: { managedAssets: async () => { throw failure; } } } });
      await expect(failing.getReleaseAssetManagementPage(fixture.release.id, { selection: 'all' })).rejects.toBe(failure);
      expect(db.inTransaction).toBe(false);
      expect(db.prepare('SELECT total_changes() AS c').get().c).toBe(changesBefore);
      expect((await service.getReleaseAssetManagementPage(fixture.release.id, { selection: 'all' })).assetTotal).toBe(247);
    });

    it('leaves no open transaction after category validation errors', async () => {
      const release = releases.create(projectId, validInput());
      await expect((async () => await service.getReleaseAssetManagementPage(release.id, { category: 'abc' }))())
        .rejects.toThrow(AssetCategoryValidationError);
      expect(db.inTransaction).toBe(false);
      await expect((async () => await service.getReleaseAssetManagementPage(release.id, { category: '999999' }))())
        .rejects.toThrow(AssetCategoryNotFoundError);
      expect(db.inTransaction).toBe(false);
    });
  });

  describe('page size, page and filter normalization', () => {
    let assets;
    let release;

    beforeEach(() => {
      assets = byFilename(addAssets(237));
      release = releases.create(projectId, validInput());
    });

    it('defaults to 25 and honours every supported numeric size', async () => {
      const def = await service.getReleaseAssetManagementPage(release.id, { selection: 'all' });
      expect(def.assetPageSize).toBe(25);
      expect(ids(def.assetPage)).toEqual(ids(assets.slice(0, 25)));
      for (const size of [10, 25, 50, 100, 150, 200]) {
        const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize: String(size) });
        expect(page.assetPageSize).toBe(size);
        expect(page.assetPageCount).toBe(Math.ceil(237 / size));
        expect(ids(page.assetPage)).toEqual(ids(assets.slice(0, size)));
      }
    });

    it('returns every filtered row for explicit View All without a cap', async () => {
      const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize: 'all', page: '4' });
      expect(page.assetPageSize).toBe('all');
      expect(page.assetPageNumber).toBe(1);
      expect(page.assetPageCount).toBe(1);
      expect(ids(page.assetPage)).toEqual(ids(assets));
    });

    it.each([
      ['unsupported 7', '7'],
      ['unsupported 15', '15'],
      ['repeated sizes', ['10', '50']],
      ['single-element array', ['50']],
      ['differently-cased All', 'ALL'],
      ['leading zero', '025'],
      ['empty', ''],
    ])('falls back to 25 for %s (never View All or a custom size)', async (_label, pageSize) => {
      const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize, page: '2' });
      expect(page.assetPageSize).toBe(25);
      expect(page.assetPageNumber).toBe(2);
      expect(ids(page.assetPage)).toEqual(ids(assets.slice(25, 50)));
    });

    it('serves first, middle and last pages and clamps beyond the end', async () => {
      const expectPage = async (raw, number, slice) => {
        const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize: '50', page: raw });
        expect(page.assetPageNumber).toBe(number);
        expect(page.assetPageCount).toBe(5);
        expect(ids(page.assetPage)).toEqual(ids(slice));
      };
      await expectPage('1', 1, assets.slice(0, 50));
      await expectPage('3', 3, assets.slice(100, 150));
      await expectPage('5', 5, assets.slice(200, 237));
      await expectPage('6', 5, assets.slice(200, 237));
      await expectPage('99999999999999999999', 5, assets.slice(200, 237));
    });

    it('preserves the service page normalization before calling the repository', async () => {
      const pageOf = async (raw) => (await service.getReleaseAssetManagementPage(release.id, { selection: 'all', page: raw })).assetPageNumber;
      // Service-level coercion: a single-element array is its string value.
      expect(await pageOf(['3'])).toBe(3);
      for (const malformed of [['3', '3'], '1e2', '2.5', '-1', '0', '', '+2', 'abc', `9${'9'.repeat(400)}`]) {
        expect(await pageOf(malformed)).toBe(1);
      }
    });

    it('returns a valid empty model for an empty filtered result', async () => {
      const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', search: 'no-such-file', page: '3' });
      expect(page.assetPage).toEqual([]);
      expect(page.assetTotal).toBe(0);
      expect(page.candidateTotal).toBe(0);
      expect(page.assetPageNumber).toBe(1);
      expect(page.assetPageCount).toBe(1);
      expect(page.assetPresentation.assets).toEqual([]);
    });
  });

  describe('filter semantics and counts', () => {
    it('applies Search/Category/Extension with the saved-missing bypass and missing non-member exclusion', async () => {
      const art = addCategory('Art', 'art');
      const artPng = addAssets(6, { prefix: 'art', extension: 'png', categoryId: art.id });
      const artTxt = addAssets(4, { prefix: 'art', extension: 'txt', categoryId: art.id, start: 100 });
      const loose = addAssets(5, { prefix: 'loose', extension: 'png' });
      const release = releases.create(projectId, validInput());
      // Saved: artPng[0] (primary), loose[0] (missing; matches nothing below),
      // artTxt[0] (preview). Missing non-member: artPng[5].
      persistMembership(release.id, [
        { id: artPng[0].id, role: 'primary', sortOrder: 0 },
        { id: loose[0].id, sortOrder: 1 },
        { id: artTxt[0].id, role: 'preview', sortOrder: 2 },
      ]);
      markMissing([loose[0].id, artPng[5].id]);

      const query = { selection: 'all', category: String(art.id), extension: 'PNG', search: '  ART-0000  ' };
      const page = await service.getReleaseAssetManagementPage(release.id, query);
      // Present art png whose filename contains "art-0000" → art-00000..art-00004 (00005 missing),
      // plus the saved missing loose[0] (bypass).
      const expected = byFilename([...artPng.slice(0, 5), loose[0]]);
      expect(ids(page.assetPage)).toEqual(ids(expected));
      expect(page.assetFilters).toEqual({ search: 'ART-0000', extension: 'png', selection: 'all' });
      expect(page.activeCategoryId).toBe(art.id);
      expect(page.assetTotal).toBe(6);
      expect(page.candidateTotal).toBe(4);
      expect(ids(page.assetPage)).not.toContain(artPng[5].id);

      const selected = await service.getReleaseAssetManagementPage(release.id, { ...query, selection: 'selected' });
      expect(ids(selected.assetPage)).toEqual(ids(byFilename([artPng[0], loose[0]])));
      expect(selected.candidateTotal).toBe(0);

      // Category navigation is project-wide and independent of filters.
      expect(page.categoryNavigation).toEqual({ totalCount: 15, uncategorizedCount: 5, byCategoryId: { [art.id]: 10 } });
      expect(page.eligibleAssetCount).toBe(13);
      expect(page.eligibleCandidateCount).toBe(11);
    });

    it('treats NULL category as Uncategorized in navigation and presentation', async () => {
      const art = addCategory('Art', 'art');
      addCategory('Empty', 'empty');
      const categorized = addAssets(2, { prefix: 'c', categoryId: art.id });
      const uncategorized = addAssets(3, { prefix: 'u' });
      const release = releases.create(projectId, validInput());
      const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all' });
      expect(page.categoryNavigation).toEqual({ totalCount: 5, uncategorizedCount: 3, byCategoryId: { [art.id]: 2 } });
      expect(page.categories.map((c) => c.display_name)).toEqual(['Art', 'Empty']);
      const labels = Object.fromEntries(page.assetPresentation.assets.map((a) => [a.id, a.categoryLabel]));
      for (const asset of uncategorized) expect(labels[asset.id]).toBe('Uncategorized');
      for (const asset of categorized) expect(labels[asset.id]).toBe('Art');
    });

    it('does not count unsaved draft membership: only persisted membership drives counts', async () => {
      const assets = byFilename(addAssets(30));
      const release = releases.create(projectId, validInput());
      persistMembership(release.id, [{ id: assets[29].id, sortOrder: 0 }]);
      const page = await service.getReleaseAssetManagementPage(release.id, { selectedAssetIds: [assets[0].id] });
      expect(ids(page.assetPage)).toEqual([assets[29].id]);
      expect(page.assetTotal).toBe(1);
    });

    it('rejects invalid Category syntax with 422 and unknown/foreign Category with 404', async () => {
      const foreignProject = projectRepo.create(sampleProject({ title: 'Foreign Project' }));
      const foreignCategory = addCategory('Foreign', 'foreign', foreignProject.id);
      const release = releases.create(projectId, validInput());
      for (const bad of ['abc', '1.5', '-2', '0']) {
        let error;
        try { await service.getReleaseAssetManagementPage(release.id, { category: bad }); } catch (err) { error = err; }
        expect(error).toBeInstanceOf(AssetCategoryValidationError);
        expect(error.status).toBe(422);
      }
      await expect((async () => await service.getReleaseAssetManagementPage(release.id, { category: String(foreignCategory.id) }))())
        .rejects.toThrow(AssetCategoryNotFoundError);
      await expect((async () => await service.getReleaseAssetManagementPage(release.id, { categoryId: '999999' }))())
        .rejects.toThrow(AssetCategoryNotFoundError);
      // Accepted coercion: surrounding whitespace.
      const own = addCategory('Own', 'own');
      expect((await service.getReleaseAssetManagementPage(release.id, { category: ` ${own.id} ` })).activeCategoryId).toBe(own.id);
    });

    it('isolates releases and projects', async () => {
      const foreignProject = projectRepo.create(sampleProject({ title: 'Other Project' }));
      const own = addAssets(3, { prefix: 'own' });
      const foreign = addAssets(4, { prefix: 'foreign', project: foreignProject.id });
      const release = releases.create(projectId, validInput());
      const otherRelease = releases.create(projectId, validInput({ title: 'Other release' }));
      const foreignRelease = releases.create(foreignProject.id, validInput({ title: 'Foreign release' }));
      persistMembership(otherRelease.id, [{ id: own[0].id, sortOrder: 0 }]);
      persistMembership(foreignRelease.id, [{ id: foreign[0].id, sortOrder: 0 }]);
      // A junction row pointing at a foreign-project asset is never shown.
      persistMembership(release.id, [{ id: own[1].id, sortOrder: 0 }, { id: foreign[1].id, sortOrder: 1 }]);

      const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all' });
      expect(ids(page.assetPage)).toEqual(ids(byFilename(own)));
      expect(page.releaseAssets.map((m) => m.asset_id)).toEqual([own[1].id]);
      expect(page.categoryNavigation.totalCount).toBe(3);
      expect(page.candidateTotal).toBe(2);
      await expect((async () => await service.getReleaseAssetManagementPage(999999, {}))()).rejects.toThrow(ReleaseNotFoundError);
    });
  });

  describe('saved membership and presentation', () => {
    it('keeps the complete saved base (off-page, missing, roles, order) while rendering only the page', async () => {
      const assets = byFilename(addAssets(120));
      const release = releases.create(projectId, validInput());
      const saved = [assets[100], assets[5], assets[60], assets[110]];
      persistMembership(release.id, [
        { id: saved[0].id, role: 'primary', sortOrder: 0 },
        { id: saved[1].id, role: 'preview', sortOrder: 1 },
        { id: saved[2].id, sortOrder: 2 },
        { id: saved[3].id, sortOrder: 3 },
      ]);
      markMissing([saved[3].id]);

      const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize: '10' });
      expect(page.releaseAssets).toEqual([
        { asset_id: saved[0].id, role: 'primary', sort_order: 0, is_present: 1 },
        { asset_id: saved[1].id, role: 'preview', sort_order: 1, is_present: 1 },
        { asset_id: saved[2].id, role: 'attachment', sort_order: 2, is_present: 1 },
        { asset_id: saved[3].id, role: 'attachment', sort_order: 3, is_present: 0 },
      ]);
      expect(ids(page.assetPage)).toEqual(ids(assets.slice(0, 10)));
      const card = page.assetPresentation.assets.find((a) => a.id === saved[1].id);
      expect(card.releaseContext).toEqual({ selected: true, role: 'preview', sortOrder: 1 });
      expect(page.assetPresentation.selected.map((a) => a.id)).toEqual([saved[1].id]);
      expect(page.candidates.map((a) => a.id)).not.toContain(saved[1].id);
      expect(page.candidates).toHaveLength(9);
    });

    it('presents editable page cards identically to an independent full-read presentation', async () => {
      const category = addCategory('Images', 'images');
      const assets = byFilename([
        ...addAssets(20, { prefix: 'img', extension: 'png', categoryId: category.id }),
        ...addAssets(8, { prefix: 'doc', extension: 'txt' }),
      ]);
      db.prepare('UPDATE assets SET source_animated = 1, source_generation = 3 WHERE id = ?').run(assets[2].id);
      const release = releases.create(projectId, validInput());
      persistMembership(release.id, [
        { id: assets[4].id, role: 'primary', sortOrder: 0 },
        { id: assets[1].id, role: 'preview', sortOrder: 1 },
      ]);
      markMissing([assets[1].id]);

      const page = await service.getReleaseAssetManagementPage(release.id, { selection: 'all', pageSize: '10', page: '1' }, '12h');

      const settings = createProjectImageSettingsService({ settings: createAppMetaRepository(db) });
      const fingerprint = settings.getPresentationPolicy?.() ?? projectImagePresentationPolicy(settings.getPolicy());
      const full = assetRepo.findByProjectId(projectId, { sortBy: 'filename', order: 'asc' });
      const savedRows = releaseRecords(db).listReleaseAssets(release.id);
      const savedIds = new Set(savedRows.map((r) => r.asset_id));
      const oldPage = full.filter((a) => a.is_present === 1 || savedIds.has(a.id)).slice(0, 10);
      const expected = buildReleaseAssetPagePresentation({
        policyFingerprint: fingerprint,
        selectedAssets: savedRows,
        assets: oldPage,
        candidateAssets: oldPage.filter((a) => !savedIds.has(a.id)),
        categories: categoryRepo.listProjectCategories(projectId),
        clockFormat: '12h',
      });
      expect(page.assetPresentation.assets).toEqual(expected.assets);
      expect(page.assetPresentation.candidates).toEqual(expected.candidates);
    });

    it.each([
      ['published release', (release) => db.prepare("UPDATE releases SET published_date = '2026-01-01' WHERE id = ?").run(release.id)],
      ['archived release', (release) => db.prepare("UPDATE releases SET archived_at = '2026-01-01T00:00:00Z' WHERE id = ?").run(release.id)],
      ['archived parent project', () => db.prepare("UPDATE projects SET archived_at = '2026-01-01T00:00:00Z' WHERE id = ?").run(projectId)],
    ])('read-only %s displays the complete saved selection with metadata in stored order', async (_label, makeReadOnly) => {
      const assets = byFilename(addAssets(80));
      const release = releases.create(projectId, validInput());
      const saved = Array.from({ length: 60 }, (_, i) => assets[79 - i]);
      persistMembership(release.id, saved.map((asset, index) => ({
        id: asset.id, role: index === 0 ? 'primary' : index === 1 ? 'preview' : 'attachment', sortOrder: index,
      })));
      markMissing([saved[30].id]);
      makeReadOnly(release);

      const page = await service.getReleaseAssetManagementPage(release.id, { pageSize: '10' });
      expect(page.readOnly).toBe(true);
      expect(page.releaseAssets.map((r) => r.asset_id)).toEqual(ids(saved));
      expect(page.assetPresentation.selected.map((a) => a.id)).toEqual(ids(saved));
      expect(page.assetPresentation.selected.map((a) => a.filename)).toEqual(saved.map((a) => a.filename));
      expect(page.assetPresentation.selected[0].releaseContext).toEqual({ selected: true, role: 'primary', sortOrder: 0 });
      expect(page.assetPresentation.selected[1].releaseContext).toEqual({ selected: true, role: 'preview', sortOrder: 1 });
      expect(page.assetPresentation.selected[30].presence_state).toBe('missing');
    });
  });

  describe('read-only query contract (B-F1)', () => {
    const READ_ONLY_STATES = [
      ['published release', (release) => db.prepare("UPDATE releases SET published_date = '2026-01-01' WHERE id = ?").run(release.id)],
      ['archived release', (release) => db.prepare("UPDATE releases SET archived_at = '2026-01-01T00:00:00Z' WHERE id = ?").run(release.id)],
      ['archived parent project', () => db.prepare("UPDATE projects SET archived_at = '2026-01-01T00:00:00Z' WHERE id = ?").run(projectId)],
    ];
    const EXPECTED_SIZE = { 10: 10, 25: 25, 200: 200, all: 'all', 7: 25, 15: 25 };

    // 3,000 assets (1,500 categorized PNG + 1,500 uncategorized TXT) and 120
    // saved members spread across the project, stored in an order that is
    // neither filename nor ID order. The saved IDs are known independently.
    function buildReadOnlyFixture() {
      const category = addCategory('Scale', 'scale');
      const pngs = addAssets(1500, { prefix: 'img', extension: 'png', categoryId: category.id });
      const txts = addAssets(1500, { prefix: 'doc', extension: 'txt' });
      const assets = byFilename([...pngs, ...txts]);
      const release = releases.create(projectId, validInput({ title: 'Read-only scale' }));
      const picked = Array.from({ length: 120 }, (_, i) => assets[i * 25]);
      const saved = picked.map((_, i) => (i % 2 === 0 ? picked[i / 2] : picked[119 - (i - 1) / 2]));
      persistMembership(release.id, saved.map((asset, index) => ({
        id: asset.id, role: index === 0 ? 'primary' : index === 1 ? 'preview' : 'attachment', sortOrder: index,
      })));
      db.prepare('UPDATE assets SET source_animated = 1, source_generation = 3 WHERE id = ?').run(saved[3].id);
      const missingSaved = saved[5];
      const missingNonMember = assets[1];
      markMissing([missingSaved.id, missingNonMember.id]);
      return { category, assets, release, saved, missingSaved, nonMember: assets[2] };
    }

    function queryCases(categoryId) {
      return [
        { pageSize: '10' },
        { pageSize: '25', selection: 'all' },
        { pageSize: '200', view: 'list' },
        { pageSize: 'all', selection: 'all' },
        { pageSize: 'all', view: 'grid' },
        { pageSize: '7' },
        { pageSize: '15', selection: 'all', page: '4' },
        { pageSize: '10', selection: 'all', search: 'img-0', extension: 'PNG', category: String(categoryId), view: 'list', page: '2' },
        { pageSize: 'all', selection: 'all', search: 'doc', extension: 'txt', view: 'grid' },
      ];
    }

    async function measure(fn) {
      const changesBefore = db.prepare('SELECT total_changes() AS c').get().c;
      const { result, delivered } = await managedRead(() => fn(service));
      const changesAfter = db.prepare('SELECT total_changes() AS c').get().c;
      return { result, delivered, changed: changesAfter - changesBefore };
    }

    function expectedSavedPresentation(releaseId) {
      // The approved saved-asset path, presented exactly as the read-only page
      // presents it: the pre-correction read-only display collection.
      const settings = createProjectImageSettingsService({ settings: createAppMetaRepository(db) });
      const fingerprint = settings.getPresentationPolicy?.() ?? projectImagePresentationPolicy(settings.getPolicy());
      return buildReleaseAssetPagePresentation({
        policyFingerprint: fingerprint,
        selectedAssets: releaseRecords(db).listReleaseAssets(releaseId),
        assets: [],
        candidateAssets: [],
        categories: categoryRepo.listProjectCategories(projectId),
        clockFormat: '24h',
      }).selected;
    }

    it.each(READ_ONLY_STATES)('%s renders the complete saved collection with zero editable page reads', async (_label, makeReadOnly) => {
      const f = buildReadOnlyFixture();
      makeReadOnly(f.release);
      const savedIds = f.saved.map((asset) => asset.id);
      const expectedSelected = expectedSavedPresentation(f.release.id);
      const membershipBefore = db.prepare('SELECT * FROM release_assets WHERE release_id = ? ORDER BY asset_id').all(f.release.id);

      for (const query of queryCases(f.category.id)) {
        const context = JSON.stringify(query);
        const { result: page, delivered, changed } = await measure(async (measured) => await measured.getReleaseAssetManagementPage(f.release.id, query, '24h'));

        expect(page.readOnly, context).toBe(true);
        // L. No database mutation.
        expect(changed, context).toBe(0);
        // I/J/K. One read: no editable page, and asset metadata only for
        // exactly the saved members.
        expect(delivered, context).toMatchObject({ asset: 0, member: savedIds.length, described: 0 });

        // D/E. Complete saved selection, exact IDs, stored order, no duplicates.
        const selected = page.assetPresentation.selected;
        expect(selected.map((asset) => asset.id), context).toEqual(savedIds);
        expect(new Set(selected.map((asset) => asset.id)).size).toBe(savedIds.length);
        expect(page.releaseAssets.map((row) => row.asset_id), context).toEqual(savedIds);
        expect(selected.map((asset) => asset.releaseContext.sortOrder)).toEqual(savedIds.map((_, index) => index));
        // G. Primary and Preview roles.
        expect(selected[0].releaseContext).toEqual({ selected: true, role: 'primary', sortOrder: 0 });
        expect(selected[1].releaseContext).toEqual({ selected: true, role: 'preview', sortOrder: 1 });
        expect(selected.slice(2).every((asset) => asset.releaseContext.role === 'attachment')).toBe(true);
        // F. Missing saved member stays in place.
        expect(selected.filter((asset) => asset.presence_state === 'missing').map((asset) => asset.id)).toEqual([f.missingSaved.id]);
        expect(selected[5].id).toBe(f.missingSaved.id);
        // H. Full saved metadata.
        expect(selected.map((asset) => asset.filename)).toEqual(f.saved.map((asset) => asset.filename));
        expect(selected.map((asset) => asset.extension)).toEqual(f.saved.map((asset) => asset.extension));
        // Generated/animated metadata reaches the presenter from the saved rows.
        expect(page.releaseAssets[3]).toMatchObject({ asset_id: f.saved[3].id, source_animated: 1, source_generation: 3 });
        expect(page.releaseAssets.every((row) => typeof row.filename === 'string' && row.relative_path)).toBe(true);
        for (const asset of selected) {
          expect(asset.categoryLabel).toBe(asset.extension === 'png' ? 'Scale' : 'Uncategorized');
        }
        expect(selected, context).toEqual(expectedSelected);

        // No editable page is exposed; size/selection stay normalized for URLs.
        expect(page.assetPage).toEqual([]);
        expect(page.candidates).toEqual([]);
        expect(page.assetPresentation.assets).toEqual([]);
        expect(page.assetPresentation.candidates).toEqual([]);
        expect(page.assetPageNumber).toBe(1);
        expect(page.assetPageCount).toBe(1);
        expect(page.assetPageSize, context).toBe(EXPECTED_SIZE[query.pageSize]);
        expect(page.candidatePageSize).toBe(EXPECTED_SIZE[query.pageSize]);
        expect(page.assetTotal).toBeNull();
        expect(page.candidateTotal).toBeNull();
        expect(page.assetFilters.selection).toBe(query.selection === 'all' ? 'all' : 'selected');
        // Category and eligibility aggregates are unchanged.
        expect(page.categoryNavigation).toEqual({ totalCount: 3000, uncategorizedCount: 1500, byCategoryId: { [f.category.id]: 1500 } });
        expect(page.eligibleAssetCount).toBe(2998);
        expect(page.eligibleCandidateCount).toBe(2998 - 119);
        expect(page.assetExtensions).toEqual(['png', 'txt']);
        expect(page.activeCategoryId).toBe(query.category ? f.category.id : null);
      }

      expect(db.prepare('SELECT * FROM release_assets WHERE release_id = ? ORDER BY asset_id').all(f.release.id))
        .toEqual(membershipBefore);
    });

    it.each(READ_ONLY_STATES)('%s keeps category validation (422 syntax, 404 foreign) without editable reads', async (_label, makeReadOnly) => {
      const release = releases.create(projectId, validInput());
      addAssets(5);
      const foreignProject = projectRepo.create(sampleProject({ title: 'Foreign RO Project' }));
      const foreignCategory = addCategory('Foreign', 'foreign', foreignProject.id);
      makeReadOnly(release);
      let error;
      try { await service.getReleaseAssetManagementPage(release.id, { category: 'abc' }); } catch (err) { error = err; }
      expect(error).toBeInstanceOf(AssetCategoryValidationError);
      expect(error.status).toBe(422);
      await expect((async () => await service.getReleaseAssetManagementPage(release.id, { category: String(foreignCategory.id) }))())
        .rejects.toThrow(AssetCategoryNotFoundError);
    });

    it('editable control: the same fixture still reads one bounded page of 25 and View All reads every eligible row', async () => {
      const f = buildReadOnlyFixture();
      const numeric = await measure(async (measured) => await measured.getReleaseAssetManagementPage(f.release.id, { selection: 'all', pageSize: '25', page: '3' }));
      expect(numeric.result.readOnly).toBe(false);
      expect(numeric.delivered).toMatchObject({ asset: 25, member: 120, described: 0 });
      expect(numeric.result.assetTotal).toBe(2999);
      expect(numeric.result.assetPageNumber).toBe(3);
      expect(numeric.result.assetPageCount).toBe(120);
      expect(numeric.result.candidateTotal).toBe(2999 - 120);
      expect(numeric.changed).toBe(0);

      const viewAll = await measure(async (measured) => await measured.getReleaseAssetManagementPage(f.release.id, { selection: 'all', pageSize: 'all' }));
      expect(viewAll.delivered.asset).toBe(2999);
      expect(viewAll.result.assetPage).toHaveLength(2999);
      expect(viewAll.result.assetPageSize).toBe('all');
    });

    // B-F4: a read-only page displays only the persisted saved collection, so
    // a rejected Save's submitted IDs are never hydrated there; persisted and
    // submitted membership stay distinct in the model.
    it.each(READ_ONLY_STATES)('%s rejected Save reads only the saved collection: no editable page, no submitted-ID hydration', async (_label, makeReadOnly) => {
      const f = buildReadOnlyFixture();
      makeReadOnly(f.release);
      const savedIds = f.saved.map((asset) => asset.id);
      const submitted = [
        { asset_id: f.saved[1].id, role: 'primary', sort_order: 0 },
        { asset_id: f.nonMember.id, role: 'attachment', sort_order: 1 },
      ];
      const { result: model, delivered, changed } = await measure(async (measured) => await measured.getReleaseAssetSaveErrorPage(
        f.release.id, { selection: 'all', pageSize: '25' }, submitted, '24h',
      ));
      expect(changed).toBe(0);
      expect(delivered).toMatchObject({ asset: 0, member: savedIds.length, described: 0 });
      expect(model.readOnly).toBe(true);

      // Persisted display: complete saved collection, stored order, roles,
      // missing member and metadata.
      const selected = model.assetPresentation.selected;
      expect(selected.map((asset) => asset.id)).toEqual(savedIds);
      expect(model.releaseAssets.map((row) => row.asset_id)).toEqual(savedIds);
      expect(selected[0].releaseContext).toEqual({ selected: true, role: 'primary', sortOrder: 0 });
      expect(selected[1].releaseContext).toEqual({ selected: true, role: 'preview', sortOrder: 1 });
      expect(selected.filter((asset) => asset.presence_state === 'missing').map((asset) => asset.id)).toEqual([f.missingSaved.id]);
      expect(selected.map((asset) => asset.filename)).toEqual(f.saved.map((asset) => asset.filename));
      expect(model.releaseAssets[3]).toMatchObject({ source_animated: 1, source_generation: 3 });

      // Submitted draft kept separate; the non-member gains no metadata.
      expect(model.submittedReleaseAssets).toEqual(submitted);
      expect(model.submittedAssetPresentation.selected.map((asset) => asset.filename))
        .toEqual([f.saved[1].filename, '']);
    });
  });

  describe('Save validation-error recovery', () => {
    function buildSaveFixture() {
      const assets = byFilename([
        ...addAssets(60, { prefix: 'a', extension: 'txt' }),
        ...addAssets(1, { prefix: 'z-hidden', extension: 'png' }),
      ]);
      const hidden = assets.find((a) => a.extension === 'png');
      const release = releases.create(projectId, validInput());
      const primary = assets[0];
      const preview = assets[1];
      const offPageRemoval = assets[40];
      persistMembership(release.id, [
        { id: primary.id, role: 'primary', sortOrder: 0 },
        { id: preview.id, role: 'preview', sortOrder: 1 },
        { id: hidden.id, sortOrder: 2 },
        { id: offPageRemoval.id, sortOrder: 3 },
      ]);
      const foreignProject = projectRepo.create(sampleProject({ title: 'Foreign Save Project' }));
      const [foreign] = addAssets(1, { prefix: 'foreign', project: foreignProject.id });
      return { assets, hidden, release, primary, preview, offPageRemoval, offPageAddition: assets[50], foreign };
    }

    it('retains the submitted selection with project-scoped batched metadata and no mutation', async () => {
      const f = buildSaveFixture();
      const rawQuery = { selection: 'all', extension: 'txt', pageSize: '10', page: '1' };
      // Submitted draft: keep Primary/Preview/hidden, add an off-page asset,
      // drop the off-page saved asset, and an invalid role triggers 422.
      const submitted = [
        { asset_id: f.preview.id, role: 'preview', sort_order: 0 },
        { asset_id: f.primary.id, role: 'primary', sort_order: 1 },
        { asset_id: f.hidden.id, role: 'attachment', sort_order: 2 },
        { asset_id: f.offPageAddition.id, role: 'attachment', sort_order: 3 },
        { asset_id: f.assets[2].id, role: 'bogus', sort_order: 4 },
        { asset_id: f.foreign.id, role: 'attachment', sort_order: 5 },
      ];
      const membershipBefore = db.prepare('SELECT * FROM release_assets WHERE release_id = ? ORDER BY asset_id').all(f.release.id);
      await expect(service.selectAssets(f.release.id, submitted.map((s) => ({
        assetId: s.asset_id, role: s.role, sortOrder: s.sort_order,
      })))).rejects.toThrow(ReleaseValidationError);

      const changesBefore = db.prepare('SELECT total_changes() AS c').get().c;
      const { result: model, delivered } = await managedRead(async () => await service.getReleaseAssetSaveErrorPage(f.release.id, rawQuery, submitted, '24h'));

      expect(db.prepare('SELECT total_changes() AS c').get().c).toBe(changesBefore);
      expect(db.prepare('SELECT * FROM release_assets WHERE release_id = ? ORDER BY asset_id').all(f.release.id))
        .toEqual(membershipBefore);

      // Submitted and persisted membership stay distinct.
      expect(model.submittedReleaseAssets).toEqual(submitted);
      expect(model.releaseAssets.map((m) => [m.asset_id, m.role, m.sort_order])).toEqual([
        [f.primary.id, 'primary', 0], [f.preview.id, 'preview', 1], [f.hidden.id, 'attachment', 2],
        [f.offPageRemoval.id, 'attachment', 3],
      ]);

      // Draft presentation: exact IDs, order and roles; off-page and hidden
      // submitted assets hydrated; the foreign ID gets no metadata.
      const selected = model.submittedAssetPresentation.selected;
      expect(selected.map((a) => a.id)).toEqual(submitted.map((s) => s.asset_id));
      expect(selected.map((a) => a.releaseContext.role)).toEqual(submitted.map((s) => s.role));
      expect(selected.map((a) => a.releaseContext.sortOrder)).toEqual(submitted.map((s) => s.sort_order));
      expect(selected[2].filename).toBe(f.hidden.filename);
      expect(selected[3].filename).toBe(f.offPageAddition.filename);
      expect(selected[5]).toMatchObject({ id: f.foreign.id, filename: '', project_id: null, relative_path: null });
      expect(selected.map((a) => a.id)).not.toContain(f.offPageRemoval.id);

      // Visible page is the bounded page with draft membership applied.
      expect(ids(model.assetPage)).toEqual(ids(f.assets.filter((a) => a.extension === 'txt').slice(0, 10)));
      const cards = Object.fromEntries(model.submittedAssetPresentation.assets.map((a) => [a.id, a.releaseContext]));
      expect(cards[f.primary.id]).toEqual({ selected: true, role: 'primary', sortOrder: 1 });
      expect(cards[f.assets[3].id].selected).toBe(false);

      // Only the submitted assets of this project the page does not hold.
      expect(delivered.described).toBe(2);
    });

    it('never lets a foreign submitted ID supply presentation metadata', async () => {
      const f = buildSaveFixture();
      const model = await service.getReleaseAssetSaveErrorPage(f.release.id, { selection: 'all' }, [
        { asset_id: f.foreign.id, role: 'primary', sort_order: 0 },
      ]);
      expect(model.submittedAssetPresentation.selected).toHaveLength(1);
      expect(model.submittedAssetPresentation.selected[0]).toMatchObject({
        id: f.foreign.id, filename: '', project_id: null, relative_path: null,
      });
      expect(model.submittedAssetPresentation.assets.map((a) => a.id)).not.toContain(f.foreign.id);
    });

    // C4b: recovery hydration has two layers — the project-scoped read and the
    // same-project filter on metadata sources. The second is proved on its own
    // by a read that describes the foreign asset too, which still supplies no
    // rendering metadata.
    it('C4b: a foreign submitted ID never hydrates filename, path, category or project into the recovery model, even if the lookup returns its row', async () => {
      const f = buildSaveFixture();
      const foreignProject = projectRepo.create(sampleProject({ title: 'Quokka Isolation Project' }));
      const foreignCategory = addCategory('Quokka Vault Category', 'quokka-vault', foreignProject.id);
      const [foreign] = addAssets(1, { prefix: 'quokka-secret', extension: 'png', project: foreignProject.id, categoryId: foreignCategory.id });
      const FOREIGN_STRINGS = [foreign.filename, foreign.relative_path, 'Quokka', 'quokka'];
      expect(foreign.filename).toContain('quokka-secret');
      const rawQuery = { selection: 'all', extension: 'txt', pageSize: '10', page: '1' };
      const submitted = [
        { asset_id: f.primary.id, role: 'primary', sort_order: 0 },
        { asset_id: f.offPageAddition.id, role: 'attachment', sort_order: 1 },
        { asset_id: foreign.id, role: 'preview', sort_order: 2 },
        { asset_id: f.hidden.id, role: 'attachment', sort_order: 3 },
      ];
      const membershipBefore = db.prepare('SELECT * FROM release_assets WHERE release_id = ? ORDER BY asset_id').all(f.release.id);

      // The foreign ID cannot persist as membership (membership-only Save).
      let refusal = null;
      try {
        await service.selectAssets(f.release.id, submitted.map((s) => ({ assetId: s.asset_id })), { membershipOnly: true });
      } catch (err) {
        refusal = err;
      }
      expect(refusal).toBeInstanceOf(ReleaseValidationError);
      expect(refusal.errors).toEqual({ assets: `Asset ${foreign.id} does not belong to the release's project.` });
      expect(db.prepare('SELECT * FROM release_assets WHERE release_id = ? ORDER BY asset_id').all(f.release.id))
        .toEqual(membershipBefore);

      // Every string reachable from the model, for a leak scan.
      const strings = (value, out = []) => {
        if (typeof value === 'string') out.push(value);
        else if (Array.isArray(value)) value.forEach((item) => strings(item, out));
        else if (value && typeof value === 'object') Object.values(value).forEach((item) => strings(item, out));
        return out;
      };
      const objects = (value, out = []) => {
        if (Array.isArray(value)) value.forEach((item) => objects(item, out));
        else if (value && typeof value === 'object') { out.push(value); Object.values(value).forEach((item) => objects(item, out)); }
        return out;
      };
      const expectIsolated = (model, label) => {
        const leaked = strings(model).filter((text) => FOREIGN_STRINGS.some((needle) => text.includes(needle)));
        expect(leaked, label).toEqual([]);
        expect(objects(model).filter((o) => o.project_id === foreignProject.id || o.category_id === foreignCategory.id), label).toEqual([]);
        // The foreign entry keeps only its submitted ID, role and order.
        const presentation = model.submittedAssetPresentation;
        const entry = presentation.selected.find((asset) => asset.id === foreign.id);
        expect(entry, label).toMatchObject({ id: foreign.id, filename: '', project_id: null, relative_path: null });
        expect(entry.releaseContext, label).toEqual({ selected: true, role: 'preview', sortOrder: 2 });
        expect([...presentation.assets, ...presentation.candidates].map((asset) => asset.id), label).not.toContain(foreign.id);
        expect(model.submittedReleaseAssets, label).toEqual(submitted);
        // Local recovery metadata stays intact: on-page, off-page and hidden.
        const byId = new Map(presentation.selected.map((asset) => [asset.id, asset]));
        expect(byId.get(f.primary.id).filename, label).toBe(f.primary.filename);
        expect(byId.get(f.offPageAddition.id).filename, label).toBe(f.offPageAddition.filename);
        expect(byId.get(f.hidden.id).filename, label).toBe(f.hidden.filename);
        expect(byId.get(f.hidden.id).relative_path, label).toBe(f.hidden.relative_path);
      };

      // 1. Real service, all layers.
      expectIsolated(await service.getReleaseAssetSaveErrorPage(f.release.id, rawQuery, submitted, '24h'), 'all layers');

      // 2. A read that described the foreign asset too, as one without its
      // project scope would.
      const reads = catalogueReadsOf(db);
      const unscopedReads = {
        ...reads,
        releases: {
          async managedAssets(...args) {
            const taken = await reads.releases.managedAssets(...args);
            const { id, project_id, category_id, relative_path, filename, extension, mime_type, is_present } = foreign;
            return {
              ...taken,
              described: [...taken.described, {
                id, project_id, category_id, relative_path, filename, extension, mime_type, is_present,
              }],
            };
          },
        },
      };
      const unscoped = await releaseServiceOf(db, { catalogueReads: unscopedReads })
        .getReleaseAssetSaveErrorPage(f.release.id, rawQuery, submitted, '24h');
      // The same-project filter still keeps it out of the model.
      expectIsolated(unscoped, 'unscoped lookup');
      expect(db.prepare('SELECT * FROM release_assets WHERE release_id = ? ORDER BY asset_id').all(f.release.id))
        .toEqual(membershipBefore);
    });
  });
});
