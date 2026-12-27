export const GENERATED_IMAGE_REBUILD_KEY = 'images.project_rebuild.v1';

export class InvalidGeneratedImageRebuildRecordError extends Error {
  constructor() {
    super('Invalid generated-image rebuild record.');
  }
}

// Assets (alias `a`) whose extension and recorded MIME are both on the
// preview allowlist; shared with the publication backfill traversal.
export const PREVIEWABLE_ASSET_SQL = `(LOWER(a.extension) = 'png' AND LOWER(a.mime_type) = 'image/png'
    OR LOWER(a.extension) IN ('jpg', 'jpeg') AND LOWER(a.mime_type) = 'image/jpeg'
    OR LOWER(a.extension) = 'webp' AND LOWER(a.mime_type) = 'image/webp'
    OR LOWER(a.extension) = 'gif' AND LOWER(a.mime_type) = 'image/gif'
    OR LOWER(a.extension) IN ('kra', 'krz') AND LOWER(a.mime_type) = 'application/x-krita')`;

const ELIGIBLE = `a.is_present = 1 AND p.project_dir IS NOT NULL AND p.project_dir <> ''
  AND (${PREVIEWABLE_ASSET_SQL} OR LOWER(a.extension) IN ('cbz', 'cbr', 'cb7'))`;

/** The rebuild record a stored text is, or null where none is stored. */
export function parseGeneratedImageRebuildRecord(raw) {
  if (raw === undefined) return null;
  let record;
  try { record = JSON.parse(raw); } catch { throw new InvalidGeneratedImageRebuildRecordError(); }
  if (!record || typeof record !== 'object' || Array.isArray(record) || record.version !== 1) {
    throw new InvalidGeneratedImageRebuildRecordError();
  }
  return record;
}

/**
 * The rebuild worker's own access to its record and to the images it visits.
 * CreatorCrate Core records the rebuild a changed image policy needs and the
 * one a user asks for (persistence/settings.rs), in another process: a
 * decision of the worker that rests on the record or the policy it read is
 * written in the transaction that read them (`exclusively`), so that it never
 * overwrites a run queued since.
 */
export function createGeneratedImageRebuildRepository(db, appMetaRepository) {
  const bounds = db.prepare(`SELECT COUNT(*) AS total, COALESCE(MAX(a.id), 0) AS upperBound
    FROM assets a JOIN projects p ON p.id = a.project_id WHERE ${ELIGIBLE}`);
  const page = db.prepare(`SELECT a.id, a.project_id, a.extension, a.source_animated, a.is_present,
      a.relative_path, a.size_bytes, a.modified_at
    FROM assets a JOIN projects p ON p.id = a.project_id
    WHERE ${ELIGIBLE} AND a.id > ? AND a.id <= ?
    ORDER BY a.id ASC LIMIT ?`);
  return {
    get: () => parseGeneratedImageRebuildRecord(appMetaRepository.getValue(GENERATED_IMAGE_REBUILD_KEY)),
    /** Runs `decide` while no other process can write the database. */
    exclusively: (decide) => db.transaction(decide).immediate(),
    save(record) { appMetaRepository.setValue(GENERATED_IMAGE_REBUILD_KEY, JSON.stringify(record)); },
    bounds: () => bounds.get(),
    page: (cursor, upperBound, limit = 32) => page.all(cursor, upperBound, limit),
  };
}
