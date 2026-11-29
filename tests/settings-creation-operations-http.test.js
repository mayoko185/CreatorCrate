// ID-07.2b — Settings Tag and Default Asset category creation through the
// shared idempotent creation foundation: real application construction
// (authentication, CSRF, the production adapters registered by createApp),
// the real routes POST /settings/tags and POST /settings/asset-categories
// (URL-encoded, as the scripted forms submit), disposable SQLite databases,
// and the persisted rows, identity rows and receipts inspected directly.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createApp } from '../src/app.js';
import {
  ASSET_CATEGORY_DEFAULT_CREATE_OPERATION as CATEGORY_TYPE,
  ASSET_CATEGORY_DEFAULT_CREATION_SCOPE as CATEGORY_SCOPE,
  TAG_CREATE_OPERATION as TAG_TYPE,
  TAG_CREATION_SCOPE as TAG_SCOPE,
} from '../src/services/settings-creation-operations.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '7'.repeat(64);
const T0 = 1_800_000_000_000;
const TAGS_URL = '/settings/tags';
const CATEGORIES_URL = '/settings/asset-categories';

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

const form = (entries) => new URLSearchParams(entries).toString();

describe('ID-07.2b Settings Tag and Default Asset category creation', () => {
  let tmpDir;
  let db;
  let control;
  let app;
  let agent;
  let csrf;

  const opRow = (operationId) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);
  const tagGraph = () => ({
    tags: db.prepare('SELECT id, display_name, normalized_name FROM tags ORDER BY id').all(),
    identities: db.prepare('SELECT tag_id, operation_id FROM tag_creation_operations ORDER BY tag_id').all(),
  });
  const categoryGraph = () => ({
    categories: db.prepare('SELECT id, display_name, directory_slug, display_order, enabled FROM asset_category_defaults ORDER BY id').all(),
    identities: db.prepare('SELECT category_id, operation_id FROM asset_category_default_creation_operations ORDER BY category_id').all(),
  });
  const tagLogs = () => db.prepare("SELECT event FROM application_logs WHERE event = 'tag.created'").all().length;

  async function issue(operationType, scope) {
    const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope });
    expect(res.status, JSON.stringify(res.body)).toBe(201);
    return res.body.creation;
  }
  const send = (url, ticket, body) => {
    let req = agent.post(url).set('X-CSRF-Token', csrf).set('Accept', 'application/json').type('form');
    if (ticket) req = req.set('Idempotency-Key', ticket);
    return req.send(body);
  };
  const postTag = (ticket, name = 'Fantasy') => send(TAGS_URL, ticket, form([['name', name]]));
  const postCategory = (ticket, entries = [['displayName', 'Sketches'], ['directorySlug', 'sketches'], ['enabled', '0'], ['enabled', '1']]) =>
    send(CATEGORIES_URL, ticket, form(entries));
  const status = (ticket) => agent.get('/creation-operations/status').set('Idempotency-Key', ticket);
  const injectFailure = (name, on) => db.exec(`CREATE TEMP TRIGGER ${name} ${on} BEGIN SELECT RAISE(ABORT, 'ID-07.2b injected failure'); END`);
  const removeFailure = (name) => db.exec(`DROP TRIGGER temp.${name}`);

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id072b-http-'));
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

  it('issues required-key operations for the two global scopes only', async () => {
    expect(await issue(TAG_TYPE, TAG_SCOPE)).toMatchObject({ operationType: TAG_TYPE, scope: TAG_SCOPE, keyEnforcement: 'required' });
    expect(await issue(CATEGORY_TYPE, CATEGORY_SCOPE)).toMatchObject({ operationType: CATEGORY_TYPE, keyEnforcement: 'required' });
    for (const [operationType, scope] of [[TAG_TYPE, 'tag'], [TAG_TYPE, CATEGORY_SCOPE], [CATEGORY_TYPE, TAG_SCOPE], [CATEGORY_TYPE, 'project:1']]) {
      const bad = await agent.post('/creation-operations').set('X-CSRF-Token', csrf).send({ operationType, scope });
      expect(bad.status, `${operationType} ${scope}`).toBe(400);
    }
  });

  describe('Tags', () => {
    it('first creation commits the Tag, its identity and receipt and logs once; a replay writes nothing', async () => {
      const op = await issue(TAG_TYPE, TAG_SCOPE);
      const first = await postTag(op.ticket, '  MiXeD Tag  ');
      expect(first.status, JSON.stringify(first.body)).toBe(201);
      expect(first.body).toMatchObject({
        status: 'ok',
        redirect: '/settings/tags?notice=tag_created',
        created: { id: expect.any(Number), displayName: 'MiXeD Tag' },
        creation: { disposition: 'committed', replayed: false, operationId: op.operationId, result: { state: 'available' } },
      });
      const id = first.body.created.id;
      const created = tagGraph();
      expect(created).toEqual({
        tags: [{ id, display_name: 'MiXeD Tag', normalized_name: 'mixed tag' }],
        identities: [{ tag_id: id, operation_id: op.operationId }],
      });
      const receipt = opRow(op.operationId);
      expect(receipt).toMatchObject({ state: 'committed', operation_type: TAG_TYPE, target_scope: TAG_SCOPE });
      expect(JSON.parse(receipt.result_refs)).toEqual([{ kind: 'tag', id, key: op.operationId }]);
      expect(tagLogs()).toBe(1);

      const replay = await postTag(op.ticket, '  MiXeD Tag  ');
      expect(replay.status).toBe(200);
      expect(replay.headers['idempotency-replayed']).toBe('true');
      expect(replay.body).toMatchObject({ redirect: '/settings/tags?notice=tag_created', created: { id }, creation: { replayed: true } });
      expect(tagGraph()).toEqual(created);
      expect(opRow(op.operationId)).toEqual(receipt);
      expect(tagLogs()).toBe(1);

      const page = await agent.get('/settings/tags').expect(200);
      expect(page.text).toContain('data-creation-operation="settings.tag.create"');
      expect(page.text).toContain('MiXeD Tag');
    });

    it('lost response: status confirms the Tag and the same-ticket retry replays it, not a name conflict', async () => {
      const op = await issue(TAG_TYPE, TAG_SCOPE);
      control.dropNext = (req) => req.path === TAGS_URL;
      await expect(postTag(op.ticket)).rejects.toThrow();
      const created = tagGraph();
      expect(created.tags).toHaveLength(1);
      expect((await status(op.ticket).expect(200)).body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
      const retry = await postTag(op.ticket).expect(200);
      expect(retry.headers['idempotency-replayed']).toBe('true');
      expect(retry.body).toMatchObject({ created: { id: created.tags[0].id }, creation: { disposition: 'committed' } });
      expect(retry.body.errors).toBeUndefined();
      expect(tagGraph()).toEqual(created);
      expect(tagLogs()).toBe(1);
    });

    it('a genuine duplicate name (normalized) is a definitive rejected receipt with the existing field message', async () => {
      const existing = await issue(TAG_TYPE, TAG_SCOPE);
      await postTag(existing.ticket, 'Fantasy').expect(201);
      const before = tagGraph();
      const op = await issue(TAG_TYPE, TAG_SCOPE);
      const conflict = await postTag(op.ticket, ' fantasy ');
      expect(conflict.status).toBe(422);
      expect(conflict.body).toMatchObject({
        code: 'CREATION_REJECTED',
        errors: { name: 'A tag with this name already exists.' },
        creation: { disposition: 'rejected', outcomeCode: 'TAG_NAME_TAKEN' },
      });
      expect(opRow(op.operationId).state).toBe('rejected');
      const again = await postTag(op.ticket, ' fantasy ');
      expect(again.body.creation).toMatchObject({ disposition: 'rejected', replayed: true, outcomeCode: 'TAG_NAME_TAKEN' });
      const blank = await issue(TAG_TYPE, TAG_SCOPE);
      expect((await postTag(blank.ticket, '   ')).body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'TAG_INVALID' });
      expect(tagGraph()).toEqual(before);
    });

    it('a changed payload under the original ticket is refused, creating nothing', async () => {
      const op = await issue(TAG_TYPE, TAG_SCOPE);
      await postTag(op.ticket, 'Sci-Fi').expect(201);
      const created = tagGraph();
      for (const name of ['Other', 'sci-fi', ' Sci-Fi']) {
        const res = await postTag(op.ticket, name);
        expect(res.status, name).toBe(409);
        expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
      }
      expect(tagGraph()).toEqual(created);
    });

    it('Tag, identity and receipt are atomic: any failing write rolls back everything', async () => {
      for (const [name, on] of [
        ['fail_tag', 'BEFORE INSERT ON tags'],
        ['fail_identity', 'BEFORE INSERT ON tag_creation_operations'],
        ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
      ]) {
        const current = tagGraph();
        const op = await issue(TAG_TYPE, TAG_SCOPE);
        injectFailure(name, on);
        const res = await postTag(op.ticket, `Retry ${name}`);
        expect(res.status, name).toBe(500);
        expect(res.body.code).toBe('CREATION_NOT_COMMITTED');
        expect(tagGraph(), name).toEqual(current);
        expect(opRow(op.operationId).state, name).toBe('accepted');
        removeFailure(name);
        const retried = await postTag(op.ticket, `Retry ${name}`).expect(201);
        expect(tagGraph().tags.at(-1)).toMatchObject({ id: retried.body.created.id, display_name: `Retry ${name}` });
      }
      expect(tagGraph().identities).toHaveLength(3);
    });

    it('replay after deletion and name reuse reports the original deleted, never the new Tag', async () => {
      const op = await issue(TAG_TYPE, TAG_SCOPE);
      const id = (await postTag(op.ticket, 'Reused').expect(201)).body.created.id;
      await agent.post(`${TAGS_URL}/${id}/delete`).set('X-CSRF-Token', csrf).type('form').send(form([])).expect(302);
      expect(tagGraph()).toEqual({ tags: [], identities: [] });
      // Same name again under another operation, which may take a new id.
      const reuse = await issue(TAG_TYPE, TAG_SCOPE);
      await postTag(reuse.ticket, 'Reused').expect(201);
      const afterReuse = tagGraph();
      expect(afterReuse.tags).toEqual([{ id: expect.any(Number), display_name: 'Reused', normalized_name: 'reused' }]);
      expect(afterReuse.tags[0].id).not.toBe(id);

      const replay = await postTag(op.ticket, 'Reused').expect(200);
      expect(replay.body).toMatchObject({ creation: { disposition: 'committed', replayed: true, result: { state: 'deleted' } } });
      expect(replay.body.created).toBeUndefined();
      expect(replay.body.errors).toBeUndefined();
      expect((await status(op.ticket).expect(200)).body.creation.result).toMatchObject({ state: 'deleted' });
      expect(tagGraph()).toEqual(afterReuse);

      // A Tag holding the original id without the pairing row is not the result.
      db.prepare('DELETE FROM tags').run();
      db.prepare("INSERT INTO tags (id, display_name, normalized_name) VALUES (?, 'Impostor', 'impostor')").run(id);
      expect((await postTag(op.ticket, 'Reused').expect(200)).body.creation.result).toMatchObject({ state: 'deleted' });
    });

    it('malformed input admits nothing; unkeyed requests are answered 428 and write nothing', async () => {
      for (const body of [form([]), form([['name', 'A'], ['name', 'B']]), form([['name', 'A'], ['extra', 'x']])]) {
        const unused = await issue(TAG_TYPE, TAG_SCOPE);
        const res = await send(TAGS_URL, unused.ticket, body);
        expect(res.status, body).toBe(400);
        expect(res.body.code).toBe('CREATION_INPUT_INVALID');
        expect(opRow(unused.operationId).state).toBe('issued');
      }
      expect(tagGraph().tags).toEqual([]);
      const operationsBefore = db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n;
      for (const accept of ['text/html', 'application/json']) {
        const res = await agent.post(TAGS_URL).set('X-CSRF-Token', csrf).set('Accept', accept).type('form').send(form([['name', 'Plain']]));
        expect(res.status, accept).toBe(428);
        expect(res.body).toMatchObject({ code: 'CREATION_KEY_REQUIRED', creation: { disposition: 'key-required' } });
      }
      expect(tagGraph()).toEqual({ tags: [], identities: [] });
      expect(db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n).toBe(operationsBefore);
      expect(tagLogs()).toBe(0);
    });
  });

  describe('Default Asset categories', () => {
    it('first creation appends the category with its identity and receipt; a replay writes nothing', async () => {
      const before = categoryGraph();
      const op = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
      const first = await postCategory(op.ticket);
      expect(first.status, JSON.stringify(first.body)).toBe(201);
      expect(first.body).toMatchObject({
        redirect: '/settings/asset-categories?notice=category_added',
        created: { id: expect.any(Number), displayName: 'Sketches', directorySlug: 'sketches', enabled: true },
        creation: { disposition: 'committed', replayed: false },
      });
      const id = first.body.created.id;
      const created = categoryGraph();
      const maxOrder = Math.max(-1, ...before.categories.map((c) => c.display_order));
      expect(created.categories).toEqual([...before.categories, {
        id, display_name: 'Sketches', directory_slug: 'sketches', display_order: maxOrder + 1, enabled: 1,
      }]);
      expect(created.identities).toEqual([{ category_id: id, operation_id: op.operationId }]);
      expect(JSON.parse(opRow(op.operationId).result_refs)).toEqual([{ kind: 'asset_category_default', id, key: op.operationId }]);

      const replay = await postCategory(op.ticket).expect(200);
      expect(replay.headers['idempotency-replayed']).toBe('true');
      expect(replay.body.created.id).toBe(id);
      expect(categoryGraph()).toEqual(created);

      const page = await agent.get(CATEGORIES_URL).expect(200);
      expect(page.text).toContain('data-creation-operation="settings.asset-category-default.create"');
    });

    it('lost response: the same-ticket retry replays the category, not a slug conflict', async () => {
      const op = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
      control.dropNext = (req) => req.path === CATEGORIES_URL;
      await expect(postCategory(op.ticket)).rejects.toThrow();
      const created = categoryGraph();
      expect(created.identities).toHaveLength(1);
      expect((await status(op.ticket).expect(200)).body.creation).toMatchObject({ disposition: 'committed', result: { state: 'available' } });
      const retry = await postCategory(op.ticket).expect(200);
      expect(retry.body.created.id).toBe(created.identities[0].category_id);
      expect(retry.body.errors).toBeUndefined();
      expect(categoryGraph()).toEqual(created);
    });

    it('a genuine duplicate slug and invalid values are definitive rejected receipts', async () => {
      const first = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
      await postCategory(first.ticket).expect(201);
      const before = categoryGraph();
      const op = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
      const conflict = await postCategory(op.ticket, [['displayName', 'Other'], ['directorySlug', 'sketches'], ['enabled', '0']]);
      expect(conflict.status).toBe(422);
      expect(conflict.body).toMatchObject({
        errors: { directorySlug: 'A category with this directory slug already exists.' },
        creation: { disposition: 'rejected', outcomeCode: 'CATEGORY_SLUG_TAKEN' },
      });
      const invalid = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
      const bad = await postCategory(invalid.ticket, [['displayName', ''], ['directorySlug', 'Bad Slug!'], ['enabled', '0']]);
      expect(bad.status).toBe(422);
      expect(bad.body.creation).toMatchObject({ disposition: 'rejected', outcomeCode: 'CATEGORY_INVALID' });
      expect(Object.keys(bad.body.errors)).toEqual(expect.arrayContaining(['displayName']));
      expect(categoryGraph()).toEqual(before);
    });

    it('a changed payload (including the enabled state) is refused; equivalent switch encodings match', async () => {
      const op = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
      await postCategory(op.ticket).expect(201);
      const created = categoryGraph();
      // Hidden 0 + checked 1 and a lone 1 are the same enabled intent.
      expect((await postCategory(op.ticket, [['displayName', 'Sketches'], ['directorySlug', 'sketches'], ['enabled', '1']])).status).toBe(200);
      for (const entries of [
        [['displayName', 'Sketches'], ['directorySlug', 'sketches'], ['enabled', '0']],
        [['displayName', 'Sketches '], ['directorySlug', 'sketches'], ['enabled', '1']],
        [['displayName', 'Sketches'], ['directorySlug', 'sketch'], ['enabled', '1']],
      ]) {
        const res = await postCategory(op.ticket, entries);
        expect(res.status, JSON.stringify(entries)).toBe(409);
        expect(res.body.code).toBe('CREATION_PAYLOAD_MISMATCH');
      }
      expect(categoryGraph()).toEqual(created);
    });

    it('category, identity and receipt are atomic: any failing write rolls back everything', async () => {
      let n = 0;
      for (const [name, on] of [
        ['fail_category', 'BEFORE INSERT ON asset_category_defaults'],
        ['fail_identity', 'BEFORE INSERT ON asset_category_default_creation_operations'],
        ['fail_receipt', "BEFORE UPDATE OF state ON creation_operations WHEN NEW.state = 'committed'"],
      ]) {
        n += 1;
        const current = categoryGraph();
        const op = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
        const entries = [['displayName', `Retry ${n}`], ['directorySlug', `retry-${n}`], ['enabled', '0']];
        injectFailure(name, on);
        const res = await postCategory(op.ticket, entries);
        expect(res.status, name).toBe(500);
        expect(res.body.code).toBe('CREATION_NOT_COMMITTED');
        expect(categoryGraph(), name).toEqual(current);
        expect(opRow(op.operationId).state, name).toBe('accepted');
        removeFailure(name);
        const retried = await postCategory(op.ticket, entries).expect(201);
        expect(retried.body.created).toMatchObject({ directorySlug: `retry-${n}`, enabled: false });
      }
      expect(categoryGraph().identities).toHaveLength(3);
    });

    it('replay after deletion and slug reuse reports the original deleted, never the new category', async () => {
      const op = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
      const id = (await postCategory(op.ticket).expect(201)).body.created.id;
      const deleted = await agent.post(`${CATEGORIES_URL}/${id}/delete`).set('X-CSRF-Token', csrf)
        .set('Accept', 'application/json').type('form').send(form([]));
      expect(deleted.status, JSON.stringify(deleted.body)).toBe(200);
      expect(categoryGraph().identities).toEqual([]);
      const reuse = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
      const replacement = (await postCategory(reuse.ticket).expect(201)).body.created.id;
      expect(replacement).not.toBe(id);
      const afterReuse = categoryGraph();

      const replay = await postCategory(op.ticket).expect(200);
      expect(replay.body).toMatchObject({ creation: { disposition: 'committed', replayed: true, result: { state: 'deleted' } } });
      expect(replay.body.created).toBeUndefined();
      expect(replay.body.errors).toBeUndefined();
      expect(categoryGraph()).toEqual(afterReuse);
    });

    it('malformed input admits nothing; unkeyed requests are answered 428 and write nothing', async () => {
      const before = categoryGraph();
      for (const entries of [
        [['displayName', 'A']],
        [['displayName', 'A'], ['displayName', 'B'], ['directorySlug', 'a']],
        [['displayName', 'A'], ['directorySlug', 'a'], ['enabled', 'maybe']],
        [['displayName', 'A'], ['directorySlug', 'a'], ['projectId', '1']],
      ]) {
        const unused = await issue(CATEGORY_TYPE, CATEGORY_SCOPE);
        const res = await postCategory(unused.ticket, entries);
        expect(res.status, JSON.stringify(entries)).toBe(400);
        expect(res.body.code).toBe('CREATION_INPUT_INVALID');
        expect(opRow(unused.operationId).state).toBe('issued');
      }
      expect(categoryGraph()).toEqual(before);
      const operationsBefore = db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n;
      const unkeyed = await agent.post(CATEGORIES_URL).set('X-CSRF-Token', csrf).type('form')
        .send(form([['displayName', 'Plain'], ['directorySlug', 'plain'], ['enabled', '0'], ['enabled', '1']]));
      expect(unkeyed.status).toBe(428);
      expect(unkeyed.body).toMatchObject({ code: 'CREATION_KEY_REQUIRED', creation: { disposition: 'key-required' } });
      expect(categoryGraph()).toEqual(before);
      expect(db.prepare('SELECT COUNT(*) AS n FROM creation_operations').get().n).toBe(operationsBefore);
    });
  });
});
