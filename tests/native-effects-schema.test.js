// The native effect candidate schema stays outside the production migration
// sequence and applies, unchanged, on top of the real migrated database with
// the application's own SQLite build.
import { describe, it, expect } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { readCreationGeneration } from '../src/data/creation-operation-repository.js';
import { openMigratedDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const CANDIDATE = fileURLToPath(new URL('../native/creatorcrate-native/schema/effects.sql', import.meta.url));
const NATIVE_TABLES = [
  'native_operation_items',
  'native_operations',
  'native_registration_identities',
  'native_registration_receipts',
  'native_registration_refusals',
];
// The WAL-reset corruption bug is fixed in SQLite 3.51.3 and later
// (https://sqlite.org/wal.html, "The WAL-Reset Bug").
const WAL_RESET_FIX = [3, 51, 3];

function nativeTables(db) {
  return db
    .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name LIKE 'native\\_%' ESCAPE '\\' ORDER BY name")
    .pluck()
    .all();
}

describe('native effect candidate schema', () => {
  it('is not a production migration and applies to the migrated database', () => {
    expect(fs.readdirSync(MIGRATIONS_DIR).some((name) => fs.readFileSync(`${MIGRATIONS_DIR}/${name}`, 'utf8').includes('native_operations'))).toBe(false);

    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-native-schema-'));
    let db;
    try {
      db = openMigratedDatabase(path.join(root, 'migrated.db'), MIGRATIONS_DIR, { nativeSchema: false });
      const version = db.prepare('SELECT sqlite_version()').pluck().get();
      const parts = version.split('.').map(Number);
      const atLeast = (target) => {
        for (let i = 0; i < target.length; i += 1) {
          if ((parts[i] ?? 0) !== target[i]) return (parts[i] ?? 0) > target[i];
        }
        return true;
      };
      expect(atLeast(WAL_RESET_FIX), `SQLite ${version}`).toBe(true);

      expect(nativeTables(db)).toEqual([]);
      expect(readCreationGeneration(db)).toMatch(/^[0-9a-f]{32}$/);

      db.exec(fs.readFileSync(CANDIDATE, 'utf8'));
      expect(nativeTables(db)).toEqual(NATIVE_TABLES);
      // No candidate object references a domain table, so deleting a project
      // can never cascade into native records.
      for (const table of NATIVE_TABLES) {
        const targets = db.prepare(`SELECT DISTINCT "table" FROM pragma_foreign_key_list('${table}')`).pluck().all();
        expect(targets.every((target) => target === 'native_operations' || target === 'native_operation_items')).toBe(true);
      }
    } finally {
      closeDatabase(db);
      fs.rmSync(root, { recursive: true, force: true });
    }
  });
});
