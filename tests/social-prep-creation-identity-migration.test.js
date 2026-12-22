// ID-11b.1 — migration 060 (social_prep_creation_operations): the stable result
// identity of keyed Social Preparation attempts. Additive: an upgrade changes
// no session and adds no identity; rows are constrained and immutable, follow
// their session (deleting the Release cascades both away) and the reader
// trusts only the id / operation id pairing.
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import {
  createSocialPrepCreationIdentityRecorder,
  createSocialPrepCreationResultReader,
} from '../src/data/social-prep-creation-identity.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const MIGRATION = '060_add_social_prep_creation_operations.sql';
const OP_A = 'ab'.repeat(16);
const OP_B = 'cd'.repeat(16);
const S1 = '11111111-1111-4111-8111-111111111111';
const S2 = '22222222-2222-4222-8222-222222222222';

function copyBefore(dir) {
  fs.mkdirSync(dir, { recursive: true });
  for (const file of fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql') && f < MIGRATION)) {
    fs.copyFileSync(path.join(MIGRATIONS_DIR, file), path.join(dir, file));
  }
  return dir;
}

function seed(db) {
  const projectId = Number(db.prepare(
    "INSERT INTO projects (title, slug, description, notes, status, project_type) VALUES ('P', 'p', '', '', 'tbd', 'images')",
  ).run().lastInsertRowid);
  const releaseId = Number(db.prepare(
    "INSERT INTO releases (project_id, title, description, notes, planned_date, published_date) VALUES (?, 'R', '', '', NULL, '2026-08-01')",
  ).run(projectId).lastInsertRowid);
  const session = db.prepare(
    "INSERT INTO social_prep_sessions (id, release_id, kind, state, intent_hash, expires_at) VALUES (?, ?, 'initial', ?, ?, '2099-01-01 00:00:00')",
  );
  session.run(S1, releaseId, 'issued', 'e'.repeat(64));
  session.run(S2, releaseId, 'expired', null);
  return releaseId;
}

describe('migration 060 — Social Preparation attempt identity', () => {
  let tmpDir;
  let db;
  const rows = () => db.prepare('SELECT session_id, operation_id, platforms FROM social_prep_creation_operations ORDER BY id').all();

  beforeEach(() => { tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-060-')); });
  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('is the latest migration and upgrades a populated database without changing sessions', () => {
    const files = fs.readdirSync(MIGRATIONS_DIR).filter((f) => f.endsWith('.sql')).sort();
    expect(files.at(-1)).toBe(MIGRATION);
    expect(files.at(-2)).toBe('059_add_processing_preset_import_batches.sql');
    db = openMigratedDatabase(path.join(tmpDir, 'upgrade.db'), copyBefore(path.join(tmpDir, 'pre-060')));
    seed(db);
    const before = db.prepare('SELECT * FROM social_prep_sessions ORDER BY id').all();
    db = migrateDatabase(db);
    expect(db.prepare('SELECT * FROM social_prep_sessions ORDER BY id').all()).toEqual(before);
    expect(rows()).toEqual([]);
    expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename >= ? ORDER BY filename').pluck().all(MIGRATION))
      .toEqual([MIGRATION]);
    expect(db.pragma('foreign_key_check')).toEqual([]);
  });

  it('constrains, freezes and cascades identity rows; the reader trusts only the pairing', () => {
    db = openTestDatabase(path.join(tmpDir, 'clean.db'));
    const releaseId = seed(db);
    const recorder = createSocialPrepCreationIdentityRecorder(db);
    const reader = createSocialPrepCreationResultReader(db);
    const id = recorder.record(S1, OP_A, ['bluesky', 'x']);
    expect(rows()).toEqual([{ session_id: S1, operation_id: OP_A, platforms: 'bluesky,x' }]);
    expect(reader.findAttempt(id, OP_A)).toEqual({ sessionId: S1, platforms: ['bluesky', 'x'] });
    expect(reader.findAttempt(id, OP_B)).toBeUndefined();
    // One row per session and per operation.
    expect(() => recorder.record(S1, OP_B, ['x'])).toThrow(/UNIQUE/);
    expect(() => recorder.record(S2, OP_A, ['x'])).toThrow(/UNIQUE/);
    // Shapes are checked in both layers.
    expect(() => recorder.record(S2, 'nope', ['x'])).toThrow(TypeError);
    expect(() => recorder.record(S2, OP_B, [])).toThrow(TypeError);
    expect(() => db.prepare('INSERT INTO social_prep_creation_operations (session_id, operation_id, platforms) VALUES (?, ?, ?)').run(S2, 'X'.repeat(32), 'x'))
      .toThrow(/CHECK/);
    expect(() => db.prepare('INSERT INTO social_prep_creation_operations (session_id, operation_id, platforms) VALUES (?, ?, ?)').run('missing', OP_B, 'x'))
      .toThrow(/FOREIGN KEY/);
    expect(() => db.prepare("UPDATE social_prep_creation_operations SET platforms = 'x'").run()).toThrow(/immutable/);
    // The row follows its session: deleting the Release cascades both away.
    db.prepare('DELETE FROM releases WHERE id = ?').run(releaseId);
    expect(rows()).toEqual([]);
    expect(reader.findAttempt(id, OP_A)).toBeUndefined();
  });
});
