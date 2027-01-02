/**
 * What is done with the files of several assets at once — their movement, copy
 * and deletion, and the renames of a queued Rename with its Preview — asked for
 * through the application's own client and planner and carried out by
 * CreatorCrate Core itself: real files, the application's schema and a real
 * worker. What Core does when something changes or fails in between is tested
 * where it does it (native/creatorcrate-native/src/assets/batch/tests.rs).
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import request from 'supertest';
import { closeDatabase } from '../src/db.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { AssetActionError, UNCATEGORIZED } from '../src/native/asset-action-client.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { createNativeProcessingClient, createProcessingJobs } from '../src/native/processing-client.js';
import { createProcessingRouter } from '../src/routes/processing.js';
import { assetDeleteReviewToken } from '../src/services/asset-delete-review.js';
import { createAssetProcessingScopeService } from '../src/services/asset-processing-scope-service.js';
import { createAssetRenamePlanner } from '../src/services/asset-rename-planner.js';
import { createProjectDirectoryOwnershipVerifier } from '../src/services/project-directory-ownership.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';
import { createProjectRepository, createProjectService } from './helpers/project-records.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { openTestDatabase } from './helpers/database.js';
import { archiveProjectRecord } from './helpers/catalogue-records.js';
import { assetActionClientOf, assetActionsOf } from './helpers/catalogue-changes-core.js';
import { assetCategoriesOf, categoryRecords } from './helpers/category-records.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';

describe('the files of several assets', () => {
  let tmpDir;
  let db;
  let projects;
  let assets;
  let client;
  let planner;
  let project;
  let root;

  const at = (relativePath) => path.join(root, relativePath);
  const row = (id) => assets.findById(id);

  // An asset with its file, whose content is its path unless told otherwise.
  function asset(relativePath, { content = relativePath, project: owner = project, dir = root, ...overrides } = {}) {
    fs.mkdirSync(path.dirname(path.join(dir, relativePath)), { recursive: true });
    if (content !== null) fs.writeFileSync(path.join(dir, relativePath), content);
    const filename = relativePath.split('/').pop();
    return assets.upsert(owner.id, relativePath, {
      filename, extension: filename.split('.').pop(), mimeType: 'application/octet-stream', sizeBytes: 1, modifiedAt: null, ...overrides,
    });
  }

  function category(slug, overrides = {}) {
    const input = { displayName: slug, directorySlug: slug };
    return overrides.enabled === false ? categoryRecords(db).addDisabled(project.id, input) : categoryRecords(db).add(project.id, input, path.join(tmpDir, 'projects'));
  }

  function release(assetId, publishedDate = null) {
    const { id } = db.prepare("INSERT INTO releases (project_id, title, published_date) VALUES (?, 'r', ?) RETURNING id").get(project.id, publishedDate);
    db.prepare('INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?, ?, ?, 3)').run(id, assetId, 'primary');
    return id;
  }

  const activity = () => db.prepare("SELECT event, context_json FROM application_logs WHERE kind = 'activity' AND subsystem = 'assets' ORDER BY id").all()
    .map(({ event, context_json: context }) => [event, JSON.parse(context)]);

  // Every file of the project but its marker, with what it holds.
  function files(dir = root, prefix = '') {
    return fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
      const name = prefix + entry.name;
      if (entry.isDirectory()) return files(path.join(dir, entry.name), `${name}/`);
      if (name === '.creatorcrate-owner') return [];
      return [`${name}=${entry.isFile() ? fs.readFileSync(path.join(dir, entry.name), 'utf8') : 'other'}`];
    }).sort();
  }

  const everything = () => ({ files: files(), rows: db.prepare('SELECT * FROM assets ORDER BY id').all(), logs: activity() });
  // Every change of a row of `assets` fails from here on.
  const refuse = (change) => db.exec(`CREATE TRIGGER refuse_${change} BEFORE ${change} ON assets BEGIN SELECT RAISE(ABORT, 'injected'); END`);

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-batch-'));
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    const projectRepository = createProjectRepository(db);
    assets = createAssetRepository(db);
    projects = createProjectService(db, projectsRoot, {
      assetCategoryService: assetCategoriesOf(db),
      projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
    });
    client = assetActionClientOf(db, projectsRoot);
    planner = createAssetRenamePlanner({
      scopeService: createAssetProcessingScopeService({ reads: catalogueReadsOf(db).assets }), inspectRenames: client.inspectRenames,
    });
    project = projects.create({ title: 'Test Project', description: '', notes: '', status: 'tbd' });
    root = resolveProjectDir(projectsRoot, project.project_dir);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const failure = (code) => expect.objectContaining({ name: 'AssetActionError', code });

  describe('a selection', () => {
    it('is refused as it always was, before Core is asked, where it is none', async () => {
      for (const action of [
        (ids) => client.moveAssets(project.id, ids, UNCATEGORIZED), (ids) => client.copyAssets(project.id, ids, UNCATEGORIZED), (ids) => client.deleteAssets(project.id, ids),
      ]) {
        await expect(action('1')).rejects.toEqual(failure('INVALID_ASSET_SELECTION'));
        await expect(action([1, -1])).rejects.toEqual(failure('INVALID_ASSET_SELECTION'));
        await expect(action([1, '2'])).rejects.toEqual(failure('INVALID_ASSET_SELECTION'));
        await expect(action([])).rejects.toEqual(failure('NO_ASSETS_SELECTED'));
      }
      await expect(client.moveAssets(0, [1], UNCATEGORIZED)).rejects.toEqual(failure('INVALID_PROJECT_ID'));
      await expect(client.moveAssets(project.id, [1], 'uncategorized')).rejects.toEqual(failure('BATCH_PRECHECK_FAILED'));
      await expect(client.copyAssets(project.id, [1], null)).rejects.toEqual(failure('COPY_PRECHECK_FAILED'));
      await expect(client.deleteAssets(project.id, [1], { reviewed: new Map() })).rejects.toEqual(failure('DELETE_REVIEW_INVALID'));
      await expect(client.deleteAssets(project.id, [1], { reviewed: new Map([[1, 'v1.short']]) })).rejects.toEqual(failure('DELETE_REVIEW_INVALID'));

    });

    it('of another project, of an archived one, or of a project that is gone changes nothing', async () => {
      const other = projects.create({ title: 'Other', description: '', notes: '', status: 'tbd' });
      const foreign = asset('foreign.png', { project: other, dir: resolveProjectDir(path.dirname(root), other.project_dir) });
      const own = asset('own.png');
      const target = category('target');
      const before = everything();
      await expect(client.moveAssets(project.id, [own.id, foreign.id], target.id)).rejects.toEqual(failure('BATCH_PRECHECK_FAILED'));
      await expect(client.copyAssets(project.id, [own.id, foreign.id], target.id)).rejects.toEqual(failure('COPY_PRECHECK_FAILED'));
      await expect(client.deleteAssets(project.id, [own.id, foreign.id])).rejects.toEqual(failure('DELETE_PRECHECK_FAILED'));
      await expect(client.deleteAssets(999999, [own.id])).rejects.toEqual(failure('PROJECT_NOT_FOUND'));
      archiveProjectRecord(db, project.id);
      await expect(client.moveAssets(project.id, [own.id], target.id)).rejects.toEqual(failure('PROJECT_ARCHIVED'));
      await expect(client.copyAssets(project.id, [own.id], target.id)).rejects.toEqual(failure('PROJECT_ARCHIVED'));
      await expect(client.deleteAssets(project.id, [own.id])).rejects.toEqual(failure('PROJECT_ARCHIVED'));
      expect(everything()).toEqual(before);
    });
  });

  describe('moveAssets', () => {
    it('moves files into a category and back, their assets staying the same', async () => {
      const target = category('target');
      const [first, second] = [asset('a.png'), asset('deep/down/b.webm', { nestedPath: 'deep/down' })];
      const member = release(first.id);

      expect(await client.moveAssets(project.id, [second.id, first.id], target.id))
        .toEqual({ movedCount: 2, requestedCount: 2, completedAssetIds: [second.id, first.id] });
      expect(files()).toEqual(['target/a.png=a.png', 'target/b.webm=deep/down/b.webm']);
      expect(row(first.id)).toMatchObject({ relative_path: 'target/a.png', category_id: target.id, nested_path: '', mime_type: 'image/png', size_bytes: 5 });
      // A row recorded before videos were known has its type put right.
      expect(row(second.id)).toMatchObject({ relative_path: 'target/b.webm', nested_path: '', extension: 'webm', mime_type: 'video/webm' });
      expect(db.prepare('SELECT asset_id, role, sort_order FROM release_assets WHERE release_id = ?').get(member)).toEqual({ asset_id: first.id, role: 'primary', sort_order: 3 });

      expect(await client.moveAssets(project.id, [first.id], UNCATEGORIZED)).toMatchObject({ movedCount: 1 });
      expect(row(first.id)).toMatchObject({ relative_path: 'a.png', category_id: null });
      expect(activity()).toEqual([
        ['asset.bulk_moved', { assetCount: 2, destinationCategoryId: target.id }], ['asset.bulk_moved', { assetCount: 1, destinationCategoryId: null }],
      ]);
    });

    it('moves nothing where any file, or where it goes, does not allow it', async () => {
      const target = category('target');
      const disabled = category('disabled', { enabled: false });
      const [first, second] = [asset('a.png'), asset('b.png')];
      const [twin, there, gone, missing] = [asset('sub/a.png'), asset('target/c.png', { categoryId: target.id }), asset('gone.png', { content: null }), asset('missing.png')];
      const taken = asset('taken.png');
      asset('target/taken.png', { content: null, categoryId: target.id });
      const occupied = asset('occupied.png');
      fs.writeFileSync(at('target/occupied.png'), 'somebody else');
      db.prepare('UPDATE assets SET is_present = 0 WHERE id = ?').run(missing.id);
      const marker = asset('target/.creatorcrate-owner', { content: 'user content', categoryId: target.id });
      const before = everything();
      const own = fs.readFileSync(at('.creatorcrate-owner'), 'utf8');
      for (const [ids, destination, code] of [
        [[first.id, first.id], target.id, 'BATCH_PRECHECK_FAILED'],
        [[first.id, 999999], target.id, 'BATCH_PRECHECK_FAILED'],
        [[first.id, missing.id], target.id, 'BATCH_PRECHECK_FAILED'],
        [[first.id, gone.id], target.id, 'BATCH_PRECHECK_FAILED'],
        [[first.id, there.id], target.id, 'BATCH_PRECHECK_FAILED'],
        [[first.id], disabled.id, 'BATCH_PRECHECK_FAILED'],
        [[first.id], 999999, 'BATCH_PRECHECK_FAILED'],
        [[marker.id], UNCATEGORIZED, 'BATCH_PRECHECK_FAILED'],
        [[second.id, first.id, twin.id], target.id, 'BATCH_DUPLICATE_DESTINATION'],
        [[first.id, taken.id], target.id, 'BATCH_DESTINATION_CONFLICT'],
        [[first.id, occupied.id], target.id, 'BATCH_DESTINATION_CONFLICT'],
      ]) {
        await expect(client.moveAssets(project.id, ids, destination), code).rejects.toEqual(failure(code));
      }
      expect(everything()).toEqual(before);
      expect(fs.readFileSync(at('.creatorcrate-owner'), 'utf8')).toBe(own);
    });

    it('puts every file back where their assets cannot be recorded, and tells that none moved', async () => {
      const target = category('target');
      const ids = [asset('a.png').id, asset('b.png').id];
      const before = everything();
      refuse('UPDATE');
      await expect(client.moveAssets(project.id, ids, target.id)).rejects.toEqual(expect.objectContaining({
        code: 'BATCH_PARTIAL_FAILURE', batchContext: { movedCount: 0, requestedCount: 2, completedAssetIds: [] },
      }));
      expect(everything()).toEqual(before);
    });
  });

  describe('copyAssets', () => {
    it('makes new assets of whole copies and leaves the originals alone', async () => {
      const target = category('target');
      const [first, second] = [asset('a.png', { content: 'x'.repeat(700_000), sourceAnimated: true }), asset('sub/b.png', { nestedPath: 'sub' })];
      const originals = [row(first.id), row(second.id)];

      const result = await client.copyAssets(project.id, [first.id, second.id], target.id);
      expect(result).toEqual({ copiedCount: 2, requestedCount: 2, copiedAssetIds: [expect.any(Number), expect.any(Number)] });
      const [one, two] = result.copiedAssetIds.map(row);
      const stats = fs.statSync(at('target/a.png'));
      expect(one).toMatchObject({
        project_id: project.id, relative_path: 'target/a.png', category_id: target.id, nested_path: '', filename: 'a.png', extension: 'png',
        mime_type: 'image/png', size_bytes: 700_000, source_animated: 1, source_generation: 0, is_present: 1, missing_since: null, generated_by: null,
      });
      expect(Math.abs(new Date(one.modified_at) - stats.mtime)).toBeLessThanOrEqual(1);
      expect(two).toMatchObject({ relative_path: 'target/b.png', source_animated: null });
      expect(fs.readFileSync(at('target/a.png'), 'utf8')).toBe('x'.repeat(700_000));
      expect([row(first.id), row(second.id)]).toEqual(originals);
      expect(fs.readFileSync(at('sub/b.png'), 'utf8')).toBe('sub/b.png');

      expect(await client.copyAssets(project.id, [second.id], UNCATEGORIZED)).toMatchObject({ copiedCount: 1 });
      expect(activity()).toEqual([
        ['asset.bulk_copied', { assetCount: 2, destinationCategoryId: target.id }], ['asset.copied', { assetCount: 1, destinationCategoryId: null }],
      ]);
    });

    it('copies nothing where any file, or where it goes, does not allow it', async () => {
      const target = category('target');
      const [first, twin] = [asset('a.png'), asset('sub/a.png')];
      const occupied = asset('occupied.png');
      fs.writeFileSync(at('target/occupied.png'), 'somebody else');
      const marker = asset('target/.creatorcrate-owner', { content: 'user content', categoryId: target.id });
      const before = everything();
      for (const [ids, destination, code] of [
        [[first.id, first.id], target.id, 'COPY_PRECHECK_FAILED'],
        [[first.id], 999999, 'COPY_PRECHECK_FAILED'],
        [[marker.id], UNCATEGORIZED, 'COPY_PRECHECK_FAILED'],
        [[first.id, twin.id], target.id, 'COPY_DUPLICATE_DESTINATION'],
        [[first.id, occupied.id], target.id, 'COPY_DESTINATION_CONFLICT'],
        // A copy is a new asset, so its own file is in its way.
        [[first.id], UNCATEGORIZED, 'COPY_DESTINATION_CONFLICT'],
      ]) {
        await expect(client.copyAssets(project.id, ids, destination), code).rejects.toEqual(failure(code));
      }
      expect(everything()).toEqual(before);
    });

    it('keeps no copy that cannot be recorded', async () => {
      const target = category('target');
      const ids = [asset('a.png').id, asset('b.png').id];
      const before = everything();
      refuse('INSERT');
      await expect(client.copyAssets(project.id, ids, target.id)).rejects.toEqual(failure('COPY_FILESYSTEM_OPERATION_FAILED'));
      expect(everything()).toEqual(before);
    });
  });

  describe('deleteAssets', () => {
    it('deletes files with their assets and everything that referred to them', async () => {
      const [first, second, kept] = [asset('a.png'), asset('sub/b.png'), asset('kept.png')];
      const draft = release(first.id);
      expect(await client.deleteAssets(project.id, [second.id, first.id])).toEqual({ deletedCount: 2, requestedCount: 2, deletedAssetIds: [second.id, first.id] });
      expect(files()).toEqual(['kept.png=kept.png']);
      expect([row(first.id), row(second.id)]).toEqual([undefined, undefined]);
      expect(db.prepare('SELECT count(*) AS n FROM release_assets WHERE release_id = ?').get(draft).n).toBe(0);
      await client.deleteAssets(project.id, [kept.id]);
      expect(activity()).toEqual([['asset.bulk_deleted', { assetCount: 2 }], ['asset.deleted', { assetCount: 1 }]]);
      expect(fs.readdirSync(root).filter((name) => name.startsWith('.creatorcrate-delete-'))).toEqual([]);
    });

    it('deletes nothing where one of them must stay or cannot be reached', async () => {
      const [first, published, gone] = [asset('a.png'), asset('published.png'), asset('gone.png', { content: null })];
      const linked = asset('linked.png', { content: null });
      fs.writeFileSync(path.join(tmpDir, 'outside.png'), 'outside');
      fs.symlinkSync(path.join(tmpDir, 'outside.png'), at('linked.png'));
      const escaping = asset('linked.png/../../../outside.png', { content: null });
      release(published.id, '2026-01-01');
      const before = everything();
      for (const [ids, code] of [
        [[first.id, published.id], 'DELETE_PUBLISHED_RELEASE_ASSET'],
        [[published.id], 'DELETE_PUBLISHED_RELEASE_ASSET'],
        [[first.id, first.id], 'DELETE_PRECHECK_FAILED'],
        [[first.id, gone.id], 'DELETE_PRECHECK_FAILED'],
        [[first.id, linked.id], 'DELETE_PRECHECK_FAILED'],
        [[first.id, escaping.id], 'DELETE_PRECHECK_FAILED'],
      ]) {
        await expect(client.deleteAssets(project.id, ids), code).rejects.toEqual(failure(code));
      }
      expect(everything()).toEqual(before);
      expect(fs.readFileSync(path.join(tmpDir, 'outside.png'), 'utf8')).toBe('outside');
    });

    it('puts the files back where their assets cannot be deleted', async () => {
      const ids = [asset('a.png').id, asset('sub/b.png').id];
      const before = everything();
      refuse('DELETE');
      await expect(client.deleteAssets(project.id, ids)).rejects.toEqual(failure('DELETE_DATABASE_OPERATION_FAILED'));
      expect(everything()).toEqual(before);
    });

    it('deletes an asset only in the state its deletion was reviewed in', async () => {
      const [first, second] = [asset('a.png'), asset('b.png')];
      const reviewed = new Map([first, second].map((each) => [each.id, assetDeleteReviewToken(row(each.id))]));
      await client.renameAsset(project.id, second.id, 'c.png');
      const before = everything();
      await expect(client.deleteAssets(project.id, [first.id, second.id], { reviewed })).rejects.toEqual(failure('DELETE_STALE_ASSET'));
      expect(everything()).toEqual(before);
      reviewed.set(second.id, assetDeleteReviewToken(row(second.id)));
      expect(await client.deleteAssets(project.id, [first.id, second.id], { reviewed })).toMatchObject({ deletedCount: 2 });
    });
  });

  it('goes on beside another of Core\'s that concerns other files', async () => {
    const target = category('target');
    const ids = Array.from({ length: 8 }, (_, n) => asset(`${n}.png`).id);
    const results = await Promise.all([
      client.moveAssets(project.id, ids.slice(0, 3), target.id), client.copyAssets(project.id, ids.slice(3, 5), target.id),
      client.deleteAssets(project.id, ids.slice(5, 7)), client.renameAsset(project.id, ids[7], 'renamed.png'),
    ]);
    expect(results).toMatchObject([{ movedCount: 3 }, { copiedCount: 2 }, { deletedCount: 2 }, { filename: 'renamed.png' }]);
    expect(files()).toEqual([
      '3.png=3.png', '4.png=4.png', 'renamed.png=7.png', 'target/0.png=0.png', 'target/1.png=1.png', 'target/2.png=2.png', 'target/3.png=3.png', 'target/4.png=4.png',
    ]);
  });

  // The client whose jobs Core carries out, and what makes a Rename one.
  function renaming() {
    const { client: actions, channel } = assetActionsOf(db, path.join(tmpDir, 'projects'));
    const jobs = createProcessingJobs();
    const processing = createNativeProcessingClient({
      worker: { jobs: true, gated: true },
      channel,
      projects: createProjectRepository(db),
      ownershipVerifier: createProjectDirectoryOwnershipVerifier({
        ownershipRepository: createProjectDirectoryOwnershipRepository(db), projectsRoot: path.join(tmpDir, 'projects'),
      }),
      pollMs: 1,
      jobs,
    });
    return { actions, processing, jobs };
  }
  const ENDED = ['succeeded', 'failed', 'cancelled'];

  describe('a queued Rename', () => {
    const options = (names) => ({ renames: Object.entries(names).map(([assetId, basename]) => ({ assetId: Number(assetId), basename })) });

    // Runs the renames as the application does.
    async function queued(names, order = Object.keys(names).map(Number)) {
      const { actions, processing, jobs } = renaming();
      const id = await processing.submit({
        ...actions.renameJob(project.id, order, options(names)), projectId: project.id, operation: 'rename', assetCount: order.length,
      });
      const progress = [];
      for (;;) {
        // eslint-disable-next-line no-await-in-loop
        const job = await processing.getJob(id);
        if (job.progress) progress.push(job.progress);
        if (ENDED.includes(job.state)) {
          // Its worker has ended too, before another serves the database.
          // eslint-disable-next-line no-await-in-loop
          await jobs.waitForIdle();
          return { job, progress };
        }
        // eslint-disable-next-line no-await-in-loop
        await new Promise((resolve) => { setTimeout(resolve, 2); });
      }
    }

    it('renames each file under its new name and tells how far it is', async () => {
      const [first, second] = [asset('sub/a.PNG'), asset('b.png')];
      const { job, progress } = await queued({ [first.id]: 'x', [second.id]: 'y.z' });
      expect(job).toMatchObject({ state: 'succeeded', result: { requestedCount: 2, changedCount: 2 }, progress: { completed: 2, total: 2 }, error: null });
      expect(progress.at(-1)).toEqual({ completed: 2, total: 2 });
      expect(progress.map(({ completed }) => completed)).toEqual(progress.map(({ completed }) => completed).toSorted());
      expect(files()).toEqual(['sub/x.PNG=sub/a.PNG', 'y.z.png=b.png']);
      expect(row(first.id)).toMatchObject({ relative_path: 'sub/x.PNG', extension: 'png' });
      expect(activity()).toEqual([['asset.renamed', {}], ['asset.renamed', {}]]);
    });

    it('has files take each other\'s names', async () => {
      const ids = ['a', 'b', 'c', 'd'].map((name) => asset(`${name}.png`).id);
      const member = release(ids[0]);
      const names = { [ids[0]]: 'b', [ids[1]]: 'c', [ids[2]]: 'a', [ids[3]]: 'e' };
      const plan = await planner.planRename(project.id, { type: 'selected', assetIds: ids }, options(names));
      expect(plan.items.map((item) => item.status)).toEqual(['ready', 'ready', 'ready', 'ready']);
      expect((await queued(names)).job.state).toBe('succeeded');
      expect(files()).toEqual(['a.png=c.png', 'b.png=a.png', 'c.png=b.png', 'e.png=d.png']);
      expect(ids.map((id) => row(id).relative_path)).toEqual(['b.png', 'c.png', 'a.png', 'e.png']);
      expect(db.prepare('SELECT asset_id FROM release_assets WHERE release_id = ?').get(member).asset_id).toBe(ids[0]);
    });

    it('renames none where one cannot be, and says no more than that it failed', async () => {
      const ids = ['a', 'b'].map((name) => asset(`${name}.png`).id);
      fs.writeFileSync(at('there.png'), 'somebody else');
      const before = everything();
      const occupied = await queued({ [ids[0]]: 'x', [ids[1]]: 'there' });
      expect(occupied.job).toMatchObject({ state: 'failed', result: null, error: { code: 'PROCESSING_FAILED', message: 'Processing failed.' } });
      refuse('UPDATE');
      const unrecorded = await queued({ [ids[0]]: 'x', [ids[1]]: 'y' });
      expect(unrecorded.job).toMatchObject({ state: 'failed', error: { code: 'PROCESSING_FAILED' } });
      expect(everything()).toEqual(before);
    });

    it('needs a mapping of exactly the selected assets', async () => {
      const renamed = async (ids, mapping) => client.renameJob(project.id, ids, mapping).plan();
      const ids = ['a', 'b'].map((name) => asset(`${name}.png`).id);
      for (const mapping of [
        null, {}, { renames: [] }, options({ [ids[0]]: 'x' }), options({ [ids[0]]: 'x', [ids[1]]: 'y', 99: 'z' }),
        { renames: [{ assetId: ids[0], basename: 'x' }, { assetId: ids[0], basename: 'y' }] }, { renames: [{ assetId: ids[0], basename: 'x' }, { assetId: ids[1], basename: 1 }] },
      ]) await expect(renamed(ids, mapping)).rejects.toEqual(failure('INVALID_RENAME_MAPPING'));
      await expect(renamed([], { renames: [] })).rejects.toEqual(failure('INVALID_RENAME_MAPPING'));
      expect(files()).toEqual(['a.png=a.png', 'b.png=b.png']);
    });
  });

  // The processing routes as the application composes them.
  describe('the Rename routes', () => {
    let app;
    // What the planning of a job waits for before it begins.
    let held;

    beforeEach(() => {
      held = Promise.resolve();
      const { actions, processing } = renaming();
      const projectRepository = createProjectRepository(db);
      const unused = { listWatermarks() {}, getDefaultWatermarkId() {}, setDefaultWatermarkId() {}, getScaleMap() {}, replaceScaleMap() {}, listPresets() {} };
      app = express();
      app.use(express.json());
      app.use(createProcessingRouter({
        projectService: { find: async (id) => projectRepository.findById(id) ?? null },
        assetReads: catalogueReadsOf(db).assets,
        assetProcessingScopeService: createAssetProcessingScopeService({ reads: catalogueReadsOf(db).assets }),
        assetProcessingPlanner: {},
        assetProcessingService: {},
        assetRenamePlanner: planner,
        assetRenameJob: (...given) => {
          const job = actions.renameJob(...given);
          return { ...job, plan: async (context) => { await held; return job.plan(context); } };
        },
        watermarkService: unused, watermarkDefaultService: unused, watermarkScaleMapService: unused, processingPresetService: unused,
        processingClient: processing,
      }));
    });

    const post = (route, body) => request(app).post(route).send(body);
    const rename = (mode, names) => post(`/projects/${project.id}/assets/processing/rename/${mode}`, {
      scope: { type: 'selected', assetIds: names.map(([{ id }]) => id) },
      options: { renames: names.map(([{ id }, basename]) => ({ assetId: id, basename })) },
    });
    async function ended(jobId) {
      let job;
      await vi.waitFor(async () => {
        ({ body: { job } } = await request(app).get(`/processing/jobs/${jobId}`).expect(200));
        expect(['succeeded', 'failed', 'cancelled']).toContain(job.state);
      }, { timeout: 20_000, interval: 20 });
      return job;
    }

    it('plans, applies and polls one job to its end', async () => {
      const [first, second] = [asset('sub/a.PNG'), asset('b.png')];
      const before = everything();
      const planned = await rename('plan', [[first, 'x'], [second, 'y']]).expect(200);
      expect(planned.body).toMatchObject({ ok: true, operation: 'rename', plan: { counts: { total: 2, changed: 2 } } });
      expect(everything()).toEqual(before);

      const applied = await rename('apply', [[first, 'x'], [second, 'y']]).expect(202);
      expect(applied.body).toEqual({ ok: true, operation: 'rename', jobId: expect.any(String) });
      expect(await ended(applied.body.jobId)).toMatchObject({
        id: applied.body.jobId, state: 'succeeded', error: null,
        result: { result: { requestedCount: 2, changedCount: 2 }, refreshUrl: `/projects/${project.id}/assets` },
      });
      expect(files()).toEqual(['sub/x.PNG=sub/a.PNG', 'y.png=b.png']);
      await post(`/processing/jobs/${applied.body.jobId}/cancel`).expect(409);
    });

    it('refuses what cannot be planned before there is a job, and fails one that Core refuses once it runs', async () => {
      const own = asset('a.png');
      fs.writeFileSync(at('there.png'), 'somebody else');
      const refused = await rename('apply', [[own, 'there']]).expect(409);
      expect(refused.body.error.code).toBe('DESTINATION_CONFLICT');

      // The name is taken between the plan and the job.
      const release = holding();
      const applied = await rename('apply', [[own, 'free']]).expect(202);
      fs.writeFileSync(at('free.png'), 'somebody else');
      release();
      expect(await ended(applied.body.jobId)).toMatchObject({ state: 'failed', result: null, error: { code: 'PROCESSING_FAILED', message: 'Processing failed.' } });
      expect(files()).toEqual(['a.png=a.png', 'free.png=somebody else', 'there.png=somebody else']);
      expect(row(own.id).relative_path).toBe('a.png');
    });

    it('cancels a job that waits, whose files then keep their names', async () => {
      const own = asset('a.png');
      const release = holding();
      const applied = await rename('apply', [[own, 'x']]).expect(202);
      const cancelled = await post(`/processing/jobs/${applied.body.jobId}/cancel`).expect(200);
      expect(cancelled.body.job.id).toBe(applied.body.jobId);
      release();
      expect(await ended(applied.body.jobId)).toMatchObject({ state: 'cancelled', result: null, error: null });
      expect(files()).toEqual(['a.png=a.png']);
    });

    // Holds up the planning of the jobs that follow until it is released.
    function holding() {
      let release;
      held = new Promise((resolve) => { release = resolve; });
      return release;
    }
  });

  it('does not offer the Rename routes in silence without the job that carries a Rename out', () => {
    const unused = { listWatermarks() {}, getDefaultWatermarkId() {}, setDefaultWatermarkId() {}, getScaleMap() {}, replaceScaleMap() {}, listPresets() {} };
    const router = (overrides) => () => createProcessingRouter({
      projectService: { find() {} }, assetReads: { category() {} }, assetProcessingScopeService: { resolveAssetProcessingScope() {} },
      assetProcessingPlanner: {}, assetProcessingService: {}, assetRenamePlanner: planner,
      watermarkService: unused, watermarkDefaultService: unused, watermarkScaleMapService: unused, processingPresetService: unused,
      ...overrides,
    });
    const processingClient = Object.fromEntries(['submit', 'getJob', 'getJobReport', 'cancel', 'reserveSubmission'].map((name) => [name, () => {}]));
    expect(router({ processingClient })).toThrow(/assetRenameJob is required to offer rename/);
    expect(router({ processingClient, assetRenameJob: client.renameJob })).not.toThrow();
    expect(router({ assetRenameJob: client.renameJob })).toThrow(/processingClient is required/);
  });

  describe('the Preview of a Rename', () => {
    const plan = (names, assetIds = names.map(([{ id }]) => id)) => planner.planRename(
      project.id, { type: 'selected', assetIds }, { renames: names.map(([{ id }, basename]) => ({ assetId: id, basename })) },
    );

    it('plans the names in the order of the selection, with the extension each file has', async () => {
      const [first, second] = [asset('sub/first.PNG'), asset('second.tar.gz')];
      const before = everything();
      const planned = await planner.planRename(project.id, { type: 'selected', assetIds: [second.id, first.id] }, {
        renames: [{ assetId: String(first.id), basename: 'one' }, { assetId: second.id, basename: 'two' }],
      });
      expect(planned).toEqual({
        operation: 'rename',
        projectId: project.id,
        scope: { type: 'selected', assetIds: [second.id, first.id] },
        assetIds: [second.id, first.id],
        options: { renames: [{ assetId: second.id, basename: 'two' }, { assetId: first.id, basename: 'one' }] },
        counts: { total: 2, eligible: 2, changed: 2, unchanged: 0, skipped: 0, conflicts: 0, destructive: 0 },
        items: [
          expect.objectContaining({ plannedDestination: { relativePath: 'two.gz', filename: 'two.gz', extension: 'gz', action: 'rename-in-place' } }),
          {
            assetId: first.id, relativePath: 'sub/first.PNG', filename: 'first.PNG', eligible: true, operationEligibility: 'supported', status: 'ready',
            reasonCode: null, reason: null, conflicts: [], sourceAction: null, destructive: false, changed: true, proposedBasename: 'one',
            plannedDestination: { relativePath: 'sub/one.PNG', filename: 'one.PNG', extension: 'png', action: 'rename-in-place' },
          },
        ],
      });
      expect(everything()).toEqual(before);
    });

    it('tells of each file why it cannot have its name', async () => {
      const own = Object.fromEntries(['invalid', 'long', 'same', 'Case', 'indexed', 'occupied', 'one', 'two', 'accent', 'plain', 'gone', 'marker', 'fine']
        .map((name) => [name, asset(`${name}.png`, name === 'gone' ? { content: null } : {})]));
      asset('recorded.png', { content: null });
      fs.writeFileSync(at('there.png'), 'somebody else');
      const bare = asset('bare');
      const planned = await plan([
        [own.invalid, 'bad/name'], [own.long, 'n'.repeat(253)], [own.same, 'same'], [own.Case, 'case'], [own.indexed, 'recorded'], [own.occupied, 'there'],
        [own.one, 'both'], [own.two, 'Both'], [own.accent, '\u00e9t\u00e9'], [own.plain, 'e\u0301te\u0301'], [own.gone, 'x'], [bare, '.creatorcrate-owner'], [own.fine, 'free'],
      ]);
      expect(planned.items.map(({ status, reasonCode, reason }) => [status, reasonCode, reason])).toEqual([
        ['error', 'INVALID_FILENAME', 'Filename must not contain path separators.'],
        ['error', 'INVALID_FILENAME', expect.stringContaining('255')],
        ['error', 'UNCHANGED_LOCATION', 'New filename is unchanged.'],
        ['error', 'CASE_ONLY_RENAME_UNSUPPORTED', 'Case-only rename is not supported.'],
        ['conflict', 'DESTINATION_CONFLICT', 'Destination path already exists.'],
        ['conflict', 'DESTINATION_CONFLICT', 'Destination path already exists.'],
        ...Array(4).fill(['conflict', 'INTRA_BATCH_DESTINATION_CONFLICT', 'Two or more selected assets would have the same Rename destination.']),
        ['error', 'MISSING_SOURCE', 'Source file does not exist.'],
        ['error', 'INVALID_FILENAME', 'This filename is reserved by CreatorCrate in the project folder.'],
        ['ready', null, null],
      ]);
      expect(planned.counts).toMatchObject({ total: 13, changed: 1, conflicts: 6 });
    });

    it('refuses a mapping that is not one of the selection', async () => {
      const [first, second] = [asset('a.png'), asset('b.png')];
      const ids = [first.id, second.id];
      await expect(plan([[first, 'x']], ids)).rejects.toMatchObject({ code: 'RENAME_MAPPING_SCOPE_MISMATCH', message: `Rename mapping is missing selected asset ${second.id}.` });
      await expect(plan([[first, 'x'], [second, 'y'], [{ id: 999999 }, 'z']], ids)).rejects.toMatchObject({ code: 'RENAME_MAPPING_SCOPE_MISMATCH' });
      await expect(plan([[first, 'x'], [first, 'y']], ids)).rejects.toMatchObject({ code: 'DUPLICATE_RENAME_MAPPING' });
      await expect(plan([[{ id: 0 }, 'x']], ids)).rejects.toMatchObject({ code: 'INVALID_RENAME_MAPPING' });
      await expect(planner.planRename(project.id, { type: 'directory', relativePath: '' }, { renames: [] })).rejects.toMatchObject({ code: 'RENAME_REQUIRES_SELECTED_SCOPE' });
      await expect(planner.planRename(project.id, { type: 'selected', assetIds: ids }, { renames: [] })).rejects.toMatchObject({ code: 'INVALID_RENAME_MAPPING' });
    });

    it('tells what refuses all of it, and that nothing was changed where it was not answered', async () => {
      const own = asset('a.png');
      const unanswered = createAssetRenamePlanner({
        scopeService: { resolveAssetProcessingScope: () => ({ scope: {}, assetIds: [own.id], assets: [row(own.id)] }) },
        inspectRenames: async () => { throw new CatalogueChangeError('uncertain'); },
      });
      await expect(unanswered.planRename(project.id, { type: 'selected', assetIds: [own.id] }, { renames: [{ assetId: own.id, basename: 'x' }] }))
        .rejects.toMatchObject({ name: 'CatalogueChangeError', disposition: 'not_performed' });
      for (const code of ['PROJECT_BUSY', 'INVALID_ASSET_SELECTION']) {
        const refused = createAssetRenamePlanner({
          scopeService: { resolveAssetProcessingScope: () => ({ scope: {}, assetIds: [own.id], assets: [row(own.id)] }) },
          inspectRenames: async () => { throw new AssetActionError('refused', { code }); },
        });
        // eslint-disable-next-line no-await-in-loop
        await expect(refused.planRename(project.id, { type: 'selected', assetIds: [own.id] }, { renames: [{ assetId: own.id, basename: 'x' }] }))
          .rejects.toMatchObject({ name: 'AssetProcessingError', code });
      }
      // In the words of every other processing operation.
      const protectedFile = createAssetRenamePlanner({
        scopeService: { resolveAssetProcessingScope: () => ({ scope: {}, assetIds: [own.id], assets: [row(own.id)] }) },
        inspectRenames: async () => ['NATIVE_PATH_PENDING'],
      });
      expect((await protectedFile.planRename(project.id, { type: 'selected', assetIds: [own.id] }, { renames: [{ assetId: own.id, basename: 'x' }] })).items)
        .toMatchObject([{
          status: 'error',
          reasonCode: 'NATIVE_PATH_PENDING',
          reason: 'One or more affected files have pending recovery, so nothing was changed. Check Recovery Details for this project first, then try again.',
        }]);
      archiveProjectRecord(db, project.id);
      await expect(plan([[own, 'x']])).rejects.toMatchObject({ name: 'AssetProcessingError', code: 'PROJECT_ARCHIVED' });
    });
  });
});
