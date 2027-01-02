// Thumbnails and previews through the application's routes, their index kept by
// CreatorCrate Core itself: the client app.js composes, over a running worker.
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import request from 'supertest';
import sharp from 'sharp';
import { closeDatabase, databaseGeneration } from '../src/db.js';
import { createConnectedRecovery } from '../src/native/connected-recovery.js';
import { createScanClient } from '../src/native/scan-client.js';
import { createProjectClient } from '../src/native/project-client.js';
import { bundledWorkerPath, startNativeWorker } from '../src/native/worker-supervisor.js';
import { createApp } from './helpers/app.js';
import { AUTH_CONFIG, authenticate } from './helpers/auth.js';
import { openTestDatabase } from './helpers/database.js';
import { createAssetActionClient } from '../src/native/asset-action-client.js';
import { createCatalogueChanges } from '../src/native/catalogue-changes.js';
import { lifecycleRecords } from './helpers/generated-image-publications.js';
import { rebuildRecords } from './helpers/rebuild-queue.js';

const supported = process.platform === 'linux' && bundledWorkerPath() !== null;

describe.runIf(supported)('generated images over a running Core', () => {
  let root;
  let db;
  let worker;
  let app;
  let agent;
  let csrfToken;
  let project;
  let assets;

  const url = (name, kind = 'thumbnail') => `/projects/${project.id}/assets/${assets[name]}/${kind}`;
  const published = () => db.prepare('SELECT asset_id FROM generated_image_publications ORDER BY asset_id').pluck().all();
  const intents = () => db.prepare('SELECT COUNT(*) FROM generated_image_publication_intents').pluck().get();

  // The application over the worker and the database as it is now: its own
  // client of the index, and Settings changed through the same worker.
  async function serve() {
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot: path.join(root, 'projects'), previewRoot: path.join(root, 'previews') }, {
      authConfig: AUTH_CONFIG,
      appDataRoot: path.join(root, 'app'),
      nativeRecoveryComposition: createConnectedRecovery({ connection: worker, db }),
      catalogueChanges: createCatalogueChanges({ connection: worker, pollMs: 3 }),
      generatedImagePublications: undefined,
    });
    ({ agent, csrfToken } = await authenticate(app));
    await app.locals.generatedImagePublicationLifecycle.waitForIdle();
  }

  async function retire() {
    const services = [app?.locals.generatedImagePublicationLifecycle, app?.locals.generatedImageRebuildService].filter(Boolean);
    for (const service of services) service.stop();
    await Promise.all(services.map((service) => service.waitForIdle()));
  }

  const status = async () => (await agent.get('/settings/defaults/generated-images/rebuild-status').expect(200)).body;
  // The status page's own polling, until the run `is` what is waited for.
  async function polled(is) {
    for (let tries = 0; tries < 400; tries += 1) {
      const told = await status();
      if (is(told)) return told;
      await new Promise((resolve) => { setTimeout(resolve, 25); });
    }
    throw new Error(`The rebuild did not get there: ${JSON.stringify(await status())}`);
  }

  beforeEach(async () => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-generated-images-core-'));
    const projectsRoot = path.join(root, 'projects');
    for (const name of ['app', 'projects', 'previews']) fs.mkdirSync(path.join(root, name));
    const file = path.join(root, 'app', 'creatorcrate.db');
    db = openTestDatabase(file);
    // No older cache to import, so nothing is made in the background.
    const lifecycle = lifecycleRecords(db);
    lifecycle.initialize();
    lifecycle.complete();
    worker = await startNativeWorker({
      executable: bundledWorkerPath(), production: { database: { path: file, generation: databaseGeneration(db) }, projectsRoot },
    });
    project = await createProjectClient({ connection: worker })
      .create({ title: 'Images', status: 'tbd', priority: 'normal' });
    const directory = path.join(projectsRoot, db.prepare('SELECT project_dir FROM projects WHERE id = ?').pluck().get(project.id));
    for (let n = 0; n < 8; n += 1) {
      fs.writeFileSync(path.join(directory, `image-${n}.png`), await sharp({
        create: { width: 64, height: 48, channels: 3, background: { r: 20 * n, g: 90, b: 160 } },
      }).png().toBuffer());
    }
    await createScanClient({ connection: worker, pollMs: 3 }).scan(project.id);
    assets = Object.fromEntries(db.prepare('SELECT relative_path, id FROM assets WHERE project_id = ?').raw().all(project.id));
    await serve();
  });

  afterEach(async () => {
    await retire();
    await worker?.close();
    if (db) closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  });

  function protect(relativePath) {
    db.prepare(`INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir, phase, created_at, updated_at)
      VALUES (?, ?, 'Fixture', ?, 'projects', 'd', 'executing', 1, 1)`).run('1'.repeat(32), databaseGeneration(db), project.id);
    db.prepare(`INSERT INTO native_operation_items (operation_id, ordinal, effect, path, state, pending) VALUES (?, 0, 'publish', ?, 'planned', 1)`)
      .run('1'.repeat(32), relativePath);
    return () => db.prepare("UPDATE native_operations SET phase = 'settled', outcome = 'resolved' WHERE operation_id = ?").run('1'.repeat(32));
  }

  it('are made for a signed-in reader without any evidence of a state change, and for no one else', async () => {
    const anonymous = await request(app).get(url('image-0.png'));
    expect(anonymous.status).not.toBe(200);
    expect(published()).toEqual([]);

    const thumbnail = await agent.get(url('image-0.png')).buffer(true).expect(200);
    expect(thumbnail.headers['content-type']).toBe('image/webp');
    expect(thumbnail.request.header['x-csrf-token']).toBeUndefined();
    expect(published()).toEqual([assets['image-0.png']]);
    expect(intents()).toBe(0);
    const revision = db.prepare('SELECT directory_name FROM generated_image_publications').pluck().get();
    await agent.get(url('image-0.png', 'preview')).expect(200);
    await agent.get(url('image-0.png')).expect(200);
    expect(db.prepare('SELECT directory_name FROM generated_image_publications').pluck().get()).toBe(revision);
  });

  it('are made for every other asset while one is renamed and another is held, which alone is refused', async () => {
    const held = assets['image-7.png'];
    const release = protect('IMAGE-7.PNG');
    const actions = createAssetActionClient({
      connection: worker, pollMs: 3, changes: createCatalogueChanges({ connection: worker, pollMs: 3 }),
    });
    const names = [1, 2, 3, 4, 5].map((n) => `image-${n}.png`);
    const [refused, renamed, ...made] = await Promise.all([
      agent.get(url('image-7.png')),
      actions.renameAsset(project.id, assets['image-6.png'], 'renamed-6'),
      ...names.map((name) => agent.get(url(name))),
    ]);
    expect(made.map((response) => response.status)).toEqual(names.map(() => 200));
    expect(renamed).toBeTruthy();
    expect(refused.status).toBe(503);
    expect(published()).toEqual(names.map((name) => assets[name]));
    expect(intents()).toBe(0);

    release();
    await agent.get(url('image-7.png')).expect(200);
    expect(published()).toContain(held);
  });

  it('are neither read nor made in a database that is another one by now', async () => {
    await agent.get(url('image-0.png')).expect(200);
    db.prepare("UPDATE app_meta SET value = ? WHERE key = 'creation_operation_generation'").run('0'.repeat(32));
    expect((await agent.get(url('image-1.png'))).status).toBe(503);
    expect(published()).toEqual([assets['image-0.png']]);
  });

  it('are made again for a changed policy and for a user who asks, as the status page tells', async () => {
    expect(await status()).toEqual({ version: 1, phase: 'idle' });
    await agent.post('/settings/defaults').type('form').send({ imagesPreviewWebpQuality: '70' }).expect(403);
    expect(rebuildRecords(db).get()).toBeNull();

    await agent.post('/settings/defaults').type('form').send({ imagesPreviewWebpQuality: '70', _csrf: csrfToken }).expect(302);
    const automatic = await polled(({ phase }) => phase === 'completed');
    expect(automatic).toMatchObject({ mode: 'automatic', succeeded: 8, failed: 0, total: 8, targetPolicy: { preview: { webpQuality: 70 } } });
    expect(published()).toHaveLength(8);
    const before = db.prepare('SELECT directory_name FROM generated_image_publications ORDER BY asset_id').pluck().all();

    await agent.post('/settings/defaults/generated-images/rebuild').type('form').send({}).expect(403);
    expect((await status()).runId).toBe(automatic.runId);
    await agent.post('/settings/defaults/generated-images/rebuild').type('form').send({ _csrf: csrfToken }).expect(302);
    const manual = await polled(({ runId, phase }) => runId !== automatic.runId && phase === 'completed');
    expect(manual).toMatchObject({ mode: 'manual', succeeded: 8, cursor: Math.max(...Object.values(assets)) });
    const after = db.prepare('SELECT directory_name FROM generated_image_publications ORDER BY asset_id').pluck().all();
    expect(after.filter((name) => before.includes(name))).toEqual([]);
    expect(intents()).toBe(0);
    expect((await request(app).get('/settings/defaults/generated-images/rebuild-status')).status).not.toBe(200);
  });

  it('follow the policy saved last while an earlier one is still being followed', async () => {
    const save = (quality) => agent.post('/settings/defaults').type('form').send({ imagesPreviewWebpQuality: String(quality), _csrf: csrfToken }).expect(302);
    for (const quality of [70, 60, 50]) await save(quality);
    const told = await polled(({ phase, targetPolicy }) => phase === 'completed' && targetPolicy.preview.webpQuality === 50);
    expect(told).toMatchObject({ failed: 0, cursor: Math.max(...Object.values(assets)) });
    const qualities = db.prepare('SELECT COUNT(DISTINCT policy_fingerprint) FROM generated_image_publications').pluck().get();
    expect([published().length, qualities]).toEqual([8, 1]);
  });
});
