/**
 * ID-07.1a — stable result identity of Books created by a keyed creation
 * operation (migration 052, book_creation_operations).
 *
 * Both factories prepare their statements over the handle they are given, so
 * they can be built over a creation adapter's transaction-scoped handle: the
 * recorder over the write handle of one `create` call, the reader over a
 * read-only handle (it prepares SELECT statements only).
 */

const OPERATION_ID = /^[0-9a-f]{32}$/;

/**
 * Records that `bookId` was created by `operationId`, in the caller's
 * transaction (the orchestrator's completion transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createBookCreationIdentityRecorder(db) {
  const insert = db.prepare('INSERT INTO book_creation_operations (book_id, operation_id) VALUES (?, ?)');
  return {
    record(bookId, operationId) {
      if (!Number.isSafeInteger(bookId) || bookId <= 0) throw new TypeError('Book id is invalid.');
      if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
        throw new TypeError('Creation operation id is invalid.');
      }
      insert.run(bookId, operationId);
    },
  };
}

/**
 * Read-only lookup of a Book created by a keyed creation operation. A Book is
 * the operation's result only while its row pairs that Book id with the
 * operation id; a Book that merely occupies a reused numeric id is not the
 * result.
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createBookCreationResultReader(db) {
  const findCreated = db.prepare(`
    SELECT books.id, books.title
    FROM books
    JOIN book_creation_operations ON book_creation_operations.book_id = books.id
    WHERE books.id = ? AND book_creation_operations.operation_id = ?
  `);
  return {
    /** @returns {{ id: number, title: string }|undefined} */
    findCreatedBook(bookId, operationId) {
      return findCreated.get(bookId, operationId);
    },
  };
}
