/**
 * The selection of Krita documents through the application's own services, by
 * a real worker of CreatorCrate Core over real project directories, which has
 * the codec adapter of this tree read the documents.
 */
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { closeDatabase } from '../src/db.js';
import { CatalogueChangeError, CatalogueChangeRefusal } from '../src/native/catalogue-changes.js';
import { createKritaSelectionClient } from '../src/native/krita-selection-client.js';
import { createBookPrimaryImageService } from '../src/services/book-primary-image-service.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';
import { PROJECT_OWNERSHIP_MARKER_FILENAME } from '../src/storage/project-ownership-marker.js';
import { coverCoreOf } from './helpers/book-covers.js';
import { bookRecords } from './helpers/book-records.js';
import { openTestDatabase } from './helpers/database.js';
import { managedImageRecord, selectManagedImage } from './helpers/managed-cover-double.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { primaryImagesOf, storedPrimaryImages } from './helpers/project-primary-images.js';
import { createProjectService } from './helpers/project-records.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { makeZip } from './helpers/zip-fixture.js';

const merged = { name: 'mergedimage.png', data: 'merged' };
const thumbnail = { name: 'preview.png', data: 'small' };

describe('Krita documents selected by CreatorCrate Core', () => {
  let tmpDir;
  let db;
  let project;
  let directory;
  let info;
  let primaryImages;
  let covers;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-krita-selection-'));
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    project = createProjectService(db, projectsRoot, { projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db) })
      .create({ title: 'Krita', description: '', notes: '', status: 'tbd', priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null });
    directory = resolveProjectDir(projectsRoot, project.project_dir);
    info = vi.fn();
    primaryImages = primaryImagesOf(db, { projectsRoot, applicationLogger: { info } });
    covers = createBookPrimaryImageService({ ...coverCoreOf(db, projectsRoot), applicationLogger: { info } });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function document(name, bytes) {
    fs.writeFileSync(path.join(directory, name), bytes);
    return createAssetRepository(db).upsert(project.id, name, {
      filename: name, extension: 'kra', mimeType: 'application/x-krita', sizeBytes: bytes.length, modifiedAt: '2026-12-30T12:00:00.000Z',
    });
  }

  it('selects one with a merged image, and logs what changed alone', async () => {
    const asset = document('cover.kra', makeZip([thumbnail, { ...merged, compression: 'deflate' }]));
    const book = bookRecords(db).createBook({ title: 'Atlas' });
    for (let times = 0; times < 2; times += 1) {
      expect(await primaryImages.setPrimaryImage(project.id, asset.id)).toEqual({ project_id: project.id, asset_id: asset.id, provenance: 'manual' });
      expect(await covers.setPrimaryImage(book.id, asset.id)).toMatchObject({ book_id: book.id, asset_id: asset.id, managed_asset_id: null });
    }
    expect(storedPrimaryImages(db).findByProjectId(project.id)).toEqual({ project_id: project.id, asset_id: asset.id, provenance: 'manual' });
    expect(bookRecords(db).coverOf(book.id).id).toBe(asset.id);
    expect(info.mock.calls.map(([{ event, projectId }]) => [event, projectId])).toEqual([
      ['asset.primary_image.changed', project.id], ['book.primary_image.set', project.id],
    ]);
  });

  it('takes the place of a managed cover, which stays, only while that is the cover expected', async () => {
    const asset = document('cover.kra', makeZip([merged]));
    const book = bookRecords(db).createBook({ title: 'Atlas' });
    db.prepare(`INSERT INTO managed_assets (id, storage_key, namespace, mime_type, size_bytes, width, height, sha256)
      VALUES ('m', 'book-covers/m/source.png', 'book-covers', 'image/png', 20, 2, 2, ?)`).run('a'.repeat(64));
    selectManagedImage(db, book.id, 'm');
    await expect(covers.setPrimaryImage(book.id, asset.id, { expectedSource: null })).rejects.toMatchObject({ code: 'STALE_SOURCE', status: 409 });
    await covers.setPrimaryImage(book.id, asset.id, { expectedSource: { kind: 'managed_asset', id: 'm' } });
    expect(db.prepare('SELECT * FROM book_primary_images').all()).toEqual([{ book_id: book.id, asset_id: asset.id, managed_asset_id: null }]);
    expect(managedImageRecord(db, 'm')).toMatchObject({ id: 'm' });
  });

  it.each([
    ['has a thumbnail alone', () => makeZip([thumbnail])],
    ['has an encrypted image', () => makeZip([{ ...merged, flags: 0x801 }])],
    ['is no archive', () => Buffer.from('no archive')],
    ['is not proven the project’s own', () => {
      fs.rmSync(path.join(directory, PROJECT_OWNERSHIP_MARKER_FILENAME));
      return makeZip([merged]);
    }],
  ])('refuses one that %s', async (_, bytes) => {
    const asset = document('cover.kra', bytes());
    const book = bookRecords(db).createBook({ title: 'Atlas' });
    for (const select of [() => primaryImages.setPrimaryImage(project.id, asset.id), () => covers.setPrimaryImage(book.id, asset.id)]) {
      // eslint-disable-next-line no-await-in-loop
      await expect(select()).rejects.toMatchObject({ code: 'ASSET_UNSUPPORTED', status: 422 });
    }
    expect(db.prepare('SELECT (SELECT count(*) FROM project_primary_images) + (SELECT count(*) FROM book_primary_images)').pluck().get()).toBe(0);
    expect(info).not.toHaveBeenCalled();
  });
});

describe('the client of the selection of Krita documents', () => {
  function clientTold(told) {
    const submitted = [];
    const channel = {
      reserve: () => ({ release() {} }),
      admit: async (_, job) => { submitted.push(job); return 1; },
      follow: async (delivery, { prepare, consume }) => {
        submitted.push(JSON.parse((await prepare()).text));
        delivery.authorized = true;
        return consume({ result: { krita_selection: told } });
      },
    };
    return { client: createKritaSelectionClient({ channel: () => channel }), submitted };
  }

  it('asks once for one selection under its own grant', async () => {
    const { client, submitted } = clientTold({ operation: 'select_cover', outcome: 'done', id: 2, changed: false, project_id: 3 });
    expect(await client.selectBookCover(1, 2, { expected: { kind: 'managed_asset', id: 'm' } })).toEqual({ changed: false, project_id: 3 });
    expect(submitted).toEqual([
      { kind: 'krita_selection', project: 'krita-selection' }, { operation: 'select_cover', asset: 2, book: 1, expected: { managed: 'm' } },
    ]);
  });

  it('tells a refusal, a failure and an answer that tells nothing of it apart', async () => {
    const told = (answer) => clientTold({ operation: 'select_primary_image', id: 2, ...answer }).client.selectPrimaryImage(1, 2).catch((err) => err);
    const refused = await told({ outcome: 'refused', code: 'SOURCE_CHANGED' });
    expect(refused).toBeInstanceOf(CatalogueChangeRefusal);
    expect(refused.code).toBe('SOURCE_CHANGED');
    expect(await told({ outcome: 'failed' })).toMatchObject({ disposition: 'not_performed', failed: true, status: 500 });
    for (const answer of [{ outcome: 'unknown' }, { outcome: 'done', id: 7 }, { outcome: 'done', operation: 'select_cover' }]) {
      const unknown = await told(answer);
      expect(unknown).toBeInstanceOf(CatalogueChangeError);
      expect(unknown.disposition).toBe('uncertain');
    }
    await expect(createKritaSelectionClient().selectPrimaryImage(1, 2)).rejects.toMatchObject({ disposition: 'not_performed', status: 503 });
  });
});
