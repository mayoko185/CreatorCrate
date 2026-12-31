import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { bookRecords } from './helpers/book-records.js';
import { createProjectRepository } from './helpers/project-records.js';
import { CatalogueChangeError, CatalogueChangeRefusal } from '../src/native/catalogue-changes.js';
import { CatalogueReadError } from '../src/native/catalogue-client.js';
import { applicationLogsOf, loggerTo } from './helpers/application-logs.js';
import {
  BookPrimaryImageError,
  BOOK_PRIMARY_IMAGE_ERROR_CODES as CODES,
  createBookPrimaryImageService,
} from '../src/services/book-primary-image-service.js';
import { coverCoreOf } from './helpers/book-covers.js';
import { openTestDatabase } from './helpers/database.js';

const KRITA = 'application/x-krita';

describe('book primary-image service', () => {
  let db;
  let assetRepository;
  let core;
  let service;
  let project;

  const serviceOf = (options = {}) => createBookPrimaryImageService({ ...core, ...options });

  beforeEach(() => {
    db = openTestDatabase();
    assetRepository = createAssetRepository(db);
    core = coverCoreOf(db);
    service = serviceOf();
    project = createProject('Book image assets');
  });

  afterEach(() => {
    closeDatabase(db);
    db = undefined;
  });

  function createProject(title, { archived = false } = {}) {
    const created = createProjectRepository(db).create({
      title,
      slug: title.toLowerCase().replaceAll(' ', '-'),
      description: '',
      notes: '',
      status: 'tbd',
      priority: 'normal',
      plannedDate: null,
      publishedDate: null,
      patreonUrl: null,
      projectType: 'images',
    });
    if (archived) {
      db.prepare("UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = ?").run(created.id);
    }
    return created;
  }

  const createBook = (title) => bookRecords(db).createBook({ title });
  const coverOf = (book) => bookRecords(db).coverOf(book.id);
  const selected = (book, asset) => ({
    book_id: book.id, asset_id: asset.id, managed_asset_id: null, source: { kind: 'project_asset', id: asset.id },
  });

  function createAsset(projectId, relativePath, extension = 'png', mimeType = 'image/png') {
    return assetRepository.upsert(projectId, relativePath, {
      filename: path.basename(relativePath),
      extension,
      mimeType,
      sizeBytes: 100,
      modifiedAt: '2026-08-24T12:00:00.000Z',
    });
  }

  async function expectCode(promise, code) {
    const err = await promise.then(() => { throw new Error(`Expected ${code} error.`); }, (reason) => reason);
    expect(err).toBeInstanceOf(BookPrimaryImageError);
    expect(err.code).toBe(code);
    return err;
  }

  function loggerOver(repository, now = 1) {
    return loggerTo((record) => repository.insert(record), { now: () => now });
  }

  it('sets a present supported image and retrieves the selected asset', async () => {
    const book = createBook('Present image');
    const asset = createAsset(project.id, 'cover.png');

    expect(await service.setPrimaryImage(book.id, asset.id)).toEqual(selected(book, asset));
    expect(await service.getPrimaryImage(book.id)).toMatchObject({
      id: asset.id, project_id: project.id, relative_path: 'cover.png', is_present: 1,
    });
    expect(await service.getPrimaryImageSource(book.id)).toEqual({ kind: 'project_asset', id: asset.id });
  });

  it('replaces a book selection and permits one asset of any project for multiple books', async () => {
    const firstBook = createBook('First book');
    const secondBook = createBook('Second book');
    const firstAsset = createAsset(project.id, 'first.png');
    const shared = createAsset(createProject('Archived image project', { archived: true }).id, 'shared.png');

    await service.setPrimaryImage(firstBook.id, firstAsset.id);
    await service.setPrimaryImage(firstBook.id, shared.id);
    await service.setPrimaryImage(secondBook.id, shared.id);

    expect([coverOf(firstBook), coverOf(secondBook)].map(({ id }) => id)).toEqual([shared.id, shared.id]);
    expect(db.prepare('SELECT COUNT(*) FROM book_primary_images').pluck().get()).toBe(2);
  });

  it('returns typed book and asset validation errors', async () => {
    const book = createBook('Known book');
    const asset = createAsset(project.id, 'known.png');

    await expectCode(service.setPrimaryImage(999999, asset.id), CODES.BOOK_NOT_FOUND);
    await expectCode(service.setPrimaryImage(book.id, 999999), CODES.ASSET_NOT_FOUND);
    await expectCode(service.setPrimaryImage('1', asset.id), CODES.INVALID_ID);
    await expectCode(service.getPrimaryImageSource(999999), CODES.BOOK_NOT_FOUND);
    await expectCode(service.clearPrimaryImage(999999, asset.id), CODES.BOOK_NOT_FOUND);
  });

  it('rejects missing and unsupported assets as new selections', async () => {
    const book = createBook('Asset validation');
    const missing = createAsset(project.id, 'missing.png');
    const text = createAsset(project.id, 'notes.txt', 'txt', 'text/plain');
    assetRepository.markAllMissing(project.id);
    assetRepository.restorePresent(project.id, ['notes.txt']);

    await expectCode(service.setPrimaryImage(book.id, missing.id), CODES.ASSET_MISSING);
    await expectCode(service.setPrimaryImage(book.id, text.id), CODES.ASSET_UNSUPPORTED);
    expect(coverOf(book)).toBeNull();
  });

  it('selects only from the cover that was expected', async () => {
    const book = createBook('Expected');
    const [first, second] = ['first.png', 'second.png'].map((name) => createAsset(project.id, name));

    await service.setPrimaryImage(book.id, first.id, { expectedSource: null });
    await expectCode(service.setPrimaryImage(book.id, second.id, { expectedSource: null }), CODES.STALE_SOURCE);
    await expectCode(service.setPrimaryImage(book.id, second.id, { expectedSource: undefined }), CODES.INVALID_ID);
    expect(coverOf(book).id).toBe(first.id);
    await service.setPrimaryImage(book.id, second.id, { expectedSource: { kind: 'project_asset', id: first.id } });
    expect(coverOf(book).id).toBe(second.id);
  });

  // What Core makes of the documents themselves: krita-selection-core.test.js.
  describe('of a Krita document, which only its file decides', () => {
    let book;
    let asset;

    beforeEach(() => {
      book = createBook('Krita book');
      asset = createAsset(project.id, 'cover.kra', 'kra', KRITA);
    });

    const documentsOf = (selectBookCover) => serviceOf({ documents: { selectBookCover } });

    it('has Core select it, with the cover that is expected', async () => {
      const select = vi.fn(async () => ({ changed: true, project_id: asset.project_id }));
      expect(await documentsOf(select).setPrimaryImage(book.id, asset.id)).toEqual(selected(book, asset));
      expect(select).toHaveBeenLastCalledWith(book.id, asset.id, {});
      await documentsOf(select).setPrimaryImage(book.id, asset.id, { expectedSource: null });
      expect(select).toHaveBeenLastCalledWith(book.id, asset.id, { expected: null });
      expect(select).toHaveBeenCalledTimes(2);
    });

    it('asks for nothing of the kind for any other asset', async () => {
      const select = vi.fn();
      const archive = createAsset(project.id, 'cover.krz', 'krz', KRITA);
      await expectCode(documentsOf(select).setPrimaryImage(book.id, archive.id), CODES.ASSET_UNSUPPORTED);
      await documentsOf(select).setPrimaryImage(book.id, createAsset(project.id, 'plain.png').id);
      await expectCode(documentsOf(select).setPrimaryImage(book.id, asset.id, { expectedSource: null }), CODES.STALE_SOURCE);
      expect(select).not.toHaveBeenCalled();
    });

    it.each([
      ['ASSET_UNSUPPORTED', 422], ['SOURCE_CHANGED', 409], ['STALE_SOURCE', 409], ['ASSET_MISSING', 422],
      ['ASSET_NOT_FOUND', 404], ['BOOK_NOT_FOUND', 404],
    ])('tells its refusal %s as its own', async (code, status) => {
      const refusing = documentsOf(async () => { throw new CatalogueChangeRefusal('select_cover', code); });
      const error = await expectCode(refusing.setPrimaryImage(book.id, asset.id), code);
      expect(error.status).toBe(status);
      expect(coverOf(book)).toBeNull();
    });

    it.each([['not_performed', { failed: true }], ['uncertain', {}]])('keeps an answer of %s apart from a refusal', async (disposition, options) => {
      const unanswered = new CatalogueChangeError(disposition, options);
      await expect(documentsOf(async () => { throw unanswered; }).setPrimaryImage(book.id, asset.id)).rejects.toBe(unanswered);
    });
  });

  it('uses guarded clear semantics and retains a newer selection after a stale clear', async () => {
    const book = createBook('Guarded clear');
    const [first, second] = ['first.png', 'second.png'].map((name) => createAsset(project.id, name));
    await service.setPrimaryImage(book.id, first.id);
    await service.setPrimaryImage(book.id, second.id);

    const stale = await expectCode(service.clearPrimaryImage(book.id, first.id), CODES.STALE_CLEAR);
    expect(stale.message).toBe(`Primary image selection for book ${book.id} no longer matches asset ${first.id}.`);
    expect(coverOf(book).id).toBe(second.id);
    expect(await service.clearPrimaryImage(book.id, second.id)).toBe(true);
    expect(await service.getPrimaryImage(book.id)).toBeUndefined();
    await expectCode(service.clearPrimaryImage(book.id, second.id), CODES.STALE_CLEAR);
  });

  it('logs only effective selections and clears, with no title', async () => {
    const book = createBook('Activity book title must not be logged');
    const asset = createAsset(project.id, 'activity.png');
    const logs = applicationLogsOf(db);
    const logging = serviceOf({ applicationLogger: loggerOver(logs) });

    await logging.setPrimaryImage(book.id, asset.id);
    await logging.setPrimaryImage(book.id, asset.id);
    await logging.clearPrimaryImage(book.id, asset.id);
    await expectCode(logging.clearPrimaryImage(book.id, asset.id), CODES.STALE_CLEAR);

    const records = logs.findPage({ kind: 'activity' });
    expect(records.map((record) => record.event)).toEqual(['book.primary_image.cleared', 'book.primary_image.set']);
    expect(records[1]).toMatchObject({ level: 'info', kind: 'activity', subsystem: 'notes', project_id: project.id });
    expect(JSON.parse(records[1].context_json)).toEqual({ bookId: book.id, assetId: asset.id });
    expect(`${records[1].message}${records[1].context_json}`).not.toContain('Activity book title');
  });

  it('logs a document that became the cover, and none that was it already', async () => {
    const book = createBook('Selected twice');
    const asset = createAsset(project.id, 'cover.kra', 'kra', KRITA);
    const logs = applicationLogsOf(db);
    const answers = [{ changed: true, project_id: project.id }, { changed: false, project_id: project.id }];
    const logging = serviceOf({ documents: { selectBookCover: async () => answers.shift() }, applicationLogger: loggerOver(logs) });
    await logging.setPrimaryImage(book.id, asset.id);
    await logging.setPrimaryImage(book.id, asset.id);
    expect(logs.findPage({ kind: 'activity' }).map((record) => record.project_id)).toEqual([project.id]);
  });

  it('isolates logger failures from an authoritative primary-image selection', async () => {
    const book = createBook('Logger isolation');
    const asset = createAsset(project.id, 'logger.png');
    const logging = serviceOf({ applicationLogger: { info: vi.fn(() => { throw new Error('forced logger failure'); }) } });

    expect(await logging.setPrimaryImage(book.id, asset.id)).toEqual(selected(book, asset));
    expect(coverOf(book).id).toBe(asset.id);
  });

  it('attaches none, available, and unavailable primary-image models in input order with one read', async () => {
    const [none, available, unavailable] = ['No image', 'Available image', 'Unavailable image'].map(createBook);
    await service.setPrimaryImage(available.id, createAsset(project.id, 'available.png').id);
    await service.setPrimaryImage(unavailable.id, createAsset(project.id, 'unavailable.png').id);
    assetRepository.markAllMissing(project.id);
    assetRepository.restorePresent(project.id, ['available.png']);
    const covers = vi.fn(core.reads.covers);

    const books = await serviceOf({ reads: { ...core.reads, covers } })
      .attachPrimaryImages([unavailable, none, { ...none, id: 999999 }, available]);

    expect(books.map((book) => book.id)).toEqual([unavailable.id, none.id, 999999, available.id]);
    expect(books.map((book) => book.primaryImage.state)).toEqual(['unavailable', 'none', 'none', 'available']);
    expect(books.every((book) => book.primaryImage.provenance === null)).toBe(true);
    expect(covers).toHaveBeenCalledOnce();
    expect(await service.attachPrimaryImages([])).toEqual([]);
  });

  it('asks for the covers of a shelf of any size', async () => {
    db.prepare(`WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2100)
      INSERT INTO books (title, sort_order) SELECT 'b', i FROM n`).run();
    const last = db.prepare('SELECT * FROM books ORDER BY id DESC LIMIT 1').get();
    const asset = createAsset(project.id, 'last.png');
    bookRecords(db).selectCover(last.id, asset.id);
    const books = await service.attachPrimaryImages(db.prepare('SELECT * FROM books ORDER BY id').all());
    expect(books).toHaveLength(2100);
    expect(books.filter((book) => book.primaryImage.selectedAssetId === asset.id).map((book) => book.id)).toEqual([last.id]);
  });

  it('keeps what Core could not answer apart from a refusal', async () => {
    const book = createBook('Unanswered');
    const unread = new CatalogueReadError(503, 'catalogue_unavailable', 'later');
    const unwritten = new CatalogueChangeError('uncertain');
    const failing = serviceOf({
      reads: { ...core.reads, covers: async () => { throw unread; }, coveredBy: async () => { throw unread; } },
      changes: { selectBookCover: async () => { throw unwritten; }, clearBookCover: async () => { throw unwritten; } },
    });
    await expect(failing.attachPrimaryImages([book])).rejects.toBe(unread);
    await expect(failing.listBooksForAsset(1)).rejects.toBe(unread);
    await expect(failing.setPrimaryImage(book.id, 1)).rejects.toBe(unwritten);
    await expect(failing.clearPrimaryImage(book.id, 1)).rejects.toBe(unwritten);
    const broken = await expectCode(serviceOf({
      reads: { ...core.reads, covers: async () => { throw new TypeError('broken'); } },
    }).getPrimaryImageSource(book.id), CODES.DATABASE_ERROR);
    expect(broken.message).toBe('Primary image operation failed due to a database error.');
  });

  it('lists the Books using an asset in the shelf’s order, and only those', async () => {
    const [first, second, unused] = ['First selection', 'Second selection', 'Unused selection'].map(createBook);
    const asset = createAsset(project.id, 'shared.png');
    for (const book of [first, second]) bookRecords(db).selectCover(book.id, asset.id);
    bookRecords(db).reorderBooks([unused.id, second.id, first.id]);

    expect((await service.listBooksForAsset(asset.id)).map((book) => [book.id, book.title]))
      .toEqual([[second.id, 'Second selection'], [first.id, 'First selection']]);
    expect(await service.listBooksForAsset(999999)).toEqual([]);
  });
});
