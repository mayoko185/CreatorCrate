/**
 * Page rows as fixtures: a test's starting state, what it changes behind a
 * page's back, or what it finds stored. In the application CreatorCrate Core
 * makes these changes and reads; its behavior is never what a test using these
 * checks (tests/helpers/catalogue-core.js and catalogue-changes-core.js run
 * the real one, and `noteServiceOf` the application's service over it).
 */
import { createNoteService } from '../../src/services/note-service.js';
import { bookRecords } from './book-records.js';
import { catalogueChangesOf } from './catalogue-changes-core.js';
import { catalogueReadsOf } from './catalogue-core.js';

const NOTE = 'id, book_id, chapter_id, title, content, sort_order, created_at, updated_at';
const KEPT_REVISIONS = 10;

const sorted = (ids) => [...new Set(ids)].sort((left, right) => left - right);

/** The application's Note service over Core and the database `db`. */
export function noteServiceOf(db, { applicationLogger = null } = {}) {
  return createNoteService({ reads: catalogueReadsOf(db).notes, changes: catalogueChangesOf(db), applicationLogger });
}

export function noteRecords(db) {
  const shelf = bookRecords(db);
  const row = (id) => db.prepare(`SELECT ${NOTE} FROM notes WHERE id = ?`).get(id);
  const connected = (table, column, id) => db.prepare(`SELECT ${column} AS id FROM ${table} WHERE note_id = ? ORDER BY ${column}`)
    .all(id).map((found) => found.id);
  const projectsOf = (id) => connected('note_projects', 'project_id', id);
  const assetsOf = (id) => connected('note_assets', 'asset_id', id);
  const whole = (note) => ({ ...note, projectIds: projectsOf(note.id), assetIds: assetsOf(note.id) });
  const replace = (table, column, id, ids) => {
    db.prepare(`DELETE FROM ${table} WHERE note_id = ?`).run(id);
    for (const other of sorted(ids)) db.prepare(`INSERT INTO ${table} (note_id, ${column}) VALUES (?, ?)`).run(id, other);
  };
  const containerOf = ({ bookId = null, chapterId = null }) => (chapterId === null
    ? { bookId: shelf.getBook(bookId).id, chapterId, where: 'book_id = ? AND chapter_id IS NULL', id: bookId }
    : { bookId: shelf.getChapter(chapterId).book_id, chapterId, where: 'chapter_id = ?', id: chapterId });
  const pagesIn = (container) => db.prepare(`SELECT ${NOTE} FROM notes WHERE ${container.where} ORDER BY sort_order, id`).all(container.id);
  const place = (ids) => ids.forEach((id, index) => db.prepare('UPDATE notes SET sort_order = ? WHERE id = ?').run(index, id));
  const next = (container) => pagesIn(container).reduce((last, page) => Math.max(last, page.sort_order + 1), 0);
  const reorderedContents = (bookId) => shelf.reorderBookContents(
    bookId, db.prepare('SELECT item_type AS type, item_id AS id FROM book_contents WHERE book_id = ? ORDER BY sort_order').all(bookId),
  );
  const enter = (bookId, id) => db.prepare(`INSERT INTO book_contents (book_id, item_type, item_id, sort_order)
    VALUES (?, 'page', ?, (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM book_contents WHERE book_id = ?))`).run(bookId, id, bookId);
  const leave = (note) => {
    place(pagesIn(containerOf({ bookId: note.book_id, chapterId: note.chapter_id })).map((page) => page.id));
    if (note.chapter_id !== null) return;
    db.prepare("DELETE FROM book_contents WHERE book_id = ? AND item_type = 'page' AND item_id = ?").run(note.book_id, note.id);
    reorderedContents(note.book_id);
  };
  const found = (id) => {
    const note = row(id);
    if (!note) throw new Error(`Note ${id} not found`);
    return note;
  };
  const revisionOf = ({ project_ids_json: projects, asset_ids_json: assets, ...revision }) => ({
    ...revision, projectIds: JSON.parse(projects), assetIds: JSON.parse(assets),
  });

  const records = {
    createNote: (input) => db.transaction(() => {
      const container = containerOf(input);
      const note = db.prepare(`INSERT INTO notes (book_id, chapter_id, title, content, sort_order) VALUES (?, ?, ?, ?, ?) RETURNING ${NOTE}`)
        .get(container.bookId, container.chapterId, input.title.trim(), input.content ?? '', next(container));
      if (container.chapterId === null) enter(container.bookId, note.id);
      replace('note_projects', 'project_id', note.id, input.projectIds ?? []);
      replace('note_assets', 'asset_id', note.id, input.assetIds ?? []);
      return whole(note);
    })(),
    /** The Page's row, or undefined. */
    findById: row,
    /** The Page with its connections. */
    getNote: (id) => whole(found(id)),
    /** Saves the Page, keeping it as it was as a revision if that changes it. */
    updateNote: (id, input) => db.transaction(() => {
      const before = records.getNote(id);
      const after = {
        title: input.title?.trim() ?? before.title,
        content: input.content ?? before.content,
        projectIds: sorted(input.projectIds ?? before.projectIds),
        assetIds: sorted(input.assetIds ?? before.assetIds),
      };
      if (Object.entries(after).every(([name, value]) => JSON.stringify(value) === JSON.stringify(before[name]))) return before;
      db.prepare(`INSERT INTO note_revisions (note_id, title, content, project_ids_json, asset_ids_json, source_updated_at)
        VALUES (?, ?, ?, ?, ?, ?)`).run(
        id, before.title, before.content, JSON.stringify(before.projectIds), JSON.stringify(before.assetIds), before.updated_at,
      );
      db.prepare("UPDATE notes SET title = ?, content = ?, updated_at = datetime('now') WHERE id = ?").run(after.title, after.content, id);
      replace('note_projects', 'project_id', id, after.projectIds);
      replace('note_assets', 'asset_id', id, after.assetIds);
      db.prepare('DELETE FROM note_revisions WHERE note_id = ? AND id NOT IN (SELECT id FROM note_revisions WHERE note_id = ? ORDER BY id DESC LIMIT ?)')
        .run(id, id, KEPT_REVISIONS);
      return records.getNote(id);
    })(),
    replaceProjects: (id, ids) => replace('note_projects', 'project_id', id, ids),
    replaceAssets: (id, ids) => replace('note_assets', 'asset_id', id, ids),
    /** The Page's revisions whole, newest first. */
    listNoteRevisions: (id) => db.prepare('SELECT * FROM note_revisions WHERE note_id = ? ORDER BY id DESC').all(id).map(revisionOf),
    getNoteRevision: (noteId, id) => revisionOf(db.prepare('SELECT * FROM note_revisions WHERE note_id = ? AND id = ?').get(noteId, id)),

    /** Every Page in the order of the shelf. */
    listNotes: () => db.prepare(`SELECT ${NOTE.split(', ').map((name) => `n.${name}`).join(', ')} FROM notes n
      JOIN books b ON b.id = n.book_id LEFT JOIN chapters c ON c.id = n.chapter_id
      ORDER BY b.sort_order, b.id, n.chapter_id IS NULL, c.sort_order, c.id, n.sort_order, n.id`).all(),
    listNotesForChapter: (chapterId) => pagesIn(containerOf({ chapterId })),
    listNotesForBook: (bookId) => pagesIn(containerOf({ bookId })),
    listAllForBook: (bookId) => db.prepare(`SELECT ${NOTE} FROM notes WHERE book_id = ? ORDER BY id`).all(bookId),
    /** What the Book holds, as an order of it is submitted. */
    getBookHierarchy: (bookId) => shelf.listBookContents(bookId).map(({ type, id, pages }) => (
      type === 'chapter' ? { type, id, pages: pages.map((page) => page.id) } : { type, id }
    )),

    reorderNotes: (_chapterId, ids) => db.transaction(() => place(ids))(),
    reorderBookPages: (_bookId, ids) => db.transaction(() => place(ids))(),
    /** Moves the Page to the end of `{ bookId }` or `{ chapterId }`. */
    moveNote: (id, target) => db.transaction(() => {
      const note = found(id);
      const container = containerOf(target);
      if (note.book_id === container.bookId && note.chapter_id === container.chapterId) return note;
      db.prepare('UPDATE notes SET book_id = ?, chapter_id = ?, sort_order = ? WHERE id = ?')
        .run(container.bookId, container.chapterId, next(container), id);
      leave(note);
      if (container.chapterId === null) enter(container.bookId, id);
      return row(id);
    })(),
    moveNoteToChapter: (id, chapterId) => records.moveNote(id, { chapterId }),
    deleteNote: (id) => db.transaction(() => {
      const note = found(id);
      db.prepare('DELETE FROM notes WHERE id = ?').run(id);
      leave(note);
      return note;
    })(),

    /** The places a project gives its related notes. */
    relatedOrder: (projectId) => db.prepare('SELECT note_id FROM project_related_note_order WHERE project_id = ? ORDER BY sort_order')
      .all(projectId).map((place_) => place_.note_id),
    orderRelated: (projectId, ids) => db.transaction(() => {
      db.prepare('DELETE FROM project_related_note_order WHERE project_id = ?').run(projectId);
      ids.forEach((id, index) => db.prepare('INSERT INTO project_related_note_order VALUES (?, ?, ?)').run(projectId, id, index));
    })(),
  };
  return records;
}
