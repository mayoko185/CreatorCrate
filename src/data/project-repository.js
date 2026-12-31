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

/**
 * One project's record, for the processing, previews and recovery this process
 * still carries out. CreatorCrate Core creates, changes and deletes projects
 * (native/creatorcrate-native/src/persistence/projects.rs).
 */
export function createProjectRepository(db) {
  const findById = db.prepare(`${SELECT_ALL} WHERE id = ?`);
  return {
    /**
     * @param {number} id
     * @returns {ProjectRecord|undefined}
     */
    findById(id) {
      return findById.get(id);
    },
  };
}
