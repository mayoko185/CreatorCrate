/**
 * ID-07.3 — stable result identity of processing preset bundle imports run by
 * a keyed creation operation (migration 059, processing_preset_import_batches
 * and processing_preset_import_batch_presets).
 *
 * Every factory prepares its statements over the handle it is given, so it
 * can be built over a creation adapter's transaction-scoped handle: a
 * recorder over the write handle of one `create` call, a reader over a
 * read-only handle (it prepares SELECT statements only).
 */

const OPERATION_ID = /^[0-9a-f]{32}$/;

const PRESET_COLUMNS = [
  'id',
  'operation_type',
  'display_name',
  'system_key',
  'config_version',
  'config_json',
  'watermark_id',
  'scale_map_id',
  'created_at',
  'updated_at',
];

function assertOperationId(operationId) {
  if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
    throw new TypeError('Creation operation id is invalid.');
  }
}

function assertCount(value, label) {
  if (!Number.isSafeInteger(value) || value < 0) throw new TypeError(`${label} is invalid.`);
}

/**
 * Records one keyed import batch and its members (bundle order), in the
 * caller's transaction (the orchestrator's completion transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createProcessingPresetImportBatchRecorder(db) {
  const insertBatch = db.prepare(`
    INSERT INTO processing_preset_import_batches (operation_id, operation_type, imported_count, renamed_count)
    VALUES (?, ?, ?, ?)
    RETURNING id
  `);
  const insertMember = db.prepare(`
    INSERT INTO processing_preset_import_batch_presets (batch_id, position, preset_id) VALUES (?, ?, ?)
  `);
  return {
    /** @returns {number} the batch id */
    record({ operationId, operationType, presetIds, renamed }) {
      assertOperationId(operationId);
      if (!Array.isArray(presetIds)) throw new TypeError('Imported preset ids are invalid.');
      for (const presetId of presetIds) {
        if (!Number.isSafeInteger(presetId) || presetId <= 0) throw new TypeError('Processing preset id is invalid.');
      }
      assertCount(renamed, 'Renamed preset count');
      const { id } = insertBatch.get(operationId, operationType, presetIds.length, renamed);
      presetIds.forEach((presetId, position) => insertMember.run(id, position, presetId));
      return id;
    },
  };
}

/**
 * Read-only lookup of a keyed import batch. A batch is the operation's result
 * only while its row pairs the batch id with the operation id; its presets are
 * the members that still exist (a deleted member cascaded away, so a preset
 * that later reuses its id or name is never listed).
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createProcessingPresetImportBatchReader(db) {
  const findBatch = db.prepare(`
    SELECT id, operation_id, operation_type, imported_count, renamed_count, created_at
    FROM processing_preset_import_batches
    WHERE id = ? AND operation_id = ?
  `);
  const listMembers = db.prepare(`
    SELECT ${PRESET_COLUMNS.map((column) => `processing_presets.${column}`).join(', ')}
    FROM processing_preset_import_batch_presets
    JOIN processing_presets ON processing_presets.id = processing_preset_import_batch_presets.preset_id
    WHERE processing_preset_import_batch_presets.batch_id = ?
    ORDER BY processing_preset_import_batch_presets.position
  `);
  return {
    /** @returns {{ batch: object, presets: object[] }|undefined} stored rows */
    findBatch(batchId, operationId) {
      const batch = findBatch.get(batchId, operationId);
      if (!batch) return undefined;
      return { batch, presets: listMembers.all(batch.id) };
    },
  };
}
