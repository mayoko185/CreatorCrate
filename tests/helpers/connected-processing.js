/**
 * The application over a real worker and the real codec adapter, in its own
 * composition: what a deployment runs, of which a test keeps what it tells. A
 * test may hold every codec run at its start, and step in between the plan of a
 * job and its delivery.
 */
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import request from 'supertest';
import sharp from 'sharp';
import { expect, vi } from 'vitest';
import { closeDatabase, databaseGeneration } from '../../src/db.js';
import { createAssetActionClient } from '../../src/native/asset-action-client.js';
import { createCatalogueChanges } from '../../src/native/catalogue-changes.js';
import { createCategoryDirectoryClient } from '../../src/native/category-directory-client.js';
import { createConnectedRecovery } from '../../src/native/connected-recovery.js';
import { nativeJobChannel } from '../../src/native/job-delivery.js';
import { createKritaSelectionClient } from '../../src/native/krita-selection-client.js';
import { createProjectClient } from '../../src/native/project-client.js';
import { createScanClient } from '../../src/native/scan-client.js';
import { createWatermarkScanClient } from '../../src/native/watermark-scan-client.js';
import { CODEC_ADAPTER, bundledWorkerPath, startNativeWorker } from '../../src/native/worker-supervisor.js';
import { createApp } from './app.js';
import { openTestDatabase } from './database.js';

const POLL_MS = 5;
export const WAIT = { timeout: 55_000, interval: 10 };

export function image(color, width = 60, height = 40, format = 'png') {
  return sharp({ create: { width, height, channels: 3, background: color } })
    .composite([{ input: Buffer.from(`<svg width="${width}" height="${height}"><circle cx="${width / 3}" cy="${height / 2}" r="${height / 4}" fill="#fff8"/></svg>`) }])
    .toFormat(format).toBuffer();
}

export async function connectedProcessing() {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-processing-connected-'));
  for (const name of ['app', 'projects', 'preview']) fs.mkdirSync(path.join(tmpDir, name));
  const projectsRoot = path.join(tmpDir, 'projects');
  const [hold, codecLog, adapter] = ['hold', 'codec.log', 'adapter.mjs'].map((name) => path.join(tmpDir, name));
  const file = path.join(tmpDir, 'app', 'creatorcrate.db');
  const db = openTestDatabase(file);
  const h = { db, projectsRoot, warnings: [], failures: [], beforePlan: null, afterPlan: null };
  const rows = (sql, ...args) => db.prepare(sql).all(...args);

  h.start = async () => {
    fs.writeFileSync(adapter, `
      import fs from 'node:fs';
      fs.appendFileSync(${JSON.stringify(codecLog)}, Date.now() + ' ' + process.argv[2] + ' ' + process.pid + '\\n');
      while (fs.existsSync(${JSON.stringify(hold)})) await new Promise((resolve) => setTimeout(resolve, 5));
      await import(${JSON.stringify(pathToFileURL(CODEC_ADAPTER).href)});
    `);
    h.worker = await startNativeWorker({
      executable: bundledWorkerPath(),
      // This process holds its own timers up while it serves many requests at
      // once, which must not be taken for a worker that does not answer.
      requestTimeoutMs: 60_000,
      production: { database: { path: file, generation: databaseGeneration(db) }, projectsRoot, codec: { node: process.execPath, adapter } },
    });
    h.channel = nativeJobChannel(h.worker);
    const connected = createConnectedRecovery({ connection: h.worker, db });
    h.app = createApp({ appName: 'CreatorCrate', db, projectsRoot, previewRoot: path.join(tmpDir, 'preview') }, {
      appDataRoot: path.join(tmpDir, 'app'),
      nativeConnection: h.worker,
      nativeRecoveryComposition: {
        ...connected,
        createRecovery: (collaborators) => { h.recovery = connected.createRecovery(collaborators); return h.recovery; },
        createProcessing: (collaborators) => {
          const client = connected.createProcessing({
            ...collaborators, applicationLogger: { info() {}, warn: (entry) => h.warnings.push(entry), error: (entry) => h.failures.push(entry) },
          });
          return {
            ...client,
            submit: (job) => client.submit({
              ...job, plan: async (context) => {
                await h.beforePlan?.();
                const planned = await job.plan(context);
                await h.afterPlan?.();
                return planned;
              },
            }),
          };
        },
      },
    });
    const shared = { connection: h.worker, pollMs: POLL_MS };
    h.clients = {
      projects: createProjectClient(shared),
      assets: createAssetActionClient({ ...shared, changes: createCatalogueChanges(shared) }),
      directories: createCategoryDirectoryClient(shared),
      scans: createScanClient(shared),
      watermarks: createWatermarkScanClient(shared),
      krita: createKritaSelectionClient(shared),
    };
  };
  await h.start();

  h.project = await h.clients.projects.create({ title: 'Processing', status: 'tbd', priority: 'normal' });
  h.root = path.join(projectsRoot, rows('SELECT project_dir FROM projects WHERE id = ?', h.project.id)[0].project_dir);
  const at = (name) => path.join(h.root, name);
  const sha256 = (name) => createHash('sha256').update(fs.readFileSync(at(name))).digest('hex');

  Object.assign(h, {
    rows,
    sha256,
    exists: (name) => fs.existsSync(at(name)),
    read: (name) => fs.readFileSync(at(name)),
    write(name, bytes) {
      fs.mkdirSync(path.dirname(at(name)), { recursive: true });
      fs.writeFileSync(at(name), bytes);
    },
    remove: (name) => fs.rmSync(at(name)),
    files: () => Object.fromEntries(fs.readdirSync(h.root, { recursive: true, withFileTypes: true }).filter((entry) => entry.isFile())
      .map((entry) => path.relative(h.root, path.join(entry.parentPath, entry.name)).split(path.sep).join('/')).sort().map((name) => [name, sha256(name)])),
    row: () => rows('SELECT * FROM projects WHERE id = ?', h.project.id)[0],
    ids: () => Object.fromEntries(
      rows('SELECT id, relative_path FROM assets WHERE project_id = ? AND is_present = 1', h.project.id).map((asset) => [asset.relative_path, asset.id]),
    ),
    asset: (name) => rows('SELECT * FROM assets WHERE project_id = ? AND relative_path = ?', h.project.id, name)[0],
    category: (slug) => rows('SELECT * FROM project_asset_categories WHERE project_id = ? AND directory_slug = ?', h.project.id, slug)[0],
    codecRuns: () => (fs.existsSync(codecLog) ? fs.readFileSync(codecLog, 'utf8').trim().split('\n') : []),
    // Every codec run waits at its start while it is held.
    holdCodec: () => fs.writeFileSync(hold, ''),
    releaseCodec: () => fs.rmSync(hold, { force: true }),
    staged: (before = 0) => vi.waitFor(() => expect(h.codecRuns().length).toBeGreaterThan(before), WAIT),
    scan: () => h.clients.scans.scan(h.project.id),
    engine: () => h.channel.request('engine_query', {}, (reply) => reply),
    async watermark() {
      const logo = path.join(projectsRoot, 'watermarks', 'logo.png');
      fs.mkdirSync(path.dirname(logo), { recursive: true });
      fs.writeFileSync(logo, await sharp({ create: { width: 30, height: 12, channels: 4, background: { r: 10, g: 20, b: 200, alpha: 0.7 } } }).png().toBuffer());
      await h.clients.watermarks.scan();
      await h.clients.directories.add(h.row(), { displayName: 'Watermarked', slug: 'wm' });
      return rows('SELECT id FROM watermarks')[0].id;
    },
    post(operation, names, options) {
      const ids = h.ids();
      return request(h.app).post(`/projects/${h.project.id}/assets/processing/${operation}`)
        .send({ scope: { type: 'selected', assetIds: names.map((name) => ids[name] ?? 999_999) }, options });
    },
    async apply(operation, names, options) {
      const { body } = await h.post(`${operation}/apply`, names, options);
      expect(body, JSON.stringify(body)).toMatchObject({ ok: true, operation });
      return body.jobId;
    },
    async status(id) {
      const { status: code, body } = await request(h.app).get(`/processing/jobs/${id}`);
      expect(code, JSON.stringify(body)).toBe(200);
      return body.job;
    },
    async ended(id) {
      let job;
      await vi.waitFor(async () => {
        job = await h.status(id);
        expect(['succeeded', 'failed', 'cancelled']).toContain(job.state);
      }, WAIT);
      return job;
    },
    async succeeded(id) {
      const job = await h.ended(id);
      expect(job, JSON.stringify([job, h.failures])).toMatchObject({ state: 'succeeded', error: null });
      return job;
    },
    async section(id, name) {
      const items = [];
      let next = {};
      while (next) {
        // eslint-disable-next-line no-await-in-loop
        const { text } = await request(h.app).get(`/processing/jobs/${id}/report`).query({ section: name, ...next }).buffer(true).expect(200);
        const { report } = JSON.parse(text);
        items.push(...report.items);
        next = report.next;
      }
      return items;
    },
    publish(name) {
      const release = db.prepare("INSERT INTO releases (project_id, title, published_date) VALUES (?, 'Out', '2026-01-01')").run(h.project.id).lastInsertRowid;
      db.prepare('INSERT INTO release_assets (release_id, asset_id) VALUES (?, ?)').run(release, h.ids()[name]);
      return release;
    },
    // Nothing of a run is left anywhere but where it was asked for.
    nothingLeft() {
      const names = fs.readdirSync(projectsRoot, { recursive: true }).map(String);
      expect(names.filter((name) => /\.creatorcrate-(watermark|archive|convert|prompt)[a-z-]*staging/.test(name))).toEqual([]);
      expect(names.filter((name) => /\.creatorcrate-native[\\/]op-/.test(name))).toEqual([]);
      expect(rows("SELECT label, phase FROM native_operations WHERE phase <> 'settled'")).toEqual([]);
    },
    async nothingHeld() {
      expect(h.warnings.filter(({ event }) => event !== 'processing.job.cancel_rejected')).toEqual([]);
      await vi.waitFor(() => expect(h.channel.communication()).toMatchObject({ owned: 0, retained: 0, consumers: 0, reservations: 0 }), WAIT);
      expect(await h.engine()).toMatchObject({ queued: 0, running: 0, codec_active: 0 });
      expect(h.app.locals.processingClient.hasActiveJobs()).toBe(false);
    },
    async close() {
      h.releaseCodec();
      await h.worker?.close();
      try { closeDatabase(db); } catch { /* closed */ }
      fs.rmSync(tmpDir, { recursive: true, force: true });
    },
  });
  return h;
}
