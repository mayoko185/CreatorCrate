import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import {
  AssetNotFoundError, AssetTagReviewInvalidError, assetTagReviewToken, AssetTagsArchivedError, AssetTagSetStaleError,
  AssetTagValidationError, createAssetTagService, TagNotFoundError,
} from '../src/services/asset-tag-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { archiveProjectRecord, catalogueRecords } from './helpers/catalogue-records.js';
import { openTestDatabase } from './helpers/database.js';

describe('asset tag service over CreatorCrate Core', () => {
  // A tag as Core gives it, of its stored row.
  const given = ({ id, display_name, normalized_name }) => ({ id, display_name, normalized_name });
  let tmpDir;
  let db;
  let records;
  let applicationLogger;
  let service;
  let tags;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-asset-tag-service-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    records = catalogueRecords(db);
    applicationLogger = { info: vi.fn() };
    service = createAssetTagService({ tags: catalogueReadsOf(db).tags, changes: catalogueChangesOf(db), applicationLogger });
    const project = db.prepare("INSERT INTO projects (id, title, slug, status, project_type) VALUES (?, ?, ?, 'tbd', 'images')");
    // The third asset is a missing file: its tags change like any other's.
    const asset = db.prepare('INSERT INTO assets (id, project_id, relative_path, filename, is_present) VALUES (?, ?, ?, ?, ?)');
    for (const id of [1, 2]) project.run(id, `Project ${id}`, `project-${id}`);
    for (const [id, projectId, present] of [[1, 1, 1], [2, 2, 1], [3, 1, 0]]) asset.run(id, projectId, `${id}.png`, `${id}.png`, present);
    tags = ['zeta', 'Alpha', 'beta'].map((name) => records.createTag({ name }));
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const idsOf = (assetId) => records.listAssetTags(assetId).map(({ id }) => id);
  const replace = (projectId, assetId, tagIds, reviewed = idsOf(assetId)) => service.replaceAssetTags({
    projectId, assetId, tagIds, expectedReview: assetTagReviewToken({ projectId, assetId, tagIds: reviewed }),
  });
  const logged = () => applicationLogger.info.mock.calls.map(([entry]) => [entry.event, entry.projectId, entry.context.assignmentCount]);

  it('requires its reads and changes', () => {
    expect(() => createAssetTagService({ changes: {} })).toThrow('createAssetTagService requires its tags and changes');
  });

  it('lists the tags of an asset in catalogue order', async () => {
    const [zeta, alpha, beta] = tags;
    expect(await service.listAssetTags(1)).toEqual([]);
    records.replaceAssetTags(1, tags.map(({ id }) => id));
    expect(await service.listAssetTags(1)).toEqual([alpha, beta, zeta].map(given));
    await expect(service.listAssetTags(999)).rejects.toThrow(AssetNotFoundError);
    await expect(service.listAssetTags('1')).rejects.toThrow(AssetTagValidationError);
  });

  it('gives the asset exactly the reviewed selection and records what changed', async () => {
    const [zeta, alpha, beta] = tags;
    await replace(1, 1, [zeta.id, alpha.id, zeta.id]);
    expect(idsOf(1)).toEqual([alpha.id, zeta.id]);
    await replace(1, 1, [zeta.id, beta.id]);
    expect(idsOf(1)).toEqual([beta.id, zeta.id]);
    await replace(1, 1, [beta.id, zeta.id]);
    await replace(1, 1, []);
    await replace(1, 3, [alpha.id]);
    expect([idsOf(1), idsOf(3)]).toEqual([[], [alpha.id]]);
    expect(logged()).toEqual([
      ['asset.tags.assigned', 1, 2], ['asset.tags.assigned', 1, 1], ['asset.tags.removed', 1, 1], ['asset.tags.removed', 1, 2],
      ['asset.tags.assigned', 1, 1],
    ]);
  });

  it('refuses a selection reviewed against another set, changing nothing', async () => {
    const [zeta, alpha, beta] = tags;
    records.replaceAssetTags(1, [zeta.id]);
    await expect(replace(1, 1, [alpha.id], [])).rejects.toThrow(AssetTagSetStaleError);
    // The witness of the same set of another asset is a mismatch too.
    records.replaceAssetTags(3, [zeta.id]);
    await expect(service.replaceAssetTags({
      projectId: 1, assetId: 1, tagIds: [beta.id], expectedReview: assetTagReviewToken({ projectId: 1, assetId: 3, tagIds: [zeta.id] }),
    })).rejects.toThrow(AssetTagSetStaleError);
    expect(idsOf(1)).toEqual([zeta.id]);
    expect(logged()).toEqual([]);
  });

  it('refuses malformed identities, selections and witnesses before asking Core', async () => {
    const replaceAssetTags = vi.fn();
    const refusing = createAssetTagService({ tags: {}, changes: { replaceAssetTags } });
    const expectedReview = assetTagReviewToken({ projectId: 1, assetId: 1, tagIds: [] });
    for (const input of [
      { projectId: 0, assetId: 1, tagIds: [] }, { projectId: 1, assetId: '1', tagIds: [] }, { projectId: 1, assetId: 1 },
      { projectId: 1, assetId: 1, tagIds: '1' }, { projectId: 1, assetId: 1, tagIds: ['1'] }, { projectId: 1, assetId: 1, tagIds: [1, -2] },
    ]) {
      await expect(refusing.replaceAssetTags({ ...input, expectedReview })).rejects.toThrow(AssetTagValidationError);
    }
    for (const malformed of [undefined, null, '', 't1.short', [expectedReview]]) {
      await expect(refusing.replaceAssetTags({ projectId: 1, assetId: 1, tagIds: [], expectedReview: malformed }))
        .rejects.toThrow(AssetTagReviewInvalidError);
    }
    expect(replaceAssetTags).not.toHaveBeenCalled();
  });

  it('changes nothing for another project, a missing asset, a missing tag or an archived project', async () => {
    const [zeta, alpha] = tags;
    for (const id of [1, 2]) records.replaceAssetTags(id, [zeta.id]);
    await expect(replace(2, 1, [alpha.id])).rejects.toThrow(AssetNotFoundError);
    await expect(replace(1, 999, [alpha.id])).rejects.toThrow(AssetNotFoundError);
    await expect(replace(1, 1, [alpha.id, 999])).rejects.toThrow(TagNotFoundError);
    archiveProjectRecord(db, 2);
    await expect(replace(2, 2, [alpha.id])).rejects.toThrow(AssetTagsArchivedError);
    expect([idsOf(1), idsOf(2)]).toEqual([[zeta.id], [zeta.id]]);
    expect(logged()).toEqual([]);
  });
});
