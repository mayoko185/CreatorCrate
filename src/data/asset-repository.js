import { pathKey } from '../services/asset-processing-contracts.js';
import { classifyComicAsset } from '../services/asset-metadata.js';

/**
 * Asset repository — SQL operations for the assets table.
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

// ON CONFLICT(project_id, relative_path) for a newly written file: a restored
// row or a changed size/mtime is a new source instance. Re-upserting the same
// observed tuple keeps the generation.
const SOURCE_REPLACED_ON_CONFLICT = `CASE WHEN assets.is_present = 0
  OR assets.size_bytes IS NOT excluded.size_bytes
  OR assets.modified_at IS NOT excluded.modified_at THEN 1 ELSE 0 END`;

const ALLOWED_SORTS = {
  filename: { column: 'filename COLLATE NOCASE' },
  size: { column: 'size_bytes' },
  modified: { column: 'modified_at' },
};

const ASSET_PROCESSING_SCOPE_ORDER = 'ORDER BY filename COLLATE NOCASE ASC, id ASC';

function buildOrderClause(sortBy, order) {
  const sort = ALLOWED_SORTS[sortBy] || ALLOWED_SORTS.filename;
  const direction = order === 'asc' ? 'ASC' : 'DESC';
  return `ORDER BY ${sort.column} ${direction}`;
}

/**
 * Canonical asset-browser order clause builder. Explicit sort keys only —
 * no natural sort. Every branch ends with `a.id ASC` as a deterministic
 * tie-breaker. Null placement for modified/size/category is fixed (nulls
 * last) independent of the requested direction, so toggling asc/desc never
 * moves missing-value rows to the top.
 *
 * The project sort is opt-in for the cross-project browser. Keeping it out of
 * the default helper path preserves the existing project-scoped fallback for
 * unknown sort values.
 *
 * @param {'filename'|'modified'|'size'|'category'|'project'} sortBy
 * @param {'asc'|'desc'} order
 * @param {object} [options]
 * @param {boolean} [options.includeProjectSort]
 * @returns {string} a full `ORDER BY ...` clause
 */
function buildAssetBrowserOrderClause(sortBy, order, { includeProjectSort = false } = {}) {
  const dir = order === 'desc' ? 'DESC' : 'ASC';

  if (includeProjectSort && sortBy === 'project') {
    return `ORDER BY p.title COLLATE NOCASE ${dir}, p.id ASC, a.id ASC`;
  }
  if (sortBy === 'modified') {
    return `ORDER BY (a.modified_at IS NULL) ASC, a.modified_at ${dir}, a.id ASC`;
  }
  if (sortBy === 'size') {
    return `ORDER BY (a.size_bytes IS NULL) ASC, a.size_bytes ${dir}, a.id ASC`;
  }
  if (sortBy === 'category') {
    return `ORDER BY (a.category_id IS NULL) ASC, c.display_order ${dir}, a.category_id ${dir}, a.nested_path COLLATE NOCASE ${dir}, a.filename COLLATE NOCASE ${dir}, a.id ASC`;
  }
  return `ORDER BY a.filename COLLATE NOCASE ${dir}, a.id ASC`;
}

const CATEGORY_JOIN = 'LEFT JOIN project_asset_categories c ON c.project_id = a.project_id AND c.id = a.category_id';

const QUALIFIED_ASSET_COLUMNS = ASSET_COLUMNS.map((column) => `a.${column}`).join(', ');
const AUTO_RENAME_CATEGORY_COLUMNS = [
  'c.id AS category_record_id',
  'c.project_id AS category_project_id',
  'c.display_name AS category_display_name',
  'c.directory_slug AS category_directory_slug',
  'c.display_order AS category_display_order',
  'c.enabled AS category_enabled',
].join(', ');

function escapeLike(value) {
  return value.replace(/\\/g, '\\\\').replace(/%/g, '\\%').replace(/_/g, '\\_');
}

// ─── Release Manage Assets bounded pagination ───────────────────────────

// Detects a UNIQUE(project_id, relative_path) violation (idx_assets_project_path)
// from updateAssetLocationStmt specifically, so an unrelated constraint
// failure is never mistaken for a destination-path conflict.
function isAssetPathUniqueConstraintError(err) {
  return (
    err != null &&
    err.code === 'SQLITE_CONSTRAINT_UNIQUE' &&
    typeof err.message === 'string' &&
    err.message.includes('assets.project_id, assets.relative_path')
  );
}

function isGeneratedArtifactPathUniqueConstraintError(err) {
  return (
    err != null
    && err.code === 'SQLITE_CONSTRAINT_UNIQUE'
    && typeof err.message === 'string'
    && err.message.includes('generated_artifacts.project_id, generated_artifacts.relative_path')
  );
}

/**
 * Create an asset repository bound to a database connection.
 * @param {import('better-sqlite3').Database} db
 */
export function createAssetRepository(db) {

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
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  const findByPathStmt = db.prepare(`
    SELECT ${ASSET_COLUMNS.join(', ')}
    FROM assets
    WHERE project_id = ? AND relative_path = ?
  `);

  // Durable provenance of a generated output is internal ownership state for
  // processing, so it is read separately and never included in ASSET_COLUMNS.
  const findGeneratedOutputProvenanceStmt = db.prepare(`
    SELECT generated_output_provenance
    FROM assets
    WHERE project_id = ? AND id = ?
  `).pluck();
  // A rolled-back replacement restores the prior output's bytes as a new file, so the row's
  // provenance must describe that restored object. Compare-and-set against the provenance
  // and content the row held when processing began; nothing else about the row changes.
  const reconcileGeneratedOutputProvenanceStmt = db.prepare(`
    UPDATE assets
    SET generated_output_provenance = ?
    WHERE project_id = ?
      AND id = ?
      AND relative_path = ?
      AND generated_by = 'watermark'
      AND generated_output_sha256 IS ?
      AND generated_output_provenance IS ?
    RETURNING id
  `).pluck();
  const reconcileGeneratedOutputProvenanceTx = db.transaction((projectId, updates) => {
    if (!Array.isArray(updates)) {
      throw new TypeError('Generated output provenance reconciliation requires an array.');
    }
    for (const update of updates) {
      const reconciled = reconcileGeneratedOutputProvenanceStmt.get(
        update.provenance ?? null,
        projectId,
        update.assetId,
        update.expectedRelativePath,
        update.expectedGeneratedOutputSha256 ?? null,
        update.expectedProvenance ?? null,
      );
      if (reconciled === undefined) {
        const error = new Error('Generated output provenance did not match the expected database state.');
        error.code = 'STALE_STATE';
        throw error;
      }
    }
    return updates.length;
  });
  // The generated-artifact counterpart: a rolled-back archive replacement restores the prior
  // archive's bytes as a new file. Compare-and-set against the path, hash and provenance the
  // row held when processing began; nothing else about the row changes.
  const reconcileGeneratedArtifactProvenanceStmt = db.prepare(`
    UPDATE generated_artifacts
    SET output_provenance = ?
    WHERE project_id = ?
      AND id = ?
      AND relative_path = ?
      AND sha256 = ?
      AND output_provenance IS ?
    RETURNING id
  `).pluck();
  const reconcileGeneratedArtifactProvenanceTx = db.transaction((projectId, updates) => {
    if (!Array.isArray(updates)) {
      throw new TypeError('Generated artifact provenance reconciliation requires an array.');
    }
    for (const update of updates) {
      const reconciled = reconcileGeneratedArtifactProvenanceStmt.get(
        update.provenance ?? null,
        projectId,
        update.artifactId,
        update.expectedRelativePath,
        update.expectedSha256,
        update.expectedProvenance ?? null,
      );
      if (reconciled === undefined) {
        const error = new Error('Generated artifact provenance did not match the expected database state.');
        error.code = 'STALE_STATE';
        throw error;
      }
    }
    return updates.length;
  });

  const insertGeneratedArtifactStmt = db.prepare(`
    INSERT INTO generated_artifacts (
      project_id, relative_path, kind, generated_by, generated_mode, generated_watermark_id, sha256, size_bytes,
      output_provenance
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
    RETURNING id, project_id, relative_path, kind, generated_by, generated_mode, generated_watermark_id, sha256, size_bytes, output_provenance, created_at, updated_at
  `);
  // output_provenance is always rewritten: a replacement records the new output's
  // provenance, or NULL when its publication was not strictly proven.
  const updateGeneratedArtifactStmt = db.prepare(`
    UPDATE generated_artifacts
    SET sha256 = ?, size_bytes = ?, generated_by = ?, generated_mode = ?, generated_watermark_id = ?,
        output_provenance = ?, updated_at = datetime('now')
    WHERE project_id = ? AND id = ? AND relative_path = ? AND kind = ? AND sha256 = ? AND generated_watermark_id IS ?
      AND output_provenance IS ?
    RETURNING id, project_id, relative_path, kind, generated_by, generated_mode, generated_watermark_id, sha256, size_bytes, output_provenance, created_at, updated_at
  `);

  const findPresentProjectAssetsStmt = db.prepare(`
    SELECT ${ASSET_COLUMNS.join(', ')}
    FROM assets
    WHERE project_id = ? AND is_present = 1
    ${ASSET_PROCESSING_SCOPE_ORDER}
  `);

  const findPresentProjectRootAssetsStmt = db.prepare(`
    SELECT ${ASSET_COLUMNS.join(', ')}
    FROM assets
    WHERE project_id = ?
      AND is_present = 1
      AND instr(relative_path, '/') = 0
    ${ASSET_PROCESSING_SCOPE_ORDER}
  `);

  const findPresentProjectDirectoryAssetsStmt = db.prepare(`
    SELECT ${ASSET_COLUMNS.join(', ')}
    FROM assets
    WHERE project_id = ?
      AND is_present = 1
      AND substr(relative_path, 1, length(?)) = ?
    ${ASSET_PROCESSING_SCOPE_ORDER}
  `);

  const findPresentProjectImmediateDirectoryAssetsStmt = db.prepare(`
    SELECT ${ASSET_COLUMNS.join(', ')}
    FROM assets
    WHERE project_id = ?
      AND is_present = 1
      AND substr(relative_path, 1, length(?)) = ?
      AND instr(substr(relative_path, length(?) + 1), '/') = 0
    ${ASSET_PROCESSING_SCOPE_ORDER}
  `);

  // Same-ID location update for asset rename/move (Phase: asset actions
  // chunk 1). Identifies the row by project_id + id + the caller-supplied
  // expected old relative_path so a stale/racing caller updates nothing.
  // The UNIQUE(project_id, relative_path) index (idx_assets_project_path)
  // makes a destination already owned by another row fail this statement
  // with a SQLITE_CONSTRAINT_UNIQUE error rather than silently overwriting
  // it; the wrapping method below translates that into a conflict result.
  const updateAssetLocationStmt = db.prepare(`
    UPDATE assets
    SET relative_path = ?,
        filename = ?,
        extension = ?,
        mime_type = ?,
        category_id = ?,
        nested_path = ?,
        size_bytes = ?,
        modified_at = ?,
        is_present = 1,
        last_seen_at = datetime('now'),
        missing_since = NULL,
        updated_at = datetime('now')
    WHERE project_id = ? AND id = ? AND relative_path = ?
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  const upsertStmt = db.prepare(`
    INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension, mime_type, size_bytes, modified_at, source_animated, is_present, last_seen_at, missing_since)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, datetime('now'), NULL)
    ON CONFLICT(project_id, relative_path) DO UPDATE SET
      source_generation = assets.source_generation + (${SOURCE_REPLACED_ON_CONFLICT}),
      category_id = excluded.category_id,
      nested_path = excluded.nested_path,
      filename = excluded.filename,
      extension = excluded.extension,
      mime_type = excluded.mime_type,
      size_bytes = excluded.size_bytes,
      modified_at = excluded.modified_at,
      source_animated = excluded.source_animated,
      is_present = 1,
      last_seen_at = datetime('now'),
      missing_since = NULL,
      updated_at = datetime('now')
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  const insertConversionOutputStmt = db.prepare(`
    INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension, mime_type, size_bytes, modified_at, is_present, last_seen_at, missing_since)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, datetime('now'), NULL)
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  const insertWatermarkOutputStmt = db.prepare(`
    INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension, mime_type, size_bytes, modified_at, is_present, last_seen_at, missing_since, generated_by, generated_source_asset_id, generated_source_relative_path, generated_mode, generated_variant, generated_output_sha256, generated_watermark_id, generated_output_provenance)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, datetime('now'), NULL, 'watermark', ?, ?, ?, ?, ?, ?, ?)
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  // Recreating a generated output is one new source instance: its tuple,
  // animation classification and generation advance land together. The WHERE
  // clause pins both the generated ownership and the source authority
  // (extension/size/mtime/presence/animation/source generation) captured
  // before rendering, so a scan or request-time reconciliation that
  // established newer authority meanwhile leaves this stale write unmatched.
  const updateWatermarkOutputStmt = db.prepare(`
    UPDATE assets
    SET relative_path = ?,
        filename = ?,
        extension = ?,
        mime_type = ?,
        category_id = ?,
        nested_path = ?,
        size_bytes = ?,
        modified_at = ?,
        source_animated = ?,
        is_present = 1,
        last_seen_at = datetime('now'),
        missing_since = NULL,
        generated_by = 'watermark',
        generated_source_asset_id = ?,
        generated_source_relative_path = ?,
        generated_mode = ?,
        generated_variant = ?,
        generated_output_sha256 = ?,
        generated_watermark_id = ?,
        generated_output_provenance = ?,
        source_generation = source_generation + 1,
        updated_at = datetime('now')
    WHERE project_id = ?
      AND id = ?
      AND relative_path = ?
      AND generated_by = 'watermark'
      AND generated_source_asset_id IS ?
      AND generated_source_relative_path IS ?
      AND generated_mode IS ?
      AND generated_variant IS ?
      AND generated_output_sha256 IS ?
      AND generated_watermark_id IS ?
      AND generated_output_provenance IS ?
      AND extension IS ?
      AND size_bytes IS ?
      AND modified_at IS ?
      AND is_present = ?
      AND source_animated IS ?
      AND source_generation = ?
      RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  // A validated publication is a new source even when size and mtime match.
  // Compare the captured source authority without changing catalogue ownership.
  const updateComicSourceStmt = db.prepare(`
    UPDATE assets
    SET size_bytes = ?, modified_at = ?, source_animated = NULL,
        source_generation = source_generation + 1,
        is_present = 1, last_seen_at = datetime('now'), missing_since = NULL,
        updated_at = datetime('now')
    WHERE project_id = ? AND id = ? AND relative_path = ?
      AND extension = ? AND size_bytes = ? AND modified_at IS ?
      AND is_present = ? AND source_animated IS ? AND source_generation = ?
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  // An in-place re-encode is one new source instance: the new tuple, the new
  // bytes' animation classification and the generation advance land together
  // so a later scan or Preview reconciliation finds nothing left to correct.
  const updateConversionReencodeStmt = db.prepare(`
    UPDATE assets
    SET size_bytes = ?,
        modified_at = ?,
        source_animated = ?,
        source_generation = source_generation + 1,
        is_present = 1,
        last_seen_at = datetime('now'),
        missing_since = NULL,
        updated_at = datetime('now')
    WHERE project_id = ?
      AND id = ?
      AND relative_path = ?
      AND size_bytes = ?
      AND modified_at IS ?
      AND is_present = 1
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  const upsertManyTx = db.transaction((projectId, assets) => {
    if (!Array.isArray(assets)) {
      throw new TypeError('Asset upsert input must be an array.');
    }

    return assets.map((data) => upsertStmt.get(
      projectId,
      data.relativePath,
      data.categoryId ?? null,
      data.nestedPath ?? '',
      data.filename,
      data.extension,
      data.mimeType,
      data.sizeBytes,
      data.modifiedAt || null,
      data.sourceAnimated == null ? null : Number(data.sourceAnimated),
    ));
  });

  const deleteAssetStmt = db.prepare(`
    DELETE FROM assets
    WHERE project_id = ? AND id = ? AND relative_path = ?
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  const deleteManyTx = db.transaction((projectId, expectedAssets) => {
    if (!Array.isArray(expectedAssets)) {
      throw new TypeError('Asset delete input must be an array.');
    }

    const deleted = [];
    for (const expected of expectedAssets) {
      const asset = deleteAssetStmt.get(projectId, expected.assetId, expected.relativePath);
      if (!asset) {
        const error = new Error('Asset delete did not match the expected database state.');
        error.code = 'NOT_FOUND';
        throw error;
      }
      deleted.push(asset);
    }
    return deleted;
  });

  const deleteMissingAssetStmt = db.prepare(`
    DELETE FROM assets
    WHERE project_id = ? AND id = ? AND relative_path = ? AND is_present = 0
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  const deleteMissingManyTx = db.transaction((projectId, expectedAssets) => {
    if (!Array.isArray(expectedAssets)) {
      throw new TypeError('Missing asset delete input must be an array.');
    }

    const deleted = [];
    for (const expected of expectedAssets) {
      const asset = deleteMissingAssetStmt.get(projectId, expected.assetId, expected.relativePath);
      if (!asset) {
        const error = new Error('Missing asset delete did not match the expected database state.');
        error.code = 'NOT_FOUND';
        throw error;
      }
      deleted.push(asset);
    }
    return deleted;
  });

  const selectExistingForReconcileStmt = db.prepare(`
    SELECT id, category_id, nested_path, relative_path, filename, extension, mime_type, size_bytes, modified_at, source_animated, is_present
    FROM assets
    WHERE project_id = ?
  `);

  const insertReconcileStmt = db.prepare(`
    INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension, mime_type, size_bytes, modified_at, source_animated, is_present, last_seen_at, missing_since)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, datetime('now'), NULL)
  `);

  const updateReconcileStmt = db.prepare(`
    UPDATE assets
    SET category_id = ?,
        nested_path = ?,
        filename = ?,
        extension = ?,
        mime_type = ?,
        size_bytes = ?,
        modified_at = ?,
        source_animated = ?,
        source_generation = source_generation + ?,
        is_present = 1,
        last_seen_at = datetime('now'),
        missing_since = NULL,
        updated_at = datetime('now')
    WHERE id = ?
  `);

  const markMissingNotInReconcileStmt = (presentPaths) => {
    const placeholders = presentPaths.map(() => '?').join(',');
    return db.prepare(`
      UPDATE assets
      SET is_present = 0,
          missing_since = COALESCE(missing_since, datetime('now')),
          updated_at = datetime('now')
      WHERE project_id = ? AND relative_path NOT IN (${placeholders}) AND is_present = 1
    `);
  };

  const markAllMissingReconcileStmt = db.prepare(`
    UPDATE assets
    SET is_present = 0,
        missing_since = COALESCE(missing_since, datetime('now')),
        updated_at = datetime('now')
    WHERE project_id = ? AND is_present = 1
  `);

  const selectGeneratedArtifactPathsForReconcileStmt = db.prepare(`
    SELECT relative_path FROM generated_artifacts WHERE project_id = ?
  `);

  /**
   * Atomic scan reconciliation. Takes the complete discovered snapshot for a
   * project (already classified with categoryId/nestedPath) and applies it
   * in one transaction: inserts new paths, restores/updates existing ones
   * (including a path-derived-field-only repair when size/mtime match), and
   * marks undiscovered paths missing. Rolls back entirely on any failure.
   *
   * Supported comics may have both a catalogue row and generated-artifact
   * provenance; catalogue visibility does not grant replacement authority.
   * Other new artifact-owned paths remain excluded, matching the processing
   * planner's platform path key. Existing asset rows reconcile normally.
   *
   * `isHeld`, when given, names paths whose files an unsettled native
   * operation still protects. What a scan observes there is not a settled
   * fact: such a path is neither inserted, updated, restored nor marked
   * missing, and its row keeps its existing state until the operation
   * settles and a later scan observes it.
   *
   * @param {number} projectId
   * @param {Array<{relativePath: string, filename: string, extension: string, mimeType: string, sizeBytes: number, modifiedAt: string|null, categoryId: number|null, nestedPath: string}>} discovered
   * @param {((relativePath: string) => boolean)|null} [isHeld]
   * @returns {{ added: number, updated: number, removed: number, total: number, held?: number }}
   */
  const reconcileScannedAssetsTx = db.transaction((projectId, discovered, isHeld) => {
    const existingByPath = new Map(
      selectExistingForReconcileStmt.all(projectId).map((row) => [row.relative_path, row])
    );
    const generatedArtifactPathKeys = new Set(
      selectGeneratedArtifactPathsForReconcileStmt.all(projectId).map((row) => pathKey(row.relative_path))
    );

    let added = 0;
    let updated = 0;
    const discoveredPaths = [];
    const heldPaths = new Set();
    if (isHeld) {
      for (const relativePath of existingByPath.keys()) {
        if (isHeld(relativePath)) heldPaths.add(relativePath);
      }
    }
    let heldDiscovered = 0;

    for (const file of discovered) {
      const existing = existingByPath.get(file.relativePath);
      if (isHeld?.(file.relativePath)) {
        heldDiscovered++;
        continue;
      }
      if (!existing && generatedArtifactPathKeys.has(pathKey(file.relativePath))
        && !classifyComicAsset(file).comic) continue;
      discoveredPaths.push(file.relativePath);
      const categoryId = file.categoryId ?? null;
      const nestedPath = file.nestedPath ?? '';
      const modifiedAt = file.modifiedAt || null;

      if (!existing) {
        insertReconcileStmt.run(
          projectId,
          file.relativePath,
          categoryId,
          nestedPath,
          file.filename,
          file.extension,
          file.mimeType,
          file.sizeBytes,
          modifiedAt,
          file.sourceAnimated == null ? null : Number(file.sourceAnimated),
        );
        added++;
        continue;
      }

      const sourceAnimated = file.sourceAnimated == null ? null : Number(file.sourceAnimated);
      // A restored row or a changed observed source is a new source instance;
      // path-derived repairs and first-time animation classification are not.
      const newSourceInstance =
        existing.is_present === 0 ||
        existing.size_bytes !== file.sizeBytes ||
        existing.modified_at !== modifiedAt ||
        (existing.source_animated != null && sourceAnimated != null
          && existing.source_animated !== sourceAnimated);
      const changed =
        newSourceInstance ||
        existing.category_id !== categoryId ||
        existing.nested_path !== nestedPath ||
        existing.filename !== file.filename ||
        existing.extension !== file.extension ||
        existing.mime_type !== file.mimeType ||
        existing.source_animated !== sourceAnimated;

      if (changed) {
        updateReconcileStmt.run(
          categoryId,
          nestedPath,
          file.filename,
          file.extension,
          file.mimeType,
          file.sizeBytes,
          modifiedAt,
          sourceAnimated,
          newSourceInstance ? 1 : 0,
          existing.id,
        );
        updated++;
      }
    }

    const retainedPaths = heldPaths.size === 0
      ? discoveredPaths
      : [...new Set([...discoveredPaths, ...heldPaths])];
    const removed =
      retainedPaths.length === 0
        ? markAllMissingReconcileStmt.run(projectId).changes
        : markMissingNotInReconcileStmt(retainedPaths).run(projectId, ...retainedPaths).changes;

    const total = countByProjectStmt.get(projectId).c;

    if (!isHeld) return { added, updated, removed, total };
    return { added, updated, removed, total, held: heldDiscovered };
  });

  // ─── Phase 2 chunk 2: project-category mutation support ────────────────

  const countAssetsByCategoryStmt = db.prepare(`
    SELECT COUNT(*) AS c FROM assets WHERE project_id = ? AND category_id = ?
  `);

  const countByProjectStmt = db.prepare(`
    SELECT COUNT(*) AS c FROM assets WHERE project_id = ?
  `);

  function executeAssetLocationUpdate(projectId, assetId, expectedOldRelativePath, data) {
    let updated;
    try {
      updated = updateAssetLocationStmt.get(
        data.relativePath,
        data.filename,
        data.extension,
        data.mimeType,
        data.categoryId ?? null,
        data.nestedPath ?? '',
        data.sizeBytes,
        data.modifiedAt || null,
        projectId,
        assetId,
        expectedOldRelativePath,
      );
    } catch (err) {
      if (isAssetPathUniqueConstraintError(err)) {
        const conflict = new Error('Asset location update destination conflicts with another row.');
        conflict.code = 'DESTINATION_CONFLICT';
        throw conflict;
      }
      throw err;
    }

    if (!updated) {
      const missing = new Error('Asset location update did not match the expected row.');
      missing.code = 'NOT_FOUND';
      throw missing;
    }

    return updated;
  }

  // SQLite checks the UNIQUE(project_id, relative_path) index immediately.
  // Stage every changed row through a unique temporary path first so swaps and
  // cycles can commit as one transaction without exposing an intermediate
  // database state to callers.
  const updateAssetLocationsTx = db.transaction((projectId, updates) => {
    if (!Array.isArray(updates)) {
      throw new TypeError('Asset location updates must be an array.');
    }

    for (const update of updates) {
      if (update.expectedDatabaseFilename === undefined) continue;
      const current = findByIdStmt.get(update.assetId);
      const matches = current
        && current.project_id === projectId
        && current.relative_path === update.expectedOldRelativePath
        && current.filename === update.expectedDatabaseFilename
        && current.category_id === (update.expectedDatabaseCategoryId ?? null)
        && (current.nested_path ?? '') === (update.expectedDatabaseNestedPath ?? '')
        && current.size_bytes === update.expectedDatabaseSizeBytes
        && current.modified_at === (update.expectedDatabaseModifiedAt || null)
        && (current.is_present === 1 || current.is_present === true) === Boolean(update.expectedDatabasePresent);
      if (!matches) {
        const stale = new Error('Asset database state no longer matches the signed plan.');
        stale.code = 'STALE_STATE';
        throw stale;
      }
    }

    for (const update of updates) {
      executeAssetLocationUpdate(
        projectId,
        update.assetId,
        update.expectedOldRelativePath,
        {
          relativePath: update.temporaryRelativePath,
          filename: update.temporaryFilename,
          extension: update.temporaryExtension,
          mimeType: update.temporaryMimeType,
          categoryId: update.categoryId,
          nestedPath: update.temporaryNestedPath,
          sizeBytes: update.sizeBytes,
          modifiedAt: update.modifiedAt,
        },
      );
    }

    return updates.map((update) => executeAssetLocationUpdate(
      projectId,
      update.assetId,
      update.temporaryRelativePath,
      {
        relativePath: update.relativePath,
        filename: update.filename,
        extension: update.extension,
        mimeType: update.mimeType,
        categoryId: update.categoryId,
        nestedPath: update.nestedPath,
        sizeBytes: update.sizeBytes,
        modifiedAt: update.modifiedAt,
      },
    ));
  });

  const applyAssetConversionsTx = db.transaction((projectId, {
    moves = [],
    deletes = [],
    outputs = [],
    reencodes = [],
  } = {}) => {
    if (!Array.isArray(moves) || !Array.isArray(deletes)
      || !Array.isArray(outputs) || !Array.isArray(reencodes)) {
      throw new TypeError('Asset conversion mutation input must contain arrays.');
    }

    const moved = moves.map((move) => executeAssetLocationUpdate(
      projectId,
      move.assetId,
      move.expectedOldRelativePath,
      move.data,
    ));

    const deleted = [];
    for (const expected of deletes) {
      const asset = deleteAssetStmt.get(projectId, expected.assetId, expected.relativePath);
      if (!asset) {
        const error = new Error('Asset conversion delete did not match the expected database state.');
        error.code = 'NOT_FOUND';
        throw error;
      }
      deleted.push(asset);
    }

    const reencoded = [];
    for (const update of reencodes) {
      const asset = updateConversionReencodeStmt.get(
        update.sizeBytes,
        update.modifiedAt || null,
        update.sourceAnimated == null ? null : Number(update.sourceAnimated),
        projectId,
        update.assetId,
        update.expectedRelativePath,
        update.expectedSizeBytes,
        update.expectedModifiedAt || null,
      );
      if (!asset) {
        const error = new Error('Asset conversion re-encode did not match the expected database state.');
        error.code = 'STALE_STATE';
        throw error;
      }
      reencoded.push(asset);
    }

    const inserted = [];
    for (const output of outputs) {
      try {
        inserted.push(insertConversionOutputStmt.get(
          projectId,
          output.relativePath,
          output.categoryId ?? null,
          output.nestedPath ?? '',
          output.filename,
          output.extension,
          output.mimeType,
          output.sizeBytes,
          output.modifiedAt || null,
        ));
      } catch (err) {
        if (isAssetPathUniqueConstraintError(err)) {
          const conflict = new Error('Asset conversion output destination conflicts with another row.');
          conflict.code = 'DESTINATION_CONFLICT';
          throw conflict;
        }
        throw err;
      }
    }

    return { moved, deleted, reencoded, outputs: inserted };
  });

  const applyAssetWatermarksTx = db.transaction((projectId, {
    replacements = [],
    deletes = [],
    outputs = [],
    artifactReplacements = [],
    artifactOutputs = [],
    comicSourceUpdates = [],
  } = {}) => {
    if (![replacements, deletes, outputs, artifactReplacements, artifactOutputs, comicSourceUpdates].every(Array.isArray)) {
      throw new TypeError('Asset watermark mutation input must contain arrays.');
    }

    const comicAssetIds = new Set();
    const comicPaths = new Set();
    for (const update of comicSourceUpdates) {
      const relativePath = update?.relativePath;
      const extension = update?.expectedExtension;
      if (!Number.isSafeInteger(update?.assetId) || update.assetId <= 0
        || typeof relativePath !== 'string' || /[\\:\u0000-\u001f\u007f]/.test(relativePath)
        || relativePath.split('/').some((part) => !part || part === '.' || part === '..')
        || typeof extension !== 'string' || !['cbz', 'cbr', 'cb7'].includes(extension.toLowerCase())
        || !relativePath.toLowerCase().endsWith(`.${extension.toLowerCase()}`)
        || !Number.isSafeInteger(update.expectedSourceGeneration) || update.expectedSourceGeneration < 0
        || update.expectedSourceGeneration >= Number.MAX_SAFE_INTEGER
        || !Number.isSafeInteger(update.expectedSizeBytes) || update.expectedSizeBytes < 0
        || !(update.expectedModifiedAt === null || typeof update.expectedModifiedAt === 'string')
        || ![0, 1, false, true].includes(update.expectedIsPresent)
        || ![null, 0, 1, false, true].includes(update.expectedSourceAnimated)
        || !Number.isSafeInteger(update.data?.sizeBytes) || update.data.sizeBytes < 0
        || typeof update.data?.modifiedAt !== 'string' || !Number.isFinite(Date.parse(update.data.modifiedAt))) {
        throw new TypeError('Comic source update requires a canonical comic path and captured source state.');
      }
      // Only a destination in this publication batch can change its indexed source.
      // This binding adds no replacement authority; artifact CAS checks still apply.
      const artifacts = [...artifactReplacements, ...artifactOutputs]
        .filter((artifact) => pathKey(artifact.relativePath) === pathKey(relativePath));
      if (artifacts.length !== 1 || artifacts[0].relativePath !== relativePath
        || artifacts[0].sizeBytes !== update.data.sizeBytes
        || comicAssetIds.has(update.assetId) || comicPaths.has(pathKey(relativePath))
        || [...replacements, ...deletes].some((entry) => entry.assetId === update.assetId)
        || [...outputs, ...replacements.map((entry) => entry.data), ...deletes]
          .some((entry) => pathKey(entry.relativePath) === pathKey(relativePath))) {
        const error = new Error('Comic source update conflicts with its publication destination.');
        error.code = 'DESTINATION_CONFLICT';
        throw error;
      }
      comicAssetIds.add(update.assetId);
      comicPaths.add(pathKey(relativePath));
    }

    const replaced = [];
    for (const replacement of replacements) {
      if (!Number.isSafeInteger(replacement.expectedSourceGeneration)) {
        throw new TypeError('Asset watermark replacement requires the expected source generation.');
      }
      const data = replacement.data;
      const asset = updateWatermarkOutputStmt.get(
        data.relativePath,
        data.filename,
        data.extension,
        data.mimeType,
        data.categoryId ?? null,
        data.nestedPath ?? '',
        data.sizeBytes,
        data.modifiedAt || null,
        data.sourceAnimated == null ? null : Number(data.sourceAnimated),
        replacement.generatedSourceAssetId,
        replacement.generatedSourceRelativePath ?? null,
        replacement.generatedMode,
        replacement.generatedVariant ?? null,
        replacement.generatedOutputSha256,
        replacement.generatedWatermarkId ?? null,
        replacement.generatedOutputProvenance ?? null,
        projectId,
        replacement.assetId,
        replacement.expectedOldRelativePath,
        replacement.expectedGeneratedSourceAssetId ?? null,
        replacement.expectedGeneratedSourceRelativePath ?? null,
        replacement.expectedGeneratedMode ?? null,
        replacement.expectedGeneratedVariant ?? null,
        replacement.expectedGeneratedOutputSha256 ?? null,
        replacement.expectedGeneratedWatermarkId ?? null,
        replacement.expectedGeneratedOutputProvenance ?? null,
        replacement.expectedExtension ?? null,
        replacement.expectedSizeBytes ?? null,
        replacement.expectedModifiedAt ?? null,
        replacement.expectedIsPresent ? 1 : 0,
        replacement.expectedSourceAnimated == null ? null : Number(replacement.expectedSourceAnimated),
        replacement.expectedSourceGeneration,
      );
      if (!asset) {
        const error = new Error('Asset watermark replacement did not match the expected database state.');
        error.code = 'STALE_STATE';
        throw error;
      }
      replaced.push(asset);
    }

    const deleted = [];
    for (const expected of deletes) {
      const asset = deleteAssetStmt.get(projectId, expected.assetId, expected.relativePath);
      if (!asset) {
        const error = new Error('Asset watermark delete did not match the expected database state.');
        error.code = 'NOT_FOUND';
        throw error;
      }
      deleted.push(asset);
    }

    const inserted = [];
    for (const output of outputs) {
      try {
        inserted.push(insertWatermarkOutputStmt.get(
          projectId,
          output.relativePath,
          output.categoryId ?? null,
          output.nestedPath ?? '',
          output.filename,
          output.extension,
          output.mimeType,
          output.sizeBytes,
          output.modifiedAt || null,
          output.generatedSourceAssetId,
          output.generatedSourceRelativePath ?? null,
          output.generatedMode,
          output.generatedVariant ?? null,
          output.generatedOutputSha256,
          output.generatedWatermarkId ?? null,
          output.generatedOutputProvenance ?? null,
        ));
      } catch (err) {
        if (isGeneratedArtifactPathUniqueConstraintError(err)) {
          const conflict = new Error('Asset watermark output destination conflicts with another row.');
          conflict.code = 'DESTINATION_CONFLICT';
          throw conflict;
        }
        throw err;
      }
    }

    const comicSourceUpdated = [];
    for (const update of comicSourceUpdates) {
      const asset = updateComicSourceStmt.get(
        update.data.sizeBytes,
        update.data.modifiedAt,
        projectId,
        update.assetId,
        update.relativePath,
        update.expectedExtension,
        update.expectedSizeBytes,
        update.expectedModifiedAt,
        Number(update.expectedIsPresent),
        update.expectedSourceAnimated === null ? null : Number(update.expectedSourceAnimated),
        update.expectedSourceGeneration,
      );
      if (!asset) {
        const error = new Error('Comic source update did not match the expected database state.');
        error.code = 'STALE_STATE';
        throw error;
      }
      comicSourceUpdated.push(asset);
    }

    const artifactReplaced = [];
    for (const artifact of artifactReplacements) {
      const updated = updateGeneratedArtifactStmt.get(
        artifact.sha256,
        artifact.sizeBytes,
        artifact.generatedBy,
        artifact.generatedMode ?? null,
        artifact.generatedWatermarkId ?? null,
        artifact.outputProvenance ?? null,
        projectId,
        artifact.id,
        artifact.relativePath,
        artifact.kind,
        artifact.expectedSha256,
        artifact.expectedGeneratedWatermarkId ?? null,
        artifact.expectedOutputProvenance ?? null,
      );
      if (!updated) {
        const error = new Error('Generated artifact replacement did not match the expected database state.');
        error.code = 'STALE_STATE';
        throw error;
      }
      artifactReplaced.push(updated);
    }
    const artifactInserted = [];
    for (const artifact of artifactOutputs) {
      try {
        artifactInserted.push(insertGeneratedArtifactStmt.get(
          projectId,
          artifact.relativePath,
          artifact.kind,
          artifact.generatedBy,
          artifact.generatedMode ?? null,
          artifact.generatedWatermarkId ?? null,
          artifact.sha256,
          artifact.sizeBytes,
          artifact.outputProvenance ?? null,
        ));
      } catch (err) {
        if (isGeneratedArtifactPathUniqueConstraintError(err)) {
          const conflict = new Error('Generated artifact destination conflicts with another row.');
          conflict.code = 'DESTINATION_CONFLICT';
          throw conflict;
        }
        throw err;
      }
    }

    return {
      replaced,
      deleted,
      outputs: inserted,
      artifactReplaced,
      artifactOutputs: artifactInserted,
      comicSourceUpdated,
    };
  });

  const updateAssetPromptMetadataStmt = db.prepare(`
    UPDATE assets
    SET size_bytes = ?,
        modified_at = ?,
        source_generation = source_generation + 1,
        is_present = 1,
        last_seen_at = datetime('now'),
        missing_since = NULL,
        updated_at = datetime('now')
    WHERE project_id = ?
      AND id = ?
      AND relative_path = ?
      AND size_bytes = ?
      AND modified_at IS ?
      AND is_present = 1
    RETURNING ${ASSET_COLUMNS.join(', ')}
  `);

  const applyAssetPromptEditsTx = db.transaction((projectId, updates) => {
    if (!Array.isArray(updates)) {
      throw new TypeError('Asset prompt edit input must be an array.');
    }

    const updated = [];
    for (const update of updates) {
      const asset = updateAssetPromptMetadataStmt.get(
        update.sizeBytes,
        update.modifiedAt || null,
        projectId,
        update.assetId,
        update.expectedRelativePath,
        update.expectedSizeBytes,
        update.expectedModifiedAt || null,
      );
      if (!asset) {
        const error = new Error('Asset prompt edit did not match the expected database state.');
        error.code = 'STALE_STATE';
        throw error;
      }
      updated.push(asset);
    }
    return updated;
  });

  return {
    /**
     * Find an asset by its id.
     * @param {number} id
     * @returns {import('./asset-repository.js').AssetRecord|undefined}
     */
    findById(id) {
      return findByIdStmt.get(id);
    },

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
     * updated row, or undefined when `asset` is no longer the stored row.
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

    /**
     * Find multiple assets by id in one bounded query. Used by bulk
     * operations (e.g. adding several assets to a release) so validation
     * never issues one lookup per submitted ID. Duplicate IDs are
     * deduplicated before querying; unmatched IDs are simply absent from
     * the result (no error).
     * @param {number[]} ids
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    findByIds(ids) {
      if (!Array.isArray(ids) || ids.length === 0) return [];
      const unique = [...new Set(ids)];
      const placeholders = unique.map(() => '?').join(',');
      const sql = `SELECT ${ASSET_COLUMNS.join(', ')} FROM assets WHERE id IN (${placeholders})`;
      return db.prepare(sql).all(...unique);
    },

    /**
     * Find selected project-owned assets associated with a published release.
     * Used by permanent deletion preflight so published-release references are
     * protected while unpublished release associations may still cascade.
     * @param {number} projectId
     * @param {number[]} ids
     * @returns {number[]}
     */
    findPublishedReleaseAssetIds(projectId, ids) {
      if (!Array.isArray(ids) || ids.length === 0) return [];
      const unique = [...new Set(ids)];
      const placeholders = unique.map(() => '?').join(',');
      const sql = `
        SELECT DISTINCT ra.asset_id
        FROM release_assets ra
        JOIN releases r ON r.id = ra.release_id
        JOIN assets a ON a.id = ra.asset_id
        WHERE a.project_id = ?
          AND ra.asset_id IN (${placeholders})
          AND r.published_date IS NOT NULL
        ORDER BY ra.asset_id
      `;
      return db.prepare(sql).all(projectId, ...unique).map(({ asset_id }) => asset_id);
    },

    /**
     * Find the selected assets for one project in the exact default order used
     * by the asset browser. The order expression is deliberately shared with
     * the browser page/viewer queries rather than reproduced by a service.
     *
     * @param {number} projectId
     * @param {number[]} ids
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    findProjectAssetsByIdsInBrowserOrder(projectId, ids) {
      if (!Array.isArray(ids) || ids.length === 0) return [];
      const unique = [...new Set(ids)];
      const placeholders = unique.map(() => '?').join(',');
      const sql = `
        SELECT ${QUALIFIED_ASSET_COLUMNS}, ${AUTO_RENAME_CATEGORY_COLUMNS}
        FROM assets a
        ${CATEGORY_JOIN}
        WHERE a.project_id = ? AND a.id IN (${placeholders})
        ${buildAssetBrowserOrderClause('filename', 'asc')}
      `;
      return db.prepare(sql).all(projectId, ...unique);
    },

    /**
     * Find every indexed asset in one exact project-owned category, in the
     * Assets-browser order (canonical filename ascending by default). This
     * intentionally has no filters, LIMIT, or OFFSET: Auto Rename must
     * receive the complete category membership rather than a browser subset.
     * The optional sort/order reuse the browser page's order clause, so a
     * filtered or paginated browser page is always a subsequence of this
     * complete order.
     *
     * @param {number} projectId
     * @param {number} categoryId
     * @param {{ sort?: string, order?: string }} [options] - active browser sort/direction
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    findProjectAssetsByCategoryInBrowserOrder(projectId, categoryId, { sort = 'filename', order = 'asc' } = {}) {
      if (
        !Number.isSafeInteger(projectId)
        || projectId <= 0
        || !Number.isSafeInteger(categoryId)
        || categoryId <= 0
      ) return [];

      const sql = `
        SELECT
          ${QUALIFIED_ASSET_COLUMNS},
          ${AUTO_RENAME_CATEGORY_COLUMNS},
          (SELECT COUNT(DISTINCT ra.release_id)
           FROM release_assets ra
           JOIN releases r ON r.id = ra.release_id
           WHERE ra.asset_id = a.id AND r.project_id = a.project_id) AS release_usage_count
        FROM assets a
        ${CATEGORY_JOIN}
        WHERE a.project_id = ? AND a.category_id = ?
        ${buildAssetBrowserOrderClause(sort, order)}
      `;
      return db.prepare(sql).all(projectId, categoryId);
    },

    /**
     * Find all assets for a project, with optional filtering and sorting.
     * @param {number} projectId
     * @param {object} [options]
     * @param {string} [options.extension] - Filter by file extension (without dot)
     * @param {string} [options.search] - Filename search term
     * @param {number} [options.categoryId] - Filter by project-owned category ID
     * @param {string} [options.sortBy] - Column to sort by: filename, size, modified
     * @param {string} [options.order] - asc or desc
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    findByProjectId(projectId, options = {}) {
      const {
        extension,
        search,
        categoryId,
        sortBy = 'filename',
        order = 'asc',
      } = options;

      const conditions = ['project_id = ?'];
      const params = [projectId];

      if (extension) {
        conditions.push('extension = ?');
        params.push(extension);
      }

      if (search && search.trim()) {
        const term = `%${escapeLike(search.trim())}%`;
        conditions.push('filename LIKE ? ESCAPE \'\\\'');
        params.push(term);
      }

      if (categoryId !== undefined && categoryId !== null) {
        conditions.push('category_id = ?');
        params.push(categoryId);
      }

      const where = conditions.length > 0 ? `WHERE ${conditions.join(' AND ')}` : '';
      const orderClause = buildOrderClause(sortBy, order);
      const sql = `SELECT ${ASSET_COLUMNS.join(', ')} FROM assets ${where} ${orderClause}`;

      return db.prepare(sql).all(...params);
    },

    /**
     * Find present assets beneath one project-relative directory. Directory
     * membership is determined from the stored relative_path boundary rather
     * than from category_id or filesystem traversal.
     *
     * @param {number} projectId
     * @param {string} relativeDirectory - Canonical project-relative directory; empty is root
     * @param {{ recursive?: boolean }} [options]
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    findPresentProjectAssetsByDirectory(projectId, relativeDirectory, { recursive = false } = {}) {
      if (!Number.isSafeInteger(projectId) || projectId <= 0) return [];
      if (typeof relativeDirectory !== 'string' || typeof recursive !== 'boolean') return [];

      if (relativeDirectory === '') {
        return recursive
          ? findPresentProjectAssetsStmt.all(projectId)
          : findPresentProjectRootAssetsStmt.all(projectId);
      }

      const prefix = `${relativeDirectory}/`;
      if (recursive) {
        return findPresentProjectDirectoryAssetsStmt.all(
          projectId,
          prefix,
          prefix,
        );
      }

      return findPresentProjectImmediateDirectoryAssetsStmt.all(
        projectId,
        prefix,
        prefix,
        prefix,
      );
    },

    /**
     * Find a single asset by project and relative path.
     * @param {number} projectId
     * @param {string} relativePath
     * @returns {import('./asset-repository.js').AssetRecord|undefined}
     */
    findByProjectIdAndPath(projectId, relativePath) {
      return findByPathStmt.get(projectId, relativePath);
    },

    /**
     * The persisted publication provenance of a generated output, or null when
     * none was recorded (legacy row, or a publication without strict proof).
     * @returns {string|null}
     */
    findGeneratedOutputProvenance(projectId, assetId) {
      return findGeneratedOutputProvenanceStmt.get(projectId, assetId) ?? null;
    },

    /**
     * Atomically rewrites the provenance of generated outputs whose prior bytes a rolled-back
     * processing run restored as new files. Every row must still hold the expected path,
     * output hash and provenance, or nothing changes (STALE_STATE).
     * @param {number} projectId
     * @param {Array<{assetId: number, expectedRelativePath: string, expectedGeneratedOutputSha256: string, expectedProvenance: string|null, provenance: string|null}>} updates
     * @returns {number} rows reconciled
     */
    reconcileGeneratedOutputProvenance(projectId, updates) {
      return reconcileGeneratedOutputProvenanceTx(projectId, updates);
    },

    /**
     * Atomically rewrites the provenance of generated artifacts (archives) whose prior bytes a
     * rolled-back processing run restored as new files. Every row must still hold the expected
     * path, hash and provenance, or nothing changes (STALE_STATE).
     * @param {number} projectId
     * @param {Array<{artifactId: number, expectedRelativePath: string, expectedSha256: string, expectedProvenance: string|null, provenance: string|null}>} updates
     * @returns {number} rows reconciled
     */
    reconcileGeneratedArtifactProvenance(projectId, updates) {
      return reconcileGeneratedArtifactProvenanceTx(projectId, updates);
    },

    /**
     * Update an existing asset's location and derived metadata in place,
     * preserving its id. Used by asset rename/move (Phase: asset actions
     * chunk 1) after the filesystem move succeeds. This method performs no
     * filesystem operation itself.
     *
     * The row is identified by project_id + id + `expectedOldRelativePath`
     * (the caller's last-known relative_path) so a stale caller — or one
     * racing another mutation on the same row — updates nothing instead of
     * clobbering a path it no longer matches. `id`, `project_id`, and
     * `created_at` are never modified, and release_assets rows (associations,
     * roles, sort_order) are untouched since they reference the unchanged
     * asset id.
     *
     * @param {number} projectId
     * @param {number} assetId
     * @param {string} expectedOldRelativePath
     * @param {object} data
     * @param {string} data.relativePath - new relative_path
     * @param {string} data.filename
     * @param {string} data.extension
     * @param {string} data.mimeType
     * @param {number|null} [data.categoryId]
     * @param {string} [data.nestedPath]
     * @param {number} data.sizeBytes
     * @param {string|null} data.modifiedAt
     * @returns {{ ok: true, asset: import('./asset-repository.js').AssetRecord } | { ok: false, reason: 'NOT_FOUND' | 'DESTINATION_CONFLICT' }}
     */
    updateAssetLocation(projectId, assetId, expectedOldRelativePath, data) {
      let updated;
      try {
        updated = updateAssetLocationStmt.get(
          data.relativePath,
          data.filename,
          data.extension,
          data.mimeType,
          data.categoryId ?? null,
          data.nestedPath ?? '',
          data.sizeBytes,
          data.modifiedAt || null,
          projectId,
          assetId,
          expectedOldRelativePath,
        );
      } catch (err) {
        if (isAssetPathUniqueConstraintError(err)) {
          return { ok: false, reason: 'DESTINATION_CONFLICT' };
        }
        throw err;
      }

      if (!updated) {
        return { ok: false, reason: 'NOT_FOUND' };
      }

      return { ok: true, asset: updated };
    },

    /**
     * Update several asset locations atomically, staging through temporary
     * relative paths so selected-source swaps and cycles do not violate the
     * immediate UNIQUE(project_id, relative_path) index.
     *
     * @param {number} projectId
     * @param {Array<{
     *   assetId: number,
     *   expectedOldRelativePath: string,
     *   temporaryRelativePath: string,
     *   temporaryFilename: string,
     *   temporaryExtension: string,
     *   temporaryMimeType: string,
     *   temporaryNestedPath: string,
     *   relativePath: string,
     *   filename: string,
     *   extension: string,
     *   mimeType: string,
     *   categoryId: number|null,
     *   nestedPath: string,
     *   sizeBytes: number,
     *   modifiedAt: string|null,
     *   expectedDatabaseFilename: string,
     *   expectedDatabaseCategoryId: number|null,
     *   expectedDatabaseNestedPath: string,
     *   expectedDatabaseSizeBytes: number,
     *   expectedDatabaseModifiedAt: string|null,
     *   expectedDatabasePresent: boolean,
     * }>} updates
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    updateAssetLocations(projectId, updates) {
      return updateAssetLocationsTx(projectId, updates);
    },

    /**
     * Upsert several asset records atomically. Used after a batch filesystem
     * copy has completed so a database failure cannot leave only part of the
     * copied batch indexed.
     * @param {number} projectId
     * @param {Array<object>} assets
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    upsertMany(projectId, assets) {
      return upsertManyTx(projectId, assets);
    },

    /**
     * Apply one already-completed conversion batch atomically. Filesystem
     * work is intentionally performed by the asset-processing service before
     * this method is called; this transaction only keeps the indexed rows
     * coherent when move/delete/insert/in-place re-encode changes are committed together.
     *
     * @param {number} projectId
     * @param {{moves?: Array, deletes?: Array, outputs?: Array, reencodes?: Array}} changes
     * @returns {{moved: Array, deleted: Array, outputs: Array, reencoded: Array}}
     */
    applyAssetConversions(projectId, changes) {
      return applyAssetConversionsTx(projectId, changes);
    },

    /**
     * Apply an already-completed watermark batch atomically. Generated rows
     * carry provenance so an explicit overwrite can never claim an unrelated
     * destination merely because its path matches the naming convention.
     *
     * Optional comicSourceUpdates refresh existing catalogue rows only. Each entry
     * binds assetId + projectId to the exact canonical relativePath of one artifact
     * output/replacement in this batch, with the same published sizeBytes. Capture
     * expected source fields before publication; data must come from the validated
     * public output, without new filesystem reads after final validation. Artifact
     * ownership and filesystem publication/rollback remain the caller's responsibility.
     * Every conditional mismatch throws STALE_STATE and rolls back the entire batch.
     *
     * @param {number} projectId
     * @param {object} changes
     * @param {Array<{assetId: number, relativePath: string, expectedExtension: string,
     *   expectedSizeBytes: number, expectedModifiedAt: string|null,
     *   expectedIsPresent: number|boolean, expectedSourceAnimated: number|boolean|null,
     *   expectedSourceGeneration: number, data: {sizeBytes: number, modifiedAt: string}}>}
     *   [changes.comicSourceUpdates]
     * @returns {{replaced: Array, deleted: Array, outputs: Array,
     *   artifactReplaced: Array, artifactOutputs: Array, comicSourceUpdated: Array}}
     */
    applyAssetWatermarks(projectId, changes) {
      return applyAssetWatermarksTx(projectId, changes);
    },

    /**
     * Update filesystem-derived metadata after an in-place prompt edit. The
     * expected row values make a stale caller fail without changing the asset
     * identity, path, category, or associations.
     *
     * @param {number} projectId
     * @param {Array<{assetId: number, expectedRelativePath: string, expectedSizeBytes: number, expectedModifiedAt: string|null, sizeBytes: number, modifiedAt: string|null}>} updates
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    applyAssetPromptEdits(projectId, updates) {
      return applyAssetPromptEditsTx(projectId, updates);
    },

    /**
     * Permanently delete several project-owned asset rows atomically. Each
     * expected relative path is matched with its ID so stale callers cannot
     * delete a row after its location has changed. Foreign-key cascades remove
     * release, primary-image, and tag references according to the schema.
     * @param {number} projectId
     * @param {Array<{assetId: number, relativePath: string}>} expectedAssets
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    deleteMany(projectId, expectedAssets) {
      return deleteManyTx(projectId, expectedAssets);
    },

    /**
     * Permanently delete several project-owned asset rows that are currently
     * marked missing. Each expected relative path is matched with its ID, and
     * the presence predicate is part of the DELETE so a present row can never
     * be removed through this operation. Foreign-key cascades remove asset
     * references according to the schema.
     * @param {number} projectId
     * @param {Array<{assetId: number, relativePath: string}>} expectedAssets
     * @returns {import('./asset-repository.js').AssetRecord[]}
     */
    deleteMissingMany(projectId, expectedAssets) {
      return deleteMissingManyTx(projectId, expectedAssets);
    },

    /**
     * Atomic scan reconciliation — see {@link reconcileScannedAssetsTx}.
     * @param {number} projectId
     * @param {Array<{relativePath: string, filename: string, extension: string, mimeType: string, sizeBytes: number, modifiedAt: string|null, categoryId: number|null, nestedPath: string}>} discovered
     * @param {((relativePath: string) => boolean)|null} [isHeld]
     * @returns {{ added: number, updated: number, removed: number, total: number, held?: number }}
     */
    reconcileScannedAssets(projectId, discovered, isHeld = null) {
      return reconcileScannedAssetsTx(projectId, discovered, isHeld);
    },

  /**
   * Find missing assets for a project.
   * @param {number} projectId
   * @returns {import('./asset-repository.js').AssetRecord[]}
   */
  findMissingByProjectId(projectId) {
    return db.prepare(`
      SELECT ${ASSET_COLUMNS.join(', ')}
      FROM assets
      WHERE project_id = ? AND is_present = 0
      ORDER BY missing_since DESC
    `).all(projectId);
  },

    // ─── Phase 2 chunk 2: project-category mutation support ──────────────

    /**
     * Count every asset row (present or missing) referencing a project
     * category. Used to decide whether a category can be safely deleted.
     * @param {number} projectId
     * @param {number} categoryId
     * @returns {number}
     */
    countByCategoryId(projectId, categoryId) {
      return countAssetsByCategoryStmt.get(projectId, categoryId).c;
    },

    // ─── Phase 6D: Asset Browser Queries ──────────────────────────────────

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
