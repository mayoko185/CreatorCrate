/**
 * The single values of `app_meta` as the application reads them, with the write
 * only a test makes directly: CreatorCrate Core changes them otherwise.
 */
import { createAppMetaRepository as createApplicationRepository } from '../../src/data/app-meta-repository.js';

export function createAppMetaRepository(db) {
  const written = db.prepare(`
    INSERT INTO app_meta (key, value) VALUES (?, ?)
    ON CONFLICT(key) DO UPDATE SET value = excluded.value
    RETURNING value
  `).pluck();
  return { ...createApplicationRepository(db), setValue: (key, value) => written.get(key, value) };
}
