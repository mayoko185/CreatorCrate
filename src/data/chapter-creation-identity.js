/**
 * ID-07.1b — stable result identity of Chapters created by a keyed creation
 * operation (migration 053, chapter_creation_operations).
 *
 * Both factories prepare their statements over the handle they are given, so
 * they can be built over a creation adapter's transaction-scoped handle: the
 * recorder over the write handle of one `create` call, the reader over a
 * read-only handle (it prepares SELECT statements only).
 */

const OPERATION_ID = /^[0-9a-f]{32}$/;

/**
 * Records that `chapterId` was created by `operationId`, in the caller's
 * transaction (the orchestrator's completion transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createChapterCreationIdentityRecorder(db) {
  const insert = db.prepare('INSERT INTO chapter_creation_operations (chapter_id, operation_id) VALUES (?, ?)');
  return {
    record(chapterId, operationId) {
      if (!Number.isSafeInteger(chapterId) || chapterId <= 0) throw new TypeError('Chapter id is invalid.');
      if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
        throw new TypeError('Creation operation id is invalid.');
      }
      insert.run(chapterId, operationId);
    },
  };
}

/**
 * Read-only lookup of a Chapter created by a keyed creation operation. A
 * Chapter is the operation's result only while its row pairs that Chapter id
 * with the operation id; a Chapter that merely occupies a reused numeric id is
 * not the result.
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createChapterCreationResultReader(db) {
  const findCreated = db.prepare(`
    SELECT chapters.id, chapters.title, chapters.book_id
    FROM chapters
    JOIN chapter_creation_operations ON chapter_creation_operations.chapter_id = chapters.id
    WHERE chapters.id = ? AND chapter_creation_operations.operation_id = ?
  `);
  return {
    /** @returns {{ id: number, title: string, book_id: number }|undefined} */
    findCreatedChapter(chapterId, operationId) {
      return findCreated.get(chapterId, operationId);
    },
  };
}
