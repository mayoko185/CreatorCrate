/** Every kind of change of a whole Book, given its order by CreatorCrate Core. */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { closeDatabase } from '../src/db.js';
import { openTestDatabase } from './helpers/database.js';
import { noteRecords, noteServiceOf } from './helpers/note-records.js';

const page = (id) => ({ type: 'page', id });
const chapter = (id, pages = []) => ({ type: 'chapter', id, pages });
const CURRENT = [page(25), chapter(18, [62]), page(19), chapter(12, [51, 44]), chapter(22)];

describe('Book hierarchy orders', () => {
  let db;
  let service;
  let pages;

  beforeEach(() => {
    db = openTestDatabase(':memory:');
    db.exec(`
      INSERT INTO books (id, title, sort_order) VALUES (10, 'Book', 0), (20, 'Foreign', 1);
      INSERT INTO chapters (id, book_id, title, sort_order) VALUES (12, 10, 'Twelve', 0), (18, 10, 'Eighteen', 1), (22, 10, 'Empty', 2), (28, 20, 'Foreign', 0);
      INSERT INTO notes (id, book_id, chapter_id, title, content, sort_order, updated_at) VALUES
        (25, 10, NULL, 'p25', '25', 0, 'then'), (19, 10, NULL, 'p19', '19', 1, 'then'), (62, 10, 18, 'p62', '62', 0, 'then'),
        (51, 10, 12, 'p51', '51', 0, 'then'), (44, 10, 12, 'p44', '44', 1, 'then'), (70, 20, 28, 'p70', '70', 0, 'then');
      INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES
        (10, 'page', 25, 3), (10, 'chapter', 18, 7), (10, 'page', 19, 8), (10, 'chapter', 12, 20), (10, 'chapter', 22, 21), (20, 'chapter', 28, 0);
    `);
    service = noteServiceOf(db);
    pages = noteRecords(db);
  });
  afterEach(() => closeDatabase(db));

  const save = (target, expected = CURRENT) => service.reorderBookHierarchy(10, { version: 1, expected, target });
  const rows = () => db.prepare('SELECT * FROM notes ORDER BY id').all();

  it.each([
    ['root-only reorder', [page(19), chapter(18, [62]), page(25), chapter(12, [51, 44]), chapter(22)]],
    ['Chapter reorder', [page(25), chapter(22), page(19), chapter(12, [51, 44]), chapter(18, [62])]],
    ['within Chapter reorder', [page(25), chapter(18, [62]), page(19), chapter(12, [44, 51]), chapter(22)]],
    ['root to Chapter', [page(25), chapter(18, [62]), chapter(12, [51, 19, 44]), chapter(22)]],
    ['Chapter to root', [page(25), chapter(18, [62]), page(44), page(19), chapter(12, [51]), chapter(22)]],
    ['Chapter A to B', [page(25), chapter(18, [44, 62]), page(19), chapter(12, [51]), chapter(22)]],
    ['simultaneous destinations', [chapter(12, [62, 25]), page(44), chapter(22, [19]), chapter(18, [51])]],
    ['all Pages at root mixed around Chapters', [page(51), chapter(22), page(19), chapter(12), page(44), chapter(18), page(25), page(62)]],
    ['all Pages in one Chapter', [chapter(18), chapter(22, [19, 62, 25, 44, 51]), chapter(12)]],
    ['all Pages distributed in Chapters', [chapter(12, [25, 51]), chapter(18, [19]), chapter(22, [62, 44])]],
  ])('saves %s and nothing else of a Page', async (_name, target) => {
    const texts = rows().map(({ id, title, content, updated_at: updated }) => [id, title, content, updated]);
    expect(await save(target)).toEqual({ changed: true, hierarchy: target });
    expect(await service.getBookHierarchy(10)).toEqual(target);
    expect(pages.getBookHierarchy(10)).toEqual(target);
    expect(rows().map(({ id, title, content, updated_at: updated }) => [id, title, content, updated])).toEqual(texts);
    // Positions are closed up, and the Pages directly in the Book have none twice.
    expect(db.prepare('SELECT sort_order FROM book_contents WHERE book_id = 10 ORDER BY sort_order').pluck().all()).toEqual(target.map((_, at) => at));
    expect(pages.getBookHierarchy(20)).toEqual([chapter(28, [70])]);
  });

  it.each([
    ['omitted Page', [chapter(12, [51, 44]), chapter(18, [62]), chapter(22), page(19)]],
    ['duplicate Page', [...CURRENT, page(19)]],
    ['omitted Chapter', CURRENT.filter((node) => node.id !== 22)],
    ['duplicate Chapter', [...CURRENT, chapter(22)]],
    ['foreign Page', [page(70), ...CURRENT.slice(1)]],
    ['foreign nested Page', [page(25), chapter(18, [70]), ...CURRENT.slice(2)]],
    ['foreign Chapter', [...CURRENT.slice(0, -1), chapter(28)]],
    ['missing Chapter with owned Page moved into foreign Chapter', [page(25), chapter(28, [62]), ...CURRENT.slice(2)]],
  ])('refuses a target with an %s', async (_name, target) => {
    const before = rows();
    await expect(save(target)).rejects.toMatchObject({ name: 'BookHierarchyValidationError', code: 'HIERARCHY_INVALID' });
    expect(rows()).toEqual(before);
    expect(pages.getBookHierarchy(10)).toEqual(CURRENT);
  });

  it('ignores titles and texts edited since, and refuses any other order it was not made from', async () => {
    pages.updateNote(44, { title: 'Edited', content: 'Changed content' });
    expect(await save(CURRENT)).toEqual({ changed: false, hierarchy: CURRENT });
    for (const change of [
      () => pages.reorderNotes(12, [44, 51]),
      () => pages.moveNote(62, { bookId: 10 }),
      () => pages.createNote({ chapterId: 22, title: 'New' }),
    ]) {
      change();
      await expect(save([...CURRENT].reverse())).rejects.toMatchObject({ code: 'HIERARCHY_STALE', status: 409 });
    }
  });
});
