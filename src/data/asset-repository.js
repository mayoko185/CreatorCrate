import { PATHS_OVERLAP_SQL_FUNCTION, registerSqlFunctions } from '../db.js';

/**
 * What this process itself still reads and writes of the assets table: one asset
 * by its id, and what a request found its source to be. Each is one statement;
 * everything else of the table is CreatorCrate Core's.
 *
 * All paths stored are relative to the project directory.
 * No absolute host/container paths are ever stored.
 */

const ASSET_COLUMNS = [
  'id',
  'project_id',
  'category_id',
  'relative_path',
  'nested_path',
  'filename',
  'extension',
  'mime_type',
  'size_bytes',
  'modified_at',
  'source_animated',
  'source_generation',
  'is_present',
  'last_seen_at',
  'missing_since',
  'generated_by',
  'generated_source_asset_id',
  'generated_source_relative_path',
  'generated_mode',
  'generated_variant',
  'generated_output_sha256',
  'generated_watermark_id',
  'created_at',
  'updated_at',
];

// Whether nothing recorded still acts on the path of the row being updated, on
// a directory above it or on anything beneath it: no item of an unsettled
// native operation on the project's directory that protects its paths. While
// one does, what was read there is not a settled source. Recording such an
// item needs the write lock the update holds from its start, so the two cannot
// cross. Names compare as Core compares them by default (PATHS_OVERLAP_SQL_FUNCTION).
const NO_PENDING_PATH = `NOT EXISTS (
        SELECT 1 FROM native_operation_items AS item
        JOIN native_operations AS operation ON operation.operation_id = item.operation_id
        WHERE item.pending = 1 AND operation.phase <> 'settled'
          AND operation.root_label = 'projects' AND operation.project_id = assets.project_id
          AND (${PATHS_OVERLAP_SQL_FUNCTION}(item.path, assets.relative_path)
            OR ${PATHS_OVERLAP_SQL_FUNCTION}(item.source_path, assets.relative_path)))`;

/**
 * Create an asset repository bound to a database connection.
 * @param {import('better-sqlite3').Database} db
 */
export function createAssetRepository(db) {
  registerSqlFunctions(db);

  const findByIdStmt = db.prepare(`
    SELECT ${ASSET_COLUMNS.join(', ')}
    FROM assets
    WHERE id = ?
  `);

  const setSourceAnimationIfUnknownStmt = db.prepare(`
    UPDATE assets SET source_animated = ?
    WHERE id = ? AND project_id = ? AND relative_path = ?
      AND extension = ? AND size_bytes = ? AND modified_at IS ?
      AND is_present = 1 AND source_animated IS NULL
      AND ${NO_PENDING_PATH}
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);
  // Request-time source reconciliation: the WHERE clause pins the old
  // authoritative row (path/extension/size/mtime/animation/source generation),
  // SET writes the newly observed tuple and, in the same statement, advances
  // the source generation when a new source instance was established. A row a
  // scan or another request already moved on no longer matches and is left
  // untouched, so one observed transition never increments twice.
  const reconcileSourceStmt = db.prepare(`
    UPDATE assets SET size_bytes = ?, modified_at = ?, source_animated = ?,
      source_generation = source_generation + ?
    WHERE id = ? AND project_id = ? AND relative_path = ?
      AND extension = ? AND size_bytes = ? AND modified_at IS ?
      AND is_present = 1 AND source_animated IS ? AND source_generation = ?
      AND ${NO_PENDING_PATH}
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  return {
    /**
     * Find an asset by its id.
     * @param {number} id
     * @returns {import('./asset-repository.js').AssetRecord|undefined}
     */
    findById(id) {
      return findByIdStmt.get(id);
    },

    /**
     * Records what a source nothing was known of was read to be. Returns the
     * updated row, or undefined when `asset` is no longer the stored row, is
     * known by now, or its path is still protected for native work.
     */
    setSourceAnimationIfUnknown(asset, animated) {
      return setSourceAnimationIfUnknownStmt.get(
        animated, asset.id, asset.project_id, asset.relative_path,
        asset.extension, asset.size_bytes, asset.modified_at,
      );
    },

    /**
     * Conditionally replace an asset's source tuple (size/mtime and, for
     * GIF/WebP, `source_animated`) with a newly observed one. `source.animated`
     * undefined keeps the stored animation value (PNG/JPEG). Returns the
     * updated row, or undefined when `asset` is no longer the stored row or
     * its path is still protected for native work.
     */
    reconcileSource(asset, source, { replaced = false } = {}) {
      const animated = source.animated === undefined
        ? asset.source_animated
        : Number(source.animated);
      // `replaced` is the caller's descriptor/path proof of a new file instance
      // even when the tuple compares equal; a known animation state flipping is
      // equally a different file. Learning an unknown animation state is not.
      const newSourceInstance = replaced
        || source.size !== asset.size_bytes
        || source.mtime !== asset.modified_at
        || (asset.source_animated != null && animated != null && animated !== asset.source_animated);
      return reconcileSourceStmt.get(
        source.size, source.mtime, animated, newSourceInstance ? 1 : 0,
        asset.id, asset.project_id, asset.relative_path,
        asset.extension, asset.size_bytes, asset.modified_at, asset.source_animated,
        asset.source_generation ?? 0,
      );
    },

  };
}

/**
 * @typedef {object} AssetRecord
 * @property {number} id
 * @property {number} project_id
 * @property {number|null} category_id
 * @property {number|null} [category_record_id]
 * @property {number|null} [category_project_id]
 * @property {string|null} [category_display_name]
 * @property {string|null} [category_directory_slug]
 * @property {number|null} [category_display_order]
 * @property {number|null} [category_enabled]
 * @property {string} relative_path
 * @property {string} nested_path
 * @property {string} filename
 * @property {string} extension
 * @property {string} mime_type
 * @property {number} size_bytes
 * @property {string|null} modified_at
 * @property {number} is_present
 * @property {string|null} last_seen_at
 * @property {string|null} missing_since
 * @property {string} created_at
 * @property {string} updated_at
 */
