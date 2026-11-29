/**
 * ID-07.2e — stable result identity of processing presets saved by a keyed
 * creation operation (migration 058, processing_preset_creation_operations).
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

/**
 * Records that `presetId` was created by `operationId`, in the caller's
 * transaction (the orchestrator's completion transaction).
 * @param {import('better-sqlite3').Database} db - a connection or scoped write handle
 */
export function createProcessingPresetCreationIdentityRecorder(db) {
  const insert = db.prepare(`
    INSERT INTO processing_preset_creation_operations (preset_id, operation_id) VALUES (?, ?)
  `);
  return {
    record(presetId, operationId) {
      if (!Number.isSafeInteger(presetId) || presetId <= 0) throw new TypeError('Processing preset id is invalid.');
      if (typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
        throw new TypeError('Creation operation id is invalid.');
      }
      insert.run(presetId, operationId);
    },
  };
}

/**
 * Read-only lookup of a preset created by a keyed creation operation. A
 * preset is the operation's result only while its row pairs that preset id
 * with the operation id; a preset that merely occupies a reused id or name
 * is not.
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createProcessingPresetCreationResultReader(db) {
  const findCreated = db.prepare(`
    SELECT ${PRESET_COLUMNS.map((column) => `processing_presets.${column}`).join(', ')}
    FROM processing_presets
    JOIN processing_preset_creation_operations
      ON processing_preset_creation_operations.preset_id = processing_presets.id
    WHERE processing_presets.id = ? AND processing_preset_creation_operations.operation_id = ?
  `);
  return {
    /** @returns {object|undefined} the stored processing_presets row */
    findCreatedPreset(presetId, operationId) {
      return findCreated.get(presetId, operationId);
    },
  };
}
