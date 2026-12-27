/**
 * The asset repository of a test's database with the writes only a test makes
 * directly: one asset as a scan would record it, and assets that went missing
 * or came back. The application does these in the transaction of a scan or of
 * a file action (`reconcileScannedAssets`, `upsertMany`).
 */
import { createAssetRepository as createApplicationAssetRepository } from '../../src/data/asset-repository.js';

export function createAssetRepository(db) {
  const repository = createApplicationAssetRepository(db);
  const marked = (projectId, where, paths) => db.prepare(`
    UPDATE assets
    SET is_present = 0, missing_since = COALESCE(missing_since, datetime('now')), updated_at = datetime('now')
    WHERE project_id = ? AND is_present = 1 ${where}
  `).run(projectId, ...paths).changes;

  return {
    ...repository,

    /** Records one asset, or records it anew under its path. */
    upsert(projectId, relativePath, data) {
      return repository.upsertMany(projectId, [{ ...data, relativePath }])[0];
    },

    markAllMissing: (projectId) => marked(projectId, '', []),

    /** Marks every asset missing whose path is not among `presentPaths`. */
    markMissingByProjectIdAndPathNotIn: (projectId, presentPaths) => (
      marked(projectId, 'AND relative_path NOT IN (SELECT value FROM json_each(?))', [JSON.stringify(presentPaths)])
    ),

    /** Marks those of `presentPaths` present again, each as another instance of its file. */
    restorePresent(projectId, presentPaths) {
      return db.prepare(`
        UPDATE assets
        SET is_present = 1, source_generation = source_generation + 1, last_seen_at = datetime('now'),
            missing_since = NULL, updated_at = datetime('now')
        WHERE project_id = ? AND is_present = 0 AND relative_path IN (SELECT value FROM json_each(?))
      `).run(projectId, JSON.stringify(presentPaths)).changes;
    },
  };
}
