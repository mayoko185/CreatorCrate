// ID-07.3 — preset bundle imports (Convert, Workflow Prompt, Watermark)
// through the shared idempotent creation foundation: real application
// construction (authentication, CSRF, the production adapters registered by
// createApp), the real route POST /processing/presets/import (JSON, as the
// processing dialogs submit), disposable SQLite databases, and the persisted
// presets, batch rows and receipts inspected directly.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import {
  PROCESSING_PRESET_IMPORT_OPERATION as TYPE,
  processingPresetCreationScope as scopeOf,
} from '../src/services/processing-preset-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '7'.repeat(64);
const T0 = 1_800_000_000_000;
const URL_PATH = '/processing/presets/import';

const CONFIGS = Object.freeze({
  convert: { format: 'webp', quality: 80, originalHandling: 'move' },
  'workflow-prompt': {
    positive: [{ type: 'remove', text: 'masterwork, ' }],
    negative: [{ type: 'prepend', text: 'extra, ' }],
  },
  watermark: {
    mode: 'patreon', scaleBasis: 'window', marginRatio: 0.02, opacity: 1, primaryFormat: 'png',
    secondaryFormat: null, resizedFormat: null, position: 'bl', overwrite: true, deleteSource: false,
    outputCategorySlug: 'wm',
  },
});
const VERSIONS = Object.freeze({ convert: 1, 'workflow-prompt': 2, watermark: 1 });
const OPERATIONS = Object.keys(CONFIGS);

function responseDropper(control) {
  const router = express.Router();
  router.use((req, res, next) => {
    if (control.dropNext && req.method === 'POST' && control.dropNext(req)) {
      control.dropNext = null;
      const destroy = () => { req.socket.destroy(); return res; };
      res.end = destroy;
      res.json = destroy;
      res.send = destroy;
    }
    next();
  });
  return router;
}

const bundle = (operationType = 'convert', names = ['Imported A', 'Imported B'], config = CONFIGS[operationType]) => ({
  creatorcrate: 'processing-presets',
  version: VERSIONS[operationType],
  operationType,
  presets: names.map((displayName) => ({ displayName, config })),
});

describe('ID-07.3 preset bundle import creation', () => {
  let tmpDir;
  let db;
  let control;
  let app;
  let agent;
  let csrf;

  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const graph = () => ({
    presets: db.prepare(`
      SELECT id, operation_type, display_name, config_json FROM processing_presets
      WHERE system_key IS NULL ORDER BY id
    `).all(),
    batches: db.prepare(`
      SELECT id, operation_id, operation_type, imported_count, renamed_count FROM processing_preset_import_batches ORDER BY id
    `).all(),
    members: db.prepare('SELECT batch_id, position, preset_id FROM processing_preset_import_batch_presets ORDER BY batch_id, position').all(),
  });
  const importedLogs = () => db.prepare("SELECT event FROM application_logs WHERE event = 'processing.preset.imported'").all().length;

  async function issue(operationType = 'convert') {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope: scopeOf(operationType) });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const send = (ticket, payload) => {
    let req = agent.post(URL_PATH).set('X-CSRF-Token', csrf).set('Accept', 'application/json').type('json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.send(typeof payload === 'string' ? payload : JSON.stringify(payload));
  };
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const deletePreset = (id) => agent.post(`/processing/presets/${id}/delete`).set('X-CSRF-Token', csrf).send({});
  // Save as preset requires a key too: each save gets its own operation.
  const keyedSave = async (operationType, displayName) => {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf)
      .send({ operationType: 'processing.preset.create', scope: scopeOf(operationType) });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return agent.post('/processing/presets').set('X-CSRF-Token', csrf).set('Idempotency-Key', res.body.creation.ticket)
      .send({ operationType, displayName, config: CONFIGS[operationType] });
  };
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-07.3 injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id073-http-'));
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    db = openDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    control = { dropNext: null };
    app = createApp({ appName: 'CreatorCrate', db }, {
      appDataRoot,
      authConfig: AUTH_CONFIG,
      authState: { csrfPepper: PEPPER },
      creationOperationNow: () => T0,
      creationOperationIntegrationRouter: responseDropper(control),
    });
    ({ agent, csrfToken: csrf } = await authenticate(app));
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues required-key import operations for the three processing types only', async () => {
    for (const operationType of OPERATIONS) {
      expect(await issue(operationType)).toMatchObject({ operationType: TYPE, scope: scopeOf(operationType), keyEnforcement: 'required' });
    }
    for (const scope of ['processing-presets', 'processing-presets:archive', 'presets:convert']) {
      const bad = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope });
      expect(bad.status, scope).toBe(400);
    }
  });

  it.each(OPERATIONS)('%s: first import commits presets, one batch reference and the receipt and logs once; a replay imports nothing', async (operationType) => {
    const op = await issue(operationType);
    const first = await send(op.ticket, bundle(operationType));
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    expect(first.body).toMatchObject({
      status: 'ok',
      imported: 2,
      renamed: 0,
      presets: [
        { id: expect.any(Number), operationType, displayName: 'Imported A' },
        { id: expect.any(Number), operationType, displayName: 'Imported B' },
      ],
      creation: { disposition: 'committed', replayed: false, operationId: op.operationId, result: { state: 'available' } },
    });
    const ids = first.body.presets.map((preset) => preset.id);
    const created = graph();
    expect(created.presets.map((row) => row.id)).toEqual(ids);
    expect(created.batches).toEqual([{ id: expect.any(Number), operation_id: op.operationId, operation_type: operationType, imported_count: 2, renamed_count: 0 }]);
    const batchId = created.batches[0].id;
    expect(created.members).toEqual(ids.map((presetId, position) => ({ batch_id: batchId, position, preset_id: presetId })));
    const receipt = opRow(op.operationId);
    expect(receipt).toMatchObject({ state: 'committed', operation_type: TYPE, target_scope: scopeOf(operationType) });
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'processing_preset_import', id: batchId, key: op.operationId }]);
    expect(importedLogs()).toBe(1);

    // Every import stores the same normalized settings.
    const twinOp = await issue(operationType);
    const twin = await send(twinOp.ticket, bundle(operationType, ['Twin'])).expect(201);
    expect(twin.body).toMatchObject({ imported: 1, renamed: 0 });
    expect(twin.body.presets[0].config).toEqual(first.body.presets[0].config);
    expect(graph().batches).toHaveLength(2);
    expect(importedLogs()).toBe(2);

    const replay = await send(op.ticket, bundle(operationType));
    expect(replay.status).toBe(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body).toMatchObject({ imported: 2, renamed: 0, creation: { replayed: true } });
    expect(replay.body.presets.map((preset) => preset.id)).toEqual(ids);
    expect(graph().presets).toHaveLength(3);
    expect(opRow(op.operationId)).toEqual(receipt);
    expect(importedLogs()).toBe(2);
  });

  it('lost response: status confirms the import and the same-ticket retry replays it instead of importing again', async () => {
    const op = await issue('workflow-prompt');
    control.dropNext = (req) => req.path === URL_PATH;
    await expect(send(op.ticket, bundle('workflow-prompt'))).rejects.toThrow();
    const created = graph();
    expect(created.presets).toHaveLength(2);
    expect(created.batches).toHaveLength(1);
    expect((await status(op.ticket).expect(200)).body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    const retry = await send(op.ticket, bundle('workflow-prompt')).expect(200);
    expect(retry.headers['idempotency-replayed']).toBe('true');
    expect(retry.body).toMatchObject({ imported: 2, renamed: 0, creation: { disposition: 'committed' } });
    expect(retry.body.presets.map((preset) => preset.displayName)).toEqual(['Imported A', 'Imported B']);
    expect(graph()).toEqual(created);
    expect(importedLogs()).toBe(1);
    // An intentional second import of the same file uses a new ticket and
    // imports again, renamed as before.
    const again = await issue('workflow-prompt');
    const second = await send(again.ticket, bundle('workflow-prompt')).expect(201);
    expect(second.body).toMatchObject({ imported: 2, renamed: 2 });
    expect(second.body.presets.map((preset) => preset.displayName)).toEqual(['Imported A (1)', 'Imported B (1)']);
    expect(graph().batches).toHaveLength(2);
  });

  it('an empty bundle commits one empty batch and replays it; nothing is logged', async () => {
    const op = await issue('convert');
    const first = await send(op.ticket, bundle('convert', [])).expect(201);
    expect(first.body).toMatchObject({ imported: 0, renamed: 0, presets: [], creation: { disposition: 'committed' } });
    const created = graph();
    expect(created).toMatchObject({ presets: [], members: [], batches: [{ imported_count: 0, renamed_count: 0 }] });
    expect(JSON.parse(opRow(op.operationId).result_refs)).toEqual([{ kind: 'processing_preset_import', id: created.batches[0].id, key: op.operationId }]);
    const replay = await send(op.ticket, bundle('convert', [])).expect(200);
    expect(replay.body).toMatchObject({ imported: 0, renamed: 0, presets: [], creation: { replayed: true } });
    expect(graph()).toEqual(created);
    expect(importedLogs()).toBe(0);
  });

  it('a bundle larger than the eight-reference receipt limit commits under its single batch reference', async () => {
    const names = Array.from({ length: 12 }, (_, index) => `Bulk ${String(index + 1).padStart(2, '0')}`);
    const op = await issue('convert');
    const first = await send(op.ticket, bundle('convert', names)).expect(201);
    expect(first.body.imported).toBe(12);
    expect(first.body.presets.map((preset) => preset.displayName)).toEqual(names);
    const refs = JSON.parse(opRow(op.operationId).result_refs);
    expect(refs).toHaveLength(1);
    expect(graph().members.map((member) => member.position)).toEqual(names.map((_, index) => index));
    const replay = await send(op.ticket, bundle('convert', names)).expect(200);
    expect(replay.body.presets.map((preset) => preset.id)).toEqual(first.body.presets.map((preset) => preset.id));
    expect(graph().presets).toHaveLength(12);
  });

  it('collision renaming is unchanged: seeded, existing and in-bundle names get numbered suffixes and are counted', async () => {
    expect((await keyedSave('convert', 'Taken')).status).toBe(201);
    const op = await issue('convert');
    const res = await send(op.ticket, bundle('convert', ['taken', 'Fresh', 'Fresh', 'webp 85 — delete originals'])).expect(201);
    expect(res.body.presets.map((preset) => preset.displayName))
      .toEqual(['taken (1)', 'Fresh', 'Fresh (1)', 'webp 85 — delete originals (1)']);
    expect(res.body).toMatchObject({ imported: 4, renamed: 3 });
    expect(graph().batches).toEqual([expect.objectContaining({ imported_count: 4, renamed_count: 3 })]);
    const replay = await send(op.ticket, bundle('convert', ['taken', 'Fresh', 'Fresh', 'webp 85 — delete originals'])).expect(200);
    expect(replay.body).toMatchObject({ imported: 4, renamed: 3 });
  });

  it('a changed payload under the original ticket is refused, importing nothing', async () => {
    const op = await issue('convert');
    await send(op.ticket, bundle('convert')).expect(201);
    const created = graph();
    for (const changed of [
      bundle('convert', ['Imported A']),
      bundle('convert', ['Imported B', 'Imported A']),
      bundle('convert', ['Imported A', 'imported b']),
      bundle('convert', ['Imported A', 'Imported B'], { ...CONFIGS.convert, quality: 81 }),
    ]) {
      const res = await send(op.ticket, changed);
      expect(res.status, JSON.stringify(changed.presets)).toBe(409);
      expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    }
    // JSON member order is not intent.
    const reordered = { presets: bundle('convert').presets, operationType: 'convert', version: 1, creatorcrate: 'processing-presets' };
    expect((await send(op.ticket, reordered).expect(200)).body.creation).toMatchObject({ disposition: 'committed', replayed: true });
    const crossed = await send(op.ticket, bundle('watermark'));
    expect(crossed.status).toBeGreaterThanOrEqual(400);
    expect(graph()).toEqual(created);
  });

  it('presets, batch, members and receipt are atomic: a failure part-way rolls back everything and the retry imports once', async () => {
    for (const [name, on] of [
      ['fail_second_preset', "BEFORE INSERT ON processing_presets WHEN NEW.display_name = 'Imported B'"],
      ['fail_batch', 'BEFORE INSERT ON processing_preset_import_batches'],
      ['fail_member', 'BEFORE INSERT ON processing_preset_import_batch_presets WHEN NEW.position = 1'],
      ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
    ]) {
      const current = graph();
      const op = await issue('convert');
      injectFailure(name, on);
      const res = await send(op.ticket, bundle('convert'));
      expect(res.status, name).toBe(500);
      expect(res.body.code).toBe('CREATION_NOT_COMMITTED');
      expect(graph(), name).toEqual(current);
      expect(opRow(op.operationId).state, name).toBe('accepted');
      removeFailure(name);
      const retried = await send(op.ticket, bundle('convert')).expect(201);
      expect(retried.body.imported, name).toBe(2);
      expect(graph().presets.length, name).toBe(current.presets.length + 2);
    }
    expect(graph().batches).toHaveLength(4);
    expect(importedLogs()).toBe(4);
  });

  it('an invalid bundle is a definitive rejected receipt with the domain message and nothing written', async () => {
    for (const invalid of [
      { ...bundle('convert'), version: 9 },
      { ...bundle('convert'), creatorcrate: 'other' },
      { ...bundle('convert'), presets: 'none' },
      bundle('convert', ['  ']),
      bundle('convert', ['Bad'], { ...CONFIGS.convert, originalHandling: 'explode' }),
      bundle('convert', ['Bad'], { ...CONFIGS.convert, projectId: 1 }),
    ]) {
      const op = await issue('convert');
      const res = await send(op.ticket, invalid);
      expect(res.status, JSON.stringify(invalid)).toBe(422);
      expect(res.body).toMatchObject({ code: 'CREATION_REJECTED', creation: { disposition: 'rejected', outcomeCode: 'PRESET_BUNDLE_INVALID' } });
      expect(Object.keys(res.body.errors)).toEqual(['presets']);
      expect(opRow(op.operationId).state).toBe('rejected');
    }
    expect(graph()).toEqual({ presets: [], batches: [], members: [] });
  });

  it('replay after deletion and id/name reuse lists only surviving batch members, never a replacement', async () => {
    const op = await issue('convert');
    const first = (await send(op.ticket, bundle('convert', ['Keep', 'Drop']))).body;
    const [keep, drop] = first.presets.map((preset) => preset.id);
    await deletePreset(drop).expect(200);
    // processing_presets has no AUTOINCREMENT: the next preset reuses the
    // deleted member's id and its name.
    const replacement = await keyedSave('convert', 'Drop');
    expect(replacement.status).toBe(201);
    expect(replacement.body.preset.id).toBe(drop);
    const afterReuse = graph();
    expect(afterReuse.members.map((member) => member.preset_id)).toEqual([keep]);

    const replay = await send(op.ticket, bundle('convert', ['Keep', 'Drop'])).expect(200);
    expect(replay.body).toMatchObject({ imported: 2, renamed: 0, creation: { disposition: 'committed', replayed: true, result: { state: 'available' } } });
    expect(replay.body.presets.map((preset) => preset.id)).toEqual([keep]);
    expect(graph()).toEqual(afterReuse);

    await deletePreset(keep).expect(200);
    const empty = await send(op.ticket, bundle('convert', ['Keep', 'Drop'])).expect(200);
    expect(empty.body).toMatchObject({ imported: 2, presets: [] });
    expect((await status(op.ticket).expect(200)).body.creation.result).toMatchObject({ state: 'available' });
  });

  it('batch rows are immutable', async () => {
    const op = await issue('convert');
    await send(op.ticket, bundle('convert')).expect(201);
    expect(() => db.prepare('UPDATE processing_preset_import_batches SET renamed_count = 1').run()).toThrow(/immutable/);
    expect(() => db.prepare('UPDATE processing_preset_import_batch_presets SET position = position + 10').run()).toThrow(/immutable/);
  });

  it('malformed input admits nothing; unkeyed requests are answered 428 and write nothing', async () => {
    for (const outOfScope of [{}, { ...bundle('convert'), operationType: 7 }, bundle('watermark')]) {
      const unused = await issue('convert');
      const res = await send(unused.ticket, outOfScope);
      expect(res.status, JSON.stringify(outOfScope)).toBeGreaterThanOrEqual(400);
      expect(res.body.code).toBe('CREATION_KEY_MISMATCH');
      expect(opRow(unused.operationId).state).toBe('issued');
    }
    for (const malformed of [
      { ...bundle('convert'), extra: 'x' },
      '{"creatorcrate":"processing-presets","version":1,"operationType":"convert","presets":[{"displayName":"A","config":{"__proto__":{"x":1}}}]}',
      '[]',
    ]) {
      const unused = await issue('convert');
      const res = await send(unused.ticket, malformed);
      expect(res.status, String(malformed)).toBeGreaterThanOrEqual(400);
      expect(['CREATION_INPUT_INVALID', 'CREATION_KEY_MISMATCH']).toContain(res.body.code);
      expect(opRow(unused.operationId).state).toBe('issued');
    }
    expect(graph()).toEqual({ presets: [], batches: [], members: [] });
    const operationsBefore = db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n;
    for (const unkeyed of [bundle('convert', ['Plain']), { ...bundle('convert'), version: 9 }, {}]) {
      const res = await agent.post(URL_PATH).set('X-CSRF-Token', csrf).send(unkeyed);
      expect(res.status, JSON.stringify(unkeyed)).toBe(428);
      expect(res.body).toMatchObject({ status: 'error', code: 'CREATION_KEY_REQUIRED', creation: { disposition: 'key-required' } });
    }
    expect(graph()).toEqual({ presets: [], batches: [], members: [] });
    expect(db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n).toBe(operationsBefore);
    expect(importedLogs()).toBe(0);
  });
});
