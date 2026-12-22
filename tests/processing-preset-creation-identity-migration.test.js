// ID-07.2e — migration 058 (processing_preset_creation_operations): the
// stable result identity of keyed Save as preset. Additive: an upgrade
// changes no preset and adds no identity rows; rows are constrained,
// immutable and follow their preset (deleting it cascades the row away).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import {
  createProcessingPresetCreationIdentityRecorder,
  createProcessingPresetCreationResultReader,
} from '../src/data/processing-preset-creation-identity.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '058_add_processing_preset_creation_operations.sql';
const OP_A = 'ab'.repeat(16);
const OP_B = 'cd'.repeat(16);

function copyBefore(dir) {
  fs.mkdirSync(dir, { recursive: true });
  for (const file of fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql') && f < MIGRATION)) {
    fs.copyFileSync(path.join(MIGRATIONS_DIR, file), path.join(dir, file));
  }
  return dir;
}

const insertPreset = (db, displayName) => db.prepare(`
  INSERT INTO processing_presets (operation_type, display_name, config_version, config_json)
  VALUES ('convert', ?, 1, '{"format":"webp","originalHandling":"move","quality":80}')
`).run(displayName).lastInsertRowid;

describe('migration 058 — processing preset creation identity', () => {
  let tmpDir;
  let db;
  const rows = () => db.prepare('SELECT preset_id, operation_id FROM processing_preset_creation_operations ORDER BY preset_id').all();

  beforeEach(() => { tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-058-')); });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('is followed only by 059 and 060 and upgrades a populated database without changing presets', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    expect(files.at(-3)).toBe(MIGRATION);
    expect(files.at(-2)).toBe('059_add_processing_preset_import_batches.sql');
    expect(files.at(-1)).toBe('060_add_social_prep_creation_operations.sql');
    expect(files.at(-4)).toBe('057_add_project_option_creation_operations.sql');
    db = openMigratedDatabase(path.join(tmpDir, 'upgrade.db'), copyBefore(path.join(tmpDir, 'pre-058')));
    insertPreset(db, 'Kept');
    const before = db.prepare('SELECT * FROM processing_presets ORDER BY id').all();
    db = migrateDatabase(db);
    expect(db.prepare('SELECT * FROM processing_presets ORDER BY id').all()).toEqual(before);
    expect(rows()).toEqual([]);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([MIGRATION, '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('constrains, freezes and cascades identity rows; the reader trusts only the pairing', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const recorder = createProcessingPresetCreationIdentityRecorder(db);
    const reader = createProcessingPresetCreationResultReader(db);
    const id = Number(insertPreset(db, 'Keyed'));
    recorder.record(id, OP_A);
    expect(rows()).toEqual([{ preset_id: id, operation_id: OP_A }]);
    expect(reader.findCreatedPreset(id, OP_A)).toMatchObject({ id, display_name: 'Keyed', operation_type: 'convert' });
    expect(reader.findCreatedPreset(id, OP_B)).toBeUndefined();
    // One row per preset, one preset per operation, both shapes checked.
    expect(() => recorder.record(id, OP_B)).toThrow(/UNIQUE|PRIMARY/);
    const other = Number(insertPreset(db, 'Other'));
    expect(() => recorder.record(other, OP_A)).toThrow(/UNIQUE/);
    expect(() => recorder.record(9999, OP_B)).toThrow(/FOREIGN KEY/);
    const insert = db.prepare('INSERT INTO processing_preset_creation_operations (preset_id, operation_id) VALUES (?, ?)');
    expect(() => insert.run(other, 'AB'.repeat(16))).toThrow(/CHECK/);
    expect(() => insert.run(other, 'ab'.repeat(15))).toThrow(/CHECK/);
    expect(() => insert.run(String(other), OP_B)).not.toThrow();
    expect(rows().find((row) => row.preset_id === other)).toEqual({ preset_id: other, operation_id: OP_B });
    expect(() => db.prepare('UPDATE processing_preset_creation_operations SET operation_id = ? WHERE preset_id = ?').run('ef'.repeat(16), id))
      .toThrow(/immutable/);
    // Rename and settings edits keep the identity; Delete cascades it away and
    // a new preset under the reused id is not the original.
    db.prepare("UPDATE processing_presets SET display_name = 'Renamed' WHERE id = ?").run(id);
    expect(reader.findCreatedPreset(id, OP_A)).toMatchObject({ display_name: 'Renamed' });
    db.prepare('DELETE FROM processing_presets WHERE id = ?').run(other);
    db.prepare('DELETE FROM processing_presets WHERE id = ?').run(id);
    expect(rows()).toEqual([]);
    expect(Number(insertPreset(db, 'Keyed'))).toBe(id);
    expect(reader.findCreatedPreset(id, OP_A)).toBeUndefined();
  });
});
