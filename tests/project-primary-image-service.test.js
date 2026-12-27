import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import {
  createProjectPrimaryImageRepository,
  PRIMARY_IMAGE_PROVENANCE,
} from '../src/data/project-primary-image-repository.js';
import {
  createProjectPrimaryImageService,
  PRIMARY_IMAGE_ERROR_CODES,
  ProjectPrimaryImageError,
} from '../src/services/project-primary-image-service.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';

describe('project primary-image service', () => {
  let tmpDir;
  let db;
  let projectRepository;
  let assetRepository;
  let primaryImageRepository;
  let service;
  let project;
  let otherProject;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-primary-image-service-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    projectRepository = createProjectRepository(db);
    assetRepository = createAssetRepository(db);
    primaryImageRepository = createProjectPrimaryImageRepository(db);
    service = createProjectPrimaryImageService({
      reads: catalogueReadsOf(db).projects,
      changes: catalogueChangesOf(db),
      db,
      projectRepository,
      assetRepository,
      projectPrimaryImageRepository: primaryImageRepository,
    });
    project = createProject('Service Project');
    otherProject = createProject('Other Service Project');
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function createProject(title) {
    return projectRepository.create({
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
    });
  }

  function createAsset(projectId, relativePath, extension = 'png', mimeType = 'image/png') {
    return assetRepository.upsert(projectId, relativePath, {
      filename: path.basename(relativePath),
      extension,
      mimeType,
      sizeBytes: 100,
      modifiedAt: '2026-08-02T12:00:00.000Z',
    });
  }

  async function expectCode(callback, code) {
    try {
      await callback();
      throw new Error(`Expected ${code} error.`);
    } catch (err) {
      expect(err).toBeInstanceOf(ProjectPrimaryImageError);
      expect(err.code).toBe(code);
      return err;
    }
  }

  it('accepts an eligible present PNG and returns it as the selected asset', async () => {
    const asset = createAsset(project.id, 'cover.png');

    expect(await service.setPrimaryImage(project.id, asset.id)).toEqual({
      project_id: project.id,
      asset_id: asset.id,
      provenance: PRIMARY_IMAGE_PROVENANCE.MANUAL,
    });
    expect(await service.getPrimaryImage(project.id)).toMatchObject({
      id: asset.id,
      project_id: project.id,
      is_present: 1,
      provenance: PRIMARY_IMAGE_PROVENANCE.MANUAL,
    });
  });

  it('exposes an existing automatic selection to current-image callers', async () => {
    const asset = createAsset(project.id, 'automatic.png');
    primaryImageRepository.setPrimaryImage(
      project.id,
      asset.id,
      PRIMARY_IMAGE_PROVENANCE.AUTOMATIC,
    );

    expect(await service.getPrimaryImage(project.id)).toMatchObject({
      id: asset.id,
      provenance: PRIMARY_IMAGE_PROVENANCE.AUTOMATIC,
    });
  });

  it.each([
    ['JPEG', 'jpg', 'image/jpeg'],
    ['JPEG with jpeg extension', 'jpeg', 'image/jpeg'],
    ['WebP', 'webp', 'image/webp'],
    ['GIF', 'gif', 'image/gif'],
  ])('accepts %s according to the shared preview classifier', async (_label, extension, mimeType) => {
    const asset = createAsset(project.id, `cover.${extension}`, extension, mimeType);

    await expect(service.setPrimaryImage(project.id, asset.id)).resolves.toBeDefined();
    expect((await service.getPrimaryImage(project.id)).id).toBe(asset.id);
  });

  it.each([
    ['unsupported extension', 'kra', 'application/x-krita'],
    ['unsupported MIME', 'bin', 'image/png'],
    ['extension/MIME mismatch', 'png', 'image/jpeg'],
  ])('rejects an asset with %s', async (_label, extension, mimeType) => {
    const asset = createAsset(project.id, `cover.${extension}`, extension, mimeType);

    await expectCode(
      () => service.setPrimaryImage(project.id, asset.id),
      PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED,
    );
    expect(primaryImageRepository.findByProjectId(project.id)).toBeUndefined();
  });

  it('accepts a present KRA only after the preview probe confirms merged quality', async () => {
    const asset = createAsset(project.id, 'cover.kra', 'kra', 'application/x-krita');
    const previewProbe = vi.fn().mockResolvedValue({ quality: 'merged', entryName: 'mergedimage.png' });
    const probedService = createProjectPrimaryImageService({
      reads: catalogueReadsOf(db).projects,
      changes: catalogueChangesOf(db),
      db,
      projectRepository,
      assetRepository,
      projectPrimaryImageRepository: primaryImageRepository,
      previewProbe,
    });

    await expect(probedService.setPrimaryImage(project.id, asset.id)).resolves.toEqual({
      project_id: project.id,
      asset_id: asset.id,
      provenance: PRIMARY_IMAGE_PROVENANCE.MANUAL,
    });
    expect(previewProbe).toHaveBeenCalledWith(
      expect.objectContaining({ id: project.id }),
      expect.objectContaining({ id: asset.id, extension: 'kra' }),
    );
  });

  it.each([
    ['preview-only KRA', 'thumbnail'],
    ['corrupt KRA', null],
  ])('rejects a KRA when its probe reports %s', async (_label, quality) => {
    const asset = createAsset(project.id, 'cover.kra', 'kra', 'application/x-krita');
    const previewProbe = vi.fn().mockResolvedValue({ quality });
    const probedService = createProjectPrimaryImageService({
      reads: catalogueReadsOf(db).projects,
      changes: catalogueChangesOf(db),
      db,
      projectRepository,
      assetRepository,
      projectPrimaryImageRepository: primaryImageRepository,
      previewProbe,
    });

    await expect(probedService.setPrimaryImage(project.id, asset.id)).rejects.toMatchObject({
      code: PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED,
    });
    expect(primaryImageRepository.findByProjectId(project.id)).toBeUndefined();
  });

  it('maps an unexpected probe failure to the controlled unsupported error', async () => {
    const asset = createAsset(project.id, 'cover.kra', 'kra', 'application/x-krita');
    const previewProbe = vi.fn().mockRejectedValue(new Error('C:\\secret\\document.kra: malformed ZIP'));
    const probedService = createProjectPrimaryImageService({
      reads: catalogueReadsOf(db).projects,
      changes: catalogueChangesOf(db),
      db,
      projectRepository,
      assetRepository,
      projectPrimaryImageRepository: primaryImageRepository,
      previewProbe,
    });

    const error = await probedService.setPrimaryImage(project.id, asset.id).catch((err) => err);
    expect(error).toMatchObject({ code: PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED });
    expect(error.message).not.toContain('secret');
    expect(error.message).not.toContain('ZIP');
    expect(primaryImageRepository.findByProjectId(project.id)).toBeUndefined();
  });

  it('never probes KRZ assets', async () => {
    const asset = createAsset(project.id, 'cover.krz', 'krz', 'application/x-krita');
    const previewProbe = vi.fn().mockResolvedValue({ quality: 'merged' });
    const probedService = createProjectPrimaryImageService({
      reads: catalogueReadsOf(db).projects,
      changes: catalogueChangesOf(db),
      db,
      projectRepository,
      assetRepository,
      projectPrimaryImageRepository: primaryImageRepository,
      previewProbe,
    });

    await expectCode(
      () => probedService.setPrimaryImage(project.id, asset.id),
      PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED,
    );
    expect(previewProbe).not.toHaveBeenCalled();
  });

  it('rejects a missing asset as a new selection', async () => {
    const asset = createAsset(project.id, 'missing.png');
    assetRepository.markAllMissing(project.id);

    await expectCode(
      () => service.setPrimaryImage(project.id, asset.id),
      PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING,
    );
    expect(primaryImageRepository.findByProjectId(project.id)).toBeUndefined();
  });

  it('rejects a missing KRA before probing its source', async () => {
    const asset = createAsset(project.id, 'missing.kra', 'kra', 'application/x-krita');
    assetRepository.markAllMissing(project.id);
    const previewProbe = vi.fn();
    const probedService = createProjectPrimaryImageService({
      reads: catalogueReadsOf(db).projects,
      changes: catalogueChangesOf(db),
      db,
      projectRepository,
      assetRepository,
      projectPrimaryImageRepository: primaryImageRepository,
      previewProbe,
    });

    await expectCode(
      () => probedService.setPrimaryImage(project.id, asset.id),
      PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING,
    );
    expect(previewProbe).not.toHaveBeenCalled();
  });

  it('rejects an asset owned by another project', async () => {
    const asset = createAsset(otherProject.id, 'other.png');

    await expectCode(
      () => service.setPrimaryImage(project.id, asset.id),
      PRIMARY_IMAGE_ERROR_CODES.ASSET_NOT_FOUND,
    );
    expect(primaryImageRepository.findByProjectId(project.id)).toBeUndefined();
  });

  it('distinguishes unknown projects and unknown assets', async () => {
    const asset = createAsset(project.id, 'cover.png');

    await expectCode(
      () => service.setPrimaryImage(999999, asset.id),
      PRIMARY_IMAGE_ERROR_CODES.PROJECT_NOT_FOUND,
    );
    await expectCode(
      () => service.setPrimaryImage(project.id, 999999),
      PRIMARY_IMAGE_ERROR_CODES.ASSET_NOT_FOUND,
    );
  });

  it('rejects non-canonical or non-positive IDs', async () => {
    const asset = createAsset(project.id, 'cover.png');

    for (const [projectId, assetId] of [
      ['1', asset.id],
      [0, asset.id],
      [1.5, asset.id],
      [project.id, '1'],
      [project.id, 0],
      [project.id, Number.MAX_SAFE_INTEGER + 1],
    ]) {
      await expectCode(
        () => service.setPrimaryImage(projectId, assetId),
        PRIMARY_IMAGE_ERROR_CODES.INVALID_ID,
      );
    }
  });

  it('rejects archived projects', async () => {
    const asset = createAsset(project.id, 'cover.png');
    db.prepare(
      "UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = ?"
    ).run(project.id);

    await expectCode(
      () => service.setPrimaryImage(project.id, asset.id),
      PRIMARY_IMAGE_ERROR_CODES.PROJECT_ARCHIVED,
    );
  });

  it('replaces an existing selection atomically', async () => {
    const first = createAsset(project.id, 'first.png');
    const second = createAsset(project.id, 'second.png');
    await service.setPrimaryImage(project.id, first.id);

    await service.setPrimaryImage(project.id, second.id);

    expect((await service.getPrimaryImage(project.id)).id).toBe(second.id);
    expect(db.prepare(
      'SELECT COUNT(*) FROM project_primary_images WHERE project_id = ?'
    ).pluck().get(project.id)).toBe(1);
  });

  it('overwrites automatic provenance when the normal manual selection flow replaces it', async () => {
    const automaticAsset = createAsset(project.id, 'automatic.png');
    const manualAsset = createAsset(project.id, 'manual.png');
    primaryImageRepository.setPrimaryImage(
      project.id,
      automaticAsset.id,
      PRIMARY_IMAGE_PROVENANCE.AUTOMATIC,
    );

    expect(await service.setPrimaryImage(project.id, manualAsset.id)).toEqual({
      project_id: project.id,
      asset_id: manualAsset.id,
      provenance: PRIMARY_IMAGE_PROVENANCE.MANUAL,
    });
    expect(primaryImageRepository.findByProjectId(project.id)).toEqual({
      project_id: project.id,
      asset_id: manualAsset.id,
      provenance: PRIMARY_IMAGE_PROVENANCE.MANUAL,
    });
  });

  it('clears the current selection and rejects a stale clear without mutation', async () => {
    const first = createAsset(project.id, 'first.png');
    const second = createAsset(project.id, 'second.png');
    await service.setPrimaryImage(project.id, first.id);

    expect(await service.clearPrimaryImage(project.id, first.id)).toBe(true);
    expect(await service.getPrimaryImage(project.id)).toBeUndefined();

    await service.setPrimaryImage(project.id, first.id);
    await service.setPrimaryImage(project.id, second.id);
    await expectCode(
      () => service.clearPrimaryImage(project.id, first.id),
      PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR,
    );
    expect((await service.getPrimaryImage(project.id)).id).toBe(second.id);
  });

  it('retains a selected reference through missing and same-ID restoration', async () => {
    const asset = createAsset(project.id, 'cover.png');
    await service.setPrimaryImage(project.id, asset.id);
    const selectionBefore = primaryImageRepository.findByProjectId(project.id);

    assetRepository.markAllMissing(project.id);
    expect(await service.getPrimaryImage(project.id)).toMatchObject({
      id: asset.id,
      is_present: 0,
    });
    expect(primaryImageRepository.findByProjectId(project.id)).toEqual(selectionBefore);

    assetRepository.restorePresent(project.id, ['cover.png']);
    expect(await service.getPrimaryImage(project.id)).toMatchObject({
      id: asset.id,
      is_present: 1,
    });
    expect(primaryImageRepository.findByProjectId(project.id)).toEqual(selectionBefore);
  });

  it('rolls back a failed selection of a KRA and hides the raw failure', async () => {
    const asset = createAsset(project.id, 'cover.kra', 'kra', 'application/x-krita');
    const failingService = createProjectPrimaryImageService({
      reads: catalogueReadsOf(db).projects,
      changes: catalogueChangesOf(db),
      db,
      projectRepository,
      assetRepository,
      projectPrimaryImageRepository: {
        ...primaryImageRepository,
        setPrimaryImage(...args) {
          primaryImageRepository.setPrimaryImage(...args);
          throw new Error('forced repository failure');
        },
      },
      previewProbe: async () => ({ quality: 'merged' }),
    });

    const error = await expectCode(
      () => failingService.setPrimaryImage(project.id, asset.id),
      PRIMARY_IMAGE_ERROR_CODES.DATABASE_ERROR,
    );
    expect(error.message).toBe('Primary image operation failed due to a database error.');
    expect(primaryImageRepository.findByProjectId(project.id)).toBeUndefined();
  });

  it('decides again what it probed when it selects it', async () => {
    const asset = createAsset(project.id, 'cover.kra', 'kra', 'application/x-krita');
    const probed = (during) => createProjectPrimaryImageService({
      reads: catalogueReadsOf(db).projects,
      changes: catalogueChangesOf(db),
      db,
      projectRepository,
      assetRepository,
      projectPrimaryImageRepository: primaryImageRepository,
      previewProbe: async () => { during(); return { quality: 'merged' }; },
    });
    const missing = probed(() => assetRepository.markAllMissing(project.id));
    await expect(missing.setPrimaryImage(project.id, asset.id)).rejects.toMatchObject({ code: PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING });
    assetRepository.restorePresent(project.id, ['cover.kra']);
    const archived = probed(() => db.prepare("UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = ?").run(project.id));
    await expect(archived.setPrimaryImage(project.id, asset.id)).rejects.toMatchObject({ code: PRIMARY_IMAGE_ERROR_CODES.PROJECT_ARCHIVED });
    expect(primaryImageRepository.findByProjectId(project.id)).toBeUndefined();
  });

  it('refuses to clear for an archived or unknown project, or an asset that is not selected', async () => {
    const asset = createAsset(project.id, 'cover.png');
    primaryImageRepository.setPrimaryImage(project.id, asset.id);
    for (const [projectId, assetId, code] of [
      [999_999, asset.id, PRIMARY_IMAGE_ERROR_CODES.PROJECT_NOT_FOUND],
      [otherProject.id, asset.id, PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR],
      [project.id, 999_999, PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR],
    ]) {
      // eslint-disable-next-line no-await-in-loop
      await expect(service.clearPrimaryImage(projectId, assetId)).rejects.toMatchObject({ code });
    }
    db.prepare("UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = ?").run(project.id);
    await expect(service.clearPrimaryImage(project.id, asset.id)).rejects.toMatchObject({ code: PRIMARY_IMAGE_ERROR_CODES.PROJECT_ARCHIVED });
    expect(primaryImageRepository.findByProjectId(project.id)?.asset_id).toBe(asset.id);
  });

  it('logs a change once and nothing for a refusal, a repetition or an unknown outcome', async () => {
    const asset = createAsset(project.id, 'cover.png');
    const info = vi.fn();
    const uncertain = new CatalogueChangeError('uncertain');
    const logged = (changes) => createProjectPrimaryImageService({
      reads: catalogueReadsOf(db).projects, changes, db, applicationLogger: { info },
    });
    const changes = catalogueChangesOf(db);
    const real = logged(changes);
    await real.setPrimaryImage(project.id, asset.id);
    await real.setPrimaryImage(project.id, asset.id);
    const lost = logged({ ...changes, clearPrimaryImage: () => Promise.reject(uncertain) });
    await expect(lost.clearPrimaryImage(project.id, asset.id)).rejects.toBe(uncertain);
    await real.clearPrimaryImage(project.id, asset.id);
    await expect(real.clearPrimaryImage(project.id, asset.id)).rejects.toMatchObject({ code: PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR });
    expect(info.mock.calls.map(([{ event, projectId, context }]) => [event, projectId, context])).toEqual([
      ['asset.primary_image.changed', project.id, { primaryImageSet: true }],
      ['asset.primary_image.cleared', project.id, { primaryImageSet: false }],
    ]);
  });

  it('does not write a manifest file', async () => {
    const asset = createAsset(project.id, 'cover.png');
    await service.setPrimaryImage(project.id, asset.id);
    await service.clearPrimaryImage(project.id, asset.id);

    expect(fs.existsSync(path.join(tmpDir, 'project.json'))).toBe(false);
    expect(fs.readdirSync(tmpDir).some((name) => name === 'project.json')).toBe(false);
  });
});
