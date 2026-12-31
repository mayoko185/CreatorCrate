// The application's client of the asset actions of CreatorCrate Core: removing
// the records of missing assets over the real one, what each end of an action
// is told as, and how its actions stand beside each other and beside the
// operations this process still carries out itself. Renaming and moving over
// the real Core is tested in asset-change-core.test.js.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import {
  ASSET_CHANGE_JOB_GRANT, ASSET_CHANGE_JOB_KIND, MAX_BATCH_ASSETS, UNCATEGORIZED, createAssetActionClient,
} from '../src/native/asset-action-client.js';
import { CatalogueChangeError, CatalogueChangeRefusal } from '../src/native/catalogue-changes.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { readLive } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';

const caught = (promise) => promise.then(() => { throw new Error('it did not fail'); }, (error) => error);

describe('Remove Missing Assets by CreatorCrate Core', () => {
  let db;
  let client;
  let directory = null;

  function open(file) {
    db = openTestDatabase(file);
    db.exec(`
      INSERT INTO projects (id, title, slug, status, project_type) VALUES (7, 'p', 'p', 'tbd', 'images'), (9, 'q', 'q', 'tbd', 'images');
      INSERT INTO projects (id, title, slug, status, project_type, archived_at) VALUES (8, 'a', 'a', 'archived', 'images', datetime('now'));
    `);
    client = createAssetActionClient({ changes: catalogueChangesOf(db), projectOperationCoordinator: createProjectOperationCoordinator() });
  }

  beforeEach(() => open(':memory:'));

  afterEach(() => {
    vi.restoreAllMocks();
    closeDatabase(db);
    if (directory) fs.rmSync(directory, { recursive: true, force: true });
    directory = null;
  });

  function asset(id, projectId, relativePath, missing = null) {
    db.prepare(`INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, is_present, missing_since)
      VALUES (?, ?, ?, ?, 'png', 5, ?, ?)`).run(id, projectId, relativePath, relativePath.split('/').pop(), missing ? 0 : 1, missing);
  }
  const assetIds = () => db.prepare('SELECT id FROM assets ORDER BY id').pluck().all();
  const of = (table) => db.prepare(`SELECT asset_id FROM ${table} ORDER BY asset_id`).pluck().all();

  // An item of native work on `path`, of an outcome no recovery settles by
  // itself, and still pending unless told otherwise.
  function nativeWork(path, { projectId = 7, rootLabel = 'projects', phase = 'executing', pending = 1, sourcePath = null } = {}) {
    const id = db.prepare('SELECT lower(hex(randomblob(16)))').pluck().get();
    const generation = db.prepare("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'").pluck().get();
    db.prepare(`INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir, phase, outcome, created_at, updated_at)
      VALUES (?, ?, 'Fixture', ?, ?, ?, ?, ?, 1, 1)`).run(id, generation, projectId, rootLabel, `op-${id}`, phase, phase === 'settled' ? 'resolved' : null);
    db.prepare(`INSERT INTO native_operation_items (operation_id, ordinal, effect, path, source_path, state, pending)
      VALUES (?, 0, ?, ?, ?, 'uncertain', ?)`).run(id, sourcePath === null ? 'capture' : 'move', path, sourcePath, pending);
  }

  it('removes the missing records of the one project, the latest first, with what refers to them', async () => {
    asset(10, 7, 'present.png');
    asset(11, 7, 'older.png', '2026-01-01 00:00:00');
    asset(12, 7, 'wip/b.png', '2026-01-02 00:00:00');
    asset(13, 7, 'wip/a.png', '2026-01-02 00:00:00');
    asset(20, 9, 'other.png', '2026-01-01 00:00:00');
    db.exec(`
      INSERT INTO releases (id, project_id, title) VALUES (1, 7, 'draft');
      INSERT INTO release_assets (release_id, asset_id) VALUES (1, 10), (1, 11);
      INSERT INTO tags (id, display_name, normalized_name) VALUES (1, 'T', 't');
      INSERT INTO asset_tags (asset_id, tag_id) VALUES (10, 1), (12, 1);
      INSERT INTO books (id, title, sort_order) VALUES (1, 'b', 0);
      INSERT INTO notes (id, book_id, title, content, sort_order) VALUES (1, 1, 'n', '', 0);
      INSERT INTO note_assets (note_id, asset_id) VALUES (1, 10), (1, 13);
      INSERT INTO project_primary_images (project_id, asset_id, provenance) VALUES (7, 13, 'manual');
    `);
    const touched = ['rmSync', 'unlinkSync', 'renameSync'].map((name) => vi.spyOn(fs, name));

    expect(await client.removeMissingAssets(7)).toEqual({
      removedCount: 3, protectedCount: 0, totalMissingCandidates: 3, removedAssetIds: [13, 12, 11], protectedAssetIds: [],
    });

    for (const spy of touched) expect(spy).not.toHaveBeenCalled();
    expect(assetIds()).toEqual([10, 20]);
    expect([of('release_assets'), of('asset_tags'), of('note_assets'), of('project_primary_images')]).toEqual([[10], [10], [10], []]);
    expect(db.prepare('SELECT (SELECT count(*) FROM releases) + (SELECT count(*) FROM notes) + (SELECT count(*) FROM tags)').pluck().get()).toBe(3);
    expect(await client.removeMissingAssets(7)).toEqual({
      removedCount: 0, protectedCount: 0, totalMissingCandidates: 0, removedAssetIds: [], protectedAssetIds: [],
    });
  });

  it('keeps and reports the records of published releases', async () => {
    asset(10, 7, 'free.png', '2026-01-01');
    asset(11, 7, 'published.png', '2026-01-01');
    db.exec(`
      INSERT INTO releases (id, project_id, title, published_date) VALUES (1, 7, 'out', '2026-08-05');
      INSERT INTO release_assets (release_id, asset_id) VALUES (1, 11);
    `);
    expect(await client.removeMissingAssets(7)).toEqual({
      removedCount: 1, protectedCount: 1, totalMissingCandidates: 2, removedAssetIds: [10], protectedAssetIds: [11],
    });
    expect([assetIds(), of('release_assets')]).toEqual([[11], [11]]);
  });

  it('leaves alone, uncounted, every record whose path native work still protects', async () => {
    // Core admits a database that names native work only with the workspace it
    // bound to it before, so it changes this one where it is.
    closeDatabase(db);
    directory = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-asset-action-'));
    open(path.join(directory, 'app.db'));
    readLive(db);
    expect(await client.removeMissingAssets(7)).toMatchObject({ totalMissingCandidates: 0 });
    asset(10, 7, 'free.png', '2026-01-01');
    asset(11, 7, 'Exact/a.png', '2026-01-01');
    asset(12, 7, 'Beneath/deep/a.png', '2026-01-01');
    asset(13, 7, 'moved.png', '2026-01-01');
    asset(14, 7, 'above.png', '2026-01-01');
    asset(15, 7, 'settled.png', '2026-01-01');
    nativeWork('exact/A.png');
    nativeWork('BENEATH');
    nativeWork('elsewhere.png', { sourcePath: 'moved.png' });
    nativeWork('above.png/x');
    nativeWork('settled.png', { phase: 'settled', pending: 0 });
    nativeWork('free.png', { projectId: 9 });
    nativeWork('free.png', { pending: 0 });
    expect(await client.removeMissingAssets(7)).toEqual({
      removedCount: 2, protectedCount: 0, totalMissingCandidates: 2, removedAssetIds: [15, 10], protectedAssetIds: [],
    });
    expect(assetIds()).toEqual([11, 12, 13, 14]);
  });

  // No lock is held: after a restart the evidence is all that tells of the
  // processing that recorded it.
  it('leaves alone, uncounted, every record that processing recovery evidence names until it is dispensable', async () => {
    const evidence = (id, lifecycle, { artifact = `.private/${id}`, source = null, destination = null, projectId = 7 }) => {
      db.prepare(`INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, checkpoint, checkpoint_at, created_at, updated_at)
        VALUES (?, ?, 'watermark', 'run', 'replace', 'now', 'now', 'now')`).run(id, projectId);
      db.prepare(`INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason,
          artifact_path, source_path, destination_path, lifecycle, created_at, updated_at)
        VALUES (?, ?, ?, 'staged-original', 'pending', ?, ?, ?, ?, 'now', 'now')`).run(id, projectId, id, artifact, source, destination, lifecycle);
    };
    asset(10, 7, 'free.png', '2026-01-01');
    asset(11, 7, 'wip/Marked.png', '2026-01-01');
    asset(12, 7, 'pages/one.png', '2026-01-01');
    asset(13, 7, 'archive.cbz', '2026-01-01');
    asset(14, 7, 'done.png', '2026-01-01');
    evidence('e1', 'intent', { destination: 'WIP/marked.png' });
    evidence('e2', 'recovery-critical', { source: 'Pages' });
    evidence('e3', 'recovery-critical', { artifact: 'archive.cbz' });
    evidence('e4', 'dispensable', { artifact: 'done.png', source: 'done.png', destination: 'done.png' });
    evidence('e5', 'intent', { projectId: 9, destination: 'free.png' });
    expect(await client.removeMissingAssets(7)).toEqual({
      removedCount: 2, protectedCount: 0, totalMissingCandidates: 2, removedAssetIds: [14, 10], protectedAssetIds: [],
    });
    expect(assetIds()).toEqual([11, 12, 13]);
    db.exec("UPDATE processing_recovery_evidence SET lifecycle = 'dispensable'");
    expect((await client.removeMissingAssets(7)).removedAssetIds).toEqual([13, 12, 11]);
  });

  it('refuses a project that is gone or archived in the terms of an asset action', async () => {
    asset(10, 8, 'a.png', '2026-01-01');
    expect(await caught(client.removeMissingAssets(6))).toMatchObject({ name: 'AssetActionError', code: 'PROJECT_NOT_FOUND' });
    expect(await caught(client.removeMissingAssets(8))).toMatchObject({ name: 'AssetActionError', code: 'PROJECT_ARCHIVED' });
    expect(assetIds()).toEqual([10]);
  });

  it('removes nothing where the transaction fails part-way', async () => {
    for (const id of [10, 11, 12]) asset(id, 7, `${id}.png`, '2026-01-01');
    db.exec("CREATE TRIGGER last BEFORE DELETE ON assets WHEN OLD.id = 12 BEGIN SELECT RAISE(ABORT, 'injected'); END");
    const error = await caught(client.removeMissingAssets(7));
    expect(error).toMatchObject({ name: 'AssetActionError', code: 'REMOVE_MISSING_DATABASE_OPERATION_FAILED' });
    expect(error.message).not.toContain('injected');
    expect(assetIds()).toEqual([10, 11, 12]);
  });

  it('tells the ids of thousands of records exactly', async () => {
    const insert = db.prepare(`INSERT INTO assets (id, project_id, relative_path, filename, extension, size_bytes, is_present, missing_since)
      VALUES (?, 7, ?, 'x.png', 'png', 1, 0, ?)`);
    const expected = [];
    db.transaction(() => {
      for (let at = 0; at < 6000; at += 1) {
        const id = 2 ** 40 + ((at * 7919) % 6000) * 13;
        insert.run(id, `d/${at}.png`, '2026-01-01');
        expected.push(id);
      }
    })();
    const { removedCount, removedAssetIds } = await client.removeMissingAssets(7);
    expect(removedCount).toBe(6000);
    expect(removedAssetIds).toEqual(expected.sort((a, b) => b - a));
  });
});

describe('the ends of a removal without an answer of Core', () => {
  const over = (removeMissingAssets, projectOperationCoordinator = createProjectOperationCoordinator()) => createAssetActionClient({
    changes: { removeMissingAssets }, projectOperationCoordinator,
  });

  it('requires the changes of Core and the project coordinator', () => {
    expect(() => createAssetActionClient()).toThrow(TypeError);
    expect(() => createAssetActionClient({ changes: {} })).toThrow(/projectOperationCoordinator/);
  });

  it('refuses a project with other work at once, whether that runs or is queued, and Core is not asked', async () => {
    const coordinator = createProjectOperationCoordinator();
    const ask = vi.fn(async () => ({ removed: { count: 0, ids: '' }, published: { count: 0, ids: '' } }));
    const client = over(ask, coordinator);
    let release;
    const running = coordinator.runAsync(7, () => new Promise((resolve) => { release = resolve; }));
    const queued = coordinator.runAsync(7, () => {});
    expect(await caught(client.removeMissingAssets(7))).toMatchObject({ name: 'AssetActionError', code: 'PROJECT_BUSY' });
    expect(ask).not.toHaveBeenCalled();
    expect(await client.removeMissingAssets(9)).toMatchObject({ removedCount: 0 });
    release();
    await Promise.all([running, queued]);
    expect(await client.removeMissingAssets(7)).toMatchObject({ removedCount: 0 });
    expect(ask.mock.calls).toEqual([[9], [7]]);
    const nested = coordinator.run(7, () => client.removeMissingAssets(7));
    expect(await caught(nested)).toMatchObject({ code: 'PROJECT_BUSY' });
  });

  it('holds the project only until Core has answered or failed', async () => {
    const coordinator = createProjectOperationCoordinator();
    let end;
    const client = over(() => new Promise((resolve, reject) => { end = reject; }), coordinator);
    const removal = caught(client.removeMissingAssets(7));
    expect([coordinator.isActive(7), coordinator.isActive(9)]).toEqual([true, false]);
    expect(() => coordinator.run(7, () => {})).toThrow(expect.objectContaining({ code: 'PROJECT_OPERATION_IN_PROGRESS' }));
    end(new CatalogueChangeError('uncertain'));
    expect(await removal).toMatchObject({ disposition: 'uncertain' });
    expect(coordinator.isActive(7)).toBe(false);
  });

  it('passes on what was not performed, unknown or refused for another reason, asking once', async () => {
    for (const error of [
      new CatalogueChangeError('not_performed'), new CatalogueChangeError('not_performed', { busy: true }),
      new CatalogueChangeError('uncertain'), new CatalogueChangeRefusal('remove_missing_assets', 'another'), new TypeError('x'),
    ]) {
      const ask = vi.fn(async () => { throw error; });
      // eslint-disable-next-line no-await-in-loop
      expect(await caught(over(ask).removeMissingAssets(7))).toBe(error);
      expect(ask).toHaveBeenCalledTimes(1);
      expect(ask).toHaveBeenCalledWith(7);
    }
  });

  it('tells records too many to name by their count alone', async () => {
    const done = { removed: { count: 90_000, ids: null }, published: { count: 1, ids: null } };
    expect(await over(async () => done).removeMissingAssets(7)).toEqual({
      removedCount: 90_000, protectedCount: 1, totalMissingCandidates: 90_001, removedAssetIds: null, protectedAssetIds: null,
    });
  });

  it('does not take ids for the answer that are not as many as were removed', async () => {
    const done = { removed: { count: 2, ids: Buffer.from([2]).toString('base64') }, published: { count: 0, ids: '' } };
    expect(await caught(over(async () => done).removeMissingAssets(7))).toMatchObject({ disposition: 'uncertain' });
  });
});

describe('a renaming or movement as the application asks for it', () => {
  const REVIEWED = `v1.${'a'.repeat(43)}`;

  // A delivery channel whose jobs end as `answers` say, one after the other:
  // with a retained outcome, with an error after authorization, or before it.
  function channelOf(...answers) {
    const asked = [];
    return {
      asked,
      held: 0,
      reserve() { this.held += 1; return { release: () => { this.held -= 1; } }; },
      admit: vi.fn(async () => 11),
      async follow(delivery, { prepare, consume }) {
        asked.push(JSON.parse((await prepare()).text));
        const { before, after, wait, ...told } = answers.shift();
        if (before) { delivery.refusal = before; return null; }
        delivery.authorized = true;
        await wait;
        if (after) throw after;
        return consume({ result: { [ASSET_CHANGE_JOB_KIND]: told } });
      },
    };
  }
  const changes = { removeMissingAssets: async () => ({ removed: { count: 0, ids: '' }, published: { count: 0, ids: '' } }) };
  const over = (channel, coordinator = createProjectOperationCoordinator()) => createAssetActionClient({
    changes, channel: () => channel, projectOperationCoordinator: coordinator,
  });
  const done = (operation, id = 5) => ({ operation, outcome: 'done', id, asset: { id, filename: 'x.png' } });
  const deferred = () => { let end; const wait = new Promise((resolve) => { end = resolve; }); return { wait, end }; };

  // The coordinator forgets work of its own a few turns after it ended.
  const letGo = () => new Promise((resolve) => { setImmediate(resolve); });

  it('asks for each once, with what was submitted, and gives its hold back', async () => {
    const channel = channelOf(done('rename'), done('rename_basename'), done('move'), done('move'));
    const client = over(channel);
    expect(await client.renameAsset(7, 5, 'x.png', { reviewed: REVIEWED })).toEqual({ id: 5, filename: 'x.png' });
    await client.renameAssetBasename(7, 5, undefined);
    await client.moveAsset(7, 5, UNCATEGORIZED);
    await client.moveAsset(7, 5, 3, { reviewed: REVIEWED });
    expect(channel.asked).toEqual([
      { operation: 'rename', project: 7, asset: 5, name: 'x.png', reviewed: REVIEWED },
      { operation: 'rename_basename', project: 7, asset: 5, name: '' },
      { operation: 'move', project: 7, asset: 5, category: null },
      { operation: 'move', project: 7, asset: 5, category: 3, reviewed: REVIEWED },
    ]);
    expect(channel.admit.mock.calls).toEqual(Array(4).fill([null, { kind: ASSET_CHANGE_JOB_KIND, project: ASSET_CHANGE_JOB_GRANT }]));
    expect(channel.held).toBe(0);
  });

  it('asks for nothing that names no asset, no category or no reviewed state', async () => {
    const channel = channelOf();
    const client = over(channel);
    for (const [action, code] of [
      [() => client.renameAsset(0, 5, 'x'), 'INVALID_PROJECT_ID'], [() => client.renameAsset(7, '5', 'x'), 'INVALID_ASSET_ID'],
      [() => client.renameAsset(7, 5, 'x', { reviewed: undefined }), 'ASSET_REVIEW_INVALID'], [() => client.moveAsset(7, 5, 3, { reviewed: 'v1.x' }), 'ASSET_REVIEW_INVALID'],
      [() => client.moveAsset(7, 5, 'uncategorized'), 'DESTINATION_CATEGORY_INVALID'], [() => client.moveAsset(7, 5, null), 'DESTINATION_CATEGORY_INVALID'],
    ]) {
      // eslint-disable-next-line no-await-in-loop
      expect(await caught(action())).toMatchObject({ name: 'AssetActionError', code });
    }
    expect(channel.asked).toEqual([]);
  });

  it('asks for no batch of more assets than Core can take, whether or not they are different ones', async () => {
    const core = fs.readFileSync(new URL('../native/creatorcrate-native/src/persistence/assets/batch.rs', import.meta.url), 'utf8');
    expect(Number(/pub const MEMBERS: usize = ([\d_]+);/.exec(core)[1].replaceAll('_', ''))).toBe(MAX_BATCH_ASSETS);

    const coordinator = createProjectOperationCoordinator();
    const batches = (client, ids) => {
      const names = ids.map(() => 'x');
      return [
        () => client.moveAssets(7, ids, 3), () => client.copyAssets(7, ids, 3), () => client.deleteAssets(7, ids),
        () => client.inspectRenames(7, ids, names),
        () => client.renameAssets(7, ids, { renames: ids.map((assetId) => ({ assetId, basename: 'x' })) }),
      ];
    };
    const channel = channelOf();
    for (const ids of [Array(MAX_BATCH_ASSETS + 1).fill(5), Array.from({ length: MAX_BATCH_ASSETS + 1 }, (_, at) => at + 1)]) {
      for (const ask of batches(over(channel, coordinator), ids)) {
        // eslint-disable-next-line no-await-in-loop
        expect(await caught(ask())).toMatchObject({ name: 'AssetActionError', code: 'INVALID_ASSET_SELECTION' });
      }
    }
    expect([channel.asked, channel.admit.mock.calls, channel.held, coordinator.isActive(7)]).toEqual([[], [], 0, false]);

    const most = Array.from({ length: MAX_BATCH_ASSETS }, (_, at) => at + 1);
    const allowed = channelOf({ operation: 'move_batch', outcome: 'done', count: most.length, ids: null });
    expect(await over(allowed).moveAssets(7, most, 3)).toMatchObject({ movedCount: MAX_BATCH_ASSETS });
    expect(allowed.asked[0].assets).toHaveLength(MAX_BATCH_ASSETS);
  });

  it('tells what Core established and nothing more', async () => {
    const ended = (outcome, code = null) => ({ operation: 'rename', outcome, code, id: 5, asset: null });
    const authority = new WorkerErrorResponse({ code: 'csrf_invalid', message: 'no' });
    for (const [answer, expected] of [
      [ended('refused', 'DESTINATION_CONFLICT'), { name: 'AssetActionError', code: 'DESTINATION_CONFLICT' }],
      [ended('refused', 'NATIVE_PATH_PENDING'), { name: 'AssetActionError', code: 'NATIVE_PATH_PENDING' }],
      [ended('refused', 'MARKER_MISMATCH'), { name: 'ProjectOwnershipError', code: 'MARKER_MISMATCH' }],
      [ended('refused', 'constructor'), { disposition: 'uncertain' }],
      [ended('failed'), { name: 'AssetActionError', code: 'FILESYSTEM_OPERATION_FAILED' }],
      [ended('recovery_required'), { name: 'AssetActionError', code: 'RECOVERY_REQUIRED' }],
      [ended('unknown'), { disposition: 'uncertain' }],
      [ended('done'), { disposition: 'uncertain' }],
      [done('move'), { disposition: 'uncertain' }],
      [done('rename', 6), { disposition: 'uncertain' }],
      [{ after: new Error('lost') }, { disposition: 'uncertain' }],
      [{ before: new Error('ended') }, { disposition: 'not_performed', busy: false }],
      [{ before: Object.assign(new Error('full'), { code: 'native_busy' }) }, { disposition: 'not_performed', busy: true }],
    ]) {
      const channel = channelOf(answer);
      // eslint-disable-next-line no-await-in-loop
      expect(await caught(over(channel).renameAsset(7, 5, 'x.png'))).toMatchObject(expected);
      expect(channel.held).toBe(0);
    }
    expect(await caught(over(channelOf({ before: authority })).renameAsset(7, 5, 'x.png'))).toBe(authority);
    // Without Core nothing is renamed, by nobody.
    const alone = createAssetActionClient({ changes, projectOperationCoordinator: createProjectOperationCoordinator() });
    expect(await caught(alone.renameAsset(7, 5, 'x.png'))).toMatchObject({ disposition: 'not_performed' });
  });

  it('is refused at once beside an operation of this process, and refuses one', async () => {
    const coordinator = createProjectOperationCoordinator();
    const [processing, renaming] = [deferred(), deferred()];
    const channel = channelOf(done('rename'), { ...done('rename'), wait: renaming.wait });
    const client = over(channel, coordinator);
    const running = coordinator.runAsync(7, () => processing.wait);
    expect(await caught(client.renameAsset(7, 5, 'x.png'))).toMatchObject({ code: 'PROJECT_BUSY' });
    await client.renameAsset(9, 5, 'x.png');
    expect(channel.asked.map(({ project }) => project)).toEqual([9]);
    processing.end();
    await running;
    await letGo();

    const renamed = client.renameAsset(7, 5, 'x.png');
    expect(coordinator.isActive(7)).toBe(true);
    expect(() => coordinator.run(7, () => {})).toThrow(expect.objectContaining({ code: 'PROJECT_OPERATION_IN_PROGRESS' }));
    renaming.end();
    await renamed;
    expect(coordinator.isActive(7)).toBe(false);
    expect(coordinator.run(7, () => 'free')).toBe('free');
  });

  it('goes on beside other actions of Core on the same project, which hold it together until the last ends', async () => {
    const coordinator = createProjectOperationCoordinator();
    const [first, second] = [deferred(), deferred()];
    const channel = channelOf({ ...done('rename', 1), wait: first.wait }, { ...done('rename', 2), wait: second.wait }, done('move', 3));
    const client = over(channel, coordinator);
    const running = [client.renameAsset(7, 1, 'a.png'), client.renameAsset(7, 2, 'b.png')];
    // Neither waits for another, and a third ends before both.
    expect(await client.moveAsset(7, 3, UNCATEGORIZED)).toMatchObject({ id: 3 });
    expect(await client.removeMissingAssets(7)).toMatchObject({ removedCount: 0 });
    // But one removal of the project's missing records at a time.
    const removals = [client.removeMissingAssets(7), caught(client.removeMissingAssets(7))];
    expect(await Promise.all(removals)).toMatchObject([{ removedCount: 0 }, { code: 'PROJECT_BUSY' }]);
    first.end();
    await running[0];
    expect(coordinator.isActive(7)).toBe(true);
    second.end();
    await running[1];
    expect(coordinator.isActive(7)).toBe(false);
  });

  it('is never refused for an action of Core that is just giving the project up', async () => {
    const coordinator = createProjectOperationCoordinator();
    const channel = channelOf(...Array.from({ length: 40 }, () => done('rename')));
    const client = over(channel, coordinator);
    let turn = Promise.resolve();
    const all = Array.from({ length: 40 }, (_, at) => {
      for (let n = 0; n < at % 7; n += 1) turn = turn.then(() => {});
      return turn.then(() => client.renameAsset(7, 5, 'x.png'));
    });
    await expect(Promise.all(all)).resolves.toHaveLength(40);
    expect(coordinator.isActive(7)).toBe(false);
  });

  it('does not take the project again before work that waited for it', async () => {
    const coordinator = createProjectOperationCoordinator();
    const [renaming, processing] = [deferred(), deferred()];
    const client = over(channelOf({ ...done('rename'), wait: renaming.wait }, done('rename')), coordinator);
    const renamed = client.renameAsset(7, 5, 'x.png');
    const waited = coordinator.runAsync(7, () => processing.wait);
    renaming.end();
    await renamed;
    expect(await caught(client.renameAsset(7, 5, 'y.png'))).toMatchObject({ code: 'PROJECT_BUSY' });
    processing.end();
    await waited;
    await letGo();
    expect(await client.renameAsset(7, 5, 'y.png')).toMatchObject({ id: 5 });
  });
});
