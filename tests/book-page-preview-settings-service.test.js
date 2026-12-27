import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { closeDatabase } from '../src/db.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import {
  BookPagePreviewSettingsError,
  createBookPagePreviewSettingsService,
} from '../src/services/book-page-preview-settings-service.js';
import { PageDefaultValidationError } from '../src/services/page-defaults-service.js';
import { bookRecords } from './helpers/book-records.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';
import { noteRecords } from './helpers/note-records.js';

const NAVIGATION = 'page_defaults.book_detail.navigation';

describe('Book Page-preview settings service', () => {
  let db;
  let books;
  let pages;
  let settings;
  let service;

  beforeEach(() => {
    db = openTestDatabase();
    books = bookRecords(db);
    pages = noteRecords(db);
    settings = { refresh: vi.fn(async () => {}) };
    service = createBookPagePreviewSettingsService({
      reads: catalogueReadsOf(db).books, changes: catalogueChangesOf(db), settings,
    });
  });

  afterEach(() => closeDatabase(db));

  const navigation = () => db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(NAVIGATION);
  const random = (randomCount) => ({ mode: 'random', randomCount, selectedPageIds: [] });
  const chosen = (...selectedPageIds) => ({ mode: 'selected', randomCount: 5, selectedPageIds });

  it('resolves absence to Random/5/empty without inserting a row', async () => {
    const book = books.createBook({ title: 'Defaults' });

    expect(await service.getBookPagePreviewSettings(book.id)).toEqual(random(5));
    expect(db.prepare('SELECT COUNT(*) FROM book_page_preview_settings').pluck().get()).toBe(0);
    await expect(service.getBookPagePreviewSettings(999)).rejects.toMatchObject({ code: 'BOOK_NOT_FOUND', status: 404 });
    await expect(service.getBookPagePreviewSettings('1')).rejects.toMatchObject({ code: 'INVALID_BOOK_ID', status: 422 });
  });

  it('stores what it answers: valid settings at both count bounds, each Page once and ascending', async () => {
    const book = books.createBook({ title: 'Bounds' });
    const [first, second] = ['First', 'Second'].map((title) => pages.createNote({ bookId: book.id, title }));

    for (const [submitted, stored] of [
      [random(1), random(1)],
      [{ ...chosen(second.id, first.id, second.id), randomCount: 25 }, { ...chosen(first.id, second.id), randomCount: 25 }],
    ]) {
      expect(await service.replaceBookPagePreviewSettings(book.id, submitted)).toEqual(stored);
      expect(books.previewsOf(book.id)).toEqual(stored);
      expect(await service.getBookPagePreviewSettings(book.id)).toEqual(stored);
    }
  });

  it('rejects settings no Book can have, naming each', async () => {
    const book = books.createBook({ title: 'Invalid' });

    for (const randomCount of [0, 26, 1.5, '5', Number.NaN, undefined]) {
      await expect(service.replaceBookPagePreviewSettings(book.id, { ...random(5), randomCount })).rejects.toMatchObject({
        code: 'INVALID_INPUT', status: 422, errors: { randomCount: 'Random count must be an integer from 1 through 25.' },
      });
    }
    await expect(service.replaceBookPagePreviewSettings(book.id, { mode: 'all', randomCount: 5, selectedPageIds: ['1'] }))
      .rejects.toMatchObject({ errors: {
        mode: 'Mode must be random or selected.', selectedPageIds: 'Selected Page IDs must be positive integers.',
      } });
    for (const input of [null, [], 'random']) {
      await expect(service.replaceBookPagePreviewSettings(book.id, input)).rejects.toMatchObject({ code: 'INVALID_INPUT' });
    }
    expect(books.previewsOf(book.id)).toEqual(random(5));
  });

  it('returns a 422-capable domain error for a foreign Page without mutation', async () => {
    const [own, other] = ['First', 'Second'].map((title) => books.createBook({ title }));
    const retained = pages.createNote({ bookId: own.id, title: 'Retained' });
    const foreign = pages.createNote({ bookId: other.id, title: 'Foreign' });
    books.setPreviews(own.id, chosen(retained.id));

    const refused = await service.replaceBookPagePreviewSettings(own.id, { ...random(1), selectedPageIds: [retained.id, foreign.id] })
      .catch((error) => error);
    expect(refused).toBeInstanceOf(BookPagePreviewSettingsError);
    expect(refused).toMatchObject({
      code: 'PAGE_NOT_IN_BOOK', status: 422, errors: { selectedPageIds: 'Every selected Page must belong to this Book.' },
    });
    expect(books.previewsOf(own.id)).toEqual(chosen(retained.id));
  });

  it('saves a Book’s defaults with the navigation, and reads the settings again', async () => {
    const book = books.createBook({ title: 'Both' });
    const page = pages.createNote({ bookId: book.id, title: 'Page' });
    await service.saveBookDefaults(book.id, { navigation: 'expanded', previewSettings: chosen(page.id) });
    expect([navigation(), books.previewsOf(book.id)]).toEqual(['expanded', chosen(page.id)]);
    expect(settings.refresh).toHaveBeenCalledOnce();
  });

  it('saves neither when either is refused', async () => {
    const [book, other] = ['Both', 'Other'].map((title) => books.createBook({ title }));
    const page = pages.createNote({ bookId: book.id, title: 'Page' });
    const foreign = pages.createNote({ bookId: other.id, title: 'Foreign' });
    await service.saveBookDefaults(book.id, { navigation: 'expanded', previewSettings: chosen(page.id) });
    settings.refresh.mockClear();

    await expect(service.saveBookDefaults(book.id, { navigation: 'collapsed', previewSettings: chosen(foreign.id) }))
      .rejects.toMatchObject({ code: 'PAGE_NOT_IN_BOOK' });
    const unsupported = await service.saveBookDefaults(book.id, { navigation: 'sideways', previewSettings: random(1) }).catch((error) => error);
    expect(unsupported).toBeInstanceOf(PageDefaultValidationError);
    expect(unsupported.errors).toEqual({ navigation: 'Value "sideways" is not supported for bookDetail.navigation.' });
    await expect(service.saveBookDefaults(999, { navigation: 'collapsed', previewSettings: random(1) }))
      .rejects.toMatchObject({ code: 'BOOK_NOT_FOUND', status: 404 });
    expect([navigation(), books.previewsOf(book.id)]).toEqual(['expanded', chosen(page.id)]);
    expect(settings.refresh).not.toHaveBeenCalled();
  });

  it('tells a failed write as one that changed nothing, and keeps both', async () => {
    const book = books.createBook({ title: 'Failure' });
    const page = pages.createNote({ bookId: book.id, title: 'Page' });
    await service.saveBookDefaults(book.id, { navigation: 'expanded', previewSettings: chosen(page.id) });
    db.exec(`CREATE TRIGGER fail_preview_settings_update BEFORE UPDATE ON book_page_preview_settings
      BEGIN SELECT RAISE(ABORT, 'forced settings failure'); END`);

    const failed = await service.saveBookDefaults(book.id, { navigation: 'collapsed', previewSettings: random(25) }).catch((error) => error);
    expect(failed).toBeInstanceOf(CatalogueChangeError);
    expect(failed).toMatchObject({ disposition: 'not_performed', status: 500 });
    expect([navigation(), books.previewsOf(book.id)]).toEqual(['expanded', chosen(page.id)]);
  });
});
