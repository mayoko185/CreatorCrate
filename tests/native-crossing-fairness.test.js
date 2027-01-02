// Operations of the application crossing one another over one connection to
// CreatorCrate Core, each through its production client: a job whose client
// does not go on keeps nothing from any other; what concerns other files goes
// on beside each other; what concerns the same files ends in the outcomes the
// clients already know, with no file lost and nothing left recorded otherwise.
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import Database from 'better-sqlite3';
import { openTestDatabase } from './helpers/database.js';
import { closeDatabase, databaseGeneration } from '../src/db.js';
import { ASSET_CHANGE_JOB_GRANT, ASSET_CHANGE_JOB_KIND, UNCATEGORIZED, createAssetActionClient } from '../src/native/asset-action-client.js';
import { createCatalogueChanges } from '../src/native/catalogue-changes.js';
import { CATEGORY_CREATE_JOB_KIND, CATEGORY_DELETE_JOB_KIND, categoryAddGrant, createCategoryDirectoryClient } from '../src/native/category-directory-client.js';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { PROJECT_JOB_GRANT, PROJECT_JOB_KIND, createProjectClient } from '../src/native/project-client.js';
import { createScanClient } from '../src/native/scan-client.js';
import { bundledWorkerPath, startNativeWorker } from '../src/native/worker-supervisor.js';
import { PROJECT_SCAN } from '../src/native/worker-protocol.js';

const POLL_MS = 5;
// What the clients already answer where other work has the files, or got there first.
const REFUSALS = ['PROJECT_BUSY', 'NATIVE_PATH_PENDING', 'UNCHANGED_LOCATION', 'SOURCE_MISSING', 'BATCH_PRECHECK_FAILED', 'ProjectConflictError'];

describe('operations crossing one another over one connection', () => {
  let tmpDir;
  let projectsRoot;
  let file;
  let worker;
  let channel;
  let clients;
  let project;
  let other;

  const rows = (sql, ...args) => {
    const db = new Database(file, { readonly: true });
    try { return db.prepare(sql).all(...args); } finally { db.close(); }
  };
  const projectRow = (id) => rows('SELECT * FROM projects WHERE id = ?', id)[0];
  const rootOf = (row) => path.join(projectsRoot, projectRow(row.id).project_dir);
  const write = (row, name, bytes = name) => {
    const target = path.join(rootOf(row), name);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, bytes);
  };
  const assetIds = (row) => Object.fromEntries(
    rows('SELECT id, relative_path FROM assets WHERE project_id = ? AND is_present = 1', row.id).map((asset) => [asset.relative_path, asset.id]),
  );
  const categoryOf = (row, slug) => rows('SELECT * FROM project_asset_categories WHERE project_id = ? AND directory_slug = ?', row.id, slug)[0];
  const release = (row) => {
    const db = new Database(file);
    try {
      return Number(db.prepare(`INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url, archived_at)
        VALUES (?, 'Release', '', '', NULL, NULL, NULL, NULL)`).run(row.id).lastInsertRowid);
    } finally { db.close(); }
  };

  // Core alone decides what concerns what.
  function clientsOf() {
    const shared = { connection: worker, pollMs: POLL_MS };
    const changes = createCatalogueChanges({ connection: worker, pollMs: POLL_MS });
    return {
      changes,
      projects: createProjectClient(shared),
      assets: createAssetActionClient({ ...shared, changes }),
      directories: createCategoryDirectoryClient(shared),
      scans: createScanClient({ connection: worker, pollMs: POLL_MS }),
    };
  }

  // A job submitted and selected, whose client does not go on: it stays at its
  // gate until `abandon`.
  async function withheld(job) {
    const reservation = channel.reserve(null);
    const jobId = await channel.admit(null, job);
    let go;
    const decided = new Promise((resolve) => { go = resolve; });
    let reached;
    const atGate = new Promise((resolve) => { reached = resolve; });
    const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true };
    const followed = channel.follow(delivery, {
      projectId: null, jobId, registration: null, pollMs: POLL_MS,
      prepare: async () => {
        reached();
        await decided;
        return { text: '', paths: 0 };
      },
    }).finally(() => reservation.release());
    return {
      atGate,
      abandon: async () => {
        delivery.cancelRequested = true;
        go();
        expect((await followed).state).toBe('cancelled');
      },
    };
  }

  const recoveryJob = (row) => ({
    kind: 'recovery', project: String(row.id), scope: { project_id: row.id, directory: projectRow(row.id).project_dir, archived: false }, action: 'check',
  });

  // Begins a gated job with its specification, or an empty one: how it stands
  // now, and its end.
  async function begin(job, { specification = null } = {}) {
    const reservation = channel.reserve(null);
    let jobId;
    try {
      jobId = await channel.admit(null, job);
    } catch (err) {
      reservation.release();
      throw err;
    }
    const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true };
    const ended = channel.follow(delivery, {
      projectId: null, jobId, registration: null, pollMs: POLL_MS,
      prepare: async () => ({ text: specification ? JSON.stringify(specification) : '', paths: 0 }),
    }).finally(() => reservation.release());
    const stands = () => channel.query(jobId, ({ state, gate, write: writing }) => ({ state, gate: gate?.state, write: writing?.state }));
    return { ended, stands };
  }

  // Runs a gated job whole.
  async function run(job, options) {
    return (await begin(job, options)).ended;
  }

  // The project's records name exactly its files, and nothing is left under way.
  async function consistent(row) {
    expect(await clients.scans.scan(row.id)).toMatchObject({ added: 0, updated: 0, removed: 0 });
    const files = fs.readdirSync(rootOf(row), { recursive: true, withFileTypes: true })
      .filter((entry) => entry.isFile() && !entry.name.startsWith('.creatorcrate'))
      .map((entry) => path.relative(rootOf(row), path.join(entry.parentPath, entry.name)).replaceAll('\\', '/')).sort();
    expect(Object.keys(assetIds(row)).sort()).toEqual(files);
    expect(rows("SELECT operation_id FROM native_operations WHERE phase <> 'settled'")).toEqual([]);
    return files;
  }

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-crossing-fairness-'));
    projectsRoot = path.join(tmpDir, 'projects');
    for (const name of ['app', 'projects']) fs.mkdirSync(path.join(tmpDir, name));
    file = path.join(tmpDir, 'app', 'creatorcrate.db');
    const db = openTestDatabase(file);
    const generation = databaseGeneration(db);
    closeDatabase(db);
    worker = await startNativeWorker({ executable: bundledWorkerPath(), production: { database: { path: file, generation }, projectsRoot } });
    channel = nativeJobChannel(worker);
    clients = clientsOf();
    project = await clients.projects.create({ title: 'Crossing', status: 'tbd', priority: 'normal' });
    other = await clients.projects.create({ title: 'Elsewhere', status: 'tbd', priority: 'normal' });
  });

  afterEach(async () => {
    await worker?.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('a job whose client does not go on keeps nothing from any other, of its project or another', async () => {
    for (let n = 0; n < 8; n += 1) write(project, `file-${n}.png`);
    write(other, 'other.png');
    await clients.scans.scan(project.id);
    await clients.scans.scan(other.id);
    const slug = 'planned';
    await clients.directories.add(project, { displayName: 'Taken', slug: 'taken' });
    const taken = categoryOf(project, 'taken');

    // At their gates: of every kind and under every label the operations below
    // are submitted under, and as many scans as may run at once, twice over.
    const gates = await Promise.all([
      ...Array.from({ length: 6 }, () => ({ kind: ASSET_CHANGE_JOB_KIND, project: ASSET_CHANGE_JOB_GRANT })),
      ...Array.from({ length: 6 }, () => ({ kind: PROJECT_JOB_KIND, project: PROJECT_JOB_GRANT })),
      { kind: CATEGORY_CREATE_JOB_KIND, project: categoryAddGrant(project.id, slug) },
      { kind: CATEGORY_DELETE_JOB_KIND, project: `category:${project.id}:${taken.id}` },
      recoveryJob(project),
      recoveryJob(project),
      ...Array.from({ length: 6 }, (_, n) => ({ kind: PROJECT_SCAN, project: String(900 + n), log: 'diagnostic' })),
    ].map(withheld));
    await Promise.all(gates.map(({ atGate }) => atGate));

    const ids = assetIds(project);
    await Promise.all([
      clients.assets.renameAsset(project.id, ids['file-0.png'], 'renamed.png'),
      clients.directories.add(project, { displayName: 'Planned', slug }),
      clients.directories.remove(project, { categoryId: taken.id, slug: 'taken' }),
      clients.scans.scan(other.id),
      clients.changes.updateRelease(release(project), { title: 'Renamed' }),
    ]);
    // A check begins under the project's grant, beside which no file of the project is changed.
    expect((await run(recoveryJob(project))).state).toBe('succeeded');
    const planned = categoryOf(project, slug);
    await clients.assets.moveAssets(project.id, [ids['file-1.png'], ids['file-2.png']], planned.id);
    await clients.assets.copyAssets(project.id, [ids['file-3.png']], planned.id);
    await clients.assets.deleteAssets(project.id, [ids['file-4.png']]);
    await clients.projects.update(project.id, { title: 'Crossing renamed', status: 'tbd', priority: 'normal' });
    expect(await consistent(project)).toEqual([
      'file-3.png', 'file-5.png', 'file-6.png', 'file-7.png', 'planned/file-1.png', 'planned/file-2.png', 'planned/file-3.png', 'renamed.png',
    ]);
    expect(fs.existsSync(path.join(rootOf(project), 'taken'))).toBe(false);

    await Promise.all(gates.map(({ abandon }) => abandon()));
    await clients.projects.deleteProject(project.id);
    expect(projectRow(project.id)).toBeUndefined();
  });

  it('what concerns other files goes on beside each other, in one project and across projects', async () => {
    for (let n = 0; n < 24; n += 1) write(project, `n${n}.png`);
    for (let n = 0; n < 6; n += 1) write(other, `o${n}.png`);
    await clients.directories.add(project, { displayName: 'Final', slug: 'final' });
    await clients.directories.add(project, { displayName: 'Spare', slug: 'spare' });
    await clients.scans.scan(project.id);
    await clients.scans.scan(other.id);
    const [ids, others] = [assetIds(project), assetIds(other)];
    const [final, spare] = [categoryOf(project, 'final'), categoryOf(project, 'spare')];
    const at = (...numbers) => numbers.map((n) => ids[`n${n}.png`]);
    const [filled, published] = [release(project), release(project)];

    await Promise.all([
      ...[0, 1, 2, 3].map((n) => clients.assets.renameAsset(project.id, at(n)[0], `r${n}.png`)),
      clients.assets.moveAssets(project.id, at(4, 5, 6), final.id),
      clients.assets.moveAsset(project.id, at(7)[0], final.id),
      clients.assets.copyAssets(project.id, at(8, 9), final.id),
      clients.assets.deleteAssets(project.id, at(10, 11)),
      run({ kind: ASSET_CHANGE_JOB_KIND, project: ASSET_CHANGE_JOB_GRANT }, {
        specification: { operation: 'rename_batch', project: project.id, assets: at(15, 16), names: ['q15', 'q16'] },
      }),
      clients.directories.add(project, { displayName: 'Added', slug: 'added' }),
      clients.directories.remove(project, { categoryId: spare.id, slug: 'spare' }),
      clients.scans.scan(project.id),
      clients.scans.scan(other.id),
      Promise.all([0, 1, 2].map((n) => clients.assets.renameAsset(other.id, others[`o${n}.png`], `p${n}.png`)))
        .then(() => run(recoveryJob(other))),
      // A release is held up neither by work on its files nor by its project's.
      clients.changes.addReleaseAssets(filled, at(0, 4, 13), { project: project.id, once: false }),
      clients.changes.publishRelease(published, '2026-12-31'),
    ]);
    expect(rows('SELECT asset_id FROM release_assets WHERE release_id = ? ORDER BY asset_id', filled).map((row) => row.asset_id)).toEqual(at(0, 4, 13).sort((a, b) => a - b));
    expect(rows('SELECT published_date FROM releases WHERE id = ?', published)[0].published_date).toBe('2026-12-31');
    const files = await consistent(project);
    expect(files.filter((name) => name.startsWith('final/'))).toEqual(['final/n4.png', 'final/n5.png', 'final/n6.png', 'final/n7.png', 'final/n8.png', 'final/n9.png']);
    expect(files.filter((name) => name.startsWith('r'))).toEqual(['r0.png', 'r1.png', 'r2.png', 'r3.png']);
    expect(files).toHaveLength(24);
    expect(await consistent(other)).toEqual(['o3.png', 'o4.png', 'o5.png', 'p0.png', 'p1.png', 'p2.png']);
  });

  it('what concerns the same files ends each time in a known outcome, and loses nothing', async () => {
    const names = Array.from({ length: 6 }, (_, n) => `s${n}.png`);
    names.forEach((name) => write(project, name));
    await clients.directories.add(project, { displayName: 'Final', slug: 'final' });
    await clients.scans.scan(project.id);
    const final = categoryOf(project, 'final');
    const ids = Object.values(assetIds(project));
    const outcomes = { done: 0, refused: 0 };
    const settled = async (promise) => {
      try {
        await promise;
        outcomes.done += 1;
      } catch (err) {
        // A refusal that changed nothing; never an unknown outcome or a lost job.
        expect(REFUSALS, `${err.name} ${err.code}: ${err.message}`).toContain(err.code ?? err.name);
        outcomes.refused += 1;
      }
    };
    // Each with clients of its own, so nothing in this process orders them.
    await Promise.all(Array.from({ length: 6 }, async (_, lane) => {
      const mine = clientsOf();
      for (let round = 0; round < 5; round += 1) {
        /* eslint-disable no-await-in-loop */
        const id = ids[(lane + round) % ids.length];
        await settled([
          () => mine.assets.renameAsset(project.id, id, `l${lane}-${round}.png`),
          () => mine.assets.moveAssets(project.id, ids.slice(0, 3), round % 2 === 0 ? final.id : UNCATEGORIZED),
          () => mine.projects.update(project.id, { title: `Crossing ${lane} ${round}`, status: 'tbd', priority: 'normal' }),
          () => mine.scans.scan(project.id),
          () => mine.assets.moveAsset(project.id, id, final.id),
          () => run(recoveryJob(project)),
        ][lane]());
        /* eslint-enable no-await-in-loop */
      }
    }));
    expect(outcomes.done + outcomes.refused).toBe(30);
    expect(outcomes.done).toBeGreaterThan(10);
    const files = await consistent(project);
    expect(files).toHaveLength(names.length);
    const contents = files.map((name) => fs.readFileSync(path.join(rootOf(project), name), 'utf8')).sort();
    expect(contents).toEqual(names);
  });

  it('a check of a project waits for a change of one of its files, is passed by one more at most, and keeps no other project waiting', async () => {
    for (const name of ['a.png', 'b.png', 'c.png']) write(project, name);
    await clients.scans.scan(project.id);
    await clients.scans.scan(other.id);
    const ids = assetIds(project);
    const renaming = (name, to) => begin(
      { kind: ASSET_CHANGE_JOB_KIND, project: ASSET_CHANGE_JOB_GRANT },
      { specification: { operation: 'rename', project: project.id, asset: ids[name], name: to } },
    );
    // A change claims its names before it is recorded, and keeps them while the
    // database cannot take its record.
    const claimed = (change) => expect.poll(async () => (await change.stands()).write, { timeout: 10_000 }).toBe('deferred');
    const begun = [];
    const held = new Database(file);
    try {
      held.exec('BEGIN IMMEDIATE');
      begun.push(await renaming('a.png', 'a2.png'));
      await claimed(begun[0]);
      const check = await begin(recoveryJob(project));
      begun.push(check);
      await expect.poll(() => check.stands(), { timeout: 10_000 }).toMatchObject({ state: 'running', gate: 'authorized' });
      // The same of another project, asked for later, is done meanwhile.
      const elsewhere = await begin(recoveryJob(other));
      begun.push(elsewhere);
      await expect.poll(async () => (await elsewhere.stands()).state, { timeout: 10_000 }).toBe('succeeded');
      begun.push(await renaming('b.png', 'b2.png'));
      await claimed(begun.at(-1));
      const refused = await clients.assets.renameAsset(project.id, ids['c.png'], 'c2.png').then(() => null, (err) => err);
      expect(refused?.code).toBe('PROJECT_BUSY');
      expect(await check.stands()).toMatchObject({ state: 'running', gate: 'authorized' });
    } finally {
      if (held.inTransaction) held.exec('ROLLBACK');
      held.close();
      await Promise.allSettled(begun.map(({ ended }) => ended));
    }
    for (const { ended } of begun) expect((await ended).state).toBe('succeeded');
    await clients.assets.renameAsset(project.id, ids['c.png'], 'c2.png');
    expect(await consistent(project)).toEqual(['a2.png', 'b2.png', 'c2.png']);
  });
});
