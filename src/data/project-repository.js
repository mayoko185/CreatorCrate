export const ARCHIVED_PROJECT_STATUS = 'archived';
export const DEFAULT_PROJECT_STATUS = 'tbd';
export const DEFAULT_PROJECT_TYPE = 'images';

const COLUMNS = [
  'id',
  'title',
  'slug',
  'description',
  'notes',
  'status',
  'project_type',
  'patreon_url',
  'created_at',
  'updated_at',
  'archived_at',
  'project_dir',
];

const SELECT_ALL = `SELECT ${COLUMNS.join(', ')} FROM projects`;

/**
 * @typedef {Object} ProjectRecord
 * @property {number} id
 * @property {string} title
 * @property {string} slug
 * @property {string} description
 * @property {string} notes
 * @property {string} status
 * @property {string} project_type
 * @property {string|null} patreon_url
 * @property {string} created_at
 * @property {string} updated_at
 * @property {string|null} archived_at
 * @property {string|null} project_dir
 */

export function createProjectRepository(db) {
  const findById = db.prepare(`${SELECT_ALL} WHERE id = ?`);
  const findBySlug = db.prepare(`${SELECT_ALL} WHERE slug = ?`);
  const countBySlug = db.prepare('SELECT COUNT(*) AS c FROM projects WHERE slug = ?');
  const insert = db.prepare(`
    INSERT INTO projects (
      title, slug, description, notes, status, project_type,
      patreon_url
    ) VALUES (?, ?, ?, ?, ?, ?, ?)
    RETURNING ${COLUMNS.join(', ')}
  `);
  const update = db.prepare(`
    UPDATE projects
    SET title = ?, slug = ?, description = ?, notes = ?, status = ?,
        project_type = COALESCE(?, project_type),
        patreon_url = ?,
        updated_at = datetime('now')
    WHERE id = ? AND archived_at IS NULL AND status <> ?
    RETURNING ${COLUMNS.join(', ')}
  `);
  const setProjectDirStmt = db.prepare(`
    UPDATE projects
    SET project_dir = ?, updated_at = datetime('now')
    WHERE id = ?
    RETURNING ${COLUMNS.join(', ')}
  `);
  const deleteByIdStmt = db.prepare('DELETE FROM projects WHERE id = ?');
  const deleteReleasesStmt = db.prepare('DELETE FROM releases WHERE project_id = ?');
  const listActiveAssetFilterOptionsStmt = db.prepare(`
    SELECT id, title
    FROM projects
    WHERE archived_at IS NULL AND status <> 'archived'
    ORDER BY title COLLATE NOCASE ASC, id ASC
  `);
  return {
    /**
     * @param {number} id
     * @returns {ProjectRecord|undefined}
     */
    findById(id) {
      return findById.get(id);
    },

    /**
     * @param {string} slug
     * @returns {ProjectRecord|undefined}
     */
    findBySlug(slug) {
      return findBySlug.get(slug);
    },

    /**
     * @param {string} slug
     * @param {object} [options]
     * @param {number} [options.excludeId]
     * @returns {boolean}
     */
    slugExists(slug, { excludeId } = {}) {
      const params = [slug];
      let sql = 'SELECT COUNT(*) AS c FROM projects WHERE slug = ?';
      if (excludeId !== undefined) {
        sql += ' AND id != ?';
        params.push(excludeId);
      }
      const stmt = db.prepare(sql);
      const row = stmt.get(...params);
      return row.c > 0;
    },

    /**
     * @param {Object} input
     * @returns {ProjectRecord}
     */
    create(input) {
      if (typeof input.status !== 'string' || input.status.length === 0) {
        throw new TypeError('Project creation requires an explicit status.');
      }
      if (typeof input.projectType !== 'string' || input.projectType.length === 0) {
        throw new TypeError('Project creation requires an explicit projectType.');
      }
      const values = [
        input.title,
        input.slug,
        input.description,
        input.notes,
        input.status,
        input.projectType,
        input.patreonUrl ?? null,
      ];
      return insert.get(...values);
    },

    /**
     * @param {number} id
     * @param {Object} input
     * @returns {ProjectRecord|undefined}
     */
    update(id, input) {
      const values = [
        input.title,
        input.slug,
        input.description,
        input.notes,
        input.status,
        input.projectType ?? null,
        input.patreonUrl ?? null,
        id,
        ARCHIVED_PROJECT_STATUS,
      ];
      return update.get(...values);
    },

    /**
     * Permanently delete a project record by ID.
     * Used by project creation rollback and the project-service permanent
     * deletion workflow. This is NOT the public archive workflow — it is a
     * hard delete whose child-row behavior remains controlled by the schema.
     * @param {number} id
     * @returns {boolean} true if a row was deleted
     */
    deleteById(id) {
      const result = deleteByIdStmt.run(id);
      return result.changes > 0;
    },

    /**
     * Deletes every release of a project that is being deleted, with what the
     * schema cascades from them; releases.project_id is intentionally
     * ON DELETE RESTRICT.
     * @param {number} id
     */
    deleteReleases(id) {
      deleteReleasesStmt.run(id);
    },

    /**
     * Set the project_dir for a project and return the updated record.
     * Project directories are direct children of PROJECTS_ROOT.
     * @param {number} id
     * @param {string|null} projectDir Project directory name (e.g. "000042-my-project").
     * @returns {ProjectRecord|undefined}
     */
    setProjectDir(id, projectDir) {
      return setProjectDirStmt.get(projectDir, id);
    },

    /**
     * Every active project, unpaged. Pages take their project options from
     * CreatorCrate Core; this read serves the scheduled scan of every project
     * (`listScanEligibleProjects`), which has no web request whose authority a
     * Core catalogue read could be asked under.
     * @returns {Array<{ id: number, title: string }>}
     */
    listActiveAssetFilterOptions() {
      return listActiveAssetFilterOptionsStmt.all();
    },

  };
}
