import { beforeEach, afterEach, describe, it, expect, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createProjectRepository } from './helpers/project-records.js';
import { createBookPrimaryImageService } from '../src/services/book-primary-image-service.js';
import { createBookService } from '../src/services/book-service.js';
import { managedCoversOf, managedImageRecord, selectManagedImage } from './helpers/managed-cover-double.js';
import { coverCoreOf } from './helpers/book-covers.js';
import { bookRecords } from './helpers/book-records.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';

describe('Book dual-source domain', () => {
  let db, books, assets, managed, covers, service, book, projectAssets, records, logs;
  const projectSource = (id) => ({ kind: 'project_asset', id });
  const managedSource = (id) => ({ kind: 'managed_asset', id });
  beforeEach(() => {
    db = openTestDatabase();
    books = bookRecords(db);
    assets = createAssetRepository(db);
    managed = { findById: (id) => managedImageRecord(db, id) };
    logs = [];
    const applicationLogger = { info: (entry) => logs.push({ ...entry, inTransaction: db.inTransaction }) };
    covers = createBookPrimaryImageService({ ...coverCoreOf(db), applicationLogger });
    service = createBookService({ reads: catalogueReadsOf(db).books, changes: catalogueChangesOf(db),
      bookPrimaryImageService: covers, applicationLogger });
    book = books.createBook({ title: 'Original' });
    const project = createProjectRepository(db).create({ title: 'Images', slug: 'images',
      description: '', notes: '', status: 'tbd', priority: 'normal', plannedDate: null,
      publishedDate: null, patreonUrl: null, projectType: 'images' });
    projectAssets = ['a.png', 'b.png'].map((filename) => assets.upsert(project.id, filename, {
      filename, extension: 'png', mimeType: 'image/png', sizeBytes: 20, modifiedAt: '2026-09-06',
    }));
    // Deliberately numeric-looking managed IDs: kind, never shape, selects the domain.
    records = ['1', '2'].map((id) => db.prepare(`INSERT INTO managed_assets
      (id, storage_key, namespace, mime_type, size_bytes, width, height, sha256)
      VALUES (?, ?, 'book-covers', 'image/png', 20, 2, 2, ?) RETURNING *`).get(id, `book-covers/${id}/source.png`, 'a'.repeat(64)));
  });
  afterEach(() => { vi.restoreAllMocks(); closeDatabase(db); });

  function select(source) {
    return source.kind === 'project_asset' ? covers.setPrimaryImage(book.id, source.id)
      : selectManagedImage(db, book.id, source.id);
  }
  function stored(source) {
    expect(db.prepare('SELECT * FROM book_primary_images WHERE book_id = ?').all(book.id)).toEqual([{ book_id: book.id,
      asset_id: source.kind === 'project_asset' ? source.id : null,
      managed_asset_id: source.kind === 'managed_asset' ? source.id : null }]);
  }

  it.each(['project-managed', 'managed-project', 'managed-managed', 'project-project'])(
    'switches %s, rejects stale clears/replacements, and clears the correct source', async (transition) => {
      const [from, to] = transition.split('-');
      const first = from === 'project' ? projectSource(projectAssets[0].id) : managedSource(records[0].id);
      const second = to === 'project' ? projectSource(projectAssets[1].id) : managedSource(records[1].id);
      await select(first);
      await select(second);
      stored(second);
      expect(await covers.getPrimaryImageSource(book.id)).toEqual(second);
      await expect(covers.clearPrimaryImageSource(book.id, first)).rejects.toEqual(expect.objectContaining({ code: 'STALE_CLEAR' }));
      await expect(covers.setPrimaryImage(book.id, projectAssets[0].id, { expectedSource: first }))
        .rejects.toEqual(expect.objectContaining({ code: 'STALE_SOURCE' }));
      if (from === 'project') await expect(covers.clearPrimaryImage(book.id, first.id))
        .rejects.toEqual(expect.objectContaining({ code: 'STALE_CLEAR' }));
      stored(second);
      expect(await covers.clearPrimaryImageSource(book.id, second)).toBe(true);
      expect(await covers.getPrimaryImageSource(book.id)).toBeNull();
      expect(managed.findById(records[0].id)).toBeDefined();
      expect(managed.findById(records[1].id)).toBeDefined();
    },
  );

  it('compares source kinds even when IDs refer to the same numeric value', async () => {
    db.prepare('INSERT OR IGNORE INTO managed_assets SELECT ?, ? || storage_key, namespace, mime_type, size_bytes, width, height, sha256, created_at FROM managed_assets LIMIT 1')
      .run(String(projectAssets[0].id), 'twin-');
    selectManagedImage(db, book.id, String(projectAssets[0].id));
    await expect(covers.setPrimaryImage(book.id, projectAssets[1].id, { expectedSource: projectSource(projectAssets[0].id) }))
      .rejects.toEqual(expect.objectContaining({ code: 'STALE_SOURCE' }));
    await expect(covers.clearPrimaryImage(book.id, projectAssets[0].id))
      .rejects.toEqual(expect.objectContaining({ code: 'STALE_CLEAR' }));
    await expect(covers.setPrimaryImage(book.id, projectAssets[1].id, { expectedSource: { kind: 'project_asset', id: '1' } }))
      .rejects.toEqual(expect.objectContaining({ code: 'INVALID_ID' }));
  });

  it('attaches mixed sources without passing managed IDs to Project lookups', async () => {
    const projectBook = books.createBook({ title: 'Project' });
    const emptyBook = books.createBook({ title: 'Empty' });
    await covers.setPrimaryImage(projectBook.id, projectAssets[0].id);
    const single = vi.spyOn(assets, 'findById');
    const batch = vi.spyOn(assets, 'findByIds');
    selectManagedImage(db, book.id, records[0].id);
    expect(await covers.getPrimaryImage(book.id)).toBeUndefined();
    const attached = await covers.attachPrimaryImages([book, projectBook, emptyBook]);
    expect(single).not.toHaveBeenCalled();
    expect(batch).not.toHaveBeenCalled();
    expect(attached[0].primaryImage).toMatchObject({ selectedSource: managedSource(records[0].id),
      selectedAssetId: null, state: 'unavailable', unavailableReason: 'source_unavailable',
      previewUrl: null, thumbnailUrl: null });
    expect(attached[1].primaryImage).toMatchObject({ selectedSource: projectSource(projectAssets[0].id),
      selectedAssetId: projectAssets[0].id, state: 'available' });
    expect(attached[2].primaryImage).toMatchObject({ selectedSource: null, state: 'none' });
  });

  describe('a Book saved with its cover', () => {
    const png = { mimeType: 'image/png', extension: 'png', width: 2, height: 2, sizeBytes: 3, sha256: crypto.createHash('sha256').update('png').digest('hex') };
    let root, managedCovers;
    beforeEach(() => {
      root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-saved-cover-'));
      managedCovers = managedCoversOf(() => db, root);
    });
    afterEach(() => fs.rmSync(root, { recursive: true, force: true }));
    // Stages an image and has `save` use it.
    const saving = (save) => managedCovers.operate(async (operation) => save(operation, await operation.stage(Buffer.from('png'), png)));

    it('is told of once both are saved, and as retitled only where it is', async () => {
      const created = await saving((operation, cover) => service.createBookWithCover({ title: ' New ' }, operation, cover));
      expect(created.title).toBe('New');
      const first = await covers.getPrimaryImageSource(created.id);
      expect(first).toEqual(managedSource(expect.any(String)));
      const updated = await saving((operation, cover) => service.updateBookWithCover(created.id, { title: 'Edited' }, operation, cover, { expectedSource: first }));
      expect(updated).toMatchObject({ id: created.id, title: 'Edited' });
      const second = await covers.getPrimaryImageSource(created.id);
      expect(second).not.toEqual(first);
      expect(managed.findById(first.id)).toBeDefined();
      expect(logs.map((entry) => entry.event)).toEqual([
        'book.primary_image.set', 'book.created', 'book.primary_image.set', 'book.updated',
      ]);
      expect(logs[2].context).toEqual({ bookId: created.id, managedAssetId: second.id });
      // Without a title it keeps its own.
      await saving((operation, cover) => service.updateBookWithCover(created.id, {}, operation, cover, { expectedSource: second }));
      expect(books.getBook(created.id).title).toBe('Edited');
      expect(logs.slice(4).map((entry) => entry.event)).toEqual(['book.primary_image.set']);
    });

    it('is not saved, and nothing is told, where anything of it is refused', async () => {
      await covers.setPrimaryImage(book.id, projectAssets[0].id);
      logs.length = 0;
      const current = projectSource(projectAssets[0].id);
      const update = (id, input, expectedSource) => saving((operation, cover) => service.updateBookWithCover(id, input, operation, cover, { expectedSource }));
      await expect(saving((operation, cover) => service.createBookWithCover({ title: '' }, operation, cover))).rejects.toThrow('validation');
      await expect(update(book.id, { title: ' ' }, current)).rejects.toMatchObject({ errors: { title: 'Title is required.' } });
      await expect(update(book.id, { title: 'Changed' }, null)).rejects.toMatchObject({ name: 'BookPrimaryImageError', code: 'STALE_SOURCE', status: 409 });
      await expect(update(99999, { title: 'Changed' }, null)).rejects.toMatchObject({ name: 'BookNotFoundError', status: 404 });
      db.exec("CREATE TRIGGER refuse BEFORE UPDATE ON book_primary_images BEGIN SELECT RAISE(ABORT, 'no'); END");
      await expect(update(book.id, { title: 'Changed' }, current)).rejects.toMatchObject({ name: 'ManagedImageError', code: 'DATABASE_ERROR' });
      expect(books.listBooks().map(({ title }) => title)).toEqual(['Original']);
      stored(current);
      expect(logs).toEqual([]);
      expect(db.prepare('SELECT COUNT(*) FROM managed_assets').pluck().get()).toBe(2);
      expect(fs.readdirSync(root, { recursive: true, withFileTypes: true }).filter((entry) => entry.isFile())).toEqual([]);
    });
  });
});
