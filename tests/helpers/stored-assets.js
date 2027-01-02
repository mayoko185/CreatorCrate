/**
 * The asset repository of a test's database with the writes only a test makes
 * directly: assets as a scan would record them, assets that went missing or
 * came back, and one recorded elsewhere. CreatorCrate Core does these in its own
 * transactions. And with ways to look at many rows at once, which the
 * application asks Core for.
 */
import { createAssetRepository as createApplicationAssetRepository } from '../../src/data/asset-repository.js';

export function createAssetRepository(db) {
  const repository = createApplicationAssetRepository(db);
  const upserted = db.prepare(`
    INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension, mime_type, size_bytes, modified_at,
      source_animated, is_present, last_seen_at, missing_since)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, datetime('now'), NULL)
    ON CONFLICT(project_id, relative_path) DO UPDATE SET
      source_generation = assets.source_generation + (CASE WHEN assets.is_present = 0 OR assets.size_bytes IS NOT excluded.size_bytes
        OR assets.modified_at IS NOT excluded.modified_at THEN 1 ELSE 0 END),
      category_id = excluded.category_id, nested_path = excluded.nested_path, filename = excluded.filename, extension = excluded.extension,
      mime_type = excluded.mime_type, size_bytes = excluded.size_bytes, modified_at = excluded.modified_at,
      source_animated = excluded.source_animated, is_present = 1, last_seen_at = datetime('now'), missing_since = NULL,
      updated_at = datetime('now')
    RETURNING id
  `).pluck();
  const marked = (projectId, where, paths) => db.prepare(`
    UPDATE assets
    SET is_present = 0, missing_since = COALESCE(missing_since, datetime('now')), updated_at = datetime('now')
    WHERE project_id = ? AND is_present = 1 ${where}
  `).run(projectId, ...paths).changes;

  const rowsWhere = (where, params) => (
    db.prepare(`SELECT id FROM assets WHERE ${where} ORDER BY filename COLLATE NOCASE ASC, id ASC`).pluck().all(...params)
      .map((id) => repository.findById(id))
  );

  return {
    ...repository,

    /** Every asset of a project, by filename. */
    findByProjectId: (projectId) => rowsWhere('project_id = ?', [projectId]),
    findByIds: (ids) => rowsWhere('id IN (SELECT value FROM json_each(?))', [JSON.stringify(ids)]),
    findByProjectIdAndPath: (projectId, relativePath) => rowsWhere('project_id = ? AND relative_path = ?', [projectId, relativePath])[0],
    /** Every asset of a category in the browser's default order. */
    findProjectAssetsByCategoryInBrowserOrder: (projectId, categoryId) => rowsWhere('project_id = ? AND category_id = ?', [projectId, categoryId]),

    /** Records one asset, or records it anew under its path. */
    upsert(projectId, relativePath, data) {
      return repository.findById(upserted.get(
        projectId, relativePath, data.categoryId ?? null, data.nestedPath ?? '', data.filename, data.extension, data.mimeType, data.sizeBytes,
        data.modifiedAt || null, data.sourceAnimated == null ? null : Number(data.sourceAnimated),
      ));
    },

    /** Records several, each under its `relativePath`. */
    upsertMany(projectId, rows) {
      return rows.map((row) => this.upsert(projectId, row.relativePath, row));
    },

    /** Records an asset at another path, as a movement of its file would. */
    relocate(id, relativePath, { categoryId = null, nestedPath = '' } = {}) {
      const filename = relativePath.split('/').pop();
      const extension = filename.lastIndexOf('.') > 0 ? filename.slice(filename.lastIndexOf('.') + 1).toLowerCase() : '';
      db.prepare('UPDATE assets SET relative_path = ?, filename = ?, extension = ?, category_id = ?, nested_path = ? WHERE id = ?')
        .run(relativePath, filename, extension, categoryId, nestedPath, id);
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
