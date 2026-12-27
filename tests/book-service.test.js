// The Book service over CreatorCrate Core itself (catalogue-core.js,
// catalogue-changes-core.js): what it reads, what it words of Core's
// refusals, and what it still decides in this process for a cover upload.
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createBookRepository } from '../src/data/book-repository.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import {
  BOOK_TITLE_MAX,
  BookContentIntegrityError,
  BookNotEmptyError,
  BookNotFoundError,
  BookValidationError,
  createBookService,
} from '../src/services/book-service.js';
import { bookRecords } from './helpers/book-records.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';

const MISSING_ID = 999999;

describe('book service', () => {
  let tmpDir;
  let db;
  let shelf;
  let service;
  let info;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-book-service-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    shelf = bookRecords(db);
    info = vi.fn();
    service = createBookService({
      reads: catalogueReadsOf(db).books,
      changes: catalogueChangesOf(db),
      bookRepository: createBookRepository(db),
      applicationLogger: { info },
    });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const events = () => info.mock.calls.map(([{ event, context }]) => [event, context]);
  const place = (bookId, type, id, order) => db.prepare(
    'INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES (?, ?, ?, ?)',
  ).run(bookId, type, id, order);
  const page = (bookId, title, chapterId = null, order = 0, content = '') => Number(db.prepare(
    'INSERT INTO notes (book_id, chapter_id, title, content, sort_order) VALUES (?, ?, ?, ?, ?)',
  ).run(bookId, chapterId, title, content, order).lastInsertRowid);
  const stored = (bookId) => db.prepare('SELECT item_type, item_id, sort_order FROM book_contents WHERE book_id = ? ORDER BY sort_order')
    .raw().all(bookId).map(([type, id, order]) => `${type}:${id}:${order}`);

  it('requires the Core reads and changes, and the repository of a cover upload', () => {
    expect(() => createBookService()).toThrow('requires the Core Book reads and changes');
    expect(() => createBookService({ reads: catalogueReadsOf(db).books, changes: catalogueChangesOf(db) }))
      .toThrow('requires a bookRepository dependency');
  });

  it('lists Books in the shelf order, with their Chapters in theirs, and gets one', async () => {
    const first = shelf.createBook({ title: 'First' });
    const second = shelf.createBook({ title: 'Second' });
    const north = shelf.createChapter({ bookId: first.id, title: 'North' });
    const south = shelf.createChapter({ bookId: first.id, title: 'South' });
    shelf.reorderBooks([second.id, first.id]);
    shelf.reorderChapters(first.id, [south.id, north.id]);
    expect(await service.listBooks()).toEqual([{ ...second, sort_order: 0 }, { ...first, sort_order: 1 }]);
    expect(await service.listBooksWithChapters()).toEqual([
      { book: { ...second, sort_order: 0 }, chapters: [] },
      { book: { ...first, sort_order: 1 }, chapters: [{ ...south, sort_order: 0 }, { ...north, sort_order: 1 }] },
    ]);
    expect(await service.getBook(first.id)).toEqual({ ...first, sort_order: 1 });
  });

  it('refuses an invalid ID and a missing Book wherever one is named', async () => {
    const calls = [
      (id) => service.getBook(id), (id) => service.getBookContents(id), (id) => service.listBookContents(id),
      (id) => service.updateBook(id, { title: 'A' }), (id) => service.deleteBook(id), (id) => service.reorderBookContents(id, []),
    ];
    for (const call of calls) {
      await expect(call(MISSING_ID)).rejects.toBeInstanceOf(BookNotFoundError);
      for (const id of [0, -1, 1.5, '1', null, undefined]) await expect(call(id)).rejects.toBeInstanceOf(BookValidationError);
    }
    // The Book is looked for before the title is judged.
    await expect(service.updateBook(MISSING_ID, { title: '' })).rejects.toBeInstanceOf(BookNotFoundError);
  });

  it('gives everything in a Book in the order of its contents, whatever else is ordered otherwise', async () => {
    const book = shelf.createBook({ title: 'Interleaved' });
    const other = shelf.createBook({ title: 'Other' });
    expect(await service.getBookContents(book.id)).toEqual({ book, contents: [], unplaced: 0 });
    const pageA = page(book.id, 'Page A', null, 40);
    place(book.id, 'page', pageA, 0);
    const chapterX = shelf.createChapter({ bookId: book.id, title: 'Chapter X' });
    const pageB = page(book.id, 'Page B', null, 2);
    place(book.id, 'page', pageB, 2);
    const chapterY = shelf.createChapter({ bookId: book.id, title: 'Chapter Y' });
    const late = page(book.id, 'Late', chapterX.id, 30, 'text');
    const early = page(book.id, 'Early', chapterX.id, 10);
    db.prepare('UPDATE chapters SET sort_order = 50 WHERE id = ?').run(chapterX.id);
    shelf.createChapter({ bookId: other.id, title: 'Elsewhere' });
    // The same numeric ID names a Chapter and a Page.
    expect(chapterX.id).toBe(pageA);

    const before = [stored(book.id), db.prepare('SELECT * FROM chapters').all(), db.prepare('SELECT * FROM notes').all()];
    const { contents, unplaced } = await service.getBookContents(book.id);
    expect(contents.map(({ type, id, sortOrder }) => `${type}:${id}:${sortOrder}`)).toEqual([
      `page:${pageA}:0`, `chapter:${chapterX.id}:1`, `page:${pageB}:2`, `chapter:${chapterY.id}:3`,
    ]);
    expect(contents[0].page).toEqual({
      id: pageA, book_id: book.id, chapter_id: null, title: 'Page A', sort_order: 40,
      created_at: expect.any(String), updated_at: expect.any(String),
    });
    expect(contents[1].chapter).toMatchObject({ id: chapterX.id, book_id: book.id, title: 'Chapter X', sort_order: 50 });
    expect(contents[1].pages.map(({ id }) => id)).toEqual([early, late]);
    expect(contents[3].pages).toEqual([]);
    expect(unplaced).toBe(0);
    expect(await service.listBookContents(book.id)).toEqual(contents);
    expect([stored(book.id), db.prepare('SELECT * FROM chapters').all(), db.prepare('SELECT * FROM notes').all()]).toEqual(before);

    // Texts are asked for by Page, and only of this Book.
    const foreign = page(other.id, 'Foreign', null, 0, 'not here');
    expect(await service.getPageTexts(book.id, [late, pageA, foreign])).toEqual(new Map([[pageA, ''], [late, 'text']]));
    expect(await service.getPageTexts(book.id, [])).toEqual(new Map());
    // More than one read asks for.
    const many = Array.from({ length: 230 }, (_, index) => page(book.id, `P${index}`, chapterY.id, index, `text ${index}`));
    const texts = await service.getPageTexts(book.id, many);
    expect([texts.size, texts.get(many[0]), texts.get(many[229])]).toEqual([230, 'text 0', 'text 229']);
  });

  it('fails for contents that name nothing, another Book’s records or a Page of a Chapter', async () => {
    const book = shelf.createBook({ title: 'Damaged' });
    const other = shelf.createBook({ title: 'Other' });
    const chapter = shelf.createChapter({ bookId: book.id, title: 'Chapter' });
    const foreignChapter = shelf.createChapter({ bookId: other.id, title: 'Foreign' });
    const foreignPage = page(other.id, 'Foreign');
    const nested = page(book.id, 'Nested', chapter.id);
    for (const [type, id, code] of [
      ['chapter', MISSING_ID, 'CONTENT_ITEM_NOT_FOUND'], ['page', MISSING_ID, 'CONTENT_ITEM_NOT_FOUND'],
      ['chapter', foreignChapter.id, 'CONTENT_BOOK_MISMATCH'], ['page', foreignPage, 'CONTENT_BOOK_MISMATCH'],
      ['page', nested, 'CONTENT_PAGE_NOT_DIRECT'],
    ]) {
      place(book.id, type, id, 9);
      const failure = await service.listBookContents(book.id).catch((error) => error);
      expect(failure).toBeInstanceOf(BookContentIntegrityError);
      expect(failure).toMatchObject({ code, status: 500 });
      db.prepare('DELETE FROM book_contents WHERE book_id = ? AND sort_order = 9').run(book.id);
    }
    // What the contents do not list is told, and hides nothing they do.
    page(book.id, 'Lost');
    expect(await service.getBookContents(book.id)).toMatchObject({ unplaced: 1, contents: [{ type: 'chapter', id: chapter.id }] });
  });

  it('orders mixed contents by typed identity, leaving other Books alone', async () => {
    const book = shelf.createBook({ title: 'Mixed' });
    const chapter = shelf.createChapter({ bookId: book.id, title: 'Chapter' });
    const direct = page(book.id, 'Page');
    place(book.id, 'page', direct, 1);
    const other = shelf.createBook({ title: 'Other' });
    shelf.createChapter({ bookId: other.id, title: 'Kept' });
    const untouched = stored(other.id);
    const items = [{ type: 'page', id: direct }, { type: 'chapter', id: chapter.id }];
    expect(await service.reorderBookContents(book.id, items)).toEqual({ count: 2, changed: true });
    expect(stored(book.id)).toEqual([`page:${direct}:0`, `chapter:${chapter.id}:1`]);
    expect(await service.reorderBookContents(book.id, items)).toEqual({ count: 2, changed: false });
    expect(stored(other.id)).toEqual(untouched);
    const errors = { orderedItems: 'Book content order must contain every current item exactly once.' };
    for (const wrong of [null, [items[0]], [items[0], items[0]], [...items, { type: 'page', id: 77 }], [items[0], { type: 'note', id: 1 }]]) {
      await expect(service.reorderBookContents(book.id, wrong)).rejects.toMatchObject({ name: 'BookValidationError', errors });
    }
    expect(events()).toEqual([['book.content.reordered', { bookId: book.id, affectedCount: 2 }]]);
  });

  it('validates a new Book’s title for its cover upload', () => {
    expect(service.validateCreateBook({ title: '  A title  ' })).toEqual({ title: 'A title' });
    const refused = (input) => {
      try { service.validateCreateBook(input); } catch (error) { return error.errors; }
      return null;
    };
    expect(refused({ title: '   ' })).toEqual({ title: 'Title is required.' });
    expect(refused({ title: 'x'.repeat(BOOK_TITLE_MAX + 1) })).toEqual({ title: `Title must be ${BOOK_TITLE_MAX} characters or fewer.` });
    expect(refused({ title: ['a'] })).toEqual({ title: 'Title must be a string.' });
    expect(refused(null)).toEqual({ input: 'Input must be an object.' });
    const book = shelf.createBook({ title: 'Kept' });
    expect(service.validateUpdateBook(book.id, {})).toEqual({ title: 'Kept' });
    expect(() => service.validateUpdateBook(MISSING_ID, {})).toThrow(BookNotFoundError);
  });

  it('gives a Book another title, or keeps its own, and logs only a change', async () => {
    const book = shelf.createBook({ title: 'Before' });
    expect(await service.updateBook(book.id, { title: '  After \u00a0' })).toMatchObject({ id: book.id, title: 'After' });
    expect(await service.updateBook(book.id, {})).toMatchObject({ title: 'After' });
    expect(await service.updateBook(book.id, { title: 'After' })).toMatchObject({ title: 'After' });
    for (const [title, message] of [
      [' ', 'Title is required.'], ['x'.repeat(201), 'Title must be 200 characters or fewer.'],
      [['a', 'b'], 'Title must be a string.'], [7, 'Title must be a string.'],
    ]) {
      await expect(service.updateBook(book.id, { title })).rejects.toMatchObject({ name: 'BookValidationError', errors: { title: message } });
    }
    await expect(service.updateBook(book.id, null)).rejects.toBeInstanceOf(BookValidationError);
    expect(shelf.getBook(book.id).title).toBe('After');
    expect(events()).toEqual([['book.updated', { bookId: book.id }]]);
  });

  it('orders the whole shelf and refuses any other list', async () => {
    const [a, b, c] = ['A', 'B', 'C'].map((title) => shelf.createBook({ title }).id);
    expect(await service.reorderBooks([c, a, b])).toEqual({ count: 3, changed: true });
    expect(await service.reorderBooks([c, a, b])).toEqual({ count: 3, changed: false });
    expect(shelf.listBooks().map(({ id }) => id)).toEqual([c, a, b]);
    for (const wrong of [[a, b], [a, a, b], [a, b, c, MISSING_ID], [a, b, MISSING_ID]]) {
      await expect(service.reorderBooks(wrong)).rejects.toMatchObject({
        name: 'BookValidationError', errors: { orderedIds: 'Book order must contain every current book exactly once.' },
      });
    }
    for (const wrong of [null, 'x', [0], ['1'], [1.5]]) await expect(service.reorderBooks(wrong)).rejects.toBeInstanceOf(BookValidationError);
    expect(events()).toEqual([['book.reordered', { affectedCount: 3 }]]);
  });

  it('deletes only a Book that holds nothing and closes the gap', async () => {
    const [a, b, c] = ['A', 'B', 'C'].map((title) => shelf.createBook({ title }));
    const chapter = shelf.createChapter({ bookId: a.id, title: 'Chapter' });
    place(b.id, 'page', page(b.id, 'Page'), 0);
    for (const { id } of [a, b]) {
      await expect(service.deleteBook(id)).rejects.toBeInstanceOf(BookNotEmptyError);
      await expect(service.deleteBook(id)).rejects.toMatchObject({ status: 409, code: 'BOOK_NOT_EMPTY' });
    }
    shelf.deleteChapter(chapter.id);
    expect(await service.deleteBook(a.id)).toEqual(a);
    expect(shelf.listBooks().map(({ id, sort_order: order }) => [id, order])).toEqual([[b.id, 0], [c.id, 1]]);
    expect(events()).toEqual([['book.deleted', { bookId: a.id }]]);
  });

  it('passes on what could not be done or confirmed and logs nothing of it', async () => {
    const failure = new CatalogueChangeError('uncertain');
    const changes = Object.fromEntries(['updateBook', 'reorderBooks', 'deleteBook', 'reorderBookContents'].map((name) => [
      name, () => Promise.reject(failure),
    ]));
    const failing = createBookService({ reads: catalogueReadsOf(db).books, changes, bookRepository: {}, applicationLogger: { info } });
    for (const call of [
      () => failing.updateBook(1, { title: 'A' }), () => failing.reorderBooks([1]), () => failing.deleteBook(1),
      () => failing.reorderBookContents(1, []),
    ]) await expect(call()).rejects.toBe(failure);
    expect(info).not.toHaveBeenCalled();
  });
});
