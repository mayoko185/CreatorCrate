import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createProjectRepository } from './helpers/project-records.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import {
  PRIMARY_IMAGE_ERROR_CODES,
  PRIMARY_IMAGE_PROVENANCE,
  ProjectPrimaryImageError,
} from '../src/services/project-primary-image-service.js';
import { CatalogueChangeError, CatalogueChangeRefusal } from '../src/native/catalogue-changes.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { openTestDatabase } from './helpers/database.js';
import { primaryImagesOf, storedPrimaryImages } from './helpers/project-primary-images.js';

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
    primaryImageRepository = storedPrimaryImages(db);
    service = primaryImagesOf(db);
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
    ['unsupported extension', 'krz', 'application/x-krita'],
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

  // What Core makes of the documents themselves: krita-selection-core.test.js.
  describe('of a Krita document, which only its file decides', () => {
    const documentsOf = (selectPrimaryImage) => primaryImagesOf(db, { documents: { selectPrimaryImage } });

    it('has Core select it, once it told that its file decides', async () => {
      const asset = createAsset(project.id, 'cover.kra', 'kra', 'application/x-krita');
      const select = vi.fn(async () => ({ changed: true, project_id: project.id }));
      expect(await documentsOf(select).setPrimaryImage(project.id, asset.id)).toEqual({
        project_id: project.id, asset_id: asset.id, provenance: PRIMARY_IMAGE_PROVENANCE.MANUAL,
      });
      expect(select).toHaveBeenCalledExactlyOnceWith(project.id, asset.id);
    });

    it('asks for nothing of the kind for any other asset', async () => {
      const select = vi.fn();
      const archive = createAsset(project.id, 'cover.krz', 'krz', 'application/x-krita');
      await expectCode(() => documentsOf(select).setPrimaryImage(project.id, archive.id), PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED);
      await documentsOf(select).setPrimaryImage(project.id, createAsset(project.id, 'plain.png').id);
      const missing = createAsset(project.id, 'missing.kra', 'kra', 'application/x-krita');
      assetRepository.markAllMissing(project.id);
      await expectCode(() => documentsOf(select).setPrimaryImage(project.id, missing.id), PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING);
      expect(select).not.toHaveBeenCalled();
    });

    it.each([
      ['ASSET_UNSUPPORTED', 422], ['SOURCE_CHANGED', 409], ['ASSET_MISSING', 422], ['ASSET_NOT_FOUND', 404],
      ['project_archived', 409], ['project_not_found', 404],
    ])('tells its refusal %s as its own', async (code, status) => {
      const asset = createAsset(project.id, 'cover.kra', 'kra', 'application/x-krita');
      const refusing = documentsOf(async () => { throw new CatalogueChangeRefusal('select_primary_image', code); });
      const error = await expectCode(() => refusing.setPrimaryImage(project.id, asset.id), code.toUpperCase());
      expect(error.status).toBe(status);
    });

    it.each([['not_performed', { failed: true }], ['uncertain', {}]])('keeps an answer of %s apart from a refusal', async (disposition, options) => {
      const asset = createAsset(project.id, 'cover.kra', 'kra', 'application/x-krita');
      const unanswered = new CatalogueChangeError(disposition, options);
      await expect(documentsOf(async () => { throw unanswered; }).setPrimaryImage(project.id, asset.id)).rejects.toBe(unanswered);
    });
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
    const logged = (changes) => primaryImagesOf(db, { changes, applicationLogger: { info } });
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
