/**
 * Project-directory ownership repository — the SQLite half of the project
 * ownership witness. A row binds a project to the opaque token its
 * `.creatorcrate-owner` marker must carry.
 *
 * No row means unbound, and a `pending` one is not established yet. Rows are
 * only read here: CreatorCrate Core writes them
 * (native/creatorcrate-native/src/persistence/ownership.rs and projects.rs).
 */

export const PROJECT_OWNERSHIP_STATES = Object.freeze(['pending', 'bound']);

export class InvalidProjectOwnershipError extends Error {
  constructor(message) {
    super(message);
    this.name = 'InvalidProjectOwnershipError';
  }
}

function requireProjectId(value) {
  if (!Number.isSafeInteger(value) || value < 1) {
    throw new InvalidProjectOwnershipError('projectId must be a positive integer.');
  }
  return value;
}

function mapRow(row) {
  if (!row) return null;
  return { projectId: row.project_id, token: row.token, state: row.state };
}

const SELECT = 'SELECT project_id, token, state FROM project_directory_ownership';

/**
 * @param {import('better-sqlite3').Database} db
 */
export function createProjectDirectoryOwnershipRepository(db) {
  const findStmt = db.prepare(`${SELECT} WHERE project_id = ?`);
  return {
    /** @returns {{ projectId: number, token: string, state: 'pending'|'bound' }|null} */
    findByProjectId(projectId) {
      return mapRow(findStmt.get(requireProjectId(projectId)));
    },

  };
}
