import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createBookRepository } from '../src/data/book-repository.js';
import { applicationLogsOf, loggerOver } from './helpers/application-logs.js';
import { createBookService } from '../src/services/book-service.js';
import { createChapterService } from '../src/services/chapter-service.js';
import { bookRecords } from './helpers/book-records.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';
import { noteRecords, noteServiceOf } from './helpers/note-records.js';

describe('Notes hierarchy activity logging', () => {
  let tmpDir;
  let db;
  let bookRepository;
  let applicationLogs;
  let bookService;
  let chapterService;
  let noteService;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-notes-activity-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    bookRepository = createBookRepository(db);
    applicationLogs = applicationLogsOf(db);
    const applicationLogger = loggerOver(db, { now: () => 1 });
    bookService = createBookService({
      reads: catalogueReadsOf(db).books,
      changes: catalogueChangesOf(db),
      bookRepository,
      applicationLogger,
    });
    chapterService = createChapterService({
      reads: catalogueReadsOf(db).books,
      changes: catalogueChangesOf(db),
      applicationLogger,
    });
    noteService = noteServiceOf(db, { applicationLogger });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // A Book, a Chapter or a Page as its keyed creation makes and then records it.
  function createBook(input) {
    const book = bookRecords(db).createBook(input);
    bookService.recordBookCreatedActivity(book);
    return book;
  }
  function createChapter(input) {
    const chapter = bookRecords(db).createChapter(input);
    chapterService.recordChapterCreatedActivity({ id: chapter.id, bookId: chapter.book_id });
    return chapter;
  }

  function createNote(input, service = noteService) {
    const note = noteRecords(db).createNote(input);
    service.recordNoteCreatedActivity({ id: note.id, bookId: note.book_id, chapterId: note.chapter_id });
    return note;
  }

  function records(event) {
    return applicationLogs.findPage({ kind: 'activity' })
      .filter((record) => !event || record.event === event);
  }

  it('records committed Book, chapter, and Note mutations once with safe identifiers only', async () => {
    const book = createBook({ title: 'Book title must not be logged' });
    const otherBook = createBook({ title: 'Other book' });
    await bookService.updateBook(book.id, { title: '  Renamed book  ' });
    await bookService.updateBook(book.id, { title: 'Renamed book' });
    await bookService.reorderBooks([otherBook.id, book.id]);
    await bookService.reorderBooks([otherBook.id, book.id]);

    const chapter = createChapter({ bookId: book.id, title: 'Chapter title must not be logged' });
    const otherChapter = createChapter({ bookId: book.id, title: 'Other chapter' });
    await chapterService.updateChapter(chapter.id, { title: '  Renamed chapter  ' });
    await chapterService.updateChapter(chapter.id, { title: 'Renamed chapter' });
    await chapterService.reorderChapters(book.id, [otherChapter.id, chapter.id]);
    await chapterService.reorderChapters(book.id, [otherChapter.id, chapter.id]);

    const directPage = createNote({
      bookId: book.id,
      title: 'Direct title must not be logged',
      content: 'Direct content must not be logged',
    });
    const contents = bookRecords(db).listBookContents(book.id)
      .map(({ type, id }) => ({ type, id }))
      .reverse();
    await bookService.reorderBookContents(book.id, contents);
    await bookService.reorderBookContents(book.id, contents);

    const note = createNote({
      chapterId: chapter.id,
      title: 'Note title must not be logged',
      content: 'Note content must not be logged',
    });
    await noteService.updateNote(note.id, { title: '  Updated note  ', content: 'Updated body' });
    await noteService.updateNote(note.id, { title: 'Updated note', content: 'Updated body' });
    await noteService.moveNoteToChapter(note.id, otherChapter.id);
    await noteService.moveNoteToChapter(note.id, otherChapter.id);
    const secondNote = createNote({ chapterId: otherChapter.id, title: 'Second', content: '' });
    await noteService.reorderNotes(otherChapter.id, [secondNote.id, note.id]);
    await noteService.reorderNotes(otherChapter.id, [secondNote.id, note.id]);

    const secondDirectPage = createNote({ bookId: book.id, title: 'Second direct', content: '' });
    await noteService.reorderBookPages(book.id, [secondDirectPage.id, directPage.id]);
    await noteService.reorderBookPages(book.id, [secondDirectPage.id, directPage.id]);

    const deletedNote = createNote({ chapterId: otherChapter.id, title: 'Delete note', content: '' });
    await noteService.deleteNote(deletedNote.id);
    const deletedChapter = createChapter({ bookId: book.id, title: 'Delete chapter' });
    await chapterService.deleteChapter(deletedChapter.id);
    const deletedBook = createBook({ title: 'Delete book' });
    await bookService.deleteBook(deletedBook.id);

    expect(records().map((record) => record.event)).toEqual(expect.arrayContaining([
      'book.created', 'book.updated', 'book.reordered', 'book.content.reordered', 'book.deleted',
      'chapter.created', 'chapter.updated', 'chapter.reordered', 'chapter.deleted',
      'note.created', 'note.updated', 'note.moved', 'note.reordered', 'note.deleted',
    ]));
    expect(records('book.updated')).toHaveLength(1);
    expect(records('book.reordered')).toHaveLength(1);
    expect(records('book.content.reordered')).toHaveLength(1);
    expect(records('chapter.updated')).toHaveLength(1);
    expect(records('chapter.reordered')).toHaveLength(1);
    expect(records('note.updated')).toHaveLength(1);
    expect(records('note.moved')).toHaveLength(1);
    expect(records('note.reordered')).toHaveLength(2);

    const bookCreatedRecord = records('book.created')
      .find((record) => record.context_json.includes(`\"bookId\":${book.id}`));
    expect(bookCreatedRecord).toMatchObject({ level: 'info', kind: 'activity', subsystem: 'notes' });
    expect(JSON.parse(bookCreatedRecord.context_json)).toEqual({ bookId: book.id });
    const chapterCreatedRecord = records('chapter.created')
      .find((record) => record.context_json.includes(`\"chapterId\":${chapter.id}`));
    expect(JSON.parse(chapterCreatedRecord.context_json)).toEqual({
      bookId: book.id,
      chapterId: chapter.id,
    });
    expect(JSON.parse(records('note.created').find((record) => record.context_json.includes(`\"noteId\":${note.id}`)).context_json)).toEqual({
      bookId: book.id,
      chapterId: chapter.id,
      noteId: note.id,
    });
    expect(JSON.parse(records('note.moved')[0].context_json)).toEqual({
      bookId: book.id,
      chapterId: chapter.id,
      noteId: note.id,
      destinationBookId: book.id,
      destinationChapterId: otherChapter.id,
    });

    const persistedActivity = records().map((record) => `${record.message}${record.context_json}`).join('\n');
    expect(persistedActivity).not.toContain('must not be logged');
    expect(persistedActivity).not.toContain('Updated body');
  });

  it('does not emit success events for failures and isolates a failing logger', async () => {
    await expect(bookService.deleteBook(999999)).rejects.toThrow();
    await expect(chapterService.deleteChapter(999999)).rejects.toThrow();
    await expect(noteService.deleteNote(999999)).rejects.toThrow();
    expect(records()).toEqual([]);

    const failingLogger = { info: vi.fn(() => { throw new Error('log persistence unavailable'); }) };
    const isolatedBookService = createBookService({
      reads: catalogueReadsOf(db).books,
      changes: catalogueChangesOf(db),
      bookRepository,
      applicationLogger: failingLogger,
    });
    const isolatedChapterService = createChapterService({
      reads: catalogueReadsOf(db).books,
      changes: catalogueChangesOf(db),
      applicationLogger: failingLogger,
    });
    const isolatedNoteService = noteServiceOf(db, { applicationLogger: failingLogger });

    const book = createBook({ title: 'Logger isolation' });
    const chapter = createChapter({ bookId: book.id, title: 'Logger isolation' });
    failingLogger.info.mockClear();
    isolatedBookService.recordBookCreatedActivity(book);
    isolatedChapterService.recordChapterCreatedActivity({ id: chapter.id, bookId: book.id });
    expect(await isolatedChapterService.updateChapter(chapter.id, { title: 'Told all the same' })).toMatchObject({ title: 'Told all the same' });
    const note = createNote({ chapterId: chapter.id, title: 'Logger isolation', content: '' }, isolatedNoteService);

    expect(note.id).toBeTypeOf('number');
    expect(failingLogger.info).toHaveBeenCalledTimes(4);
  });

});
