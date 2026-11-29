// ID-07.2d — migration 057 (project_option_creation_operations): the stable
// result identity of keyed Project Status / Project Type option additions.
// Additive: an upgrade changes no catalogue and adds no identity rows; rows
// are constrained and immutable, and they are retired by the catalogue
// rewrite that removes their value (never by color or order changes).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import {
  createProjectOptionCreationIdentityRecorder,
  createProjectOptionCreationResultReader,
} from '../src/data/project-option-creation-identity.js';
import {
  PROJECT_STATUS_CATALOGUE_KEY,
  PROJECT_TYPE_CATALOGUE_KEY,
} from '../src/services/project-option-catalogue-service.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '057_add_project_option_creation_operations.sql';
const OP_A = 'ab'.repeat(16);
const OP_B = 'cd'.repeat(16);
const OP_C = 'ef'.repeat(16);

function copyBefore(dir) {
  fs.mkdirSync(dir, { recursive: true });
  for (const file of fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql') && f < MIGRATION)) {
    fs.copyFileSync(path.join(MIGRATIONS_DIR, file), path.join(dir, file));
  }
  return dir;
}

describe('migration 057 — Project option creation identity', () => {
  let tmpDir;
  let db;
  const stored = (key) => db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(key);
  const setStored = (key, value) => db.prepare('UPDATE app_meta SET value = ? WHERE key = ?').run(value, key);
  const rows = () => db.prepare('SELECT id, catalogue, option_value, operation_id FROM project_option_creation_operations ORDER BY id').all();
  const withEntry = (key, entry) => {
    const document = JSON.parse(stored(key));
    setStored(key, JSON.stringify({ ...document, entries: [...document.entries, entry] }));
  };

  beforeEach(() => { tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-057-')); });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('upgrades a populated database without changing either catalogue', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    // ID-07.2e's processing preset identity (058) and ID-07.3's preset import
    // batches (059) and ID-11b.1's Social Preparation attempt identity (060)
    // are the only later migrations.
    expect(files.at(-4)).toBe(MIGRATION);
    expect(files.at(-3)).toBe('058_add_processing_preset_creation_operations.sql');
    expect(files.at(-2)).toBe('059_add_processing_preset_import_batches.sql');
    expect(files.at(-1)).toBe('060_add_social_prep_creation_operations.sql');
    expect(files.at(-5)).toBe('056_add_project_asset_category_creation_operations.sql');
    db = openDatabase(path.join(tmpDir, 'upgrade.db'));
    runMigrations(db, copyBefore(path.join(tmpDir, 'pre-057')));
    withEntry(PROJECT_STATUS_CATALOGUE_KEY, { value: 'on-hold', label: 'On hold', color: '#123456' });
    const before = { status: stored(PROJECT_STATUS_CATALOGUE_KEY), type: stored(PROJECT_TYPE_CATALOGUE_KEY) };
    runMigrations(db, MIGRATIONS_DIR);
    expect({ status: stored(PROJECT_STATUS_CATALOGUE_KEY), type: stored(PROJECT_TYPE_CATALOGUE_KEY) }).toEqual(before);
    expect(rows()).toEqual([]);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([MIGRATION, '058_add_processing_preset_creation_operations.sql', '059_add_processing_preset_import_batches.sql', '060_add_social_prep_creation_operations.sql']);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('constrains and freezes identity rows; the reader trusts only the pairing', () => {
    db = openDatabase(path.join(tmpDir, 'clean.db'));
    runMigrations(db, MIGRATIONS_DIR);
    withEntry(PROJECT_STATUS_CATALOGUE_KEY, { value: 'on-hold', label: 'On hold', color: '#123456' });
    withEntry(PROJECT_TYPE_CATALOGUE_KEY, { value: 'on-hold', label: 'On hold', color: '#123456' });
    const recorder = createProjectOptionCreationIdentityRecorder(db);
    const reader = createProjectOptionCreationResultReader(db);
    const id = recorder.record('status', 'on-hold', OP_A);
    expect(Number.isSafeInteger(id) && id > 0).toBe(true);
    // The same value in the other catalogue is a different option.
    const typeId = recorder.record('projectType', 'on-hold', OP_B);
    expect(() => recorder.record('status', 'on-hold', OP_C)).toThrow(/UNIQUE/);
    expect(() => recorder.record('status', 'other', OP_A)).toThrow(/UNIQUE/);
    expect(() => recorder.record('nope', 'x', OP_C)).toThrow(/invalid/);
    expect(() => recorder.record('status', 'Not A Slug', OP_C)).toThrow(/invalid/);
    expect(() => recorder.record('status', 'x', 'XYZ')).toThrow(/invalid/);
    const insert = db.prepare('INSERT INTO project_option_creation_operations (catalogue, option_value, operation_id) VALUES (?, ?, ?)');
    expect(() => insert.run('releases', 'x', OP_C)).toThrow(/CHECK/);
    expect(() => insert.run('status', 'Bad Value', OP_C)).toThrow(/CHECK/);
    expect(() => insert.run('status', '', OP_C)).toThrow(/CHECK/);
    expect(() => insert.run('status', 'x', 'A'.repeat(32))).toThrow(/CHECK/);
    expect(() => db.prepare('UPDATE project_option_creation_operations SET option_value = ? WHERE id = ?').run('x', id)).toThrow(/immutable/);
    expect(reader.findCreatedOption(id, OP_A)).toEqual({ catalogue: 'status', value: 'on-hold' });
    expect(reader.findCreatedOption(typeId, OP_B)).toEqual({ catalogue: 'projectType', value: 'on-hold' });
    expect(reader.findCreatedOption(id, OP_B)).toBeUndefined();
    // ID-07-F1a (F3): any value the catalogue accepts is storable; its
    // slugs of names up to 100 characters can be several times longer.
    const longValue = 'shch'.repeat(100).slice(0, 399);
    const longId = recorder.record('status', longValue, OP_C);
    expect(reader.findCreatedOption(longId, OP_C)).toEqual({ catalogue: 'status', value: longValue });
  });

  it('retires a row only when its value leaves its own catalogue; ids are never reused', () => {
    db = openDatabase(path.join(tmpDir, 'retire.db'));
    runMigrations(db, MIGRATIONS_DIR);
    withEntry(PROJECT_STATUS_CATALOGUE_KEY, { value: 'on-hold', label: 'On hold', color: '#123456' });
    withEntry(PROJECT_TYPE_CATALOGUE_KEY, { value: 'on-hold', label: 'On hold', color: '#123456' });
    const recorder = createProjectOptionCreationIdentityRecorder(db);
    const statusId = recorder.record('status', 'on-hold', OP_A);
    recorder.record('projectType', 'on-hold', OP_B);
    const initial = rows();

    // Color and order changes keep the value: nothing is retired.
    const status = JSON.parse(stored(PROJECT_STATUS_CATALOGUE_KEY));
    const recolored = status.entries.map((entry) => (entry.value === 'on-hold' ? { ...entry, color: '#ABCDEF' } : entry));
    setStored(PROJECT_STATUS_CATALOGUE_KEY, JSON.stringify({ ...status, entries: [...recolored].reverse() }));
    // An unrelated app_meta write never touches the table.
    db.prepare("INSERT INTO app_meta (key, value) VALUES ('id072d.unrelated', '{}') ON CONFLICT(key) DO UPDATE SET value = excluded.value").run();
    db.prepare("UPDATE app_meta SET value = 'x' WHERE key = 'id072d.unrelated'").run();
    expect(rows()).toEqual(initial);

    // Removing the value from the Status catalogue retires only that row.
    const current = JSON.parse(stored(PROJECT_STATUS_CATALOGUE_KEY));
    setStored(PROJECT_STATUS_CATALOGUE_KEY, JSON.stringify({ ...current, entries: current.entries.filter((e) => e.value !== 'on-hold') }));
    expect(rows()).toEqual([initial[1]]);

    // Re-adding the same value later is a new identity under a new id.
    withEntry(PROJECT_STATUS_CATALOGUE_KEY, { value: 'on-hold', label: 'On hold', color: '#123456' });
    const reused = recorder.record('status', 'on-hold', OP_C);
    expect(reused).toBeGreaterThan(initial[1].id);
    expect(reused).not.toBe(statusId);
    expect(createProjectOptionCreationResultReader(db).findCreatedOption(statusId, OP_A)).toBeUndefined();

    // A document that no longer lists entries retires every row of that catalogue.
    setStored(PROJECT_TYPE_CATALOGUE_KEY, 'not json');
    expect(rows().map((row) => row.catalogue)).toEqual(['status']);
    // Removing the document retires the rest.
    db.prepare('DELETE FROM app_meta WHERE key = ?').run(PROJECT_STATUS_CATALOGUE_KEY);
    expect(rows()).toEqual([]);
  });
});
