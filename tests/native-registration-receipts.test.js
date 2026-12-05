// The Node.js registration receipt transaction against the real migrated
// database with the candidate schema, around a real existing domain
// transaction (assetRepository.applyAssetWatermarks registering standalone
// archive artifacts, as Archive processing does).
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { readCreationGeneration } from '../src/data/creation-operation-repository.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { createAssetRepository } from '../src/data/asset-repository.js';
import {
  attemptRegistration, createRegistrationReceipts, MAX_REGISTRATION_REPLY_BYTES,
} from '../src/native/registration-receipts.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const CANDIDATE = fileURLToPath(new URL('../native/creatorcrate-native/schema/effects.sql', import.meta.url));
const SRC = fileURLToPath(new URL('../src', import.meta.url));
const OP = '0123456789abcdef0123456789abcd01';
const PERMIT = 'aa'.repeat(16);

let db;
let receipts;
let assets;
let projectId;

function artifact(n) {
  return JSON.stringify({
    kind: 'archive-cbz', generatedBy: 'archives', generatedMode: 'standalone',
    sha256: String(n).repeat(64).slice(0, 64), sizeBytes: 100 + n,
  });
}

// The native records exactly as the worker's issue_registration leaves them:
// round 1 under PERMIT holds the applied items 0 and 1; item 2 is uncertain
// and in no round. The worker's own issuing is qualified across processes by
// tests/native-qualification/registration-qualify.mjs.
function nativeRound(generation = readCreationGeneration(db)) {
  db.prepare(`INSERT INTO native_operations
      (operation_id, generation, label, project_id, root_label, private_dir, phase,
       registration_round, permit_token, registration_context, created_at, updated_at)
    VALUES (?, ?, 'Archive', ?, 'projects', 'private', 'registering', 1, ?, '{}', 1, 1)`)
    .run(OP, generation, projectId, PERMIT);
  const item = db.prepare(`INSERT INTO native_operation_items
      (operation_id, ordinal, effect, path, state, pending, registered_round, registration_context)
    VALUES (?, ?, 'publish', ?, ?, 1, ?, ?)`);
  item.run(OP, 0, 'Final/one.cbz', 'applied', 1, artifact(1));
  item.run(OP, 1, 'Final/two.cbz', 'applied', 1, artifact(2));
  item.run(OP, 2, 'Final/three.cbz', 'uncertain', null, artifact(3));
}

// The domain side a Stage 5 caller supplies: its existing repository
// transaction, driven by the round's members and their context.
const registerArchives = vi.fn(({ operation, items }) => {
  const artifactOutputs = items.map((item) => ({ relativePath: item.path, ...JSON.parse(item.context) }));
  const result = assets.applyAssetWatermarks(operation.projectId, { artifactOutputs });
  return { artifacts: result.artifactOutputs.map((row) => row.relative_path) };
});

const request = (overrides = {}) => ({
  operationId: OP, generation: readCreationGeneration(db), round: 1, permitToken: PERMIT, ...overrides,
});
const artifactPaths = () => db.prepare('SELECT relative_path FROM generated_artifacts ORDER BY relative_path').pluck().all();
const receiptCount = () => db.prepare('SELECT count(*) FROM native_registration_receipts').pluck().get();
const nativeState = () => ({
  operation: db.prepare('SELECT phase, registration_round, permit_token FROM native_operations').get(),
  items: db.prepare('SELECT ordinal, state, pending, registered_round FROM native_operation_items ORDER BY ordinal').all(),
});

beforeEach(() => {
  db = openDatabase(':memory:');
  runMigrations(db, MIGRATIONS_DIR);
  db.exec(fs.readFileSync(CANDIDATE, 'utf8'));
  projectId = createProjectRepository(db).create({
    title: 'Registration', slug: 'registration', description: '', notes: '', status: 'planned', projectType: 'images',
  }).id;
  assets = createAssetRepository(db);
  receipts = createRegistrationReceipts(db);
  registerArchives.mockClear();
  nativeRound();
});

afterEach(() => closeDatabase(db));

describe('native registration receipts', () => {
  it('commits one round once and answers only its exact request', () => {
    const before = nativeState();
    const first = receipts.registerOnce(request(), registerArchives);
    expect(first.replayed).toBe(false);
    expect(first.reply).toEqual({ artifacts: ['Final/one.cbz', 'Final/two.cbz'] });
    expect(artifactPaths()).toEqual(['Final/one.cbz', 'Final/two.cbz']);
    expect(db.prepare('SELECT operation_id, registration_round, permit_token, reply FROM native_registration_receipts').get())
      .toEqual({ operation_id: OP, registration_round: 1, permit_token: PERMIT, reply: JSON.stringify(first.reply) });
    // Native records are the worker's: the transaction reads them only.
    expect(nativeState()).toEqual(before);

    // The reply was lost and the request is repeated, also after the worker
    // has settled the round and moved on.
    const replay = receipts.registerOnce(request(), registerArchives);
    expect(replay).toEqual({ ...first, replayed: true });
    db.prepare("UPDATE native_operations SET phase = 'executing'").run();
    expect(receipts.registerOnce(request(), registerArchives).replayed).toBe(true);
    expect(registerArchives).toHaveBeenCalledTimes(1);
    expect(artifactPaths()).toHaveLength(2);

    const refusal = (overrides) => {
      try {
        receipts.registerOnce(request(overrides), registerArchives);
      } catch (err) {
        return [err.code, err.retryable];
      }
      return 'accepted';
    };
    expect(refusal({ permitToken: 'bb'.repeat(16) })).toEqual(['PERMIT_MISMATCH', false]);
    expect(refusal({ round: 2 })).toEqual(['UNKNOWN_ROUND', false]);
    expect(refusal({ operationId: 'cc'.repeat(16) })).toEqual(['UNKNOWN_OPERATION', false]);
    expect(refusal({ generation: 'dd'.repeat(16) })).toEqual(['STALE_GENERATION', false]);
    expect(refusal({ round: 0 })).toEqual(['INVALID_REQUEST', false]);

    // A Restore rotates the generation: neither the old request nor a request
    // for the new generation can use a record or receipt of the old one.
    const old = readCreationGeneration(db);
    db.prepare("UPDATE app_meta SET value = ? WHERE key = 'creation_operation_generation'").run('ee'.repeat(16));
    expect(refusal({ generation: old })).toEqual(['STALE_GENERATION', false]);
    expect(refusal({})).toEqual(['STALE_GENERATION', false]);
    expect(registerArchives).toHaveBeenCalledTimes(1);
    expect(receiptCount()).toBe(1);
  });

  it('leaves neither business rows nor a receipt when any part fails', () => {
    const before = nativeState();
    const failed = (register) => {
      const priorArtifacts = artifactPaths();
      try {
        receipts.registerOnce(request(), register);
      } catch (err) {
        expect(artifactPaths()).toEqual(priorArtifacts);
        expect(receiptCount()).toBe(0);
        // The applied effects stay recorded and protected, and the round
        // stays open for the worker's decision.
        expect(nativeState()).toEqual(before);
        return { code: err.code, retryable: err.retryable, domainCode: err.domainCode };
      }
      throw new Error('registration unexpectedly committed');
    };

    // Definite domain refusal after part of the business rows were written:
    // the second destination is already registered.
    db.prepare(`INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
      VALUES (?, 'Final/two.cbz', 'archive-cbz', 'archives', ?, 1)`).run(projectId, 'f'.repeat(64));
    expect(failed(registerArchives)).toEqual({ code: 'REGISTRATION_REFUSED', retryable: false, domainCode: 'DESTINATION_CONFLICT' });
    db.prepare("DELETE FROM generated_artifacts WHERE relative_path = 'Final/two.cbz'").run();
    expect(artifactPaths()).toEqual([]);

    // The receipt cannot be written after the business rows were.
    const oversized = (round) => ({ ...registerArchives(round), padding: 'x'.repeat(MAX_REGISTRATION_REPLY_BYTES) });
    expect(failed(oversized).code).toBe('REGISTRATION_REFUSED');
    // A domain registration that would wait inside the transaction.
    expect(failed(async (round) => registerArchives(round)).code).toBe('REGISTRATION_REFUSED');
    // Transient database failure: nothing committed, and the same round may
    // be requested again under the same permit.
    const busy = (round) => {
      registerArchives(round);
      throw Object.assign(new Error('database is locked'), { code: 'SQLITE_BUSY' });
    };
    expect(failed(busy)).toEqual({ code: 'REGISTRATION_FAILED', retryable: true, domainCode: undefined });

    const retried = receipts.registerOnce(request(), registerArchives);
    expect(retried.replayed).toBe(false);
    expect(artifactPaths()).toEqual(['Final/one.cbz', 'Final/two.cbz']);
    expect(receiptCount()).toBe(1);
  });

  it('reports a gate\'s registration attempt as committed, refused or failed, committing at most once', () => {
    const gate = (overrides = {}) => ({
      state: 'registration', token: 'ab'.repeat(16), operation_id: OP, generation: readCreationGeneration(db),
      round: 1, permit_token: PERMIT, ...overrides,
    });
    // Nothing committed, and the round may be requested again: failed.
    const busy = () => { throw Object.assign(new Error('database is locked'), { code: 'SQLITE_BUSY' }); };
    expect(attemptRegistration(receipts, gate(), busy)).toBe('failed');
    expect(attemptRegistration(receipts, gate(), undefined)).toBe('failed');
    expect(receiptCount()).toBe(0);
    // A definite refusal of the round, by the domain or the records.
    db.prepare(`INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
      VALUES (?, 'Final/two.cbz', 'archive-cbz', 'archives', ?, 1)`).run(projectId, 'f'.repeat(64));
    expect(attemptRegistration(receipts, gate(), registerArchives)).toBe('refused');
    expect(attemptRegistration(receipts, gate({ permit_token: 'bb'.repeat(16) }), registerArchives)).toBe('refused');
    db.prepare("DELETE FROM generated_artifacts WHERE relative_path = 'Final/two.cbz'").run();
    expect(receiptCount()).toBe(0);
    // Committed once; an attempt repeated after a lost report replays it.
    expect(attemptRegistration(receipts, gate(), registerArchives)).toBe('committed');
    expect(attemptRegistration(receipts, gate(), registerArchives)).toBe('committed');
    expect(receiptCount()).toBe(1);
    expect(artifactPaths()).toEqual(['Final/one.cbz', 'Final/two.cbz']);
  });

  it('is not used by the production application', () => {
    const users = [];
    const visit = (dir) => {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) visit(full);
        else if (full.endsWith('.js') && fs.readFileSync(full, 'utf8').includes('registration-receipts')) users.push(full);
      }
    };
    visit(SRC);
    expect(users.map((file) => path.relative(SRC, file).replaceAll('\\', '/'))).toEqual([]);
  });
});
