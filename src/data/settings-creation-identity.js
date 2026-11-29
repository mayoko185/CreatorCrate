/**
 * ID-07.2b — stable result identity of Tags and Default Asset categories
 * created by a keyed creation operation (migration 055,
 * tag_creation_operations and asset_category_default_creation_operations).
 *
 * Every factory prepares its statements over the handle it is given, so it
 * can be built over a creation adapter's transaction-scoped handle: a
 * recorder over the write handle of one `create` call, a reader over a
 * read-only handle (it prepares SELECT statements only).
 */

const OPERATION_ID = /^[0-9a-f]{32}$/;

function assertIds(entityId, operationId, label) {
  if (!Number.isSafeInteger(entityId) || entityId <= 0) throw new TypeError(`${label} id is invalid.`);
  if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
    throw new TypeError('Creation operation id is invalid.');
  }
}

/**
 * Records that `tagId` was created by `operationId`, in the caller's
 * transaction (the orchestrator's completion transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createTagCreationIdentityRecorder(db) {
  const insert = db.prepare('INSERT INTO tag_creation_operations (tag_id, operation_id) VALUES (?, ?)');
  return {
    record(tagId, operationId) {
      assertIds(tagId, operationId, 'Tag');
      insert.run(tagId, operationId);
    },
  };
}

/**
 * Read-only lookup of a Tag created by a keyed creation operation. A Tag is
 * the operation's result only while its row pairs that Tag id with the
 * operation id; a Tag that merely occupies a reused id or name is not.
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createTagCreationResultReader(db) {
  const findCreated = db.prepare(`
    SELECT tags.id, tags.display_name
    FROM tags
    JOIN tag_creation_operations ON tag_creation_operations.tag_id = tags.id
    WHERE tags.id = ? AND tag_creation_operations.operation_id = ?
  `);
  return {
    /** @returns {{ id: number, display_name: string }|undefined} */
    findCreatedTag(tagId, operationId) {
      return findCreated.get(tagId, operationId);
    },
  };
}

/**
 * Records that the Default Asset category `categoryId` was created by
 * `operationId`, in the caller's transaction.
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createAssetCategoryDefaultCreationIdentityRecorder(db) {
  const insert = db.prepare(`
    INSERT INTO asset_category_default_creation_operations (category_id, operation_id) VALUES (?, ?)
  `);
  return {
    record(categoryId, operationId) {
      assertIds(categoryId, operationId, 'Asset category default');
      insert.run(categoryId, operationId);
    },
  };
}

/**
 * Read-only lookup of a Default Asset category created by a keyed creation
 * operation (same pairing rule as Tags).
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createAssetCategoryDefaultCreationResultReader(db) {
  const findCreated = db.prepare(`
    SELECT asset_category_defaults.id, asset_category_defaults.display_name,
           asset_category_defaults.directory_slug, asset_category_defaults.enabled
    FROM asset_category_defaults
    JOIN asset_category_default_creation_operations
      ON asset_category_default_creation_operations.category_id = asset_category_defaults.id
    WHERE asset_category_defaults.id = ? AND asset_category_default_creation_operations.operation_id = ?
  `);
  return {
    /** @returns {{ id: number, display_name: string, directory_slug: string, enabled: number }|undefined} */
    findCreatedCategory(categoryId, operationId) {
      return findCreated.get(categoryId, operationId);
    },
  };
}
