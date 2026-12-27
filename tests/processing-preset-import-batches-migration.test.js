// ID-07.3 — migration 059 (processing_preset_import_batches and
// processing_preset_import_batch_presets): the stable result identity of
// keyed preset bundle imports. Additive: an upgrade changes no preset and adds
// no batch; rows are constrained and immutable, members follow their preset
// (deleting it cascades the member away) and the reader trusts only the
// batch id / operation id pairing.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '059_add_processing_preset_import_batches.sql';
const OP_A = 'ab'.repeat(16);
const OP_B = 'cd'.repeat(16);

function copyBefore(dir) {
  fs.mkdirSync(dir, { recursive: true });
  for (const file of fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql') && f < MIGRATION)) {
    fs.copyFileSync(path.join(MIGRATIONS_DIR, file), path.join(dir, file));
  }
  return dir;
}

const insertPreset = (db, displayName) => Number(db.prepare(`
  INSERT INTO processing_presets (operation_type, display_name, config_version, config_json)
  VALUES ('convert', ?, 1, '{"format":"webp","originalHandling":"move","quality":80}')
`).run(displayName).lastInsertRowid);

describe('migration 059 — processing preset import batches', () => {
  let tmpDir;
  let db;
  const members = () => db.prepare('SELECT batch_id, position, preset_id FROM processing_preset_import_batch_presets ORDER BY batch_id, position').all();

  beforeEach(() => { tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-059-')); });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('is followed only by 060 and upgrades a populated database without changing presets', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    expect(files.at(-2)).toBe(MIGRATION);
    expect(files.at(-1)).toBe('060_add_social_prep_creation_operations.sql');
    expect(files.at(-3)).toBe('058_add_processing_preset_creation_operations.sql');
    db = openMigratedDatabase(path.join(tmpDir, 'upgrade.db'), copyBefore(path.join(tmpDir, 'pre-059')));
    insertPreset(db, 'Kept');
    const before = db.prepare('SELECT * FROM processing_presets WHERE system_key IS NULL ORDER BY id').all();
    db = migrateDatabase(db);
    expect(db.prepare('SELECT * FROM processing_presets WHERE system_key IS NULL ORDER BY id').all()).toEqual(before);
    expect(db.prepare('SELECT COUNT(*) FROM processing_preset_import_batches').pluck().get()).toBe(0);
    expect(members()).toEqual([]);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([MIGRATION, '060_add_social_prep_creation_operations.sql']);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('records ordered batches, constrains and freezes rows, and cascades members', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const insertBatch = db.prepare(`INSERT INTO processing_preset_import_batches (operation_id, operation_type, imported_count, renamed_count)
      VALUES (?, ?, ?, ?)`);
    const insertMember = db.prepare('INSERT INTO processing_preset_import_batch_presets (batch_id, position, preset_id) VALUES (?, ?, ?)');
    const record = db.transaction((operationId, operationType, presetIds, renamed) => {
      const id = Number(insertBatch.run(operationId, operationType, presetIds.length, renamed).lastInsertRowid);
      presetIds.forEach((presetId, position) => insertMember.run(id, position, presetId));
      return id;
    });
    const batch = (id) => db.prepare('SELECT * FROM processing_preset_import_batches WHERE id = ?').get(id);
    const second = insertPreset(db, 'Second');
    const first = insertPreset(db, 'First');
    const batchId = record(OP_A, 'convert', [first, second], 1);
    expect(members()).toEqual([
      { batch_id: batchId, position: 0, preset_id: first },
      { batch_id: batchId, position: 1, preset_id: second },
    ]);
    expect(batch(batchId)).toMatchObject({ operation_id: OP_A, operation_type: 'convert', imported_count: 2, renamed_count: 1 });

    // An empty batch is a batch.
    expect(batch(record(OP_B, 'watermark', [], 0))).toMatchObject({ imported_count: 0 });

    // One batch per operation, one batch per preset, constrained values.
    const third = insertPreset(db, 'Third');
    expect(() => record(OP_A, 'convert', [third], 0)).toThrow(/UNIQUE/);
    expect(() => record('ef'.repeat(16), 'convert', [first], 0)).toThrow(/UNIQUE/);
    expect(() => record('34'.repeat(16), 'convert', [9999], 0)).toThrow(/FOREIGN KEY/);
    expect(() => insertBatch.run('AB'.repeat(16), 'convert', 0, 0)).toThrow(/CHECK/);
    expect(() => insertBatch.run('12'.repeat(16), 'archive', 0, 0)).toThrow(/CHECK/);
    expect(() => insertBatch.run('12'.repeat(16), 'convert', 1, 2)).toThrow(/CHECK/);
    expect(() => insertBatch.run('12'.repeat(16), 'convert', -1, 0)).toThrow(/CHECK/);
    expect(() => db.prepare('INSERT INTO processing_preset_import_batch_presets (batch_id, position, preset_id) VALUES (?, -1, ?)').run(batchId, third)).toThrow(/CHECK/);

    // Immutable.
    expect(() => db.prepare('UPDATE processing_preset_import_batches SET renamed_count = 0').run()).toThrow(/immutable/);
    expect(() => db.prepare('UPDATE processing_preset_import_batch_presets SET preset_id = ?').run(third)).toThrow(/immutable/);

    // A deleted member cascades away (id reuse is covered over HTTP); the
    // batch and its summary remain.
    db.prepare('DELETE FROM processing_presets WHERE id = ?').run(second);
    expect(members().filter((row) => row.batch_id === batchId)).toEqual([{ batch_id: batchId, position: 0, preset_id: first }]);
    expect(batch(batchId)).toMatchObject({ imported_count: 2 });
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });
});
