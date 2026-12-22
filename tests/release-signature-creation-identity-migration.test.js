// ID-07.2a — migration 054 (release_signature_creation_operations): the
// stable result identity of keyed Release signature additions. Additive: an
// upgrade changes no existing catalogue and adds no identity rows; rows are
// constrained and immutable, and the reader trusts only the pairing.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import {
  createReleaseSignatureCreationIdentityRecorder,
  createReleaseSignatureCreationResultReader,
} from '../src/data/release-signature-creation-identity.js';
import { RELEASE_SIGNATURES_KEY } from '../src/services/release-signature-settings-service.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '054_add_release_signature_creation_operations.sql';
const OP = 'ab'.repeat(16);
const SIG_A = '11111111-1111-4111-8111-111111111111';
const SIG_B = '22222222-2222-4222-8222-222222222222';

function copyBefore(dir) {
  fs.mkdirSync(dir, { recursive: true });
  for (const file of fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql') && f < MIGRATION)) {
    fs.copyFileSync(path.join(MIGRATIONS_DIR, file), path.join(dir, file));
  }
  return dir;
}

describe('migration 054 — release signature creation identity', () => {
  let tmpDir;
  let db;

  beforeEach(() => { tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-054-')); });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('is followed only by ID-07.2b (055) and upgrades a populated database without changing the catalogue', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    expect(files.slice(files.indexOf(MIGRATION) + 1)).toEqual(['055_add_settings_creation_operations.sql', '056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    expect(files[files.indexOf(MIGRATION) - 1]).toBe('053_add_chapter_creation_operations.sql');
    db = openMigratedDatabase(path.join(tmpDir, 'upgrade.db'), copyBefore(path.join(tmpDir, 'pre-054')));
    const stored = JSON.stringify({ version: 1, entries: [{ id: SIG_A, name: 'A', body: '' }], defaultId: SIG_A });
    db.prepare('INSERT INTO app_meta (key, value) VALUES (?, ?)').run(RELEASE_SIGNATURES_KEY, stored);
    db = migrateDatabase(db);
    expect(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(RELEASE_SIGNATURES_KEY)).toBe(stored);
    expect(db.prepare('SELECT COUNT(*) FROM release_signature_creation_operations').pluck().get()).toBe(0);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([MIGRATION, '055_add_settings_creation_operations.sql', '056_add_project_asset_category_creation_operations.sql', '057_add_project_option_creation_operations.sql', '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
  });

  it('constrains and freezes identity rows; the reader trusts only the pairing', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const recorder = createReleaseSignatureCreationIdentityRecorder(db);
    const reader = createReleaseSignatureCreationResultReader(db);
    const id = recorder.record(SIG_A, OP);
    expect(Number.isSafeInteger(id) && id > 0).toBe(true);
    expect(() => recorder.record(SIG_B, OP)).toThrow(/UNIQUE/);
    expect(() => recorder.record(SIG_A, 'cd'.repeat(16))).toThrow(/UNIQUE/);
    expect(() => recorder.record('not-a-uuid', 'cd'.repeat(16))).toThrow(/invalid/);
    expect(() => recorder.record(SIG_B, 'XYZ')).toThrow(/invalid/);
    const insert = db.prepare('INSERT INTO release_signature_creation_operations (signature_id, operation_id) VALUES (?, ?)');
    expect(() => insert.run('ABCDEF12-3456-4789-8abc-def012345678', 'cd'.repeat(16))).toThrow(/CHECK/);
    expect(() => insert.run(SIG_B, 'A'.repeat(32))).toThrow(/CHECK/);
    expect(() => db.prepare('UPDATE release_signature_creation_operations SET signature_id = ? WHERE id = ?').run(SIG_B, id)).toThrow(/immutable/);
    expect(reader.findCreatedSignatureId(id, OP)).toBe(SIG_A);
    expect(reader.findCreatedSignatureId(id, 'cd'.repeat(16))).toBeUndefined();
    expect(reader.findCreatedSignatureId(id + 1, OP)).toBeUndefined();
  });
});
