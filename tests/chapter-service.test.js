// The Chapter service over CreatorCrate Core itself (catalogue-core.js,
// catalogue-changes-core.js).
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { BookNotFoundError } from '../src/services/book-service.js';
import {
  CHAPTER_TITLE_MAX,
  ChapterNotEmptyError,
  ChapterNotFoundError,
  ChapterValidationError,
  createChapterService,
} from '../src/services/chapter-service.js';
import { bookRecords } from './helpers/book-records.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';

const MISSING_ID = 999999;

describe('chapter service', () => {
  let tmpDir;
  let db;
  let shelf;
  let service;
  let info;
  let book;
  let other;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-chapter-service-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    shelf = bookRecords(db);
    info = vi.fn();
    service = createChapterService({ reads: catalogueReadsOf(db).books, changes: catalogueChangesOf(db), applicationLogger: { info } });
    book = shelf.createBook({ title: 'Book' });
    other = shelf.createBook({ title: 'Other' });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const events = () => info.mock.calls.map(([{ event, context }]) => [event, context]);
  const chapters = (...titles) => titles.map((title) => shelf.createChapter({ bookId: book.id, title }));
  const contents = (bookId) => shelf.listBookContents(bookId).map(({ type, id, sortOrder }) => `${type}:${id}:${sortOrder}`);

  it('requires the Core reads and changes', () => {
    expect(() => createChapterService()).toThrow('requires the Core Book reads and changes');
  });

  it('lists the Chapters of a Book in their order and gets one with its Book', async () => {
    const [first, second] = chapters('First', 'Second');
    shelf.reorderChapters(book.id, [second.id, first.id]);
    expect(await service.listChapters(book.id)).toEqual([{ ...second, sort_order: 0 }, { ...first, sort_order: 1 }]);
    expect(await service.listChapters(other.id)).toEqual([]);
    expect(await service.getChapter(second.id)).toEqual({ ...second, sort_order: 0 });
    expect(await service.getChapterWithBook(first.id)).toEqual({ chapter: { ...first, sort_order: 1 }, book });
  });

  it('refuses invalid IDs and tells a missing Book from a missing Chapter', async () => {
    for (const call of [(id) => service.getChapter(id), (id) => service.updateChapter(id, { title: '' }), (id) => service.deleteChapter(id)]) {
      await expect(call(MISSING_ID)).rejects.toBeInstanceOf(ChapterNotFoundError);
      for (const id of [0, 1.5, '1', null]) await expect(call(id)).rejects.toMatchObject({ errors: { id: 'id must be a positive integer.' } });
    }
    for (const call of [(id) => service.listChapters(id), (id) => service.reorderChapters(id, [])]) {
      await expect(call(MISSING_ID)).rejects.toBeInstanceOf(BookNotFoundError);
      for (const id of [0, 1.5, '1', null]) await expect(call(id)).rejects.toMatchObject({ errors: { bookId: 'bookId must be a positive integer.' } });
    }
  });

  it('gives a Chapter another title, or keeps its own, and logs only a change', async () => {
    const [chapter] = chapters('Before');
    expect(await service.updateChapter(chapter.id, { title: ' After ' })).toMatchObject({ id: chapter.id, book_id: book.id, title: 'After' });
    expect(await service.updateChapter(chapter.id, {})).toMatchObject({ title: 'After' });
    for (const [title, message] of [
      ['\t', 'Title is required.'], ['x'.repeat(CHAPTER_TITLE_MAX + 1), `Title must be ${CHAPTER_TITLE_MAX} characters or fewer.`],
      [{ a: 1 }, 'Title must be a string.'],
    ]) {
      const refused = await service.updateChapter(chapter.id, { title }).catch((error) => error);
      expect(refused).toBeInstanceOf(ChapterValidationError);
      expect(refused.errors).toEqual({ title: message });
    }
    await expect(service.updateChapter(chapter.id, [])).rejects.toBeInstanceOf(ChapterValidationError);
    expect(events()).toEqual([['chapter.updated', { bookId: book.id, chapterId: chapter.id }]]);
  });

  it('orders all Chapters of one Book among themselves, not its contents', async () => {
    const [a, b] = chapters('A', 'B');
    const foreign = shelf.createChapter({ bookId: other.id, title: 'Foreign' });
    const placed = contents(book.id);
    expect(await service.reorderChapters(book.id, [b.id, a.id])).toEqual({ count: 2, changed: true });
    expect(await service.reorderChapters(book.id, [b.id, a.id])).toEqual({ count: 2, changed: false });
    expect(shelf.listChapters(book.id).map(({ id }) => id)).toEqual([b.id, a.id]);
    expect(contents(book.id)).toEqual(placed);
    for (const wrong of [[a.id], [a.id, a.id], [a.id, foreign.id], [a.id, b.id, foreign.id]]) {
      await expect(service.reorderChapters(book.id, wrong)).rejects.toMatchObject({
        name: 'ChapterValidationError', errors: { orderedIds: 'Chapter order must contain every current chapter exactly once.' },
      });
    }
    for (const wrong of [null, [0], ['1']]) await expect(service.reorderChapters(book.id, wrong)).rejects.toBeInstanceOf(ChapterValidationError);
    expect(events()).toEqual([['chapter.reordered', { bookId: book.id, affectedCount: 2 }]]);
  });

  it('deletes only a Chapter without Pages, with its place in the contents', async () => {
    const [a, b, c] = chapters('A', 'B', 'C');
    db.prepare("INSERT INTO notes (book_id, chapter_id, title) VALUES (?, ?, 'Page')").run(book.id, c.id);
    await expect(service.deleteChapter(c.id)).rejects.toBeInstanceOf(ChapterNotEmptyError);
    await expect(service.deleteChapter(c.id)).rejects.toMatchObject({ status: 409, code: 'CHAPTER_NOT_EMPTY' });
    expect(await service.deleteChapter(a.id)).toEqual(a);
    expect(contents(book.id)).toEqual([`chapter:${b.id}:0`, `chapter:${c.id}:1`]);
    expect(shelf.listChapters(book.id).map(({ sort_order: order }) => order)).toEqual([0, 1]);
    expect(events()).toEqual([['chapter.deleted', { bookId: book.id, chapterId: a.id }]]);
  });

  it('deletes nothing of a Chapter its Book does not list', async () => {
    const [a] = chapters('A');
    db.prepare('DELETE FROM book_contents WHERE item_id = ?').run(a.id);
    const failure = await service.deleteChapter(a.id).catch((error) => error);
    expect(failure).toBeInstanceOf(CatalogueChangeError);
    expect(failure).toMatchObject({ disposition: 'not_performed', status: 500 });
    expect(shelf.getChapter(a.id)).toEqual(a);
    expect(info).not.toHaveBeenCalled();
  });
});
