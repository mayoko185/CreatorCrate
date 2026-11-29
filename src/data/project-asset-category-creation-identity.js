/**
 * ID-07.2c — stable result identity of disabled Project asset categories
 * created by a keyed creation operation (migration 056,
 * project_asset_category_creation_operations).
 *
 * Every factory prepares its statements over the handle it is given, so it
 * can be built over a creation adapter's transaction-scoped handle: the
 * recorder over the write handle of one `create` call, the reader over a
 * read-only handle (it prepares a SELECT statement only).
 */

const OPERATION_ID = /^[0-9a-f]{32}$/;

function assertIds(categoryId, operationId) {
  if (!Number.isSafeInteger(categoryId) || categoryId <= 0) throw new TypeError('Project asset category id is invalid.');
  if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
    throw new TypeError('Creation operation id is invalid.');
  }
}

/**
 * Records that the Project category `categoryId` was created by
 * `operationId`, in the caller's transaction (the orchestrator's completion
 * transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createProjectAssetCategoryCreationIdentityRecorder(db) {
  const insert = db.prepare(`
    INSERT INTO project_asset_category_creation_operations (category_id, operation_id) VALUES (?, ?)
  `);
  return {
    record(categoryId, operationId) {
      assertIds(categoryId, operationId);
      insert.run(categoryId, operationId);
    },
  };
}

/**
 * Read-only lookup of a Project category created by a keyed creation
 * operation. A category is the operation's result only while its row pairs
 * that category id with the operation id, inside the Project the operation
 * targeted; a category that merely occupies a reused id or slug is not.
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createProjectAssetCategoryCreationResultReader(db) {
  const findCreated = db.prepare(`
    SELECT c.id, c.project_id, c.display_name, c.directory_slug, c.enabled
    FROM project_asset_categories c
    JOIN project_asset_category_creation_operations o ON o.category_id = c.id
    WHERE c.id = ? AND c.project_id = ? AND o.operation_id = ?
  `);
  return {
    /**
     * @returns {{ id: number, project_id: number, display_name: string,
     *   directory_slug: string, enabled: number }|undefined}
     */
    findCreatedCategory(categoryId, projectId, operationId) {
      return findCreated.get(categoryId, projectId, operationId);
    },
  };
}
