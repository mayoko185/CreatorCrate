import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createBookPrimaryImageRepository } from '../src/data/book-primary-image-repository.js';
import { createBookRepository } from '../src/data/book-repository.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { CatalogueReadError } from '../src/native/catalogue-client.js';
import { applicationLogsOf, loggerTo } from './helpers/application-logs.js';
import {
  BookPrimaryImageError,
  BOOK_PRIMARY_IMAGE_ERROR_CODES as CODES,
  createBookPrimaryImageService,
} from '../src/services/book-primary-image-service.js';
import { coverCoreOf } from './helpers/book-covers.js';
import { bookRecords } from './helpers/book-records.js';
import { openTestDatabase } from './helpers/database.js';

const KRITA = 'application/x-krita';

describe('book primary-image service', () => {
  let db;
  let assetRepository;
  let bookRepository;
  let primaryImageRepository;
  let core;
  let service;
  let project;

  const serviceOf = (options = {}) => createBookPrimaryImageService({
    ...core, db, assetRepository, bookRepository, bookPrimaryImageRepository: primaryImageRepository, ...options,
  });

  beforeEach(() => {
    db = openTestDatabase();
    assetRepository = createAssetRepository(db);
    bookRepository = createBookRepository(db);
    primaryImageRepository = createBookPrimaryImageRepository(db);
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

  const createBook = (title) => bookRepository.create({ title });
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

  function createDeferred() {
    let resolve;
    const promise = new Promise((nextResolve) => { resolve = nextResolve; });
    return { promise, resolve };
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

  describe('of a Krita document, which only its file decides', () => {
    let book;
    let asset;

    beforeEach(() => {
      book = createBook('Krita book');
      asset = createAsset(project.id, 'cover.kra', 'kra', KRITA);
    });

    it('selects one with a merged image, in this process', async () => {
      const previewProbe = vi.fn().mockResolvedValue({ quality: 'merged' });
      const select = vi.spyOn(primaryImageRepository, 'setPrimaryImageWithOutcome');

      expect(await serviceOf({ previewProbe }).setPrimaryImage(book.id, asset.id)).toEqual(selected(book, asset));
      expect(previewProbe).toHaveBeenCalledExactlyOnceWith(asset.project_id, expect.objectContaining({ id: asset.id, extension: 'kra' }));
      expect(select).toHaveBeenCalledOnce();
    });

    it.each([
      ['has no merged image', () => ({ quality: 'thumbnail' })],
      ['cannot be read', () => { throw new Error('unreadable'); }],
    ])('refuses one that %s', async (_, previewProbe) => {
      await expectCode(serviceOf({ previewProbe }).setPrimaryImage(book.id, asset.id), CODES.ASSET_UNSUPPORTED);
      await expectCode(service.setPrimaryImage(book.id, asset.id), CODES.ASSET_UNSUPPORTED);
      expect(coverOf(book)).toBeNull();
    });

    it('reads no file for anything else', async () => {
      const previewProbe = vi.fn();
      const archive = createAsset(project.id, 'cover.krz', 'krz', KRITA);
      await expectCode(serviceOf({ previewProbe }).setPrimaryImage(book.id, archive.id), CODES.ASSET_UNSUPPORTED);
      await serviceOf({ previewProbe }).setPrimaryImage(book.id, createAsset(project.id, 'plain.png').id);
      expect(previewProbe).not.toHaveBeenCalled();
    });

    it('checks the expected cover again once the file was read', async () => {
      const plain = createAsset(project.id, 'plain.png');
      const probe = createDeferred();
      const probed = serviceOf({ previewProbe: () => probe.promise });
      const pending = probed.setPrimaryImage(book.id, asset.id, { expectedSource: null });
      await service.setPrimaryImage(book.id, plain.id);
      probe.resolve({ quality: 'merged' });
      await expectCode(pending, CODES.STALE_SOURCE);
      expect(coverOf(book).id).toBe(plain.id);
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

  it('logs only authoritative changes across overlapping selections of one Krita document', async () => {
    const book = createBook('Overlapping selections');
    const asset = createAsset(project.id, 'cover.kra', 'kra', KRITA);
    const logs = applicationLogsOf(db);
    const probes = [createDeferred(), createDeferred()];
    let probed = 0;
    const logging = serviceOf({
      previewProbe: () => { probed += 1; return probes[probed - 1].promise; }, applicationLogger: loggerOver(logs),
    });

    const both = [logging.setPrimaryImage(book.id, asset.id), logging.setPrimaryImage(book.id, asset.id)];
    await vi.waitFor(() => expect(probed).toBe(2), { timeout: 30_000 });
    for (const probe of probes) probe.resolve({ quality: 'merged' });
    await Promise.all(both);
    expect(logs.findPage({ kind: 'activity' })).toHaveLength(1);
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
