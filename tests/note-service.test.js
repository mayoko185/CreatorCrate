/**
 * The Notes service over CreatorCrate Core itself: what each operation does to
 * the stored Pages, what its refusals are called, and what it records. Core's
 * own decisions are tested in native/creatorcrate-native/src/persistence/notes.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { closeDatabase } from '../src/db.js';
import { CatalogueChangeError, CatalogueChangeRefusal } from '../src/native/catalogue-changes.js';
import { BookHierarchyValidationError } from '../src/services/book-hierarchy.js';
import { BookContentIntegrityError, BookNotFoundError } from '../src/services/book-service.js';
import { ChapterNotFoundError } from '../src/services/chapter-service.js';
import {
  createNoteService,
  NOTE_TITLE_MAX,
  NoteNotFoundError,
  NoteRelatedOrderStaleError,
  NoteRevisionAssociationUnavailableError,
  NoteRevisionMalformedError,
  NoteRevisionNotFoundError,
  NoteValidationError,
} from '../src/services/note-service.js';
import { ProjectNotFoundError } from '../src/services/project-service.js';
import { bookRecords } from './helpers/book-records.js';
import { openTestDatabase } from './helpers/database.js';
import { noteRecords, noteServiceOf } from './helpers/note-records.js';

const MISSING = 999999;

describe('Notes service', () => {
  let db;
  let service;
  let pages;
  let shelf;
  let info;
  let book;
  let chapter;

  beforeEach(() => {
    db = openTestDatabase(':memory:');
    info = vi.fn();
    service = noteServiceOf(db, { applicationLogger: { info } });
    pages = noteRecords(db);
    shelf = bookRecords(db);
    book = shelf.createBook({ title: 'Book' });
    chapter = shelf.createChapter({ bookId: book.id, title: 'Chapter' });
  });
  afterEach(() => closeDatabase(db));

  const activity = () => info.mock.calls.map(([{ event, context }]) => [event, context]);
  const project = (title = 'Project') => Number(db.prepare(`INSERT INTO projects (title, slug, description, notes, status, project_type)
    VALUES (?, ?, '', '', 'tbd', 'images')`).run(title, title.toLowerCase()).lastInsertRowid);
  const asset = (projectId, name = 'a') => Number(db.prepare('INSERT INTO assets (project_id, relative_path, filename) VALUES (?, ?, ?)')
    .run(projectId, `${name}.png`, `${name}.png`).lastInsertRowid);
  const add = (title, input = {}) => pages.createNote({ chapterId: chapter.id, title, content: title.toLowerCase(), ...input });
  const stored = () => ({
    notes: db.prepare('SELECT * FROM notes ORDER BY id').all(),
    contents: db.prepare('SELECT * FROM book_contents ORDER BY book_id, sort_order').all(),
    revisions: db.prepare('SELECT * FROM note_revisions ORDER BY id').all(),
    connections: db.prepare('SELECT * FROM note_projects UNION ALL SELECT note_id, -asset_id FROM note_assets').all(),
  });

  it('needs Core’s reads and changes', () => {
    expect(() => createNoteService()).toThrow('requires the Core Page reads and changes');
  });

  it('gives a Page whole, and lists without texts', async () => {
    const owner = project();
    const text = `é漢🦄\r\n${'x'.repeat(200_000)}`;
    const note = add('One', { content: text, projectIds: [owner], assetIds: [asset(owner)] });
    expect(await service.getNote(note.id)).toEqual(pages.getNote(note.id));
    const direct = pages.createNote({ bookId: book.id, title: 'Direct' });
    const [listed] = await service.listNotesForChapter(chapter.id);
    expect(listed).toMatchObject({ id: note.id, title: 'One' });
    expect(listed).not.toHaveProperty('content');
    expect((await service.listNotesForBook(book.id)).map(({ id }) => id)).toEqual([direct.id]);
    expect((await service.listNotes()).map(({ id }) => id)).toEqual([note.id, direct.id]);
    await expect(service.getNote(MISSING)).rejects.toThrow(NoteNotFoundError);
    await expect(service.getNote('1')).rejects.toThrow(NoteValidationError);
    await expect(service.listNotesForChapter(MISSING)).rejects.toThrow(ChapterNotFoundError);
    await expect(service.listNotesForBook(MISSING)).rejects.toThrow(BookNotFoundError);
  });

  describe('saving', () => {
    it('keeps what a save replaces, with every value the Page then has', async () => {
      const [one, two] = [project('One'), project('Two')];
      const note = add('Before', { projectIds: [one] });
      const long = `# ${'漢字\n'.repeat(40_000)}`;
      const saved = await service.updateNote(note.id, { title: '  After ', content: long, projectIds: [two, one, two], assetIds: [] });
      expect(saved).toMatchObject({ id: note.id, title: 'After', content: long, projectIds: [one, two], assetIds: [] });
      expect(pages.getNote(note.id)).toEqual(saved);
      expect(pages.listNoteRevisions(note.id)).toEqual([
        expect.objectContaining({ title: 'Before', content: 'before', projectIds: [one], assetIds: [], source_updated_at: note.updated_at }),
      ]);
      expect(activity()).toEqual([['note.updated', { bookId: book.id, chapterId: chapter.id, noteId: note.id }]]);
    });

    it('writes nothing for what is already so, and leaves alone what is not given', async () => {
      const owner = project();
      const note = add('Same', { projectIds: [owner] });
      db.prepare("UPDATE notes SET updated_at = 'then' WHERE id = ?").run(note.id);
      const before = stored();
      expect(await service.updateNote(note.id, { title: ' Same', content: 'same', projectIds: [owner], assetIds: [] })).toMatchObject({ title: 'Same' });
      expect(await service.updateNote(note.id, {})).toEqual(pages.getNote(note.id));
      expect(stored()).toEqual(before);
      expect(activity()).toEqual([]);
      await service.updateNote(note.id, { title: 'Other' });
      expect(pages.getNote(note.id)).toMatchObject({ title: 'Other', content: 'same', projectIds: [owner] });
    });

    it('tells every field’s message at once and changes nothing', async () => {
      const note = add('Note');
      const errorsOf = (input) => service.updateNote(note.id, input).then(() => null, (error) => {
        expect(error).toBeInstanceOf(NoteValidationError);
        return error.errors;
      });
      expect(await errorsOf({ title: 'x'.repeat(NOTE_TITLE_MAX + 1), content: 7, projectIds: 'all', assetIds: ['x'] })).toEqual({
        title: `Title must be ${NOTE_TITLE_MAX} characters or fewer.`,
        content: 'Content must be a string.',
        projectIds: 'projectIds must be an array.',
        assetIds: 'assetIds must contain positive integer IDs.',
      });
      expect(await errorsOf({ title: ' ' })).toEqual({ title: 'Title is required.' });
      expect(await errorsOf({ title: 5 })).toEqual({ title: 'Title must be a string.' });
      expect(await errorsOf({ projectIds: [MISSING], assetIds: [MISSING] })).toEqual({
        projectIds: `Project ${MISSING} not found.`, assetIds: `Asset ${MISSING} not found.`,
      });
      expect(await errorsOf({ bookId: 1, chapterId: 1 })).toEqual({
        bookId: 'bookId cannot be changed by updating a Note.', chapterId: 'chapterId cannot be changed by updating a Note.',
      });
      await expect(service.updateNote(MISSING, { title: 'x' })).rejects.toThrow(NoteNotFoundError);
      expect(pages.findById(note.id).title).toBe('Note');
    });

    it('stays told as committed when nothing can be read after it', async () => {
      const reads = { related: vi.fn(), find: vi.fn().mockRejectedValue(new Error('unavailable')) };
      const record = { id: 3, book_id: 1, chapter_id: null, title: 'Saved' };
      const over = createNoteService({ reads, changes: { updatePage: async () => ({ record, changed: true }) } });
      const current = { content: 'kept', projectIds: [4], assetIds: [] };
      expect(await over.updateNote(3, { title: 'Saved' }, { current })).toEqual({ ...record, ...current });
      expect(reads.find).not.toHaveBeenCalled();
    });

    it('keeps as many revisions as the setting says', async () => {
      const note = add('Note');
      db.prepare("INSERT INTO app_meta (key, value) VALUES ('notes.revision_retention_count', '2')").run();
      for (const content of ['1', '2', '3', '4']) await service.updateNote(note.id, { content });
      expect(pages.listNoteRevisions(note.id).map(({ content }) => content)).toEqual(['3', '2']);
      await service.updateNote(note.id, { content: '4' });
      expect(pages.listNoteRevisions(note.id)).toHaveLength(2);
    });
  });

  describe('revisions', () => {
    it('are listed without what they keep, and one is given whole with what is gone', async () => {
      const [kept, gone] = [project('Kept'), project('Gone')];
      const note = add('First', { projectIds: [kept, gone] });
      pages.updateNote(note.id, { title: 'Second', projectIds: [kept] });
      pages.updateNote(note.id, { title: 'Third' });
      db.prepare('DELETE FROM projects WHERE id = ?').run(gone);
      const listed = await service.listNoteRevisions(note.id);
      expect(listed.map((revision) => Object.keys(revision))).toEqual([['id', 'created_at'], ['id', 'created_at']]);
      const first = await service.getNoteRevision(note.id, listed[1].id);
      expect(first).toMatchObject({
        id: listed[1].id, note_id: note.id, title: 'First', content: 'first', projectIds: [kept, gone], assetIds: [], missingProjectIds: [gone], missingAssetIds: [],
      });
      await expect(service.restoreNoteRevision(note.id, first.id)).rejects.toThrow(NoteRevisionAssociationUnavailableError);
      await expect(service.listNoteRevisions(MISSING)).rejects.toThrow(NoteNotFoundError);
      await expect(service.getNoteRevision(MISSING, first.id)).rejects.toThrow(NoteNotFoundError);
      await expect(service.getNoteRevision(add('Other').id, first.id)).rejects.toThrow(NoteRevisionNotFoundError);
      expect(pages.getNote(note.id).title).toBe('Third');
    });

    it('are restored as a save of their own', async () => {
      const owner = project();
      const note = add('First', { projectIds: [owner], assetIds: [asset(owner)] });
      pages.updateNote(note.id, { title: 'Second', content: 'two', projectIds: [], assetIds: [] });
      const [{ id }] = pages.listNoteRevisions(note.id);
      const restored = await service.restoreNoteRevision(note.id, id);
      expect(restored).toMatchObject({ id: note.id, title: 'First' });
      const { updated_at: _updated, ...now } = pages.getNote(note.id);
      const { updated_at: _was, ...before } = note;
      expect(now).toEqual(before);
      expect(pages.listNoteRevisions(note.id).map(({ title }) => title)).toEqual(['Second', 'First']);
      expect(activity()).toEqual([['note.restored', { bookId: book.id, chapterId: chapter.id, noteId: note.id, revisionId: id }]]);
      await service.restoreNoteRevision(note.id, id);
      expect(pages.listNoteRevisions(note.id)).toHaveLength(2);
      expect(activity()).toHaveLength(1);
    });

    it('are shown and restored in whatever order they keep their connections', async () => {
      const owners = [project('One'), project('Two')];
      const note = add('First', { projectIds: owners });
      pages.updateNote(note.id, { title: 'Second', projectIds: [] });
      const [{ id }] = pages.listNoteRevisions(note.id);
      const reversed = [...owners].reverse();
      db.prepare('UPDATE note_revisions SET project_ids_json = ?').run(JSON.stringify(reversed));
      expect(await service.getNoteRevision(note.id, id)).toMatchObject({ title: 'First', projectIds: reversed });
      expect(await service.restoreNoteRevision(note.id, id)).toMatchObject({ title: 'First' });
      expect(pages.getNote(note.id).projectIds).toEqual(owners);
    });

    it('are neither shown nor restored when malformed', async () => {
      const note = add('First');
      pages.updateNote(note.id, { title: 'Second' });
      const [{ id }] = pages.listNoteRevisions(note.id);
      db.prepare("UPDATE note_revisions SET project_ids_json = '[2,1,2]'").run();
      const before = stored();
      await expect(service.getNoteRevision(note.id, id)).rejects.toThrow(NoteRevisionMalformedError);
      await expect(service.restoreNoteRevision(note.id, id)).rejects.toThrow(NoteRevisionMalformedError);
      await expect(service.restoreNoteRevision(note.id, MISSING)).rejects.toThrow(NoteRevisionNotFoundError);
      await expect(service.restoreNoteRevision(MISSING, id)).rejects.toThrow(NoteNotFoundError);
      expect(stored()).toEqual(before);
      // The list needs none of it.
      expect(await service.listNoteRevisions(note.id)).toHaveLength(1);
    });
  });

  describe('places and orders', () => {
    it('moves a Page between Books and Chapters', async () => {
      const other = shelf.createBook({ title: 'Other' });
      const [one, two] = [add('One'), add('Two')];
      expect(await service.moveNote(one.id, { bookId: book.id })).toMatchObject({ book_id: book.id, chapter_id: null });
      expect(pages.getBookHierarchy(book.id)).toEqual([{ type: 'chapter', id: chapter.id, pages: [two.id] }, { type: 'page', id: one.id }]);
      await service.moveNote(one.id, { bookId: other.id });
      await service.moveNoteToChapter(one.id, chapter.id);
      expect(pages.getBookHierarchy(book.id)).toEqual([{ type: 'chapter', id: chapter.id, pages: [two.id, one.id] }]);
      expect(pages.getBookHierarchy(other.id)).toEqual([]);
      expect(pages.findById(two.id).sort_order).toBe(0);
      const noted = activity();
      expect(noted).toEqual([
        ['note.moved', { bookId: book.id, chapterId: chapter.id, noteId: one.id, destinationBookId: book.id }],
        ['note.moved', { bookId: book.id, noteId: one.id, destinationBookId: other.id }],
        ['note.moved', { bookId: other.id, noteId: one.id, destinationBookId: book.id, destinationChapterId: chapter.id }],
      ]);
      await service.moveNoteToChapter(one.id, chapter.id);
      expect(activity()).toEqual(noted);
      await expect(service.moveNote(MISSING, { bookId: book.id })).rejects.toThrow(NoteNotFoundError);
      await expect(service.moveNote(one.id, { bookId: MISSING })).rejects.toThrow(BookNotFoundError);
      await expect(service.moveNoteToChapter(one.id, MISSING)).rejects.toThrow(ChapterNotFoundError);
    });

    it('orders the Pages of a Chapter, or those directly in a Book', async () => {
      const [one, two] = [add('One'), add('Two')];
      const direct = [1, 2].map((at) => pages.createNote({ bookId: book.id, title: `Direct ${at}` }).id);
      expect(await service.reorderNotes(chapter.id, [two.id, one.id])).toEqual({ count: 2, changed: true });
      expect(await service.reorderNotes(chapter.id, [two.id, one.id])).toEqual({ count: 2, changed: false });
      expect(await service.reorderBookPages(book.id, [...direct].reverse())).toEqual({ count: 2, changed: true });
      expect(pages.listNotesForChapter(chapter.id).map(({ id }) => id)).toEqual([two.id, one.id]);
      expect(pages.listNotesForBook(book.id).map(({ id }) => id)).toEqual([...direct].reverse());
      expect(activity()).toEqual([
        ['note.reordered', { chapterId: chapter.id, affectedCount: 2 }], ['note.reordered', { bookId: book.id, affectedCount: 2 }],
      ]);
      for (const wrong of [[one.id], [one.id, one.id], [one.id, direct[0]], ['1'], 'all']) {
        await expect(service.reorderNotes(chapter.id, wrong)).rejects.toThrow(NoteValidationError);
      }
      await expect(service.reorderNotes(MISSING, [])).rejects.toThrow(ChapterNotFoundError);
      await expect(service.reorderBookPages(MISSING, [])).rejects.toThrow(BookNotFoundError);
    });
  });

  describe('a whole hierarchy', () => {
    let second;
    let ids;
    beforeEach(() => {
      second = shelf.createChapter({ bookId: book.id, title: 'Second' });
      ids = { one: add('One').id, two: add('Two').id, root: pages.createNote({ bookId: book.id, title: 'Root' }).id };
    });
    const submission = (target, expected = pages.getBookHierarchy(book.id)) => ({ version: 1, expected, target });

    it('is saved at once, with one record and no revision', async () => {
      expect(await service.getBookHierarchy(book.id)).toEqual(pages.getBookHierarchy(book.id));
      const before = stored();
      expect(await service.reorderBookHierarchy(book.id, submission(pages.getBookHierarchy(book.id)))).toMatchObject({ changed: false });
      expect([stored(), activity()]).toEqual([before, []]);
      const target = [
        { type: 'page', id: ids.two }, { type: 'chapter', id: second.id, pages: [ids.root, ids.one] }, { type: 'chapter', id: chapter.id, pages: [] },
      ];
      expect(await service.reorderBookHierarchy(book.id, submission(target))).toEqual({ changed: true, hierarchy: target });
      expect(pages.getBookHierarchy(book.id)).toEqual(target);
      expect(activity()).toEqual([['book.hierarchy.reordered', { bookId: book.id }]]);
      expect(stored().revisions).toEqual([]);
      expect(stored().notes.map(({ updated_at: updated }) => updated)).toEqual(before.notes.map(({ updated_at: updated }) => updated));
    });

    it('is refused when it changed since, when it is not all of it, and when it is damaged', async () => {
      const expected = pages.getBookHierarchy(book.id);
      const target = [...expected].reverse();
      const late = add('Late');
      const before = stored();
      const save = (asked) => service.reorderBookHierarchy(book.id, asked).then(() => null, (error) => error);
      expect(await save(submission(target, expected))).toMatchObject({ name: 'BookHierarchyValidationError', code: 'HIERARCHY_STALE', status: 409 });
      expect(await save(submission(target))).toMatchObject({ code: 'HIERARCHY_INVALID' });
      expect(await save({ version: 2 })).toBeInstanceOf(BookHierarchyValidationError);
      await expect(service.reorderBookHierarchy(MISSING, submission([], []))).rejects.toThrow(BookNotFoundError);
      expect(stored()).toEqual(before);
      expect(await save(submission([...target, { type: 'page', id: late.id }]))).toBeNull();
      db.prepare("DELETE FROM book_contents WHERE item_type = 'chapter' AND item_id = ?").run(second.id);
      expect(await save(submission(target, expected))).toBeInstanceOf(BookContentIntegrityError);
      await expect(service.getBookHierarchy(book.id)).rejects.toThrow(BookContentIntegrityError);
      await expect(service.getBookHierarchy(MISSING)).rejects.toThrow(BookNotFoundError);
    });

    it('is not saved in part when a later step fails', async () => {
      const before = stored();
      db.exec(`CREATE TRIGGER fail BEFORE UPDATE OF chapter_id ON notes WHEN NEW.id = ${ids.two} BEGIN SELECT RAISE(ABORT, 'injected failure'); END`);
      const target = [
        { type: 'chapter', id: chapter.id, pages: [] }, { type: 'chapter', id: second.id, pages: [ids.one, ids.two] }, { type: 'page', id: ids.root },
      ];
      await expect(service.reorderBookHierarchy(book.id, submission(target))).rejects.toMatchObject({ disposition: 'not_performed' });
      expect([stored(), activity()]).toEqual([before, []]);
    });
  });

  describe('related notes of a project', () => {
    let host;
    let ids;
    beforeEach(() => {
      host = project('Host');
      const other = project('Other');
      const [own, foreign] = [asset(host, 'own'), asset(other, 'foreign')];
      ids = {
        direct: add('Direct', { projectIds: [host, other] }).id,
        both: add('Both', { projectIds: [host], assetIds: [own, foreign] }).id,
        byAsset: add('By asset', { assetIds: [own] }).id,
        own,
        other,
      };
      add('Unrelated', { assetIds: [foreign] });
    });
    const order = async () => (await service.listRelatedNotesForProject(host)).notes.map(({ id }) => id);

    it('are each told once, with how they are related', async () => {
      const { projectId, notes } = await service.listRelatedNotesForProject(host);
      expect(projectId).toBe(host);
      expect(notes.map(({ id, projectLinked, assetIds }) => ({ id, projectLinked, assetIds }))).toEqual([
        { id: ids.direct, projectLinked: true, assetIds: [] },
        { id: ids.both, projectLinked: true, assetIds: [ids.own] },
        { id: ids.byAsset, projectLinked: false, assetIds: [ids.own] },
      ]);
      expect(notes[0].content).toBe('direct');
      expect((await service.listRelatedNotesForProject(host, { texts: false })).notes[0]).not.toHaveProperty('content');
      await expect(service.listRelatedNotesForProject(MISSING)).rejects.toThrow(ProjectNotFoundError);
    });

    it('have an order of that project’s own, saved only from the current one', async () => {
      const [first, second, third] = [ids.byAsset, ids.direct, ids.both];
      const shelfOrder = stored();
      const saved = await service.reorderRelatedNotesForProject(host, { expectedNoteIds: await order(), orderedNoteIds: [first, second, third] });
      expect(saved).toEqual({
        projectId: host, changed: true, notes: [{ id: first, title: 'By asset' }, { id: second, title: 'Direct' }, { id: third, title: 'Both' }],
      });
      expect(await order()).toEqual([first, second, third]);
      expect((await service.listRelatedNotesForProject(ids.other)).notes[0].id).toBe(ids.direct);
      expect(stored()).toEqual(shelfOrder);
      expect(activity()).toEqual([['note.related_order.saved', { projectId: host, affectedCount: 3 }]]);
      const reorder = (expectedNoteIds, orderedNoteIds) => service.reorderRelatedNotesForProject(host, { expectedNoteIds, orderedNoteIds });
      await expect(reorder([second, first, third], [first, second, third])).rejects.toThrow(NoteRelatedOrderStaleError);
      await expect(reorder([first, second, third], [first, second])).rejects.toMatchObject({ code: 'RELATED_NOTES_ORDER_INVALID' });
      await expect(reorder([first, second, third], [first, first, second])).rejects.toThrow(NoteValidationError);
      await expect(service.reorderRelatedNotesForProject(MISSING, { expectedNoteIds: [], orderedNoteIds: [] })).rejects.toThrow(ProjectNotFoundError);
      expect(await order()).toEqual([first, second, third]);
      // A new one comes after those that have a place.
      const late = add('Late', { projectIds: [host] });
      expect(await order()).toEqual([first, second, third, late.id]);
    });
  });

  it('tells an unknown outcome as Core does, and records nothing for it', async () => {
    const uncertain = new CatalogueChangeError('uncertain');
    const over = (error) => createNoteService({
      reads: { related: vi.fn() }, changes: { updatePage: vi.fn(), deletePage: vi.fn().mockRejectedValue(error) }, applicationLogger: { info },
    });
    await expect(over(uncertain).deleteNote(1)).rejects.toBe(uncertain);
    const refused = over(new CatalogueChangeRefusal('delete_page', 'UNDO_SNAPSHOT_TOO_LARGE'));
    await expect(refused.deleteNoteWithUndo(1, { deletionId: 'a'.repeat(64), ownerKey: 'b'.repeat(64) }))
      .rejects.toMatchObject({ code: 'UNDO_SNAPSHOT_TOO_LARGE', status: 422 });
    expect(activity()).toEqual([]);
  });

  it('is not undone by an activity record that fails', async () => {
    const note = add('Note');
    const failing = noteServiceOf(db, { applicationLogger: { info() { throw new Error('log'); } } });
    expect((await failing.updateNote(note.id, { title: 'Saved' })).title).toBe('Saved');
    await failing.deleteNote(note.id);
    expect(pages.findById(note.id)).toBeUndefined();
  });
});
