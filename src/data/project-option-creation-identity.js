/**
 * ID-07.2d — stable result identity of Project Status and Project Type
 * options added by a keyed creation operation (migration 057,
 * project_option_creation_operations).
 *
 * Both factories prepare their statements over the handle they are given, so
 * they can be built over a creation adapter's transaction-scoped handle: the
 * recorder over the write handle of one `create` call, the reader over a
 * read-only handle (it prepares SELECT statements only).
 */

const OPERATION_ID = /^[0-9a-f]{32}$/;
const OPTION_VALUE = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const CATALOGUES = new Set(['status', 'projectType']);

/**
 * Records that the option `value` of `catalogue` was added by `operationId`,
 * in the caller's transaction (the orchestrator's completion transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createProjectOptionCreationIdentityRecorder(db) {
  const insert = db.prepare(`
    INSERT INTO project_option_creation_operations (catalogue, option_value, operation_id) VALUES (?, ?, ?)
    RETURNING id
  `);
  return {
    /** @returns {number} the identity row id (the receipt's result reference id) */
    record(catalogue, value, operationId) {
      if (!CATALOGUES.has(catalogue)) throw new TypeError('Project option catalogue is invalid.');
      if (typeof value !== 'string' || !OPTION_VALUE.test(value)) {
        throw new TypeError('Project option value is invalid.');
      }
      if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
        throw new TypeError('Creation operation id is invalid.');
      }
      return insert.get(catalogue, value, operationId).id;
    },
  };
}

/**
 * Read-only lookup of the option a keyed addition created. The row is the
 * operation's result only while it pairs that id with the operation id; the
 * row is retired (migration 057 triggers) when its value leaves the
 * catalogue. Whether the option is still listed is confirmed against the
 * catalogue by the caller as well.
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createProjectOptionCreationResultReader(db) {
  const find = db.prepare(`
    SELECT catalogue, option_value FROM project_option_creation_operations WHERE id = ? AND operation_id = ?
  `);
  return {
    /** @returns {{ catalogue: string, value: string }|undefined} */
    findCreatedOption(id, operationId) {
      const row = find.get(id, operationId);
      return row ? { catalogue: row.catalogue, value: row.option_value } : undefined;
    },
  };
}
