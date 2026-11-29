/**
 * ID-06.1 — stable result identity of Releases created by a keyed creation
 * operation (migration 051, release_creation_operations).
 *
 * Both factories prepare their statements over the handle they are given, so
 * they can be built over a creation adapter's transaction-scoped handle: the
 * recorder over the write handle of one `create` call, the reader over a
 * read-only handle (it prepares SELECT statements only).
 */

const OPERATION_ID = /^[0-9a-f]{32}$/;

/**
 * Records that `releaseId` was created by `operationId`, in the caller's
 * transaction (the orchestrator's completion transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createReleaseCreationIdentityRecorder(db) {
  const insert = db.prepare('INSERT INTO release_creation_operations (release_id, operation_id) VALUES (?, ?)');
  return {
    record(releaseId, operationId) {
      if (!Number.isSafeInteger(releaseId) || releaseId <= 0) throw new TypeError('Release id is invalid.');
      if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
        throw new TypeError('Creation operation id is invalid.');
      }
      insert.run(releaseId, operationId);
    },
  };
}

/**
 * Read-only lookup of a Release created by a keyed creation operation. A
 * Release is the operation's result only while its row pairs that Release id
 * with the operation id; a Release that merely occupies a reused numeric id
 * is not the result.
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createReleaseCreationResultReader(db) {
  const findCreated = db.prepare(`
    SELECT releases.id, releases.project_id, releases.title
    FROM releases
    JOIN release_creation_operations ON release_creation_operations.release_id = releases.id
    WHERE releases.id = ? AND release_creation_operations.operation_id = ?
  `);
  const countAssets = db.prepare('SELECT COUNT(*) AS n FROM release_assets WHERE release_id = ?');
  return {
    /** @returns {{ id: number, project_id: number, title: string }|undefined} */
    findCreatedRelease(releaseId, operationId) {
      return findCreated.get(releaseId, operationId);
    },
    /** ID-06.2: the Release's current attachment count. */
    countReleaseAssets(releaseId) {
      return countAssets.get(releaseId).n;
    },
  };
}
