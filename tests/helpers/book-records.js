/**
 * Book, Chapter and Book-content rows as fixtures: a test's starting state,
 * what it changes behind a page's back, or what it finds stored. In the
 * application CreatorCrate Core makes these changes and reads; its behavior
 * is never what a test using these checks (tests/helpers/catalogue-core.js
 * and catalogue-changes-core.js run the real one).
 */
const BOOK = 'id, title, sort_order, created_at, updated_at';
const CHAPTER = 'id, book_id, title, sort_order, created_at, updated_at';

export function bookRecords(db) {
  const found = (row, name, id) => {
    if (!row) throw new Error(`${name} ${id} not found`);
    return row;
  };
  const contentsOf = (bookId) => db.prepare('SELECT * FROM book_contents WHERE book_id = ? ORDER BY sort_order').all(bookId);
  const orderContents = (bookId, items) => {
    // A position is unique in its Book, so every row is first moved beyond them all.
    db.prepare('UPDATE book_contents SET sort_order = sort_order + 1000000 WHERE book_id = ?').run(bookId);
    const place = db.prepare('UPDATE book_contents SET sort_order = ? WHERE book_id = ? AND item_type = ? AND item_id = ?');
    items.forEach(({ type, id }, index) => {
      if (place.run(index, bookId, type, id).changes !== 1) throw new Error(`Book ${bookId} does not contain ${type} ${id}`);
    });
  };
  const place = (table, ids) => ids.forEach((id, index) => db.prepare(`UPDATE ${table} SET sort_order = ? WHERE id = ?`).run(index, id));

  const records = {
    createBook: ({ title }) => db.prepare(`INSERT INTO books (title, sort_order)
      VALUES (?, (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM books)) RETURNING ${BOOK}`).get(title.trim()),
    getBook: (id) => found(db.prepare(`SELECT ${BOOK} FROM books WHERE id = ?`).get(id), 'Book', id),
    listBooks: () => db.prepare(`SELECT ${BOOK} FROM books ORDER BY sort_order, id`).all(),
    updateBook: (id, { title }) => found(
      db.prepare(`UPDATE books SET title = ?, updated_at = datetime('now') WHERE id = ? RETURNING ${BOOK}`).get(title, id), 'Book', id,
    ),
    reorderBooks: (ids) => db.transaction(() => place('books', ids))(),
    /** An empty Book. */
    deleteBook: (id) => db.transaction(() => {
      if (db.prepare('DELETE FROM books WHERE id = ?').run(id).changes !== 1) throw new Error(`Book ${id} not found`);
      place('books', records.listBooks().map((book) => book.id));
    })(),

    createChapter: ({ bookId, title }) => db.transaction(() => {
      const chapter = db.prepare(`INSERT INTO chapters (book_id, title, sort_order)
        VALUES (?, ?, (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM chapters WHERE book_id = ?)) RETURNING ${CHAPTER}`)
        .get(bookId, title.trim(), bookId);
      db.prepare(`INSERT INTO book_contents (book_id, item_type, item_id, sort_order)
        VALUES (?, 'chapter', ?, (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM book_contents WHERE book_id = ?))`)
        .run(bookId, chapter.id, bookId);
      return chapter;
    })(),
    getChapter: (id) => found(db.prepare(`SELECT ${CHAPTER} FROM chapters WHERE id = ?`).get(id), 'Chapter', id),
    listChapters: (bookId) => db.prepare(`SELECT ${CHAPTER} FROM chapters WHERE book_id = ? ORDER BY sort_order, id`).all(bookId),
    reorderChapters: (_bookId, ids) => db.transaction(() => place('chapters', ids))(),
    /** A Chapter without Pages. */
    deleteChapter: (id) => db.transaction(() => {
      const { book_id: bookId } = records.getChapter(id);
      db.prepare('DELETE FROM chapters WHERE id = ?').run(id);
      db.prepare("DELETE FROM book_contents WHERE book_id = ? AND item_type = 'chapter' AND item_id = ?").run(bookId, id);
      place('chapters', records.listChapters(bookId).map((chapter) => chapter.id));
      orderContents(bookId, contentsOf(bookId).map((row) => ({ type: row.item_type, id: row.item_id })));
    })(),

    /** What the Book's stored cover is made from: `{ kind, id }`, or null. */
    coverOf: (bookId) => {
      const cover = db.prepare('SELECT asset_id, managed_asset_id FROM book_primary_images WHERE book_id = ?').get(bookId);
      if (!cover) return null;
      return cover.asset_id !== null ? { kind: 'project_asset', id: cover.asset_id } : { kind: 'managed_asset', id: cover.managed_asset_id };
    },
    selectCover: (bookId, assetId) => db.prepare(`INSERT INTO book_primary_images (book_id, asset_id) VALUES (?, ?)
      ON CONFLICT(book_id) DO UPDATE SET asset_id = excluded.asset_id, managed_asset_id = NULL`).run(bookId, assetId),
    clearCover: (bookId) => db.prepare('DELETE FROM book_primary_images WHERE book_id = ?').run(bookId),

    /** The Book's stored preview settings, or the defaults without any. */
    previewsOf: (bookId) => {
      const stored = db.prepare('SELECT mode, random_count FROM book_page_preview_settings WHERE book_id = ?').get(bookId);
      return {
        mode: stored?.mode ?? 'random',
        randomCount: stored?.random_count ?? 5,
        selectedPageIds: db.prepare('SELECT page_id FROM book_page_preview_pages WHERE book_id = ? ORDER BY page_id').pluck().all(bookId),
      };
    },
    setPreviews: (bookId, { mode, randomCount, selectedPageIds }) => db.transaction(() => {
      db.prepare(`INSERT INTO book_page_preview_settings (book_id, mode, random_count) VALUES (?, ?, ?)
        ON CONFLICT(book_id) DO UPDATE SET mode = excluded.mode, random_count = excluded.random_count`).run(bookId, mode, randomCount);
      db.prepare('DELETE FROM book_page_preview_pages WHERE book_id = ?').run(bookId);
      for (const pageId of new Set(selectedPageIds)) {
        db.prepare('INSERT INTO book_page_preview_pages (book_id, page_id) VALUES (?, ?)').run(bookId, pageId);
      }
    })(),

    reorderBookContents: (bookId, items) => db.transaction(() => orderContents(bookId, items))(),
    /** The Book's stored contents in order, each Page as its whole row. */
    listBookContents: (bookId) => contentsOf(bookId).map(({ item_type: type, item_id: id, sort_order: sortOrder }) => (type === 'chapter' ? {
      type,
      id,
      sortOrder,
      chapter: records.getChapter(id),
      pages: db.prepare('SELECT * FROM notes WHERE chapter_id = ? ORDER BY sort_order, id').all(id),
    } : { type, id, sortOrder, page: db.prepare('SELECT * FROM notes WHERE id = ?').get(id) })),
  };
  return records;
}
