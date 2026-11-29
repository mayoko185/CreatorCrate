/**
 * ID-11b.1 — stable result identity of Social Preparation attempts started by
 * a keyed creation operation (migration 060, social_prep_creation_operations).
 *
 * Both factories prepare their statements over the handle they are given, so
 * they can be built over a creation adapter's transaction-scoped handle: the
 * recorder over the write handle of one `create` call, the reader over a
 * read-only handle (it prepares SELECT statements only).
 */

const OPERATION_ID = /^[0-9a-f]{32}$/;
const SESSION_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const PLATFORM = /^[a-z][a-z0-9_-]{0,31}$/;

/**
 * Records that `sessionId` was issued by `operationId` for `platforms`, in the
 * caller's transaction (the orchestrator's completion transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createSocialPrepCreationIdentityRecorder(db) {
  const insert = db.prepare(`
    INSERT INTO social_prep_creation_operations (session_id, operation_id, platforms) VALUES (?, ?, ?)
    RETURNING id
  `);
  return {
    /** @returns {number} the identity row id (the receipt's result reference id) */
    record(sessionId, operationId, platforms) {
      if (typeof sessionId !== 'string' || !SESSION_ID.test(sessionId)) throw new TypeError('Social Preparation session id is invalid.');
      if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) throw new TypeError('Creation operation id is invalid.');
      if (!Array.isArray(platforms) || platforms.length === 0 || platforms.some((platform) => typeof platform !== 'string' || !PLATFORM.test(platform))) {
        throw new TypeError('Social Preparation attempt platforms are invalid.');
      }
      return insert.get(sessionId, operationId, platforms.join(',')).id;
    },
  };
}

/**
 * Read-only lookup of the attempt a keyed operation issued. The row is the
 * operation's result only while it pairs that id with the operation id.
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createSocialPrepCreationResultReader(db) {
  const find = db.prepare(`
    SELECT session_id, platforms FROM social_prep_creation_operations WHERE id = ? AND operation_id = ?
  `);
  return {
    /** @returns {{ sessionId: string, platforms: string[] } | undefined} */
    findAttempt(id, operationId) {
      const row = find.get(id, operationId);
      return row ? { sessionId: row.session_id, platforms: row.platforms.split(',') } : undefined;
    },
  };
}
