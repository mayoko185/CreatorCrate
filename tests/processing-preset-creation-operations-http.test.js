// ID-07.2e — Save as preset (Convert, Workflow Prompt, Watermark) through the
// shared idempotent creation foundation: real application construction
// (authentication, CSRF, the production adapters registered by createApp),
// the real route POST /processing/presets (JSON, as the processing dialogs
// submit), disposable SQLite databases, and the persisted presets, identity
// rows and receipts inspected directly.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { closeDatabase } from '../src/db.js';
import { createApp } from './helpers/app.js';
import {
  PROCESSING_PRESET_CREATE_OPERATION as TYPE,
  processingPresetCreationScope as scopeOf,
} from '../src/services/processing-preset-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';

const PEPPER = '7'.repeat(64);
const T0 = Date.now();
const URL_PATH = '/processing/presets';

const CONFIGS = Object.freeze({
  convert: { format: 'webp', quality: 80, originalHandling: 'move' },
  'workflow-prompt': {
    positive: [{ type: 'remove', text: 'masterwork, ' }, { type: 'replace', search: 'a', replacement: 'b' }],
    negative: [{ type: 'prepend', text: 'extra, ' }],
  },
  watermark: {
    mode: 'patreon', scaleBasis: 'window', marginRatio: 0.02, opacity: 1, primaryFormat: 'png',
    secondaryFormat: null, resizedFormat: null, position: 'bl', overwrite: true, deleteSource: false,
    outputCategorySlug: 'wm',
  },
});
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

describe('ID-07.2e Save as preset creation', () => {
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
    identities: db.prepare('SELECT preset_id, operation_id FROM processing_preset_creation_operations ORDER BY preset_id').all(),
  });
  const createdLogs = () => db.prepare("SELECT event FROM application_logs WHERE event = 'processing.preset.created'").all().length;

  async function issue(operationType = 'convert') {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope: scopeOf(operationType) });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const send = (ticket, body) => {
    let req = agent.post(URL_PATH).set('X-CSRF-Token', csrf).set('Accept', 'application/json').type('json');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.send(typeof body === 'string' ? body : JSON.stringify(body));
  };
  const body = (operationType = 'convert', displayName = 'My preset', config = CONFIGS[operationType]) => ({ operationType, displayName, config });
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const deletePreset = (id) => agent.post(`${URL_PATH}/${id}/delete`).set('X-CSRF-Token', csrf).send({});
  const injectFailure = (name, on) => db.exec(`CREATE TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-07.2e injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER ${name}`);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072e-http-'));
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot);
    db = openTestDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    control = { dropNext: null };
    app = createApp({ appName: 'CreatorCrate', db }, {
      appDataRoot,
      authConfig: AUTH_CONFIG,
      authentication: installationAuthentication(PEPPER),
      creationOperationNow: () => T0,
      creationOperationIntegrationRouter: responseDropper(control),
    });
    ({ agent, csrfToken: csrf } = await authenticate(app));
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('issues required-key operations for the three processing types only', async () => {
    for (const operationType of OPERATIONS) {
      expect(await issue(operationType)).toMatchObject({ operationType: TYPE, scope: scopeOf(operationType), keyEnforcement: 'required' });
    }
    for (const scope of ['processing-presets', 'processing-presets:archive', 'processing-presets:rename', 'presets:convert', 'project:1']) {
      const bad = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType: TYPE, scope });
      expect(bad.status, scope).toBe(400);
    }
  });

  it.each(OPERATIONS)('%s: first Save commits the preset, its identity and receipt and logs once; a replay writes nothing', async (operationType) => {
    const op = await issue(operationType);
    const first = await send(op.ticket, body(operationType, '  Keyed Preset  '));
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    expect(first.body).toMatchObject({
      status: 'ok',
      preset: { id: expect.any(Number), operationType, displayName: 'Keyed Preset', systemKey: null },
      creation: { disposition: 'committed', replayed: false, operationId: op.operationId, result: { state: 'available' } },
    });
    const id = first.body.preset.id;
    const created = graph();
    expect(created.presets).toEqual([{ id, operation_type: operationType, display_name: 'Keyed Preset', config_json: expect.any(String) }]);
    expect(created.identities).toEqual([{ preset_id: id, operation_id: op.operationId }]);
    // The existing normalization stores the same settings for every Save.
    const twinOp = await issue(operationType);
    const twin = await send(twinOp.ticket, body(operationType, 'Keyed twin')).expect(201);
    expect(twin.body.preset.config).toEqual(first.body.preset.config);
    expect(graph().identities).toEqual([...created.identities, { preset_id: twin.body.preset.id, operation_id: twinOp.operationId }]);
    const receipt = opRow(op.operationId);
    expect(receipt).toMatchObject({ state: 'committed', operation_type: TYPE, target_scope: scopeOf(operationType) });
    expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'processing_preset', id, key: op.operationId }]);
    expect(createdLogs()).toBe(2);

    const replay = await send(op.ticket, body(operationType, '  Keyed Preset  '));
    expect(replay.status).toBe(200);
    expect(replay.headers['idempotency-replayed']).toBe('true');
    expect(replay.body).toMatchObject({ preset: { id, displayName: 'Keyed Preset' }, creation: { replayed: true } });
    expect(graph().presets).toHaveLength(2);
    expect(opRow(op.operationId)).toEqual(receipt);
    expect(createdLogs()).toBe(2);
    // The new preset is listed (ordering and selection data unchanged).
    const listed = await agent.get(`${URL_PATH}?operationType=${operationType}`).expect(200);
    expect(listed.body.presets.map((preset) => preset.id)).toContain(id);
  });

  it('lost response: status confirms the preset and the same-ticket retry replays it, not a name conflict', async () => {
    const op = await issue('workflow-prompt');
    control.dropNext = (req) => req.path === URL_PATH;
    await expect(send(op.ticket, body('workflow-prompt'))).rejects.toThrow();
    const created = graph();
    expect(created.presets).toHaveLength(1);
    expect((await status(op.ticket).expect(200)).body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
    const retry = await send(op.ticket, body('workflow-prompt')).expect(200);
    expect(retry.headers['idempotency-replayed']).toBe('true');
    expect(retry.body).toMatchObject({ preset: { id: created.presets[0].id }, creation: { disposition: 'committed' } });
    expect(retry.body.errors).toBeUndefined();
    expect(graph()).toEqual(created);
    expect(createdLogs()).toBe(1);
  });

  it('JSON member order is not intent: a reordered body under the same ticket replays', async () => {
    const op = await issue('watermark');
    await send(op.ticket, body('watermark', 'Ordered')).expect(201);
    const reordered = Object.fromEntries(Object.entries(CONFIGS.watermark).reverse());
    const replay = await send(op.ticket, { config: reordered, displayName: 'Ordered', operationType: 'watermark' }).expect(200);
    expect(replay.body.creation).toMatchObject({ disposition: 'committed', replayed: true });
  });

  it('a genuine name conflict (NOCASE, per processing type) is a definitive rejected receipt with the existing message', async () => {
    const existing = await issue('convert');
    await send(existing.ticket, body('convert', 'Shared Name')).expect(201);
    const before = graph();
    const op = await issue('convert');
    const conflict = await send(op.ticket, body('convert', ' shared name '));
    expect(conflict.status).toBe(422);
    expect(conflict.body).toMatchObject({
      code: 'CREATION_REJECTED',
      errors: { displayName: 'A preset with that operation type and display name already exists.' },
      creation: { disposition: 'rejected', outcomeCode: 'PRESET_NAME_TAKEN' },
    });
    expect(opRow(op.operationId).state).toBe('rejected');
    const again = await send(op.ticket, body('convert', ' shared name '));
    expect(again.body.creation).toMatchObject({ disposition: 'rejected', replayed: true, outcomeCode: 'PRESET_NAME_TAKEN' });
    // A seeded (system) preset name conflicts too; the same name in another
    // processing type does not.
    const seeded = await issue('convert');
    expect((await send(seeded.ticket, body('convert', 'webp 85 — delete originals'))).body.creation)
      .toMatchObject({ disposition: 'rejected', outcomeCode: 'PRESET_NAME_TAKEN' });
    expect(graph()).toEqual(before);
    const otherType = await issue('watermark');
    await send(otherType.ticket, body('watermark', 'Shared Name')).expect(201);
    // Invalid names and settings are rejected with the domain's message.
    for (const [displayName, config, field] of [['   ', CONFIGS.convert, 'displayName'], ['Bad', { ...CONFIGS.convert, originalHandling: 'explode' }, 'config']]) {
      const invalid = await issue('convert');
      const res = await send(invalid.ticket, body('convert', displayName, config));
      expect(res.status, displayName).toBe(422);
      expect(res.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'PRESET_INVALID' });
      expect(Object.keys(res.body.errors)).toEqual([field]);
    }
    expect(graph().presets).toHaveLength(before.presets.length + 1);
  });

  it('a changed payload under the original ticket is refused, creating nothing', async () => {
    const op = await issue('convert');
    await send(op.ticket, body('convert', 'Original')).expect(201);
    const created = graph();
    for (const changed of [
      body('convert', 'Other'),
      body('convert', 'original'),
      body('convert', ' Original'),
      body('convert', 'Original', { ...CONFIGS.convert, quality: 81 }),
    ]) {
      const res = await send(op.ticket, changed);
      expect(res.status, JSON.stringify(changed)).toBe(409);
      expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
    }
    // Another processing type under this ticket is another scope.
    const crossed = await send(op.ticket, body('watermark', 'Original'));
    expect(crossed.status).toBeGreaterThanOrEqual(400);
    expect(graph()).toEqual(created);
  });

  it('preset, identity and receipt are atomic: any failing write rolls back everything', async () => {
    for (const [name, on] of [
      ['fail_preset', 'BEFORE INSERT ON processing_presets'],
      ['fail_identity', 'BEFORE INSERT ON processing_preset_creation_operations'],
      ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
    ]) {
      const current = graph();
      const op = await issue('convert');
      injectFailure(name, on);
      const res = await send(op.ticket, body('convert', `Retry ${name}`));
      expect(res.status, name).toBe(500);
      expect(res.body.code).toBe('CREATION_NOT_COMMITTED');
      expect(graph(), name).toEqual(current);
      expect(opRow(op.operationId).state, name).toBe('accepted');
      removeFailure(name);
      const retried = await send(op.ticket, body('convert', `Retry ${name}`)).expect(201);
      expect(graph().presets.at(-1)).toMatchObject({ id: retried.body.preset.id, display_name: `Retry ${name}` });
    }
    expect(graph().identities).toHaveLength(3);
    expect(createdLogs()).toBe(3);
  });

  it('replay after deletion and name reuse (even under the reused id) reports the original deleted', async () => {
    const op = await issue('convert');
    const id = (await send(op.ticket, body('convert', 'Reused')).expect(201)).body.preset.id;
    await deletePreset(id).expect(200);
    expect(graph()).toEqual({ presets: [], identities: [] });
    // Same name again under another operation. processing_presets has no
    // AUTOINCREMENT, so the new preset takes the deleted preset's id.
    const reuse = await issue('convert');
    const recreated = await send(reuse.ticket, body('convert', 'Reused')).expect(201);
    expect(recreated.body.preset.id).toBe(id);
    const afterReuse = graph();

    const replay = await send(op.ticket, body('convert', 'Reused')).expect(200);
    expect(replay.body).toMatchObject({ creation: { disposition: 'committed', replayed: true, result: { state: 'deleted' } } });
    expect(replay.body.preset).toBeUndefined();
    expect(replay.body.errors).toBeUndefined();
    expect((await status(op.ticket).expect(200)).body.creation.result).toMatchObject({ state: 'deleted' });
    expect(graph()).toEqual(afterReuse);

    // A keyed re-creation under the reused id pairs with its own operation only.
    await deletePreset(id).expect(200);
    const second = await issue('convert');
    const secondId = (await send(second.ticket, body('convert', 'Reused')).expect(201)).body.preset.id;
    expect(secondId).toBe(id);
    expect((await send(op.ticket, body('convert', 'Reused')).expect(200)).body.creation.result).toMatchObject({ state: 'deleted' });
    expect((await send(second.ticket, body('convert', 'Reused')).expect(200)).body.preset).toMatchObject({ id: secondId });
  });

  it('identity rows are immutable', async () => {
    const op = await issue('convert');
    const id = (await send(op.ticket, body()).expect(201)).body.preset.id;
    expect(() => db.prepare("UPDATE processing_preset_creation_operations SET operation_id = ? WHERE preset_id = ?").run('f'.repeat(32), id))
      .toThrow(/immutable/);
  });

  it('accepts and ignores a top-level watermarkId, as Save as preset always did', async () => {
    const op = await issue('watermark');
    const first = await send(op.ticket, { ...body('watermark', 'With binding'), watermarkId: 1 });
    expect(first.status, JSON.stringify(first.body)).toBe(201);
    expect(first.body.preset).toMatchObject({ displayName: 'With binding', watermarkId: null });
    expect(first.body.preset.config).not.toHaveProperty('watermarkId');
    // Not part of the intent: the same ticket with another (or no) value replays.
    for (const retry of [{ ...body('watermark', 'With binding'), watermarkId: 2 }, body('watermark', 'With binding')]) {
      const replay = await send(op.ticket, retry).expect(200);
      expect(replay.body).toMatchObject({ preset: { id: first.body.preset.id }, creation: { replayed: true } });
    }
    expect(graph().presets).toHaveLength(1);
  });

  it('settings Core cannot take or the authority cannot bind are refused before admission', async () => {
    const nested = (depth) => { let value = {}; for (let at = 1; at < depth; at += 1) value = { a: value }; return value; };
    const refused = async (config) => {
      const op = await issue('convert');
      const text = typeof config === 'string' ? config : JSON.stringify(config);
      const res = await send(op.ticket, `{"operationType":"convert","displayName":"Odd","config":${text}}`);
      expect(opRow(op.operationId).state).toBe(res.body.creation.disposition === 'input-invalid' ? 'issued' : 'rejected');
      return res.body;
    };
    expect(await refused(nested(65))).toMatchObject({ code: 'CREATION_INPUT_INVALID', errors: { config: 'Preset settings are nested too deeply.' } });
    // Nested as deeply as Core reads, it is the preset rule's to refuse.
    expect(await refused(nested(64))).toMatchObject({ creation: { disposition: 'rejected', outcomeCode: 'PRESET_INVALID' } });
    // Each number is written with 21 digits: over what can be fingerprinted.
    expect(await refused(`{"a":[${Array(15_000).fill('1e20').join(',')}]}`))
      .toMatchObject({ code: 'CREATION_INPUT_INVALID', errors: { config: 'Preset settings are too large.' } });
    expect(graph().presets).toEqual([]);
  });

  it('keeps an unpaired surrogate and every number exactly as submitted', async () => {
    const op = await issue('workflow-prompt');
    const text = '{"operationType":"workflow-prompt","displayName":"Exact","config":{"positive":[{"type":"remove","text":"\\ud800 \\u00e9 \\ud83d\\ude00"}]}}';
    const saved = await send(op.ticket, text).expect(201);
    expect(saved.body.preset.config.positive[0].text).toBe('\ud800 é \ud83d\ude00');
    const watermark = await issue('watermark');
    const config = { ...CONFIGS.watermark, scale: 1e-7, windowAspect: 22935929738152.062 };
    expect((await send(watermark.ticket, body('watermark', 'Numbers', config)).expect(201)).body.preset.config).toMatchObject({ scale: 1e-7, windowAspect: 22935929738152.062 });
    expect(JSON.parse(graph().presets.at(-1).config_json)).toMatchObject({ scale: 1e-7, windowAspect: 22935929738152.062 });
  });

  it('malformed input admits nothing; unkeyed requests are answered 428 and write nothing', async () => {
    // A body naming no (or another) processing type is not this ticket's
    // scope: refused before admission, like any key used out of scope.
    for (const outOfScope of [{}, { ...body(), operationType: 7 }]) {
      const unused = await issue('convert');
      const res = await send(unused.ticket, outOfScope);
      expect(res.status, JSON.stringify(outOfScope)).toBeGreaterThanOrEqual(400);
      expect(res.body.code).toBe('CREATION_KEY_MISMATCH');
      expect(opRow(unused.operationId).state).toBe('issued');
    }
    for (const malformed of [
      { operationType: 'convert', displayName: 'A' },
      { ...body(), scaleMapId: 1 },
      { ...body(), extra: 'x' },
      body('convert', ['A', 'B']),
      body('convert', 'A', []),
      body('convert', 'A', { ...CONFIGS.convert, watermarkPath: 'C:/x.png' }),
      '{"operationType":"convert","displayName":"A","config":{"__proto__":{"x":1}}}',
    ]) {
      const unused = await issue('convert');
      const res = await send(unused.ticket, malformed);
      expect(res.status, JSON.stringify(malformed)).toBe(400);
      expect(res.body.code).toBe('CREATION_INPUT_INVALID');
      expect(opRow(unused.operationId).state).toBe('issued');
    }
    expect(graph().presets).toEqual([]);
    const operationsBefore = db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n;
    for (const unkeyed of [body('convert', 'Plain'), { ...body('watermark', 'Plain'), watermarkId: 1 }, {}]) {
      const res = await agent.post(URL_PATH).set('X-CSRF-Token', csrf).send(unkeyed);
      expect(res.status, JSON.stringify(unkeyed)).toBe(428);
      expect(res.body).toMatchObject({ status: 'error', code: 'CREATION_KEY_REQUIRED', creation: { disposition: 'key-required' } });
    }
    expect(graph()).toEqual({ presets: [], identities: [] });
    expect(db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n).toBe(operationsBefore);
    expect(createdLogs()).toBe(0);
  });
});
