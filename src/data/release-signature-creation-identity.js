/**
 * ID-07.2a — stable result identity of Release signatures added by a keyed
 * creation operation (migration 054, release_signature_creation_operations).
 *
 * Both factories prepare their statements over the handle they are given, so
 * they can be built over a creation adapter's transaction-scoped handle: the
 * recorder over the write handle of one `create` call, the reader over a
 * read-only handle (it prepares SELECT statements only).
 */

const OPERATION_ID = /^[0-9a-f]{32}$/;
const SIGNATURE_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/**
 * Records that `signatureId` was added by `operationId`, in the caller's
 * transaction (the orchestrator's completion transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createReleaseSignatureCreationIdentityRecorder(db) {
  const insert = db.prepare(`
    INSERT INTO release_signature_creation_operations (signature_id, operation_id) VALUES (?, ?)
    RETURNING id
  `);
  return {
    /** @returns {number} the identity row id (the receipt's result reference id) */
    record(signatureId, operationId) {
      if (typeof signatureId !== 'string' || !SIGNATURE_ID.test(signatureId)) {
        throw new TypeError('Release signature id is invalid.');
      }
      if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
        throw new TypeError('Creation operation id is invalid.');
      }
      return insert.get(signatureId, operationId).id;
    },
  };
}

/**
 * Read-only lookup of the signature UUID a keyed addition created. The row is
 * the operation's result only while it pairs that id with the operation id.
 * Whether the signature still exists is the catalogue's answer, not this
 * table's.
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createReleaseSignatureCreationResultReader(db) {
  const find = db.prepare(`
    SELECT signature_id FROM release_signature_creation_operations WHERE id = ? AND operation_id = ?
  `);
  return {
    /** @returns {string|undefined} */
    findCreatedSignatureId(id, operationId) {
      return find.get(id, operationId)?.signature_id;
    },
  };
}
