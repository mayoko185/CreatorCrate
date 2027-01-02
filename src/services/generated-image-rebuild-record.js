/**
 * The record of the generated-image rebuild as CreatorCrate Core keeps it
 * (native/creatorcrate-native/src/persistence/settings/rebuild.rs) and as the
 * Settings pages show it. Core alone writes it.
 */
export class InvalidGeneratedImageRebuildRecordError extends Error {
  constructor() {
    super('Invalid generated-image rebuild record.');
  }
}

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
