// Watermark as CreatorCrate Core carries it out, through the application's real
// routes, its native processing client, the real worker and the real codec
// adapter, composed here alone: no deployment supplies `createProcessing`.
// What it makes is what the outgoing Watermark makes of the same files, its
// sources go only once all of it is registered, and it, Archive and the
// project's other work keep out of each other's way only where they concern the
// same files, whichever is first.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import { createHash } from 'node:crypto';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import request from 'supertest';
import sharp from 'sharp';
import yauzl from 'yauzl';
import { createApp } from './helpers/app.js';
import { openTestDatabase } from './helpers/database.js';
import { closeDatabase, databaseGeneration } from '../src/db.js';
import { UNCATEGORIZED, createAssetActionClient } from '../src/native/asset-action-client.js';
import { createCatalogueChanges } from '../src/native/catalogue-changes.js';
import { createCategoryDirectoryClient } from '../src/native/category-directory-client.js';
import { createConnectedRecovery } from '../src/native/connected-recovery.js';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { createProjectClient } from '../src/native/project-client.js';
import { createScanClient } from '../src/native/scan-client.js';
import { CODEC_ADAPTER, bundledWorkerPath, startNativeWorker } from '../src/native/worker-supervisor.js';
import { createWatermarkScanClient } from '../src/native/watermark-scan-client.js';
import {
  WATERMARK_WINDOW_SCALE_MAP, deriveWatermarkOutputPlan, normalizeWatermarkOptions, prepareWatermark, renderWatermarkedImage,
} from '../src/services/watermark-engine.js';

const POLL_MS = 5;
const WAIT = { timeout: 55_000, interval: 10 };
const REMOVING = 'Watermark and delete sources';

describe('Watermark in Core through the application', () => {
  let tmpDir;
  let projectsRoot;
  let file;
  let db;
  let worker;
  let app;
  let channel;
  let clients;
  let recovery;
  // What happens between a plan and its delivery.
  let afterPlan = null;
  let project;
  let root;
  let hold;
  let codecLog;
  let warnings;
  let failures;
  let watermarkId;
  let logo;

  const rows = (sql, ...args) => db.prepare(sql).all(...args);
  const assetIds = () => Object.fromEntries(
    rows('SELECT id, relative_path FROM assets WHERE project_id = ? AND is_present = 1', project.id).map((asset) => [asset.relative_path, asset.id]),
  );
  const exists = (name) => fs.existsSync(path.join(root, name));
  const read = (name) => fs.readFileSync(path.join(root, name));
  const sha256 = (name) => createHash('sha256').update(read(name)).digest('hex');
  const write = (name, bytes) => {
    fs.mkdirSync(path.dirname(path.join(root, name)), { recursive: true });
    fs.writeFileSync(path.join(root, name), bytes);
  };
  const image = (color, width = 60, height = 40, format = 'png') => sharp({ create: { width, height, channels: 3, background: color } })
    .composite([{ input: Buffer.from(`<svg width="${width}" height="${height}"><circle cx="${width / 3}" cy="${height / 2}" r="${height / 4}" fill="#fff8"/></svg>`) }])
    .toFormat(format).toBuffer();
  const codecRuns = () => (fs.existsSync(codecLog) ? fs.readFileSync(codecLog, 'utf8').trim().split('\n') : []);
  const categoryOf = (slug) => rows('SELECT * FROM project_asset_categories WHERE project_id = ? AND directory_slug = ?', project.id, slug)[0];
  const files = () => Object.fromEntries(fs.readdirSync(root, { recursive: true, withFileTypes: true }).filter((entry) => entry.isFile())
    .map((entry) => path.relative(root, path.join(entry.parentPath, entry.name)).split(path.sep).join('/')).sort().map((name) => [name, sha256(name)]));

  // Every codec run waits at its start while `hold` exists.
  const holdCodec = () => fs.writeFileSync(hold, '');
  const releaseCodec = () => fs.rmSync(hold, { force: true });

  async function start() {
    const generation = databaseGeneration(db);
    const adapter = path.join(tmpDir, 'adapter.mjs');
    fs.writeFileSync(adapter, `
      import fs from 'node:fs';
      fs.appendFileSync(${JSON.stringify(codecLog)}, Date.now() + ' ' + process.argv[2] + ' ' + process.pid + '\\n');
      while (fs.existsSync(${JSON.stringify(hold)})) await new Promise((resolve) => setTimeout(resolve, 5));
      await import(${JSON.stringify(pathToFileURL(CODEC_ADAPTER).href)});
    `);
    worker = await startNativeWorker({
      executable: bundledWorkerPath(),
      // This process holds its own timers up while it serves many requests at
      // once, which must not be taken for a worker that does not answer.
      requestTimeoutMs: 60_000,
      production: { database: { path: file, generation }, projectsRoot, codec: { node: process.execPath, adapter } },
    });
    channel = nativeJobChannel(worker);
    // The application's own composition, of which only what it tells is kept.
    const connected = createConnectedRecovery({ connection: worker, db });
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot, previewRoot: path.join(tmpDir, 'preview') }, {
      appDataRoot: path.join(tmpDir, 'app'),
      nativeConnection: worker,
      nativeRecoveryComposition: {
        ...connected,
        createRecovery: (collaborators) => {
          recovery = connected.createRecovery(collaborators);
          return recovery;
        },
        createProcessing: (collaborators) => {
          const client = connected.createProcessing({
            ...collaborators, applicationLogger: { info() {}, warn: (entry) => warnings.push(entry), error: (entry) => failures.push(entry) },
          });
          return {
            ...client,
            submit: (job) => client.submit({
              ...job, plan: async (context) => { const planned = await job.plan(context); await afterPlan?.(); return planned; },
            }),
          };
        },
      },
    });
    const shared = { connection: worker, pollMs: POLL_MS };
    const changes = createCatalogueChanges({ connection: worker, pollMs: POLL_MS });
    clients = {
      projects: createProjectClient(shared),
      assets: createAssetActionClient({ ...shared, changes }),
      directories: createCategoryDirectoryClient(shared),
      scans: createScanClient({ connection: worker, pollMs: POLL_MS }),
    };
  }

  const scan = () => clients.scans.scan(project.id);
  const post = (operation, names, options) => {
    const ids = assetIds();
    return request(app).post(`/projects/${project.id}/assets/processing/${operation}`)
      .send({ scope: { type: 'selected', assetIds: names.map((name) => ids[name]) }, options });
  };
  async function submit(operation, names, options) {
    const response = await post(`${operation}/apply`, names, options);
    expect(response.body, JSON.stringify(response.body)).toMatchObject({ ok: true, operation });
    return response.body.jobId;
  }
  const options = (rest = {}) => ({
    mode: 'custom', watermarkId, outputCategorySlug: 'wm', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null,
    deleteSource: false, ...rest,
  });
  const apply = (names, rest) => submit('watermark', names, options(rest));
  const archive = (names, setName) => submit('archive', names, { archives: [{ archiveFormat: 'zip', imageFormat: 'jpeg', quality: 80, setName }] });
  async function status(id) {
    const { status: code, body } = await request(app).get(`/processing/jobs/${id}`);
    expect(code, JSON.stringify(body)).toBe(200);
    return body.job;
  }
  async function ended(id) {
    let job;
    await vi.waitFor(async () => {
      job = await status(id);
      expect(['succeeded', 'failed', 'cancelled']).toContain(job.state);
    }, WAIT);
    return job;
  }
  async function section(id, name) {
    const items = [];
    let next = {};
    while (next) {
      const { text } = await request(app).get(`/processing/jobs/${id}/report`).query({ section: name, ...next }).buffer(true).expect(200);
      const { report } = JSON.parse(text);
      items.push(...report.items);
      next = report.next;
    }
    return items;
  }
  const succeeded = async (id) => {
    const job = await ended(id);
    expect(job, JSON.stringify([job, failures])).toMatchObject({ state: 'succeeded', result: null, report: { state: 'published', summary: { registered: true } } });
    return job;
  };
  const staged = async (before = 0) => vi.waitFor(() => expect(codecRuns().length).toBeGreaterThan(before), WAIT);
  const publish = (name) => {
    const release = db.prepare("INSERT INTO releases (project_id, title, published_date) VALUES (?, 'Out', '2026-01-01')").run(project.id).lastInsertRowid;
    db.prepare('INSERT INTO release_assets (release_id, asset_id) VALUES (?, ?)').run(release, assetIds()[name]);
    return release;
  };

  // Nothing of a run is left anywhere but where it was asked for.
  function nothingLeft() {
    const names = fs.readdirSync(projectsRoot, { recursive: true }).map(String);
    expect(names.filter((name) => /\.creatorcrate-(watermark|archive)-staging/.test(name))).toEqual([]);
    expect(names.filter((name) => /\.creatorcrate-native[\\/]op-/.test(name))).toEqual([]);
    expect(fs.readdirSync(root, { recursive: true }).map(String).filter((name) => name.includes('.creatorcrate-native'))).toEqual([]);
    expect(rows("SELECT phase FROM native_operations WHERE phase <> 'settled'")).toEqual([]);
  }
  async function nothingHeld() {
    expect(warnings.filter(({ event }) => event !== 'processing.job.cancel_rejected')).toEqual([]);
    await vi.waitFor(() => expect(channel.communication()).toMatchObject({ owned: 0, retained: 0, consumers: 0, reservations: 0 }), WAIT);
    const engine = await channel.request('engine_query', {}, (reply) => reply);
    expect(engine).toMatchObject({ queued: 0, running: 0, codec_active: 0 });
  }

  // What the outgoing Watermark renders of `name` at each destination.
  async function rendered(name, rawOptions, scaleMap = WATERMARK_WINDOW_SCALE_MAP) {
    const normalized = normalizeWatermarkOptions(rawOptions, { scaleMap });
    const watermarkInput = await prepareWatermark(logo, sharp, normalized.trimWatermark);
    const render = async ({ maxDimension, outputFormat }, over = {}) => (await renderWatermarkedImage({
      baseInput: read(name), watermarkInput, options: { ...normalized, maxDimension, ...over }, outputFormat,
    })).buffer;
    return { normalized, render, outputs: deriveWatermarkOutputPlan(name, normalized).outputs };
  }
  const pixels = async (bytes) => {
    const { data, info } = await sharp(bytes).raw().toBuffer({ resolveWithObject: true });
    return { width: info.width, height: info.height, channels: info.channels, sha256: createHash('sha256').update(data).digest('hex') };
  };
  const members = (name) => new Promise((resolve, reject) => {
    const found = {};
    yauzl.fromBuffer(read(name), { lazyEntries: true }, (err, zip) => {
      if (err) return reject(err);
      zip.on('entry', (entry) => zip.openReadStream(entry, async (error, stream) => {
        if (error) return reject(error);
        found[entry.fileName] = Buffer.concat(await stream.toArray());
        return zip.readEntry();
      })).on('end', () => resolve(found)).on('error', reject);
      return zip.readEntry();
    });
  });

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-watermark-connected-'));
    projectsRoot = path.join(tmpDir, 'projects');
    for (const name of ['app', 'projects', 'preview']) fs.mkdirSync(path.join(tmpDir, name));
    hold = path.join(tmpDir, 'hold');
    codecLog = path.join(tmpDir, 'codec.log');
    warnings = [];
    failures = [];
    file = path.join(tmpDir, 'app', 'creatorcrate.db');
    db = openTestDatabase(file);
    await start();
    project = await clients.projects.create({ title: 'Watermark', status: 'tbd', priority: 'normal' });
    root = path.join(projectsRoot, rows('SELECT project_dir FROM projects WHERE id = ?', project.id)[0].project_dir);
    logo = path.join(projectsRoot, 'watermarks', 'ロゴ', 'знак.png');
    fs.mkdirSync(path.dirname(logo), { recursive: true });
    fs.writeFileSync(logo, await sharp({ create: { width: 30, height: 12, channels: 4, background: { r: 10, g: 20, b: 200, alpha: 0.7 } } })
      .extend({ top: 4, bottom: 4, left: 4, right: 4, background: { r: 0, g: 0, b: 0, alpha: 0 } }).png().toBuffer());
    await createWatermarkScanClient({ connection: worker, pollMs: POLL_MS }).scan();
    watermarkId = rows('SELECT id FROM watermarks')[0].id;
    await clients.directories.add(rows('SELECT * FROM projects WHERE id = ?', project.id)[0], { displayName: 'Watermarked', slug: 'wm' });
    write('final/ページ 01.png', await image('#c94f4f'));
    write('final/Страница 02.jpg', await image('#3f7fbf', 90, 50, 'jpeg'));
    for (const name of ['spare-a', 'spare-b', 'spare-c', 'spare-d']) write(`final/${name}.png`, await image('#5f9e4f', 16, 12));
    await scan();
  });

  afterEach(async () => {
    afterPlan = null;
    releaseCodec();
    await worker?.close();
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const PAGES = ['final/ページ 01.png', 'final/Страница 02.jpg'];
  const ARCHIVES = { makeArchives: true, setName: '書庫', makeCbz: true };

  describe('what it makes', () => {
    it.each([
      ['patreon', { mode: 'patreon', primaryFormat: 'png', secondaryFormat: 'webp', quality: 91, position: 'tr', opacity: 0.5 }],
      ['social', { mode: 'social', primaryFormat: null, resizedFormat: 'jpg', maxDimension: 48, deleteSource: false, watermarkBeforeResize: true }],
      ['custom', {
        mode: 'custom', primaryFormat: 'webp', webpLossless: true, resizedFormat: 'png', maxDimension: 33, unresizedSuffix: '_完', resizedSuffix: '_小',
        fixedWatermarkWidthPx: 17, marginPx: 3, nudgeX: 2, containment: 'shrink', position: 'c',
      }],
    ])('is what the outgoing Watermark makes, in the mode %s', async (_mode, rest) => {
      const raw = options(rest);
      const before = files();
      const job = await succeeded(await apply(PAGES, rest));
      const expected = {};
      for (const name of PAGES) {
        const { render, outputs } = await rendered(name, raw);
        for (const output of outputs) expected[output.outputRelativePath] = await render(output);
      }
      expect(job.report.summary).toMatchObject({ operation: 'watermark_create', outputs: Object.keys(expected).length, sources: 2, members: 0 });
      for (const [name, bytes] of Object.entries(expected)) {
        expect(sha256(name), name).toBe(createHash('sha256').update(bytes).digest('hex'));
        expect(await pixels(read(name))).toEqual(await pixels(bytes));
      }
      // Each has the row the outgoing Watermark gives it, and a scan finds nothing to correct.
      const ids = assetIds();
      for (const name of Object.keys(expected)) {
        expect(rows(`SELECT generated_by, generated_mode, generated_watermark_id, generated_output_sha256, size_bytes, category_id
          FROM assets WHERE id = ?`, ids[name])[0]).toEqual({
          generated_by: 'watermark', generated_mode: raw.mode, generated_watermark_id: watermarkId,
          generated_output_sha256: sha256(name), size_bytes: read(name).length, category_id: categoryOf('wm').id,
        });
      }
      expect(await scan()).toMatchObject({ added: 0, removed: 0, updated: 0 });
      expect(files()).toMatchObject(before);
      nothingLeft();
      await nothingHeld();
    });

    it('scales by the managed map, and holds every page of its archives as the outgoing Watermark does', async () => {
      const scaleMap = { '60x40': 0.9, '90x50': 0.15, default: 0.4 };
      const rest = {
        primaryFormat: 'png', resizedFormat: 'webp', maxDimension: 40, quality: 97, webpLossless: true,
        ...ARCHIVES, archiveIncludeResized: true, zipJpgQuality: 72, zipWebpQuality: 64, cbzJpgQuality: 55,
      };
      const raw = options(rest);
      db.prepare('UPDATE watermark_scale_maps SET definition_json = ? WHERE system_key IS NOT NULL').run(JSON.stringify(scaleMap));
      const plan = await post('watermark/plan', PAGES, raw).expect(200);
      expect(plan.body.plan.operationBlockers).toEqual([]);
      expect(plan.body.plan.archives.map((entry) => entry.status)).toEqual(['ready', 'ready', 'ready']);
      const id = await apply(PAGES, rest);
      const job = await succeeded(id);
      expect(job.report.summary).toMatchObject({ outputs: 7, sources: 2, counts: { published: 7 } });
      const slug = rows('SELECT slug FROM projects WHERE id = ?', project.id)[0].slug;
      expect(slug).toBeTruthy();
      const sizes = [['_wm', null], ['_lq_wm', 40]];
      for (const [name, extension, quality, held] of [
        ['書庫_jpg_q72.zip', 'jpg', 72, sizes], ['書庫_webp_q64.zip', 'webp', 64, sizes], ['書庫_jpg_q55.cbz', 'jpg', 55, sizes.slice(0, 1)],
      ]) {
        const found = await members(name);
        const wanted = {};
        for (const page of PAGES) {
          const { render } = await rendered(page, raw, scaleMap);
          for (const [suffix, maxDimension] of held) {
            wanted[`${page.replace(/\.[a-z]+$/, '')}${suffix}.${extension}`] = await render(
              { maxDimension, outputFormat: extension === 'jpg' ? 'jpeg' : 'webp' }, { quality, webpLossless: false },
            );
          }
        }
        expect(Object.keys(found), name).toEqual(Object.keys(wanted));
        for (const [member, bytes] of Object.entries(wanted)) expect(found[member].equals(bytes), `${name}: ${member}`).toBe(true);
        expect(rows('SELECT kind, generated_by, generated_mode, generated_watermark_id, sha256 FROM generated_artifacts WHERE relative_path = ?', name))
          .toEqual([{ kind: expect.stringMatching(/^watermark-/), generated_by: 'watermark', generated_mode: 'custom', generated_watermark_id: watermarkId, sha256: sha256(name) }]);
      }
      // All of it in one operation and one registration.
      expect(rows('SELECT label, outcome FROM native_operations')).toEqual(expect.arrayContaining([{ label: 'Watermark', outcome: 'resolved' }]));
      expect(rows(`SELECT count(*) AS n FROM native_registration_receipts JOIN native_operations USING (operation_id) WHERE label = 'Watermark'`)).toEqual([{ n: 1 }]);
      expect((await section(id, 'artifacts')).map(({ path: name, sha256: hash }) => [name, hash]))
        .toEqual(expect.arrayContaining([['書庫_jpg_q72.zip', sha256('書庫_jpg_q72.zip')]]));
      nothingLeft();
      await nothingHeld();
    });

    it('replaces what it made before, and nothing edited since or made by another', async () => {
      const rest = { secondaryFormat: 'webp', ...ARCHIVES };
      await succeeded(await apply(PAGES, rest));
      const first = files();
      // The archives are there, and replacing them was not asked for: nothing is touched.
      await post('watermark/apply', PAGES, options(rest)).expect(409);
      expect(files()).toEqual(first);
      const job = await succeeded(await apply(PAGES, { ...rest, quality: 40, replaceExistingArchives: true, zipJpgQuality: 80, cbzJpgQuality: 85 }));
      expect(job.report.summary.counts).toMatchObject({ replaced: 7, published: 0 });
      expect(rows('SELECT count(*) AS n FROM generated_artifacts')).toEqual([{ n: 3 }]);

      // Edited between its plan and its capture: kept, and the others replaced.
      const runs = codecRuns().length;
      holdCodec();
      const edited = await apply(PAGES, { ...rest, replaceExistingArchives: true });
      await staged(runs);
      write('wm/ページ 01_wm.png', 'somebody\'s own 編集済み');
      releaseCodec();
      const partly = await ended(edited);
      expect(partly).toMatchObject({ state: 'failed', report: { summary: { counts: { replaced: 6, not_published: 1 }, registered: true } } });
      expect(read('wm/ページ 01_wm.png').toString()).toBe('somebody\'s own 編集済み');
      nothingLeft();
      await nothingHeld();
    });

    it('registers what a Watermark deleted meanwhile made without it, or makes nothing under it', async () => {
      holdCodec();
      const refused = await apply(PAGES, {});
      await staged();
      db.prepare('DELETE FROM watermarks WHERE id = ?').run(watermarkId);
      db.prepare(`INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height) VALUES (?, 'another', 'wm-another.png', ?, 1, 1)`)
        .run(watermarkId, 'e'.repeat(64));
      releaseCodec();
      const job = await ended(refused);
      expect(job).toMatchObject({ state: 'failed', report: { summary: { counts: { published: 0, not_published: 2 } } } });
      expect((await section(refused, 'artifacts')).map(({ reason }) => reason)).toEqual(['not_admitted', 'not_admitted']);
      expect(rows("SELECT count(*) AS n FROM assets WHERE generated_by = 'watermark'")).toEqual([{ n: 0 }]);
      nothingLeft();
      await nothingHeld();
    });
  });

  describe('deleting its sources', () => {
    it('deletes them with their rows once everything is registered, but for one of which an output was skipped', async () => {
      write('wm/Страница 02_wm.webp', 'not CreatorCrate output');
      const ids = assetIds();
      const rest = { deleteSource: true, overwrite: false, secondaryFormat: 'webp', ...ARCHIVES };
      const plan = await post('watermark/plan', PAGES, options(rest)).expect(200);
      expect(plan.body.plan.operationBlockers).toEqual([]);
      expect(plan.body.plan.items.map((item) => item.sourceAction.type)).toEqual(['delete', 'keep']);
      const job = await succeeded(await apply(PAGES, rest));
      expect(job.report.summary.counts).toMatchObject({ published: 6 });
      expect(read('wm/Страница 02_wm.webp').toString()).toBe('not CreatorCrate output');
      expect(PAGES.map(exists)).toEqual([false, true]);
      expect(rows('SELECT id FROM assets WHERE id IN (?, ?)', ids[PAGES[0]], ids[PAGES[1]])).toEqual([{ id: ids[PAGES[1]] }]);
      expect(Object.keys(await members('書庫_jpg_q80.zip'))).toEqual(['final/ページ 01_wm.jpg', 'final/Страница 02_wm.jpg']);
      expect(rows('SELECT label, outcome FROM native_operations WHERE label = ?', REMOVING)).toEqual([{ label: REMOVING, outcome: 'resolved' }]);
      // What was there already and the comic it made, which a scan lists.
      expect(await scan()).toMatchObject({ removed: 0, updated: 0, added: 2 });
      nothingLeft();
      await nothingHeld();
    });

    it('never deletes what a published release has, whenever it was published', async () => {
      const before = files();
      // Published before: refused as it is planned, and nothing is rendered.
      const release = publish(PAGES[1]);
      const refused = await post('watermark/apply', PAGES, options({ deleteSource: true, ...ARCHIVES })).expect(409);
      expect(refused.body.error.code).toBe('PUBLISHED_RELEASE_PROTECTED');
      expect(codecRuns()).toEqual([]);
      db.prepare('DELETE FROM releases WHERE id = ?').run(release);

      // Published while it is rendered: everything it had published is taken back.
      holdCodec();
      const late = await apply(PAGES, { deleteSource: true, ...ARCHIVES });
      await staged();
      publish(PAGES[1]);
      releaseCodec();
      const job = await ended(late);
      expect(job).toMatchObject({ state: 'failed', report: { summary: { counts: { published: 0, not_published: 5 }, registered: null } } });
      expect((await section(late, 'diagnostics')).length + failures.length).toBeGreaterThan(0);
      expect(files()).toEqual(before);
      expect(rows('SELECT outcome FROM native_operations WHERE label = ?', REMOVING)).toEqual([{ outcome: 'compensated' }]);
      expect(rows('SELECT count(*) AS n FROM generated_artifacts')).toEqual([{ n: 0 }]);
      expect(await scan()).toMatchObject({ added: 0, removed: 0, updated: 0 });
      nothingLeft();
      await nothingHeld();
    });

    it('loses no source wherever the worker is lost: everything is as it was, or everything was done', async () => {
      const outcomes = [];
      for (const delay of [0, 2, 5, 9, 14, 20, 28, 40, 60, 90]) {
        const names = [`run/${delay} 一.png`, `run/${delay} 二.png`];
        for (const [index, name] of names.entries()) write(name, await image(index ? '#225577' : '#775522', 20 + delay, 20));
        await scan();
        const before = Object.fromEntries(names.map((name) => [name, sha256(name)]));
        const made = [...names.map((name) => `wm/${path.posix.basename(name, '.png')}_wm.png`), `set-${delay}_jpg_q85.cbz`];
        const runs = codecRuns().length;
        holdCodec();
        await apply(names, { deleteSource: true, makeCbz: true, setName: `set-${delay}` });
        await staged(runs);
        const [{ operation_id: operation }] = rows('SELECT operation_id FROM native_operations WHERE label = ? ORDER BY created_at DESC, rowid DESC LIMIT 1', REMOVING);
        const state = () => rows('SELECT phase, outcome FROM native_operations WHERE operation_id = ?', operation)[0];
        releaseCodec();
        await vi.waitFor(() => expect(state().phase).not.toBe('preparing'), { timeout: 45_000, interval: 1 });
        await new Promise((resolve) => { setTimeout(resolve, delay); });
        process.kill(worker.pid, 'SIGKILL');
        await worker.exited;
        warnings.length = 0;
        const lostAt = state().phase;
        // Each source is where it was or kept whole in the operation's directory,
        // unless everything made of them is registered.
        const receipt = rows('SELECT 1 FROM native_registration_receipts WHERE operation_id = ?', operation).length > 0;
        const kept = path.join(projectsRoot, '.creatorcrate-native', `op-${operation}`);
        const held = fs.existsSync(kept) ? fs.readdirSync(kept, { recursive: true, withFileTypes: true }).filter((entry) => entry.isFile())
          .map((entry) => createHash('sha256').update(fs.readFileSync(path.join(entry.parentPath, entry.name))).digest('hex')) : [];
        for (const name of names) {
          expect(receipt || (exists(name) ? sha256(name) === before[name] : held.includes(before[name])), `${name} after ${delay} ms`).toBe(true);
        }
        await start();
        expect(await recovery.checkAgain(project.id)).toMatchObject({ state: 'succeeded' });
        outcomes.push(`${lostAt} > ${state().outcome}`);
        expect(state().phase, outcomes.join(', ')).toBe('settled');
        const recorded = new Set([...Object.keys(assetIds()), ...rows('SELECT relative_path FROM generated_artifacts').map((row) => row.relative_path)]);
        if (receipt) {
          expect([...names.map(exists), ...made.map(exists)]).toEqual([false, false, true, true, true]);
          expect(made.every((name) => recorded.has(name)) && names.every((name) => !recorded.has(name))).toBe(true);
        } else {
          expect(Object.fromEntries(names.map((name) => [name, exists(name) && sha256(name)]))).toEqual(before);
          expect(made.map(exists)).toEqual([false, false, false]);
          expect(made.every((name) => !recorded.has(name)) && names.every((name) => recorded.has(name))).toBe(true);
        }
        nothingLeft();
      }
      expect(new Set(outcomes).size, outcomes.join(', ')).toBeGreaterThan(1);
      await nothingHeld();
    });
  });

  describe('beside other work', () => {
    // Every other action of the project, each on files no Watermark concerns.
    async function others() {
      const ids = assetIds();
      const row = rows('SELECT * FROM projects WHERE id = ?', project.id)[0];
      await clients.assets.renameAssetBasename(project.id, ids['final/spare-a.png'], 'renamed');
      await clients.directories.add(row, { displayName: 'Extra', slug: 'extra' });
      await clients.assets.moveAssets(project.id, [ids['final/spare-b.png']], categoryOf('extra').id);
      await clients.assets.copyAssets(project.id, [ids['final/spare-c.png'], ids[PAGES[0]]], categoryOf('extra').id);
      await clients.assets.deleteAssets(project.id, [ids['final/spare-d.png']]);
      expect(await scan()).toMatchObject({ added: 0, removed: 0 });
      const release = db.prepare("INSERT INTO releases (project_id, title, description, notes) VALUES (?, 'Beside', '', '')").run(project.id).lastInsertRowid;
      await request(app).post(`/releases/${release}/archive`).type('form').send({ returnTo: '/' }).expect(302);
      expect(rows('SELECT archived_at FROM releases WHERE id = ?', release)[0].archived_at).not.toBeNull();
      expect(['extra/spare-b.png', 'extra/spare-c.png', 'extra/ページ 01.png', 'final/renamed.png', 'final/spare-c.png'].every(exists)).toBe(true);
    }

    it('goes on with whatever concerns other files while it has its sources, and Archive of the same ones', async () => {
      holdCodec();
      const watermark = await apply(PAGES, { ...ARCHIVES });
      await staged();
      // An Archive reads what the Watermark reads; neither waits for the other.
      const same = await archive(PAGES, 'beside');
      await others();
      expect((await status(watermark)).state).toBe('running');
      releaseCodec();
      await succeeded(watermark);
      await succeeded(same);
      nothingLeft();
      await nothingHeld();
    });

    it('goes on while an action or an Archive has other files of the project', async () => {
      const large = path.join(root, 'final/large.png');
      fs.writeFileSync(large, '');
      fs.truncateSync(large, 1_500_000_000);
      await clients.directories.add(rows('SELECT * FROM projects WHERE id = ?', project.id)[0], { displayName: 'Extra', slug: 'extra' });
      await scan();
      let copied = null;
      const copy = clients.assets.copyAssets(project.id, [assetIds()['final/large.png']], categoryOf('extra').id).then(() => { copied = Date.now(); });
      await vi.waitFor(() => expect(rows("SELECT 1 FROM native_operations WHERE phase <> 'settled'")).not.toEqual([]), WAIT);
      // Its sources go while the copy has the project.
      await succeeded(await apply(PAGES, { deleteSource: true }));
      const [firstRun] = codecRuns();
      await copy;
      expect(Number(firstRun.split(' ')[0])).toBeLessThan(copied);
      expect(PAGES.some(exists)).toBe(false);

      // An Archive first, which has its sources while the Watermark comes.
      holdCodec();
      const runs = codecRuns().length;
      const first = await archive(['final/spare-a.png'], 'first');
      await staged(runs);
      const watermark = await apply(['final/spare-b.png', 'final/spare-a.png'], {});
      expect((await status(first)).state).toBe('running');
      releaseCodec();
      await succeeded(first);
      await succeeded(watermark);
      nothingLeft();
      await nothingHeld();
    });

    it('keeps its sources from an action that came after it, and a source it deletes from one that reads it', async () => {
      holdCodec();
      const watermark = await apply(PAGES, { deleteSource: true });
      await staged();
      const source = assetIds()[PAGES[0]];
      const told = [];
      for (const attempt of [
        () => clients.assets.renameAssetBasename(project.id, source, 'taken'),
        () => clients.assets.moveAsset(project.id, source, UNCATEGORIZED),
        () => clients.assets.deleteAssets(project.id, [source]),
      ]) told.push(await attempt().then((value) => value, (error) => error));
      for (const outcome of told) expect(JSON.stringify(outcome?.code ?? outcome?.errorCode ?? outcome)).toMatch(/PROJECT_BUSY|NATIVE_PATH_PENDING|BUSY|PENDING/);
      // An Archive of the same source reads it whole, or finds it gone.
      const reading = await archive([PAGES[0]], 'reads');
      releaseCodec();
      await succeeded(watermark);
      const read = await ended(reading);
      expect(PAGES.some(exists)).toBe(false);
      if (read.state === 'succeeded') expect(Object.keys(await members('reads_jpg_q80.zip'))).toEqual(['final/ページ 01.jpg']);
      else expect(exists('reads_jpg_q80.zip')).toBe(false);
      nothingLeft();
      await nothingHeld();
    });

    it('leaves a destination to whoever had it first, in either order', async () => {
      // Taken by an action while the Watermark rendered.
      holdCodec();
      const late = await apply(PAGES, {});
      await staged();
      await clients.assets.moveAsset(project.id, assetIds()['final/spare-a.png'], categoryOf('wm').id);
      await clients.assets.renameAssetBasename(project.id, assetIds()['wm/spare-a.png'], 'ページ 01_wm');
      const taken = sha256('wm/ページ 01_wm.png');
      releaseCodec();
      const job = await ended(late);
      expect(job).toMatchObject({ state: 'failed', report: { summary: { counts: { published: 1, not_published: 1 }, registered: true } } });
      expect(sha256('wm/ページ 01_wm.png')).toBe(taken);
      // Published by the Watermark first: the action is refused and both kept.
      const refused = await clients.assets.renameAssetBasename(project.id, assetIds()['wm/ページ 01_wm.png'], 'Страница 02_wm').then(() => null, (error) => error);
      expect(refused?.code).toBe('DESTINATION_CONFLICT');
      expect(sha256('wm/ページ 01_wm.png')).toBe(taken);
      // Of two Watermarks for one destination one has it, and neither waits for ever.
      for (const order of [[0, 1], [1, 0]]) {
        const runs = codecRuns().length;
        write(`${order[0]}/同じ.png`, await image('#123456'));
        write(`${order[1]}x/同じ.png`, await image('#654321'));
        await scan();
        holdCodec();
        const suffix = `_${order.join('')}`;
        const both = [await apply([`${order[0]}/同じ.png`], { unresizedSuffix: suffix })];
        await staged(runs);
        both.push(await apply([`${order[1]}x/同じ.png`], { unresizedSuffix: suffix }));
        releaseCodec();
        const jobs = await Promise.all(both.map(ended));
        expect(jobs.map(({ state }) => state).sort()).toEqual(['failed', 'succeeded']);
        const [made] = await section(both[jobs.findIndex(({ state }) => state === 'succeeded')], 'artifacts');
        expect(sha256(`wm/同じ${suffix}.png`)).toBe(made.sha256);
      }
      nothingLeft();
      await nothingHeld();
    });

    it('shares the codec with everything else that needs it, however much is asked, and is answered and stopped meanwhile', async () => {
      const engine = await channel.request('engine_query', {}, (reply) => reply);
      expect(engine.running).toBe(0);
      const pages = [];
      for (let n = 0; n < 24; n += 1) {
        pages.push(`many/${String(n).padStart(2, '0')}.png`);
        write(pages[n], await image('#446688', 30 + n, 30));
      }
      await scan();
      holdCodec();
      const jobs = [];
      for (let n = 0; n < 24; n += 2) {
        jobs.push(await apply([pages[n]], { makeCbz: true, setName: `mixed-${n}`, deleteSource: n % 4 === 0 }));
        jobs.push(await archive([pages[n + 1]], `mixed-${n + 1}`));
      }
      const converted = await submit('convert', ['final/spare-a.png', 'final/spare-b.png'], { format: 'webp', quality: 80, originalHandling: 'keep' });
      await staged();
      // Every unit of the codec is taken, and far more waits for one than there are workers.
      await vi.waitFor(async () => expect((await Promise.all(jobs.map(status))).filter(({ state }) => state === 'running').length).toBe(jobs.length), WAIT);
      const busy = await channel.request('engine_query', {}, (reply) => reply);
      expect(busy.codec_active).toBeGreaterThan(0);
      expect(codecRuns().length).toBe(busy.codec_active);
      const began = Date.now();
      const answers = await Promise.all(Array.from({ length: 50 }, (_, n) => request(app).get(`/processing/jobs/${jobs[n % jobs.length]}`)));
      expect(answers.every(({ status: code }) => code === 200 || code === 503)).toBe(true);
      await scan();
      const row = rows('SELECT * FROM projects WHERE id = ?', project.id)[0];
      await clients.directories.add(row, { displayName: 'Meanwhile', slug: 'meanwhile' });
      expect(Date.now() - began).toBeLessThan(10_000);
      expect(codecRuns().length).toBe(busy.codec_active);
      releaseCodec();
      for (const id of jobs) await succeeded(id);
      expect(await ended(converted)).toMatchObject({ state: 'succeeded' });
      expect(pages.filter((name, n) => exists(name) === (n % 4 === 0))).toEqual([]);
      // Three images and a container for each Watermark, its listing among them, and three for each Archive.
      expect(new Set(codecRuns().map((line) => line.split(' ')[1]))).toEqual(new Set(['watermark_prepare', 'watermark_render', 'archive_render', 'convert_render', 'zip_encode', 'zip_inspect']));
      nothingLeft();
      await nothingHeld();
    });
  });

  describe('when it is stopped', () => {
    it('is cancelled while it is queued, and no later', async () => {
      let planned;
      const planning = new Promise((resolve) => { planned = resolve; });
      const { follow } = channel;
      const following = vi.spyOn(channel, 'follow').mockImplementation((delivery, rest) => follow(delivery, {
        ...rest, prepare: async () => { const plan = await rest.prepare(); await planning; return plan; },
      }));
      const waiting = await apply(PAGES, { deleteSource: true });
      await vi.waitFor(() => expect(following).toHaveBeenCalled(), WAIT);
      expect((await status(waiting)).state).toBe('queued');
      const cancelling = request(app).post(`/processing/jobs/${waiting}/cancel`).expect(200).then((response) => response.body.job);
      expect(['queued', 'cancelled']).toContain((await cancelling).state);
      planned();
      expect(await ended(waiting)).toMatchObject({ state: 'cancelled', result: null, error: null });
      expect(codecRuns()).toEqual([]);
      following.mockRestore();

      holdCodec();
      const running = await apply(PAGES, {});
      await staged();
      const late = await request(app).post(`/processing/jobs/${running}/cancel`).expect(409);
      expect(late.body.error.code).toBe('PROCESSING_JOB_NOT_CANCELLABLE');
      releaseCodec();
      await succeeded(running);
      expect(PAGES.every(exists)).toBe(true);
      nothingLeft();
      await nothingHeld();
    });

    it.each([['an ordered end of the session', false], ['the loss of the worker', true]])('publishes nothing at %s, leaves no codec behind, and recovery clears what it staged', async (_name, lost) => {
      const before = files();
      holdCodec();
      const watermark = await apply(PAGES, { deleteSource: true, ...ARCHIVES });
      await apply(PAGES, { unresizedSuffix: '_other' });
      await staged();
      const children = codecRuns().map((line) => Number(line.split(' ')[2]));
      if (lost) {
        process.kill(worker.pid, 'SIGKILL');
        await worker.exited;
      } else {
        const began = Date.now();
        const report = await channel.shutdown({ budgetMs: 10_000 });
        expect(report).toMatchObject({ complete: true, unconfirmed: false, outstanding: { deliveries: 0 } });
        expect(Date.now() - began).toBeLessThan(10_000);
      }
      // Killed with the worker that started them, or reaped by it.
      const alive = (pid) => { try { return !/\) Z /.test(fs.readFileSync(`/proc/${pid}/stat`, 'utf8')); } catch { return false; } };
      await vi.waitFor(() => expect(children.filter(alive)).toEqual([]), WAIT);
      releaseCodec();
      expect((await request(app).get(`/processing/jobs/${watermark}`)).status).toBe(503);
      expect(files()).toEqual(before);

      await start();
      expect(await recovery.checkAgain(project.id)).toMatchObject({ state: 'succeeded' });
      nothingLeft();
      expect(files()).toEqual(before);
      // Nothing it left keeps the same Watermark from being made now.
      await succeeded(await apply(PAGES, { deleteSource: true, ...ARCHIVES }));
      expect(PAGES.some(exists)).toBe(false);
      nothingLeft();
    });
  });
});
