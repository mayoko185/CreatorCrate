/**
 * The tag statements of physical project creation and update, which assign a
 * project's tags in the transaction that writes its record. CreatorCrate Core
 * owns every other tag read and change (src/native/catalogue-client.js,
 * src/native/catalogue-changes.js).
 *
 * @param {import('better-sqlite3').Database} db
 */
export function createTagRepository(db) {
  const findByIdStmt = db.prepare(
    'SELECT id, display_name, normalized_name, created_at, updated_at FROM tags WHERE id = ?'
  );
  const assignToProjectStmt = db.prepare(`
    INSERT INTO project_tags (project_id, tag_id)
    VALUES (?, ?)
    ON CONFLICT(project_id, tag_id) DO NOTHING
  `);
  const removeFromProjectStmt = db.prepare(
    'DELETE FROM project_tags WHERE project_id = ? AND tag_id = ?'
  );
  const listProjectTagIdsStmt = db.prepare(
    'SELECT tag_id FROM project_tags WHERE project_id = ?'
  ).pluck();

  const replaceForProjectTx = db.transaction((projectId, tagIds) => {
    const desiredTagIds = new Set(tagIds);
    const currentTagIds = new Set(listProjectTagIdsStmt.all(projectId));

    for (const tagId of currentTagIds) {
      if (!desiredTagIds.has(tagId)) removeFromProjectStmt.run(projectId, tagId);
    }

    for (const tagId of desiredTagIds) {
      if (!currentTagIds.has(tagId)) assignToProjectStmt.run(projectId, tagId);
    }
  });

  return {
    /**
     * @param {number} id
     * @returns {{id: number, display_name: string, normalized_name: string, created_at: string, updated_at: string}|undefined}
     */
    findById(id) {
      return findByIdStmt.get(id);
    },

    /**
     * Assign an existing tag to an existing project.
     *
     * The composite primary key makes the operation idempotent. Foreign-key
     * violations are intentionally left to SQLite.
     *
     * @param {number} projectId
     * @param {number} tagId
     * @returns {boolean} true when a row was inserted, false when it existed
     */
    assignToProject(projectId, tagId) {
      return assignToProjectStmt.run(projectId, tagId).changes > 0;
    },

    /**
     * Replace a project's complete tag set atomically. Existing assignments
     * that remain desired are not rewritten; foreign-key errors roll back the
     * complete transaction.
     *
     * @param {number} projectId
     * @param {number[]} tagIds
     */
    replaceForProject(projectId, tagIds) {
      if (!Array.isArray(tagIds)) {
        throw new TypeError('Project tag IDs must be an array.');
      }
      replaceForProjectTx(projectId, tagIds);
    },
  };
}
