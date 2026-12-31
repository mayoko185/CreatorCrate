// Which callers of the real application graph take the native pending-path
// protection once native recovery is composed without native processing, what
// each does at a protected path, and that everything else of the same project
// goes on. Records are seeded as the native owner writes them.
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomBytes } from 'node:crypto';
import { createApp } from './helpers/app.js';
import { assetActionClientOf, autoRenameClientOf } from './helpers/catalogue-changes-core.js';
import { categoryRecords } from './helpers/category-records.js';
import { readLive } from './helpers/catalogue-core.js';
import { coreScansOf } from './helpers/core-scans.js';
import { AUTH_CONFIG, authenticate } from './helpers/auth.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';
import { activeEvidence } from './helpers/processing-recovery-evidence.js';
import { closeDatabase } from '../src/db.js';
import { createNativePendingPaths } from '../src/native/pending-paths.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';

const ROOT_LABEL = 'projects';

describe('native protection in the application graph', () => {
  let tmpDir;
  let db;
  let coordinator;
  let app;
  let agent;
  let csrf;
  let project;
  let root;

  // `permanent` is the application's own composition.
  async function start({ permanent = false } = {}) {
    const composition = {
      pendingPaths: createNativePendingPaths(db, { rootLabel: ROOT_LABEL }),
      createRecovery: () => ({ view: async () => ({ entries: [], next: null }), processingRestricted: async () => false }),
    };
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot: path.join(tmpDir, 'projects'), previewRoot: path.join(tmpDir, 'preview') }, {
      appDataRoot: path.join(tmpDir, 'app'),
      authConfig: AUTH_CONFIG,
      authentication: installationAuthentication('9'.repeat(64)),
      projectOperationCoordinator: coordinator,
      ...(permanent ? {} : { nativeRecoveryComposition: composition }),
    });
    ({ agent, csrfToken: csrf } = await authenticate(app));
  }

  function hold(items, { phase = 'executing', generation } = {}) {
    const id = randomBytes(16).toString('hex');
    const now = Date.now();
    db.prepare(`
      INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir,
        phase, outcome, created_at, updated_at, origin, legacy)
      VALUES (?, ?, 'Fixture', ?, ?, ?, ?, NULL, ?, ?, 'native', NULL)
    `).run(id, generation ?? db.prepare("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'").pluck().get(),
      project.id, ROOT_LABEL, `op-${id}`, phase, now, now);
    items.forEach((item, ordinal) => db.prepare(`
      INSERT INTO native_operation_items (operation_id, ordinal, effect, path, source_path, state, pending)
      VALUES (?, ?, ?, ?, ?, 'applied', 1)
    `).run(id, ordinal, item.effect ?? 'capture', item.path, item.sourcePath ?? null));
    return () => db.prepare("UPDATE native_operations SET phase = 'settled', outcome = 'resolved' WHERE operation_id = ?").run(id);
  }

  const write = (relativePath, bytes = 'bytes') => {
    fs.mkdirSync(path.dirname(path.join(root, relativePath)), { recursive: true });
    fs.writeFileSync(path.join(root, relativePath), bytes);
  };
  const exists = (relativePath) => fs.existsSync(path.join(root, relativePath));
  const assets = () => app.locals.assetScanner.repository;
  const asset = (relativePath) => assets().findByProjectIdAndPath(project.id, relativePath);
  const categories = () => app.locals.projectAssetCategoryService.listForReorder(project.id);
  const category = (slug) => categories().find((row) => row.directory_slug === slug);
  const scan = () => app.locals.assetScanner.scanProjectAssets(project.id);
  // Core scans the application's own database file: the workspace it binds there
  // before anything is held is the one the held operations then belong to.
  const coreScan = () => {
    readLive(db);
    return coreScansOf(db, path.join(tmpDir, 'projects')).scanScheduledProject(project.id);
  };
  const pendingError = expect.objectContaining({ code: 'NATIVE_PATH_PENDING' });
  const post = (url, body = {}) => agent.post(url).set('X-CSRF-Token', csrf).type('form').send({ _csrf: csrf, ...body });
  const noticeOf = (res) => new URL(res.headers.location, 'http://x').searchParams.get('notice');

  async function png(relativePath, color) {
    const sharp = (await import('sharp')).default;
    write(relativePath, await sharp({ create: { width: 32, height: 24, channels: 3, background: color } }).png().toBuffer());
  }

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-native-crossing-'));
    for (const name of ['app', 'projects', 'preview']) fs.mkdirSync(path.join(tmpDir, name));
    db = openTestDatabase(path.join(tmpDir, 'app', 'creatorcrate.db'));
    coordinator = createProjectOperationCoordinator();
    await start();
    const created = await post('/projects', { title: 'Crossing', status: 'tbd', priority: 'normal' }).expect(302);
    project = app.locals.projectService.findById(Number(created.headers.location.replace('/projects/', '')));
    root = path.join(tmpDir, 'projects', project.project_dir);
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('category directories', () => {
    beforeEach(async () => {
      categoryRecords(db).add(project.id, { displayName: 'Extras', directorySlug: 'extras' }, path.join(tmpDir, 'projects'));
      await coreScan();
    });
    const at = (route = '') => `/projects/${project.id}/asset-categories${route}`;

    it('neither creates nor removes a directory native work holds, and answers as it already does', async () => {
      const extras = category('extras');
      // The operation emptied the directory it still has to restore a file to.
      const settle = hold([{ path: 'extras/cover.png' }, { path: 'planned' }]);

      const removal = await post(at(`/${extras.id}/delete`));
      expect(noticeOf(removal)).toBe('category_delete_in_use');
      const creation = await post(at(), { displayName: 'Planned', directorySlug: 'planned' });
      expect(creation.status).toBe(409);
      expect(category('extras')).toBeTruthy();
      expect(exists('extras')).toBe(true);
      expect(category('planned')).toBeUndefined();
      expect(exists('planned')).toBe(false);

      // Another category of the project is unaffected.
      expect(noticeOf(await post(at(), { displayName: 'Free', directorySlug: 'free' }))).toBe('category_added');
      expect(exists('free')).toBe(true);
      expect(noticeOf(await post(at(`/${category('free').id}/delete`)))).toBe('category_deleted');
      expect(exists('free')).toBe(false);

      settle();
      expect(noticeOf(await post(at(`/${extras.id}/delete`)))).toBe('category_deleted');
      expect(exists('extras')).toBe(false);
    });

    it('neither creates, enables nor removes a directory the recovery evidence of a processing run names, in any case of its name', async () => {
      const extras = category('extras');
      const evidence = activeEvidence(db, project.id, { artifactPath: 'Extras/cover.png', sourcePath: 'cover.png', destinationPath: 'ORIGINALS/cover.png' });

      expect(noticeOf(await post(at(`/${extras.id}/delete`)))).toBe('category_delete_in_use');
      expect((await post(at(), { displayName: 'Originals', directorySlug: 'originals' })).status).toBe(409);
      categoryRecords(db).disable(extras.id);
      expect(noticeOf(await post(at(`/${extras.id}/enabled`), { enabled: '1' }))).toBe('category_directory_in_use');
      const page = await agent.get(`/projects/${project.id}/assets?manage_categories=1&notice=category_directory_in_use`);
      expect(page.text).toMatch(/folder is in use or awaiting recovery\. Open Recovery Details for this project and use Check again before trying again\./);
      expect([exists('extras'), exists('originals'), category('originals'), category('extras').enabled]).toEqual([true, false, undefined, 0]);

      evidence.dispensable();
      expect(noticeOf(await post(at(`/${extras.id}/enabled`), { enabled: '1' }))).toBe('category_enabled');
      expect(noticeOf(await post(at(), { displayName: 'Originals', directorySlug: 'originals' }))).toBe('category_added');
      expect(noticeOf(await post(at(`/${extras.id}/delete`)))).toBe('category_deleted');
    });

    it('is refused at once beside this process\'s own work on the project, asking Core for nothing, and gives the project back', async () => {
      const extras = category('extras');
      const before = categories();
      let end;
      const running = coordinator.runAsync(project.id, () => new Promise((resolve) => { end = resolve; }));
      const json = (url, body) => agent.post(url).set('Accept', 'application/json').type('form').send({ _csrf: csrf, ...body });
      for (const [url, body] of [[at(), { displayName: 'New', directorySlug: 'new' }], [at(`/${extras.id}/delete`), {}]]) {
        const res = await json(url, body);
        expect([res.status, res.body.status, res.body.message]).toEqual([409, 'error', expect.stringContaining('Another project operation is already in progress. Nothing was changed')]);
        expect(res.body).not.toHaveProperty('native');
      }
      expect(noticeOf(await post(at(`/${extras.id}/enabled`), { enabled: '1' }))).toBe('category_project_busy');
      expect([categories(), exists('extras'), exists('new')]).toEqual([before, true, false]);
      expect(db.prepare('SELECT COUNT(*) FROM native_operations').pluck().get()).toBe(0);
      end();
      await running;
      while (coordinator.isActive(project.id)) await new Promise((resolve) => { setTimeout(resolve, 1); });

      expect(noticeOf(await post(at(), { displayName: 'New', directorySlug: 'new' }))).toBe('category_added');
      expect(coordinator.isActive(project.id)).toBe(false);
    });
  });

  it('refuses asset actions only at an exact, ancestor or descendant path of a hold', async () => {
    const [first, second] = categories();
    for (const name of ['held.png', 'deep.png', 'free.png', 'gone.png']) write(`${first.directory_slug}/${name}`);
    await coreScan();
    const at = (name) => asset(`${first.directory_slug}/${name}`);
    const core = assetActionClientOf(db, path.join(tmpDir, 'projects'), { projectOperationCoordinator: coordinator });
    const settle = hold([
      { path: `${first.directory_slug}/held.png` },
      { path: `${first.directory_slug}/deep.png/inner` },
      { path: `${second.directory_slug}` },
    ]);

    await expect(core.renameAsset(project.id, at('held.png').id, 'x.png')).rejects.toThrow(pendingError);
    await expect(core.moveAsset(project.id, at('free.png').id, second.id)).rejects.toThrow(pendingError);
    await expect(core.deleteAssets(project.id, [at('deep.png').id])).rejects.toThrow(pendingError);
    await expect(core.moveAssets(project.id, [at('free.png').id], second.id)).rejects.toThrow(pendingError);
    await expect(core.copyAssets(project.id, [at('free.png').id], second.id)).rejects.toThrow(pendingError);
    expect(fs.readdirSync(path.join(root, first.directory_slug)).sort()).toEqual(['deep.png', 'free.png', 'gone.png', 'held.png']);

    // Disjoint work of the same project goes on beside the hold.
    await core.renameAsset(project.id, at('free.png').id, 'renamed.png');
    await core.deleteAssets(project.id, [at('gone.png').id]);
    write('new.png');
    await expect(coreScan()).resolves.toMatchObject({ added: 1, removed: 0 });
    expect(at('renamed.png')).toBeTruthy();

    settle();
    await core.renameAsset(project.id, at('held.png').id, 'x.png');
    expect(exists(`${first.directory_slug}/x.png`)).toBe(true);
  });

  it('refuses Auto Rename for a category with a held member, in any order, and no other category', async () => {
    const [first, second] = categories();
    for (const slug of [first.directory_slug, second.directory_slug]) for (const name of ['b.png', 'a.png', 'c.png']) write(`${slug}/${name}`);
    await coreScan();
    const members = (slug) => ['a.png', 'b.png', 'c.png'].map((name) => asset(`${slug}/${name}`).id);
    hold([{ path: `${first.directory_slug}/b.png` }]);
    const client = autoRenameClientOf(db, path.join(tmpDir, 'projects'), { projectOperationCoordinator: coordinator });
    const apply = async (row, orderedAssetIds) => {
      const { token } = await client.buildPlan({ projectId: project.id, categoryId: row.id, orderedAssetIds });
      return client.applyPlan(project.id, token);
    };
    const orders = (slug) => { const [a, b, c] = members(slug); return [[a, b, c], [c, a, b], [b, c, a]]; };

    // The order changes which name each file gets, never whether it may.
    for (const order of orders(first.directory_slug)) {
      // eslint-disable-next-line no-await-in-loop
      await expect(apply(first, order)).rejects.toThrow(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
    }
    expect(fs.readdirSync(path.join(root, first.directory_slug)).sort()).toEqual(['a.png', 'b.png', 'c.png']);
    await apply(second, orders(second.directory_slug)[1]);
    expect(fs.readdirSync(path.join(root, second.directory_slug))).toHaveLength(3);
    expect(exists(`${second.directory_slug}/a.png`)).toBe(false);
  });

  it('keeps a preview from rewriting the row of a held source, and refuses none for other project work', async () => {
    await png('held.png', '#204060');
    await png('free.png', '#604020');
    await png('steady.png', '#206040');
    scan();
    const held = asset('held.png');
    const free = asset('free.png');
    hold([{ path: 'held.png' }, { path: 'steady.png' }]);
    await new Promise((resolve) => setTimeout(resolve, 20));
    await png('held.png', '#ffffff');
    await png('free.png', '#eeeeee');

    // Unrelated work holds the project's coordination throughout.
    let release;
    const working = coordinator.runAsync(project.id, () => new Promise((resolve) => { release = resolve; }));
    try {
      const previews = app.locals.previewService;
      await expect(previews.getPreview(project.id, held.id)).rejects.toThrow('Source changed since inspection.');
      expect(assets().findById(held.id)).toEqual(held);
      await previews.getPreview(project.id, free.id);
      expect(assets().findById(free.id).source_generation).toBe(free.source_generation + 1);
      // A held source that still is the one its row describes keeps its preview.
      await expect(previews.getPreview(project.id, asset('steady.png').id)).resolves.toMatchObject({ revision: expect.any(String) });
    } finally {
      release();
      await working;
    }
  });

  it('protects held paths in the application\'s own composition', async () => {
    write('held.png');
    await coreScan();
    hold([{ path: 'held.png' }, { path: 'planned' }]);
    await start({ permanent: true });
    expect((await post(`/projects/${project.id}/asset-categories`, { displayName: 'Planned', directorySlug: 'planned' })).status).toBe(409);
    expect(category('planned')).toBeUndefined();
    expect((await post(`/projects/${project.id}/assets/${asset('held.png').id}/rename`, { origin: 'assets', filename: 'renamed' })).status).toBe(409);
    expect((await post(`/projects/${project.id}/assets/delete-selected`, { selectedAssetIds: String(asset('held.png').id) })).status).toBe(409);
    fs.rmSync(path.join(root, 'held.png'));
    await expect(coreScan()).resolves.toMatchObject({ removed: 0 });
    expect(asset('held.png')).toMatchObject({ is_present: 1 });
  });

  describe('a refused request', () => {
    const MESSAGE = 'One or more affected files have pending recovery, so nothing was changed. Check Recovery Details for this project first, then try again.';
    const json = (url, body) => post(url, body).set('Accept', 'application/json');
    let row;
    let slug;

    beforeEach(async () => {
      slug = categories()[0].directory_slug;
      write(`${slug}/held.png`);
      write(`${slug}/free.png`);
      await coreScan();
      row = asset(`${slug}/held.png`);
      hold([{ path: `${slug}/held.png` }]);
    });
    afterEach(() => {
      expect(fs.readdirSync(path.join(root, slug)).sort()).toEqual(['free.png', 'held.png']);
      expect(asset(`${slug}/held.png`)).toMatchObject({ id: row.id, is_present: 1 });
    });

    it.each(['rename', 'move', 'delete'])('answers an enhanced %s of one asset with 409 and the way forward', async (action) => {
      const page = await agent.get(`/projects/${project.id}/assets/${row.id}`).expect(200);
      const review = (field) => page.text.match(new RegExp(`name="${field}" value="([^"]+)"`))?.[1];
      const fields = {
        rename: { filename: 'renamed.png', assetReview: review('assetReview') },
        move: { destinationCategory: 'uncategorized', assetReview: review('assetReview') },
        delete: { deleteReview: review('deleteReview') },
      }[action];
      const url = `/projects/${project.id}/assets/${row.id}/${action}`;
      const refused = await json(url, fields);
      expect([refused.status, refused.body]).toEqual([409, expect.objectContaining({
        code: 'NATIVE_PATH_PENDING', outcome: 'refused', message: MESSAGE,
      })]);
      const native = await post(url, fields);
      expect(native.status).toBe(409);
      expect(native.text).toContain(MESSAGE);
    });

    it.each(['move', 'copy', 'delete'])('answers a batch %s with 409 and the way forward', async (action) => {
      const other = categories()[1].id;
      const refused = await post(`/projects/${project.id}/assets/${action}-selected`, {
        selectedAssetIds: String(row.id), ...(action === 'delete' ? {} : { destinationCategory: String(other) }),
      });
      expect(refused.status).toBe(409);
      expect(refused.text).toContain(MESSAGE);
    });

    it('answers Auto Rename with 409, as a refusal that renamed nothing', async () => {
      const categoryId = String(categories()[0].id);
      const ids = ['held.png', 'free.png'].map((name) => asset(`${slug}/${name}`).id);
      const reviewed = await post(`/projects/${project.id}/assets/auto-rename/preview`, { categoryId, orderedAssetIds: JSON.stringify(ids) }).expect(200);
      const value = (name) => reviewed.text.match(new RegExp(`name="${name}" value="([^"]+)"`))[1];
      const refused = await json(`/projects/${project.id}/assets/auto-rename/apply`, {
        categoryId, planToken: value('planToken'), attemptId: value('attemptId'),
      });
      expect([refused.status, refused.body]).toEqual([409, expect.objectContaining({
        code: 'NATIVE_PATH_PENDING', outcome: 'refused', recoveryRequired: false, message: MESSAGE,
      })]);
    });
  });
});
