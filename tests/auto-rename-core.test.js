/**
 * Auto Rename as the application asks for it: the review of a category and its
 * application, carried out by CreatorCrate Core itself with real files, the
 * application's schema and a real worker. What Core does when something changes
 * or fails in between is tested where it does it
 * (native/creatorcrate-native/src/assets/numbering/tests.rs).
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import sharp from 'sharp';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { MAX_BATCH_ASSETS } from '../src/native/asset-action-client.js';
import { AUTO_RENAME_ERROR_CODES as CODES, createAutoRenameClient } from '../src/native/auto-rename-client.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { createSourceAnimationService } from '../src/services/source-animation-service.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';
import { createProjectRepository, createProjectService } from './helpers/project-records.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { openTestDatabase } from './helpers/database.js';
import { archiveProjectRecord } from './helpers/catalogue-records.js';
import { assetActionClientOf, autoRenameClientOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';

describe('Auto Rename', () => {
  let tmpDir;
  let db;
  let assets;
  let projectRepository;
  let ownershipRepository;
  let coordinator;
  let client;
  let project;
  let projectsRoot;
  let root;
  let category;
  let stem;

  const row = (id) => assets.findById(id);
  const at = (relativePath) => path.join(root, relativePath);
  const failure = (code) => expect.objectContaining({ name: 'AutoRenameError', code });
  const code = (promise) => promise.then(() => 'done', (err) => err.code ?? err.message);

  function addCategory(slug, enabled = 1) {
    return db.prepare(`INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
      VALUES (?, ?, ?, 90, ?) RETURNING *`).get(project.id, slug, slug, enabled);
  }

  // An asset of the category with its file, recorded as the file is.
  function asset(name, { content = name, categoryId = category.id, directory = category.directory_slug } = {}) {
    const relativePath = directory ? `${directory}/${name}` : name;
    fs.mkdirSync(path.dirname(at(relativePath)), { recursive: true });
    fs.writeFileSync(at(relativePath), content);
    const stat = fs.statSync(at(relativePath));
    const filename = path.posix.basename(name);
    const extension = path.posix.extname(filename).slice(1).toLowerCase();
    return assets.upsert(project.id, relativePath, {
      filename,
      extension,
      mimeType: { png: 'image/png', webp: 'image/webp', kra: 'application/x-krita' }[extension] ?? 'application/octet-stream',
      sizeBytes: stat.size,
      modifiedAt: stat.mtime.toISOString(),
      categoryId,
      nestedPath: path.posix.dirname(name) === '.' ? '' : path.posix.dirname(name),
    });
  }

  const review = (order, selectedAssetIds, categoryId = category.id) => client.buildPlan({
    projectId: project.id, categoryId, orderedAssetIds: order.map((item) => item.id ?? item), selectedAssetIds: selectedAssetIds?.map((item) => item.id ?? item),
  });
  const files = (directory = category.directory_slug) => fs.readdirSync(at(directory), { withFileTypes: true })
    .filter((entry) => entry.isFile()).map((entry) => `${entry.name}=${fs.readFileSync(at(`${directory}/${entry.name}`), 'utf8')}`).sort();
  const everything = () => ({ files: files(), rows: db.prepare('SELECT * FROM assets ORDER BY id').all() });
  const activity = () => db.prepare("SELECT event, message, context_json FROM application_logs WHERE kind = 'activity' AND subsystem = 'assets' ORDER BY id").all();

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-auto-rename-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    projectRepository = createProjectRepository(db);
    ownershipRepository = createProjectDirectoryOwnershipRepository(db);
    assets = createAssetRepository(db);
    const projects = createProjectService(db, projectsRoot, {
      assetCategoryService: createAssetCategoryService(createAssetCategoryRepository(db)),
      projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
    });
    coordinator = createProjectOperationCoordinator();
    client = autoRenameClientOf(db, projectsRoot, { projectOperationCoordinator: coordinator });
    project = projects.create({ title: 'Dragon Poster', description: '', notes: '', status: 'tbd' });
    root = resolveProjectDir(projectsRoot, project.project_dir);
    category = addCategory('sheets');
    stem = `${project.slug}-sheets`;
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('numbers a whole category in the order given, and gives its files the names it told', async () => {
    const nested = asset('nested/z.PNG', { content: 'first' });
    const plain = asset('a.kra', { content: 'second' });
    const release = db.prepare('INSERT INTO releases (project_id, title) VALUES (?, ?) RETURNING id').get(project.id, 'r');
    db.prepare("INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?, ?, 'primary', 7)").run(release.id, plain.id);
    db.prepare('INSERT INTO project_primary_images (project_id, asset_id) VALUES (?, ?)').run(project.id, plain.id);
    const before = everything();
    const plan = await review([nested, plain]);
    expect(plan).toMatchObject({
      projectId: project.id,
      categoryId: category.id,
      category: { id: category.id, displayName: 'sheets', directorySlug: 'sheets' },
      orderedAssetIds: [nested.id, plain.id],
      selectedAssetIds: null,
      canApply: true,
      counts: { selected: 2, rename: 2, unchanged: 0, blocked: 0 },
    });
    expect(plan.items[0]).toMatchObject({
      assetId: nested.id,
      status: 'rename',
      reason: null,
      currentRelativePath: 'sheets/nested/z.PNG',
      proposedRelativePath: `sheets/nested/${stem}-01.PNG`,
      currentFilename: 'z.PNG',
      proposedFilename: `${stem}-01.PNG`,
      presenceState: 'present',
      sizeBytes: 5,
    });
    expect(everything()).toEqual(before);

    await expect(client.applyPlan(project.id, plan.token)).resolves.toEqual({
      renamed: 2,
      unchanged: 0,
      selected: 2,
      items: [
        { assetId: nested.id, previousRelativePath: 'sheets/nested/z.PNG', relativePath: `sheets/nested/${stem}-01.PNG`, status: 'rename' },
        { assetId: plain.id, previousRelativePath: 'sheets/a.kra', relativePath: `sheets/${stem}-02.kra`, status: 'rename' },
      ],
    });
    expect(files()).toEqual([`${stem}-02.kra=second`]);
    expect(files('sheets/nested')).toEqual([`${stem}-01.PNG=first`]);
    expect(row(nested.id)).toMatchObject({ relative_path: `sheets/nested/${stem}-01.PNG`, nested_path: 'nested', category_id: category.id });
    expect(db.prepare('SELECT asset_id, sort_order FROM release_assets').all()).toEqual([{ asset_id: plain.id, sort_order: 7 }]);
    expect(db.prepare('SELECT asset_id FROM project_primary_images').pluck().all()).toEqual([plain.id]);
    expect(activity()).toEqual([{ event: 'asset.bulk_renamed', message: 'Assets renamed.', context_json: '{"assetCount":2}' }]);
    // What was applied is not applied again, and a second review finds nothing to do.
    await expect(client.applyPlan(project.id, plan.token)).rejects.toEqual(failure(CODES.STALE_PLAN));
    const again = await review([nested, plain]);
    expect(again).toMatchObject({ canApply: false, counts: { rename: 0, unchanged: 2 } });
    await expect(client.applyPlan(project.id, again.token)).rejects.toEqual(failure(CODES.NO_CHANGES));
  });

  it('numbers the selected files alone, each blocked one keeping its number', async () => {
    const [a, b, c, d, e] = ['a.png', 'b.png', 'c.png', 'd.png', 'e.png'].map((name) => asset(name));
    db.prepare('UPDATE assets SET is_present = 0 WHERE id = ?').run(c.id);
    const plan = await review([a, b, c, d, e], [e, c]);
    expect(plan.selectedAssetIds).toEqual([c.id, e.id]);
    expect(plan.items.map(({ status, reason, proposedFilename }) => [status, reason, proposedFilename])).toEqual([
      ['unchanged', null, 'a.png'], ['unchanged', null, 'b.png'], ['blocked', 'missing', null], ['unchanged', null, 'd.png'], ['rename', null, `${stem}-02.png`],
    ]);
    expect(plan).toMatchObject({ canApply: false, counts: { selected: 2, rename: 1, unchanged: 0, blocked: 1 } });
    await expect(client.applyPlan(project.id, plan.token)).rejects.toEqual(failure(CODES.PLAN_BLOCKED));
    // Of the whole category, one that is missing takes no number.
    expect((await review([c, a, b, d, e])).items.map((item) => item.proposedFilename))
      .toEqual([null, `${stem}-01.png`, `${stem}-02.png`, `${stem}-03.png`, `${stem}-04.png`]);

    const chosen = await review([a, b, c, d, e], [d, a]);
    await expect(client.applyPlan(project.id, chosen.token)).resolves.toMatchObject({ renamed: 2, unchanged: 0, selected: 2 });
    expect(files()).toEqual(['b.png=b.png', 'c.png=c.png', `${stem}-01.png=a.png`, `${stem}-02.png=d.png`, 'e.png=e.png'].sort());
  });

  it('has files take each other\'s names, in twos and in a circle', async () => {
    const order = [2, 3, 1, 5, 4].map((number) => asset(`${stem}-0${number}.png`, { content: `was ${number}` }));
    const plan = await review(order);
    expect(plan.counts).toEqual({ selected: 5, rename: 5, unchanged: 0, blocked: 0 });
    await client.applyPlan(project.id, plan.token);
    expect(files()).toEqual([2, 3, 1, 5, 4].map((number, index) => `${stem}-0${index + 1}.png=was ${number}`));
    expect(order.map(({ id }) => row(id).relative_path)).toEqual([1, 2, 3, 4, 5].map((number) => `sheets/${stem}-0${number}.png`));
  });

  it('tells what is in the way of a name', async () => {
    const [a, b, c] = ['a.png', 'b.png', 'c.png'].map((name) => asset(name));
    asset(`${stem}-01.png`, { categoryId: null });
    fs.rmSync(at(`sheets/${stem}-01.png`));
    fs.writeFileSync(at(`sheets/${stem}-02.png`), 'there');
    fs.writeFileSync(at(`sheets/${stem.toUpperCase()}-03.PNG`), 'there');
    expect((await review([a, b, c])).items.map((item) => item.reason)).toEqual(['database-conflict', 'filesystem-conflict', 'case-conflict']);
  });

  it('refuses what is no order of the whole category, and no category that can be numbered', async () => {
    const [a, b] = ['a.png', 'b.png'].map((name) => asset(name));
    const other = asset('o.png', { categoryId: null, directory: '' });
    for (const order of [[a], [a, b, other], [a, a], [a, 99999], [], [0], ['1']]) expect(await code(review(order))).toBe(CODES.ORDER_INVALID);
    for (const selected of [[other], [a, a], [-1]]) expect(await code(review([a, b], selected))).toBe(CODES.ORDER_INVALID);
    expect(await code(review(Array.from({ length: MAX_BATCH_ASSETS + 1 }, (_, index) => index + 1)))).toBe(CODES.ORDER_INVALID);
    expect(await code(review([a, b], undefined, null))).toBe(CODES.CATEGORY_REQUIRED);
    expect(await code(review([a, b], undefined, 'x'))).toBe(CODES.CATEGORY_INVALID);
    expect(await code(review([a, b], undefined, 99999))).toBe(CODES.CATEGORY_INVALID);
    expect(await code(review([a, b], undefined, addCategory('off', 0).id))).toBe(CODES.CATEGORY_DISABLED);
    expect(await code(review([a, b], undefined, addCategory('none').id))).toBe(CODES.CATEGORY_EMPTY);
    expect(await code(client.buildPlan({ projectId: '1' }))).toBe(CODES.INVALID_PROJECT_ID);
    expect(await code(client.buildPlan({ projectId: 987654, categoryId: category.id, orderedAssetIds: [1] }))).toBe(CODES.PROJECT_NOT_FOUND);
    const { token } = await review([a, b]);
    archiveProjectRecord(db, project.id);
    expect(await code(review([a, b]))).toBe(CODES.PROJECT_ARCHIVED);
    expect(await code(client.applyPlan(project.id, token))).toBe(CODES.STALE_PLAN);
    expect(files()).toEqual(['a.png=a.png', 'b.png=b.png']);
  });

  it('applies no token but the one of this review', async () => {
    const [a, b] = ['a.png', 'b.png'].map((name) => asset(name));
    const { token } = await review([a, b]);
    const before = everything();
    const [prefix, named, signature] = token.split('.');
    const naming = (value) => `${prefix}.${Buffer.from(JSON.stringify(value)).toString('base64url')}.${signature}`;
    const forged = [
      null, '', 'x', named, `${token}.x`, `${prefix}.${named}`, `cc-auto-rename-h1.${named}.${signature}`, `${prefix}.${named}=.${signature}`,
      `${prefix}.${named}.${signature.slice(0, -1)}`, `${prefix}.${named}.${(await review([b, a])).token.split('.')[2]}`,
      naming([project.id, category.id, [b.id, a.id], null]), naming([project.id, category.id, [a.id, b.id], [a.id]]), naming([project.id, category.id, [a.id], null]),
      naming([project.id, category.id, 'x', null]), naming(null),
    ];
    for (const other of forged) expect(await code(client.applyPlan(project.id, other)), String(other)).toBe(CODES.STALE_PLAN);
    expect(await code(client.applyPlan(project.id + 1, token))).toBe(CODES.STALE_PLAN);
    expect(everything()).toEqual(before);
    // Another client, as after a restart, applies it: the signature is Core's.
    await expect(autoRenameClientOf(db, projectsRoot).applyPlan(project.id, token)).resolves.toMatchObject({ renamed: 2 });
  });

  describe('of files that were changed outside of the application', () => {
    // The application's own request-time reconciliation, as an image request does it.
    const images = () => createSourceAnimationService({
      assetRepository: assets, projectRepository, projectsRoot, projectDirectoryOwnershipRepository: ownershipRepository,
    });
    const image = (color, format = 'png') => sharp({ create: { width: 9, height: 7, channels: 3, background: color } })[format]().toBuffer();
    let order;

    beforeEach(async () => {
      order = [];
      for (const [name, format] of [['a.png', 'png'], ['b.webp', 'webp'], ['c.png', 'png']]) order.push(asset(name, { content: await image('#204060', format) }));
      await new Promise((resolve) => { setTimeout(resolve, 15); });
      fs.writeFileSync(at('sheets/a.png'), await image('#ffeedd'));
      fs.writeFileSync(at('sheets/b.webp'), await image('#ddeeff', 'webp'));
    });

    it('applies a review once the application has brought their records up to date', async () => {
      for (const selected of [undefined, order.slice(0, 2)]) {
        const plan = await review(order, selected);
        const service = images();
        for (const { id } of order.slice(0, 2)) {
          const known = row(id);
          const reconciled = service.reconcileSource(known);
          if (selected === undefined) expect(reconciled).toMatchObject({ source_generation: known.source_generation + 1 });
        }
        // The same review, whose items now tell the records as they are.
        const later = await review(order, selected);
        expect(later.token).toBe(plan.token);
      }
      const { token } = await review(order);
      await expect(client.applyPlan(project.id, token)).resolves.toMatchObject({ renamed: 3 });
      expect(order.map(({ id }) => row(id).relative_path)).toEqual([`sheets/${stem}-01.png`, `sheets/${stem}-02.webp`, `sheets/${stem}-03.png`]);
      expect(row(order[0].id).size_bytes).toBe(fs.statSync(at(`sheets/${stem}-01.png`)).size);
    });

    it('applies it where a legacy animation state becomes known after the review', async () => {
      const [, webp] = order;
      images().reconcileSource(row(webp.id));
      db.prepare('UPDATE assets SET source_animated = NULL WHERE id = ?').run(webp.id);
      const { token } = await review(order);
      expect(images().ensureKnown(row(webp.id)).source_animated).toBe(0);
      await expect(client.applyPlan(project.id, token)).resolves.toMatchObject({ renamed: 3 });
    });

    it('refuses it where a file changes again after the review, whatever its record says', async () => {
      const { token } = await review(order);
      images().reconcileSource(row(order[0].id));
      await new Promise((resolve) => { setTimeout(resolve, 15); });
      fs.writeFileSync(at('sheets/a.png'), await image('#000000'));
      images().reconcileSource(row(order[0].id));
      const before = everything();
      await expect(client.applyPlan(project.id, token)).rejects.toEqual(failure(CODES.STALE_PLAN));
      expect(everything()).toEqual(before);
    });
  });

  it('puts every file back where Core cannot record the names', async () => {
    const order = ['a.png', 'b.png'].map((name) => asset(name));
    const { token } = await review(order);
    const before = everything();
    db.exec("CREATE TRIGGER refuse BEFORE UPDATE ON assets BEGIN SELECT RAISE(ABORT, 'injected'); END");
    await expect(client.applyPlan(project.id, token)).rejects.toEqual(failure(CODES.AUTO_RENAME_FAILED));
    expect(everything()).toEqual(before);
    expect(activity()).toEqual([]);
  });

  it('proves the project\'s folder its own for a review and again for its application', async () => {
    const only = asset('a.png');
    const { token } = await review([only]);
    fs.writeFileSync(at('.creatorcrate-owner'), `creatorcrate-owner/1 ${'c'.repeat(64)}\n`);
    for (const asked of [() => review([only]), () => client.applyPlan(project.id, token)]) {
      // eslint-disable-next-line no-await-in-loop
      await expect(asked()).rejects.toEqual(expect.objectContaining({
        code: CODES.PROJECT_OWNERSHIP_UNAVAILABLE, message: 'Project directory belongs to a different project.', details: { ownershipCode: 'MARKER_MISMATCH' },
      }));
    }
    expect(files()).toEqual(['a.png=a.png']);
  });

  it('is refused at once while this process changes files of the project, and a review holds up nothing', async () => {
    const only = asset('a.png');
    const { token } = await review([only]);
    let end;
    const working = coordinator.runAsync(project.id, () => new Promise((resolve) => { end = resolve; }));
    for (const asked of [() => review([only]), () => client.applyPlan(project.id, token)]) {
      // eslint-disable-next-line no-await-in-loop
      await expect(asked()).rejects.toEqual(failure(CODES.PROJECT_BUSY));
    }
    end();
    await working;
    await vi.waitFor(() => expect(coordinator.isActive(project.id)).toBe(false));
    const held = vi.spyOn(coordinator, 'runAsync');
    await review([only]);
    expect(held).not.toHaveBeenCalled();
    await client.applyPlan(project.id, token);
    expect(held).toHaveBeenCalledTimes(1);
    expect(coordinator.isActive(project.id)).toBe(false);
  });

  describe('what Core tells', () => {
    const reads = () => catalogueReadsOf(db).assets;

    it('is no review where the records changed before they were read', async () => {
      const only = asset('a.png');
      const actions = assetActionClientOf(db, projectsRoot);
      const between = createAutoRenameClient({
        actions: {
          async numberAssets(...args) {
            const told = await actions.numberAssets(...args);
            db.prepare("UPDATE assets SET relative_path = 'sheets/z.webp' WHERE id = ?").run(only.id);
            return told;
          },
        },
        reads: reads(),
      });
      expect(await code(between.buildPlan({ projectId: project.id, categoryId: category.id, orderedAssetIds: [only.id] }))).toBe(CODES.PROJECT_BUSY);
    });

    it('is passed on as it is where nothing can be told of the files', async () => {
      const only = asset('a.png');
      const { token } = await review([only]);
      for (const error of [new CatalogueChangeError('uncertain'), new CatalogueChangeError('not_performed')]) {
        const failing = createAutoRenameClient({ actions: { numberAssets: async () => { throw error; } }, reads: reads() });
        // eslint-disable-next-line no-await-in-loop
        await expect(failing.applyPlan(project.id, token)).rejects.toBe(error);
      }
      expect(() => createAutoRenameClient({ reads: reads() })).toThrow(TypeError);
      expect(() => createAutoRenameClient({ actions: assetActionClientOf(db, projectsRoot) })).toThrow(TypeError);
    });
  });
});
