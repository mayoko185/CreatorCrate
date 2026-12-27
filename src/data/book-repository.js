const COLUMNS = ['id', 'title', 'sort_order', 'created_at', 'updated_at'];

/**
 * The Books as this process's own transactions still need them: one written
 * together with an uploaded cover, or looked up beside the cover it is given.
 * CreatorCrate Core makes every other read and change of a Book
 * (native/creatorcrate-native/src/persistence/books.rs).
 *
 * @param {import('better-sqlite3').Database} db
 */
export function createBookRepository(db) {
  const findByIdStmt = db.prepare(`SELECT ${COLUMNS.join(', ')} FROM books WHERE id = ?`);
  const maxSortOrderStmt = db.prepare('SELECT MAX(sort_order) AS max_order FROM books');
  const insertStmt = db.prepare(`
    INSERT INTO books (title, sort_order)
    VALUES (?, ?)
    RETURNING ${COLUMNS.join(', ')}
  `);
  const updateTitleStmt = db.prepare(`
    UPDATE books
    SET title = ?, updated_at = datetime('now')
    WHERE id = ?
    RETURNING ${COLUMNS.join(', ')}
  `);

  return {
    /** @returns {{ id: number, title: string, sort_order: number, created_at: string, updated_at: string }|undefined} */
    findById(id) {
      return findByIdStmt.get(id);
    },

    /** @returns {{ id: number, title: string, sort_order: number, created_at: string, updated_at: string }} */
    create({ title }) {
      const { max_order: maxOrder } = maxSortOrderStmt.get();
      const sortOrder = maxOrder === null ? 0 : maxOrder + 1;
      return insertStmt.get(title, sortOrder);
    },

    /** @returns {{ id: number, title: string, sort_order: number, created_at: string, updated_at: string }|undefined} */
    update(id, { title }) {
      return updateTitleStmt.get(title, id);
    },
  };
}
