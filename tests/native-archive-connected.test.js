// Archive as CreatorCrate Core carries it out, through the application's real
// routes, its native processing client, the real worker and the real codec
// adapter, composed here alone: no deployment supplies `createProcessing`.
// What its reports tell, and that it and the project's other work keep out of
// each other's way only where they concern the same files, whichever is first.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import { createHash } from 'node:crypto';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import Database from 'better-sqlite3';
import request from 'supertest';
import sharp from 'sharp';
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

const POLL_MS = 5;
const WAIT = { timeout: 55_000, interval: 10 };

describe('Archive in Core through the application', () => {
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

  const rows = (sql, ...args) => db.prepare(sql).all(...args);
  const assetIds = () => Object.fromEntries(
    rows('SELECT id, relative_path FROM assets WHERE project_id = ? AND is_present = 1', project.id).map((asset) => [asset.relative_path, asset.id]),
  );
  const exists = (name) => fs.existsSync(path.join(root, name));
  const sha256 = (name) => createHash('sha256').update(fs.readFileSync(path.join(root, name))).digest('hex');
  const write = (name, bytes) => {
    fs.mkdirSync(path.dirname(path.join(root, name)), { recursive: true });
    fs.writeFileSync(path.join(root, name), bytes);
  };
  const image = (color, size = 24) => sharp({ create: { width: size, height: size, channels: 3, background: color } }).png().toBuffer();
  const codecRuns = () => (fs.existsSync(codecLog) ? fs.readFileSync(codecLog, 'utf8').trim().split('\n') : []);
  const categoryOf = (slug) => rows('SELECT * FROM project_asset_categories WHERE project_id = ? AND directory_slug = ?', project.id, slug)[0];

  // Every codec run of an Archive waits at its start while `hold` exists.
  const holdCodec = () => fs.writeFileSync(hold, '');
  const releaseCodec = () => fs.rmSync(hold, { force: true });

  async function start() {
    const generation = databaseGeneration(db);
    const adapter = path.join(tmpDir, 'adapter.mjs');
    fs.writeFileSync(adapter, `
      import fs from 'node:fs';
      fs.appendFileSync(${JSON.stringify(codecLog)}, Date.now() + ' ' + process.argv[2] + '\\n');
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
      changes,
      projects: createProjectClient(shared),
      assets: createAssetActionClient({ ...shared, changes }),
      directories: createCategoryDirectoryClient(shared),
      scans: createScanClient({ connection: worker, pollMs: POLL_MS }),
    };
  }

  const scan = () => clients.scans.scan(project.id);

  async function apply(names, options) {
    const ids = assetIds();
    const response = await request(app).post(`/projects/${project.id}/assets/processing/archive/apply`)
      .send({ scope: { type: 'selected', assetIds: names.map((name) => ids[name]) }, options });
    expect(response.body, JSON.stringify(response.body)).toMatchObject({ ok: true, operation: 'archive' });
    return response.body.jobId;
  }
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
  // A whole section, page by page, as the client reads it.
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
  const staged = async (before = 0) => vi.waitFor(() => expect(codecRuns().length).toBeGreaterThan(before), WAIT);
  const entry = (archiveFormat = 'zip', setName = 'set', rest = {}) => ({ archiveFormat, imageFormat: 'jpeg', quality: 80, setName, ...rest });

  // Nothing of the Archive is left anywhere but where it was asked for.
  function nothingLeft({ operations = 'settled' } = {}) {
    const names = fs.readdirSync(projectsRoot, { recursive: true }).map(String);
    expect(names.filter((name) => name.includes('.creatorcrate-archive-staging'))).toEqual([]);
    expect(names.filter((name) => /\.creatorcrate-native[\\/]op-/.test(name))).toEqual([]);
    expect(fs.readdirSync(root, { recursive: true }).map(String).filter((name) => name.includes('.creatorcrate-native'))).toEqual([]);
    expect(rows('SELECT phase FROM native_operations WHERE phase <> ?', operations)).toEqual([]);
  }
  async function nothingHeld() {
    expect(warnings.filter(({ event }) => event !== 'processing.job.cancel_rejected')).toEqual([]);
    await vi.waitFor(() => expect(channel.communication()).toMatchObject({ owned: 0, retained: 0, consumers: 0, reservations: 0 }), WAIT);
    const engine = await channel.request('engine_query', {}, (reply) => reply);
    expect(engine).toMatchObject({ queued: 0, running: 0, codec_active: 0 });
  }

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-archive-connected-'));
    projectsRoot = path.join(tmpDir, 'projects');
    for (const name of ['app', 'projects', 'preview']) fs.mkdirSync(path.join(tmpDir, name));
    hold = path.join(tmpDir, 'hold');
    codecLog = path.join(tmpDir, 'codec.log');
    warnings = [];
    failures = [];
    file = path.join(tmpDir, 'app', 'creatorcrate.db');
    db = openTestDatabase(file);
    await start();
    project = await clients.projects.create({ title: 'Archive', status: 'tbd', priority: 'normal' });
    root = path.join(projectsRoot, rows('SELECT project_dir FROM projects WHERE id = ?', project.id)[0].project_dir);
    write('final/ページ 01.png', await image('#c94f4f'));
    write('final/Страница 02.png', await image('#3f7fbf', 40));
    for (const name of ['spare-a', 'spare-b', 'spare-c', 'spare-d']) write(`final/${name}.png`, await image('#5f9e4f', 8));
    await scan();
  });

  afterEach(async () => {
    afterPlan = null;
    releaseCodec();
    await worker?.close();
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const PAGES = ['final/ページ 01.png', 'final/Страница 02.png'];

  describe('its report', () => {
    it('tells every archive of every format, its members, its sources and what was registered', async () => {
      // Identifiers up to the widest the application allows.
      const wide = BigInt(Number.MAX_SAFE_INTEGER) - 16n;
      db.prepare(`INSERT INTO generated_artifacts (id, project_id, relative_path, kind, generated_by, sha256, size_bytes)
        VALUES (?, ?, 'elsewhere.zip', 'zip', 'archives', 'ff', 1)`).run(wide, project.id);
      const archives = [
        ...['zip', '7z', 'cbz', 'cb7'].flatMap((archiveFormat) => [
          { archiveFormat, imageFormat: 'jpeg', quality: 80, setName: '書庫' },
          { archiveFormat, imageFormat: 'webp', quality: 75, lossless: false, setName: '書庫' },
          { archiveFormat, imageFormat: 'webp', lossless: true, setName: '書庫' },
          { archiveFormat, imageFormat: 'png', setName: '書庫' },
        ]),
      ];
      const before = Object.fromEntries(PAGES.map((name) => [name, sha256(name)]));
      const id = await apply(PAGES, { archives, outputDirectory: 'アーカイブ/セット' });
      // Any number may ask while it runs: each is answered, or told to ask again.
      const polls = await Promise.all(Array.from({ length: 60 }, () => request(app).get(`/processing/jobs/${id}`)));
      expect(polls.every(({ status: code }) => code === 200 || code === 503)).toBe(true);
      const job = await ended(id);
      expect(job, JSON.stringify(job)).toMatchObject({
        state: 'succeeded', result: null, error: null, progress: { completed: 48, total: 48 },
        report: {
          state: 'published', detail: 'available',
          summary: {
            operation: 'archive_create', project: project.id, state: 'succeeded', outputs: 16, sources: 2, members: 32,
            counts: { published: 16, replaced: 0, not_published: 0, stopped: 0, uncertain: 0, not_attempted: 0 },
            registered: true,
          },
        },
      });
      // Bounded whatever the operation: the members are only in its pages.
      expect(JSON.stringify(job).length).toBeLessThan(1024);

      const artifacts = await section(id, 'artifacts');
      expect(artifacts).toHaveLength(16);
      const magic = { zip: 'PK\u0003\u0004', cbz: 'PK\u0003\u0004', '7z': '7z\u00bc\u00af', cb7: '7z\u00bc\u00af' };
      for (const artifact of artifacts) {
        expect(artifact).toMatchObject({ state: 'published', sha256: sha256(artifact.path) });
        expect(artifact.path).toMatch(/^アーカイブ\/セット\/書庫_/);
        const bytes = fs.readFileSync(path.join(root, artifact.path));
        expect(bytes.subarray(0, 4).toString('latin1')).toBe(magic[path.extname(artifact.path).slice(1)]);
        expect(artifact.size_bytes).toBe(bytes.length);
        expect(rows('SELECT sha256, size_bytes FROM generated_artifacts WHERE project_id = ? AND relative_path = ?', project.id, artifact.path))
          .toEqual([{ sha256: artifact.sha256, size_bytes: artifact.size_bytes }]);
      }
      const ids = assetIds();
      expect((await section(id, 'sources')).map(({ asset_id: asset, path: name }) => [asset, name])).toEqual(PAGES.map((name) => [ids[name], name]));
      const members = await section(id, 'members');
      expect(members).toHaveLength(32);
      expect(JSON.stringify(members)).toContain('ページ 01.webp');
      expect(JSON.stringify(members)).toContain('Страница 02.jpg');
      expect(await section(id, 'diagnostics')).toEqual([]);

      // The identities as the registration made them, digit for digit.
      const { text } = await request(app).get(`/processing/jobs/${id}/report`).query({ section: 'identities' }).buffer(true).expect(200);
      const told = [...text.matchAll(/"entity_id":"?(\d+)"?/g)].map((match) => BigInt(match[1]));
      const made = db.prepare("SELECT id FROM generated_artifacts WHERE relative_path LIKE 'アーカイブ/%' ORDER BY id").pluck().safeIntegers().all();
      expect([made[0], made.at(-1)]).toEqual([wide + 1n, BigInt(Number.MAX_SAFE_INTEGER)]);
      expect(told.toSorted((a, b) => (a < b ? -1 : 1))).toEqual(made);
      expect(job.report.summary.identities).toEqual({ state: 'recorded', count: 16 });

      for (const name of PAGES) expect(sha256(name)).toBe(before[name]);
      nothingLeft();
      await nothingHeld();
      expect(rows("SELECT phase, outcome FROM native_operations WHERE label = 'Archive'")).toEqual([{ phase: 'settled', outcome: 'resolved' }]);
    });

    it('may be evicted only once it was acknowledged, and is told apart from one that never was', async () => {
      const seen = [];
      channel.observeReports((record) => seen.push(record));
      const id = await apply(PAGES, { archives: [entry()] });
      await ended(id);
      expect(warnings.filter(({ event }) => event !== 'processing.job.cancel_rejected')).toEqual([]);
      const [record] = seen;
      expect(record).toMatchObject({ expired: false, summary: { outputs: 1 } });
      await channel.releaseReport(record.jobId);
      const gone = await request(app).get(`/processing/jobs/${id}/report`).query({ section: 'artifacts' }).expect(410);
      expect(gone.body.error.code).toBe('PROCESSING_REPORT_EXPIRED');
      expect((await status(id)).report).toEqual({ state: 'published', summary: record.summary, detail: 'expired' });
      await request(app).get('/processing/jobs/unknown/report').query({ section: 'artifacts' }).expect(404);
    });

    it('replaces what Core made when asked to, and nothing it did not', async () => {
      await ended(await apply(PAGES, { archives: [entry('zip', 'set'), entry('7z', 'set')] }));
      const again = await request(app).post(`/projects/${project.id}/assets/processing/archive/apply`)
        .send({ scope: { type: 'selected', assetIds: [assetIds()[PAGES[0]]] }, options: { archives: [entry()], replaceExistingArchives: false } });
      expect(again.status).toBe(409);
      const before = sha256('set_jpg_q80.zip');
      const replaced = await apply([PAGES[0]], { archives: [entry('zip', 'set'), entry('7z', 'set')], replaceExistingArchives: true });
      expect(await ended(replaced)).toMatchObject({ state: 'succeeded', report: { summary: { counts: { published: 0, replaced: 2 }, registered: true } } });
      expect(sha256('set_jpg_q80.zip')).not.toBe(before);
      expect(rows('SELECT count(*) AS n FROM generated_artifacts')).toEqual([{ n: 2 }]);

      // Edited between its plan and its capture: kept as it is, the other replaced.
      holdCodec();
      const runs = codecRuns().length;
      const edited = await apply(PAGES, { archives: [entry('zip', 'set'), entry('7z', 'set')], replaceExistingArchives: true });
      await staged(runs);
      write('set_jpg_q80.zip', 'somebody\'s own 編集済み');
      releaseCodec();
      const job = await ended(edited);
      expect(job).toMatchObject({ state: 'failed', error: { code: 'PROCESSING_FAILED' }, report: { summary: { counts: { replaced: 1, not_published: 1 }, registered: true } } });
      expect(fs.readFileSync(path.join(root, 'set_jpg_q80.zip'), 'utf8')).toBe('somebody\'s own 編集済み');
      expect((await section(edited, 'artifacts')).map(({ state, reason }) => [state, reason])).toEqual([['not_published', 'changed'], ['replaced', null]]);
      expect((await section(edited, 'diagnostics')).map(({ text }) => text).join('\n')).toContain('set_jpg_q80.zip');
      nothingLeft();
      await nothingHeld();
    });

    it('tells of a selection that is no longer as it was submitted, having read nothing', async () => {
      const run = await apply(PAGES, { archives: [entry('zip', 'first')] });
      await ended(run);
      const runs = codecRuns().length;
      afterPlan = () => db.prepare("UPDATE assets SET is_present = 0 WHERE project_id = ? AND relative_path = ?").run(project.id, PAGES[1]);
      const id = await apply(PAGES, { archives: [entry('zip', 'second')] });
      // Ended before its physical authorization, it has no report: why it was
      // refused, and that nothing was changed, is told instead.
      const job = await ended(id);
      expect(job).toEqual({
        id, state: 'failed', progress: null, result: null, planned: { requested: 2, archives: 1 },
        error: {
          code: 'PROCESSING_STALE',
          message: 'The project or a selected file changed before processing began, so nothing was changed. Run Preview again before applying.',
        },
      });
      await request(app).get(`/processing/jobs/${id}/report`).query({ section: 'diagnostics' }).expect(404);
      expect(JSON.stringify(failures)).toMatch(/stale authorization: selected asset \d+ is marked missing/);
      expect(codecRuns()).toHaveLength(runs);
      expect(exists('second_jpg_q80.zip')).toBe(false);
      nothingLeft();
      await nothingHeld();
    });
  });

  describe('beside the project\'s other work', () => {
    it('goes on with whatever concerns other files while it has its sources', async () => {
      holdCodec();
      const archive = await apply(PAGES, { archives: [entry(), entry('cb7')] });
      await staged();
      const ids = assetIds();
      const final = categoryOf('final').id;
      await clients.assets.renameAssetBasename(project.id, ids['final/spare-a.png'], 'renamed');
      await clients.directories.add(rows('SELECT * FROM projects WHERE id = ?', project.id)[0], { displayName: 'Extra', slug: 'extra' });
      await clients.assets.moveAssets(project.id, [ids['final/spare-b.png']], categoryOf('extra').id);
      await clients.assets.copyAssets(project.id, [ids['final/spare-c.png']], categoryOf('extra').id);
      // A copy only reads what the Archive reads.
      await clients.assets.copyAssets(project.id, [ids[PAGES[0]]], categoryOf('extra').id);
      await clients.assets.deleteAssets(project.id, [ids['final/spare-d.png']]);
      expect(await scan()).toMatchObject({ added: 0, removed: 0 });
      const release = db.prepare(`INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url, archived_at)
        VALUES (?, 'Beside', '', '', NULL, NULL, NULL, NULL)`).run(project.id).lastInsertRowid;
      await request(app).post(`/releases/${release}/archive`).type('form').send({ returnTo: '/' }).expect(302);
      expect(rows('SELECT archived_at FROM releases WHERE id = ?', release)[0].archived_at).not.toBeNull();
      const second = await apply(['final/spare-c.png'], { archives: [entry('zip', 'second')] });
      expect((await status(archive)).state).toBe('running');
      expect((await status(second)).state).not.toBe('failed');

      releaseCodec();
      expect(await ended(archive)).toMatchObject({ state: 'succeeded', report: { summary: { counts: { published: 2 } } } });
      expect(await ended(second)).toMatchObject({ state: 'succeeded' });
      expect(Object.keys(assetIds()).filter((name) => name.includes('.png')).sort()).toEqual([
        ...PAGES, 'extra/spare-b.png', 'extra/spare-c.png', 'extra/ページ 01.png', 'final/renamed.png', 'final/spare-c.png',
      ].sort());
      expect(final).toBeGreaterThan(0);
      nothingLeft();
      await nothingHeld();
    });

    it('goes on while an action on other files has the project', async () => {
      // Long enough to be under way while an Archive begins and ends.
      const large = path.join(root, 'final/large.png');
      fs.writeFileSync(large, '');
      fs.truncateSync(large, 1_500_000_000);
      await clients.directories.add(rows('SELECT * FROM projects WHERE id = ?', project.id)[0], { displayName: 'Extra', slug: 'extra' });
      await scan();
      let copied = null;
      const copy = clients.assets.copyAssets(project.id, [assetIds()['final/large.png']], categoryOf('extra').id)
        .then(() => { copied = Date.now(); });
      await vi.waitFor(() => expect(rows("SELECT 1 FROM native_operations WHERE phase <> 'settled'")).not.toEqual([]), WAIT);
      const job = await ended(await apply(PAGES, { archives: [entry()] }));
      expect(job).toMatchObject({ state: 'succeeded' });
      const [firstRun] = codecRuns();
      await copy;
      expect(Number(firstRun.split(' ')[0])).toBeLessThan(copied);
      expect(exists('extra/large.png')).toBe(true);
      nothingLeft();
      await nothingHeld();
    });

    it('keeps its sources from an action that came after it, and its archive whole', async () => {
      holdCodec();
      const archive = await apply(PAGES, { archives: [entry()] });
      await staged();
      const ids = assetIds();
      const source = ids[PAGES[0]];
      const attempts = [
        () => clients.assets.renameAssetBasename(project.id, source, 'taken'),
        () => clients.assets.moveAsset(project.id, source, UNCATEGORIZED),
        () => clients.assets.deleteAssets(project.id, [source]),
      ];
      const told = [];
      for (const attempt of attempts) {
        told.push(await attempt().then((value) => value, (error) => error));
      }
      // Each is refused for that file, at once and the same way each time.
      for (const outcome of told) expect(JSON.stringify(outcome?.code ?? outcome?.errorCode ?? outcome)).toMatch(/PROJECT_BUSY|NATIVE_PATH_PENDING|BUSY|PENDING/);
      expect(PAGES.every(exists)).toBe(true);
      releaseCodec();
      expect(await ended(archive)).toMatchObject({ state: 'succeeded' });
      await clients.assets.renameAssetBasename(project.id, source, 'taken');
      expect(exists('final/taken.png')).toBe(true);
      nothingLeft();
      await nothingHeld();
    });

    it('leaves a destination to whoever had it first, and publishes its other archives', async () => {
      // Taken by an action while the Archive rendered.
      write('final/asset.cbz', 'an indexed file');
      await scan();
      holdCodec();
      const late = await apply(PAGES, { archives: [entry('cbz', 'contested'), entry('zip', 'free')] });
      await staged();
      await clients.assets.moveAsset(project.id, assetIds()['final/asset.cbz'], UNCATEGORIZED);
      await clients.assets.renameAssetBasename(project.id, assetIds()['asset.cbz'], 'contested_jpg_q80');
      releaseCodec();
      const job = await ended(late);
      expect(job).toMatchObject({ state: 'failed', report: { summary: { counts: { published: 1, not_published: 1 }, registered: true } } });
      expect(fs.readFileSync(path.join(root, 'contested_jpg_q80.cbz'), 'utf8')).toBe('an indexed file');
      expect(exists('free_jpg_q80.zip')).toBe(true);
      const [contested] = await section(late, 'artifacts');
      expect(contested).toMatchObject({ state: 'not_published', reason: expect.any(String) });
      nothingLeft();

      // Published by the Archive first: the action is refused and both kept.
      await ended(await apply(PAGES, { archives: [entry('cbz', 'mine')] }));
      const refused = await clients.assets.renameAssetBasename(project.id, assetIds()['contested_jpg_q80.cbz'], 'mine_jpg_q80')
        .then(() => null, (error) => error);
      expect(refused?.code).toBe('DESTINATION_CONFLICT');
      expect(fs.readFileSync(path.join(root, 'mine_jpg_q80.cbz')).subarray(0, 2).toString()).toBe('PK');
      expect(exists('contested_jpg_q80.cbz')).toBe(true);
      await nothingHeld();
    });

    it('lets one of two Archives have a destination, whichever began first, and neither waits for ever', async () => {
      for (const order of [[0, 1], [1, 0]]) {
        const names = order.map((index) => PAGES[index]);
        const runs = codecRuns().length;
        holdCodec();
        const setName = `twice-${order.join('')}`;
        const both = [await apply([names[0]], { archives: [entry('zip', setName)] })];
        await staged(runs);
        both.push(await apply([names[1]], { archives: [entry('zip', setName)] }));
        releaseCodec();
        const jobs = await Promise.all(both.map(ended));
        expect(jobs.map((job) => job.state).sort()).toEqual(['failed', 'succeeded']);
        const winner = jobs.findIndex((job) => job.state === 'succeeded');
        const [artifact] = await section(both[winner], 'artifacts');
        expect(sha256(`${setName}_jpg_q80.zip`)).toBe(artifact.sha256);
        nothingLeft();
      }
      await nothingHeld();
    });
  });

  describe('when it is stopped', () => {
    it('is cancelled while it is queued, and no later', async () => {
      // Selected, it is still presented as queued while it is being planned.
      let planned;
      const planning = new Promise((resolve) => { planned = resolve; });
      const { follow } = channel;
      const following = vi.spyOn(channel, 'follow').mockImplementation((delivery, options) => follow(delivery, {
        ...options, prepare: async () => { const plan = await options.prepare(); await planning; return plan; },
      }));
      const waiting = await apply(PAGES, { archives: [entry('zip', 'never')] });
      await vi.waitFor(() => expect(following).toHaveBeenCalled(), WAIT);
      expect((await status(waiting)).state).toBe('queued');
      const cancelling = request(app).post(`/processing/jobs/${waiting}/cancel`).expect(200).then((response) => response.body.job);
      expect(['queued', 'cancelled']).toContain((await cancelling).state);
      planned();
      expect(await ended(waiting)).toMatchObject({ state: 'cancelled', result: null, error: null });
      expect(exists('never_jpg_q80.zip')).toBe(false);
      expect(codecRuns()).toEqual([]);
      following.mockRestore();

      holdCodec();
      const runs = codecRuns().length;
      const running = await apply(PAGES, { archives: [entry('zip', 'late')] });
      await staged(runs);
      const late = await request(app).post(`/processing/jobs/${running}/cancel`).expect(409);
      expect(late.body.error.code).toBe('PROCESSING_JOB_NOT_CANCELLABLE');
      releaseCodec();
      expect(await ended(running)).toMatchObject({ state: 'succeeded' });
      nothingLeft();
      await nothingHeld();
    });

    it('loses nothing wherever the worker is lost after staging: settled as recorded, or kept protected for a decision', async () => {
      const outcomes = [];
      for (const delay of [0, 3, 6, 10, 15, 25, 60]) {
        // Its zip replaces one Core made, its 7z is new.
        const set = `whole-${delay}`;
        const names = [`${set}_jpg_q80.zip`, `${set}_jpg_q80.7z`];
        await ended(await apply([PAGES[0]], { archives: [entry('zip', set)] }));
        const original = sha256(names[0]);
        holdCodec();
        const runs = codecRuns().length;
        await apply(PAGES, { archives: [entry('zip', set), entry('7z', set)], replaceExistingArchives: true });
        await staged(runs);
        const [{ operation_id: operation }] = rows("SELECT operation_id FROM native_operations WHERE label = 'Archive' ORDER BY created_at DESC, rowid DESC LIMIT 1");
        const phase = () => rows('SELECT phase FROM native_operations WHERE operation_id = ?', operation)[0].phase;
        const settledAs = () => rows('SELECT outcome FROM native_operations WHERE operation_id = ?', operation)[0].outcome;
        releaseCodec();
        // From the first thing recorded of its publication on.
        await vi.waitFor(() => expect(phase()).not.toBe('preparing'), { timeout: 45_000, interval: 1 });
        await new Promise((resolve) => { setTimeout(resolve, delay); });
        process.kill(worker.pid, 'SIGKILL');
        await worker.exited;
        const lostAt = phase();
        await start();
        // That the report of a job went with its worker is no fault here.
        warnings.length = 0;
        expect(await recovery.checkAgain(project.id)).toMatchObject({ state: 'succeeded' });

        const recorded = Object.fromEntries(rows('SELECT relative_path, sha256 FROM generated_artifacts WHERE relative_path LIKE ?', `${set}%`).map((row) => [row.relative_path, row.sha256]));
        const held = Object.fromEntries(names.filter(exists).map((name) => [name, sha256(name)]));
        const directory = path.join(projectsRoot, '.creatorcrate-native', `op-${operation}`);
        outcomes.push(`${lostAt} > ${phase()} ${settledAs()}`);
        if (phase() === 'settled') {
          // Each file is what is recorded of it, and nothing is recorded of none.
          expect(held, `after ${delay} ms`).toEqual(recorded);
          expect(Object.keys(held)).toContain(names[0]);
          // Staging no record names is left where it is, and told as such.
          expect(settledAs()).toBe(fs.existsSync(directory) ? 'resolved_with_residue' : 'resolved');
        } else {
          // What may have been done is not guessed: its paths stay protected,
          // and the archive there is the one recorded, or the one it was to
          // replace is kept beside it.
          expect(rows('SELECT 1 FROM native_operation_items WHERE operation_id = ? AND pending = 1', operation)).not.toEqual([]);
          const kept = fs.readdirSync(directory, { recursive: true, withFileTypes: true }).filter((file) => file.isFile())
            .map((file) => createHash('sha256').update(fs.readFileSync(path.join(file.parentPath, file.name))).digest('hex'));
          if (held[names[0]] === undefined || held[names[0]] !== recorded[names[0]]) {
            expect(kept, `after ${delay} ms: ${outcomes.at(-1)}`).toContain(original);
          }
        }
      }
      expect(new Set(outcomes).size, outcomes.join(', ')).toBeGreaterThan(1);
      expect(PAGES.every(exists)).toBe(true);
      await nothingHeld();
    });

    it.each([['an ordered end of the session', false], ['the loss of the worker', true]])('publishes nothing at %s, and recovery clears what it staged', async (_name, lost) => {
      holdCodec();
      const archive = await apply(PAGES, { archives: [entry('zip', 'cut'), entry('7z', 'cut')] });
      await staged();
      if (lost) {
        process.kill(worker.pid, 'SIGKILL');
        await worker.exited;
      } else {
        const began = Date.now();
        const report = await channel.shutdown({ budgetMs: 10_000 });
        expect(report).toMatchObject({ complete: true, unconfirmed: false, outstanding: { deliveries: 0 } });
        expect(Date.now() - began).toBeLessThan(10_000);
      }
      releaseCodec();
      expect((await request(app).get(`/processing/jobs/${archive}`)).status).toBe(503);
      expect(['cut_jpg_q80.zip', 'cut_jpg_q80.7z'].filter(exists)).toEqual([]);
      expect(PAGES.every(exists)).toBe(true);

      await start();
      expect(await recovery.checkAgain(project.id)).toMatchObject({ state: 'succeeded' });
      nothingLeft();
      expect(rows('SELECT count(*) AS n FROM generated_artifacts')).toEqual([{ n: 0 }]);
      // Nothing it left keeps the same Archive from being made now.
      expect(await ended(await apply(PAGES, { archives: [entry('zip', 'cut'), entry('7z', 'cut')] })))
        .toMatchObject({ state: 'succeeded', report: { summary: { counts: { published: 2 } } } });
      nothingLeft();
      await nothingHeld();
    });
  });
});
