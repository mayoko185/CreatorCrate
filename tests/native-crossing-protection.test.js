// Which callers of the real application graph take the native pending-path
// protection once native recovery is composed without native processing, what
// each does at a protected path, and that everything else of the same project
// goes on. Records are seeded as the native owner writes them.
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomBytes, randomUUID } from 'node:crypto';
import { createApp } from './helpers/app.js';
import { AUTH_CONFIG, authenticate } from './helpers/auth.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';
import { closeDatabase } from '../src/db.js';
import { createNativePendingPaths } from '../src/native/pending-paths.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { SOCIAL_PREP_ACTIVATE_OPERATION } from '../src/services/social-prep-creation-operations.js';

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
  let afterConflicts;

  // `permanent` is the application's own composition, without the hook.
  async function start({ permanent = false } = {}) {
    const fence = createNativePendingPaths(db, { rootLabel: ROOT_LABEL });
    const composition = {
      pendingPaths: { ...fence, conflicts: (...args) => {
        const found = fence.conflicts(...args);
        const hook = afterConflicts;
        afterConflicts = null;
        hook?.();
        return found;
      } },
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
  const categories = () => app.locals.projectAssetCategoryService.list(project.id);
  const category = (slug) => categories().find((row) => row.directory_slug === slug);
  const scan = () => app.locals.assetScanner.scanProjectAssets(project.id);
  const pendingError = expect.objectContaining({ code: 'NATIVE_PATH_PENDING' });
  const post = (url, body = {}) => agent.post(url).set('X-CSRF-Token', csrf).type('form').send({ _csrf: csrf, ...body });
  const noticeOf = (res) => new URL(res.headers.location, 'http://x').searchParams.get('notice');

  async function png(relativePath, color) {
    const sharp = (await import('sharp')).default;
    write(relativePath, await sharp({ create: { width: 32, height: 24, channels: 3, background: color } }).png().toBuffer());
  }

  beforeEach(async () => {
    afterConflicts = null;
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

  describe('category directories, without native processing', () => {
    beforeEach(() => app.locals.projectAssetCategoryService.add(project.id, { displayName: 'Extras', directorySlug: 'extras' }));

    it('neither creates nor removes a directory native work holds, and answers as it already does', async () => {
      const extras = category('extras');
      // The operation emptied the directory it still has to restore a file to.
      const settle = hold([{ path: 'extras/cover.png' }, { path: 'planned' }]);

      const removal = await post(`/projects/${project.id}/asset-categories/${extras.id}/delete`);
      expect(noticeOf(removal)).toBe('category_delete_in_use');
      const creation = await post(`/projects/${project.id}/asset-categories`, { displayName: 'Planned', directorySlug: 'planned' });
      expect(creation.status).toBe(409);
      expect(category('extras')).toBeTruthy();
      expect(exists('extras')).toBe(true);
      expect(category('planned')).toBeUndefined();
      expect(exists('planned')).toBe(false);

      // Another category of the project is unaffected.
      app.locals.projectAssetCategoryService.add(project.id, { displayName: 'Free', directorySlug: 'free' });
      expect(app.locals.projectAssetCategoryService.delete(project.id, category('free').id)).toBe(true);
      expect(exists('free')).toBe(false);

      settle();
      expect(app.locals.projectAssetCategoryService.delete(project.id, extras.id)).toBe(true);
      expect(exists('extras')).toBe(false);
    });

    it('keeps the category, and puts its directory back, for a hold recorded after the first check', () => {
      const extras = category('extras');
      let absent;
      const removeDirectory = fs.rmdirSync;
      // The hold begins once the directory is gone, before the rows are deleted.
      afterConflicts = () => {
        fs.rmdirSync = (target, ...rest) => {
          fs.rmdirSync = removeDirectory;
          removeDirectory(target, ...rest);
          absent = !exists('extras');
          hold([{ path: 'extras/cover.png' }]);
        };
      };
      try {
        expect(() => app.locals.projectAssetCategoryService.delete(project.id, extras.id))
          .toThrow(expect.objectContaining({ code: 'IN_USE' }));
      } finally {
        fs.rmdirSync = removeDirectory;
      }
      expect(absent).toBe(true);
      expect(category('extras')).toEqual(extras);
      expect(exists('extras')).toBe(true);
    });
  });

  it('refuses asset actions only at an exact, ancestor or descendant path of a hold', () => {
    const [first, second] = categories();
    for (const name of ['held.png', 'deep.png', 'free.png', 'gone.png']) write(`${first.directory_slug}/${name}`);
    scan();
    const at = (name) => asset(`${first.directory_slug}/${name}`);
    const actions = app.locals.assetActionService;
    const settle = hold([
      { path: `${first.directory_slug}/held.png` },
      { path: `${first.directory_slug}/deep.png/inner` },
      { path: `${second.directory_slug}` },
    ]);

    expect(() => actions.renameAsset(project.id, at('held.png').id, 'x.png')).toThrow(pendingError);
    expect(() => actions.deleteAssets(project.id, [at('deep.png').id])).toThrow(pendingError);
    expect(() => actions.moveAssets(project.id, [at('free.png').id], second.id)).toThrow(pendingError);
    expect(() => actions.copyAssets(project.id, [at('free.png').id], second.id)).toThrow(pendingError);
    expect(fs.readdirSync(path.join(root, first.directory_slug)).sort()).toEqual(['deep.png', 'free.png', 'gone.png', 'held.png']);

    // Disjoint work of the same project goes on beside the hold.
    actions.renameAsset(project.id, at('free.png').id, 'renamed.png');
    actions.deleteAssets(project.id, [at('gone.png').id]);
    write('new.png');
    expect(scan()).toMatchObject({ added: 1, removed: 0 });
    expect(at('renamed.png')).toBeTruthy();

    settle();
    actions.renameAsset(project.id, at('held.png').id, 'x.png');
    expect(exists(`${first.directory_slug}/x.png`)).toBe(true);
  });

  it('refuses Auto Rename for a category with a held member, in any order, and no other category', () => {
    const [first, second] = categories();
    for (const slug of [first.directory_slug, second.directory_slug]) for (const name of ['b.png', 'a.png', 'c.png']) write(`${slug}/${name}`);
    scan();
    const members = (slug) => ['a.png', 'b.png', 'c.png'].map((name) => asset(`${slug}/${name}`).id);
    hold([{ path: `${first.directory_slug}/b.png` }]);
    const service = app.locals.autoRenameService;
    const plan = (row, orderedAssetIds) => service.buildPlan({ projectId: project.id, categoryId: row.id, orderedAssetIds });
    const orders = (slug) => { const [a, b, c] = members(slug); return [[a, b, c], [c, a, b], [b, c, a]]; };

    // The order changes which name each file gets, never whether it may.
    for (const order of orders(first.directory_slug)) {
      expect(() => service.applyPlan(project.id, plan(first, order).token)).toThrow(pendingError);
    }
    expect(fs.readdirSync(path.join(root, first.directory_slug)).sort()).toEqual(['a.png', 'b.png', 'c.png']);
    service.applyPlan(project.id, plan(second, orders(second.directory_slug)[1]).token);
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

  describe('a published release', () => {
    let release;

    beforeEach(() => {
      write('held.png');
      write('free.png');
      scan();
      release = db.prepare("INSERT INTO releases (project_id, title, description, notes) VALUES (?, 'Crossing release', 'Body', '') RETURNING *").get(project.id);
      const social = app.locals.socialPrepSettingsService;
      social.setEnabled(true);
      social.setPlatforms(['x']);
      app.locals.socialPrepRepository.ensurePlatforms(release.id, ['x']);
    });

    const attach = (relativePath) => db.prepare(
      "INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?, ?, 'attachment', ?)",
    ).run(release.id, asset(relativePath).id, relativePath === 'held.png' ? 0 : 1);
    const publish = () => db.prepare("UPDATE releases SET published_date = '2026-08-01' WHERE id = ?").run(release.id);
    const sessions = () => db.prepare('SELECT COUNT(*) AS n FROM social_prep_sessions').get().n;

    async function activateKeyed() {
      const issued = await agent.post('/creation-operations').set('X-CSRF-Token', csrf)
        .send({ operationType: SOCIAL_PREP_ACTIVATE_OPERATION, scope: `releases/${release.id}/social-prep` });
      expect(issued.status, JSON.stringify(issued.body)).toBe(201);
      return agent.post(`/releases/${release.id}/social-prep/activate`).set('X-CSRF-Token', csrf)
        .set('Idempotency-Key', issued.body.creation.ticket).send({ platforms: ['x'] });
    }

    it('snapshots no held asset for Social Preparation, keyed or not', async () => {
      attach('held.png');
      attach('free.png');
      publish();
      const settle = hold([{ path: 'held.png' }]);
      const direct = () => app.locals.socialPrepService.activate({
        releaseId: release.id, platforms: ['x'], intentHash: randomUUID(), expiresAt: new Date(Date.now() + 60_000),
      });
      expect(direct).toThrow(expect.objectContaining({ code: 'validation_failed',
        issues: [expect.objectContaining({ code: 'asset_native_pending', assetId: asset('held.png').id })] }));
      const refused = await activateKeyed();
      expect(refused.status).toBe(422);
      expect(JSON.stringify(refused.body)).toContain('asset_native_pending');
      expect(sessions()).toBe(0);

      settle();
      expect((await activateKeyed()).status).toBe(201);
      expect(sessions()).toBe(1);
    });

    it('prepares a release whose assets are free while another file of the project is held', async () => {
      attach('free.png');
      publish();
      hold([{ path: 'held.png' }]);
      expect((await activateKeyed()).status).toBe(201);
    });

    it('still attaches a held asset: an attachment names a row no native settlement removes', async () => {
      hold([{ path: 'held.png' }]);
      await post(`/projects/${project.id}/assets/add-to-release`, { releaseId: String(release.id), selectedAssetIds: String(asset('held.png').id) })
        .expect(302);
      expect(db.prepare('SELECT asset_id FROM release_assets WHERE release_id = ?').pluck().all(release.id)).toEqual([asset('held.png').id]);
    });
  });

  it('protects held paths in the application\'s own composition', async () => {
    write('held.png');
    scan();
    hold([{ path: 'held.png' }, { path: 'planned' }]);
    await start({ permanent: true });
    expect(() => app.locals.projectAssetCategoryService.add(project.id, { displayName: 'Planned', directorySlug: 'planned' })).toThrow();
    expect(() => app.locals.assetActionService.renameAsset(project.id, asset('held.png').id, 'renamed.png')).toThrow(pendingError);
    fs.rmSync(path.join(root, 'held.png'));
    expect(scan()).toMatchObject({ removed: 0 });
  });

  describe('a refused request', () => {
    const MESSAGE = 'One or more affected files have pending recovery, so nothing was changed. Check Recovery Details for this project first, then try again.';
    const json = (url, body) => post(url, body).set('Accept', 'application/json');
    let row;
    let slug;

    beforeEach(() => {
      slug = categories()[0].directory_slug;
      write(`${slug}/held.png`);
      write(`${slug}/free.png`);
      scan();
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
