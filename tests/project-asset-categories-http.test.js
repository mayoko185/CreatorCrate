/**
 * Phase 2 chunk 3 — project-specific asset category HTTP integration tests.
 *
 * Covers dependency injection into the dedicated project-asset-categories
 * router, authentication/CSRF, listing/rendering, add/edit/rename/enable/
 * disable/reorder/move/delete route behavior, controlled error mapping, and
 * a focused set of real-service integration checks (no manifest writes,
 * filesystem rename, asset/release ID stability, archived immutability,
 * and global-default independence).
 */
import { describe, it, expect, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp } from './helpers/app.js';
import { closeDatabase } from '../src/db.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';
import { MANIFEST_FILENAME } from './helpers/legacy-manifest.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';
import request from 'supertest';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';

const APP_NAME = 'CreatorCrate';

function setupTmp() {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-pac-http-'));
  const appDataRoot = path.join(tmpDir, 'app');
  fs.mkdirSync(appDataRoot, { recursive: true });
  const projectsRoot = path.join(tmpDir, 'projects');
  fs.mkdirSync(projectsRoot, { recursive: true });
  const databasePath = path.join(appDataRoot, 'creatorcrate.db');
  const db = openTestDatabase(databasePath);
  return { tmpDir, appDataRoot, projectsRoot, databasePath, db };
}

async function createProject(agent, csrfToken, title) {
  const res = await agent
    .post('/projects')
    .type('form')
    .send({ title, status: 'tbd', priority: 'normal', _csrf: csrfToken })
    .expect(302);
  return Number(res.headers.location.replace('/projects/', ''));
}

function listProjectCategories(db, projectId) {
  return db
    .prepare('SELECT * FROM project_asset_categories WHERE project_id = ? ORDER BY display_order ASC, id ASC')
    .all(projectId);
}

function listReleaseAssets(db, releaseId) {
  return db
    .prepare('SELECT asset_id, role, sort_order FROM release_assets WHERE release_id = ? ORDER BY sort_order ASC, asset_id ASC')
    .all(releaseId);
}

function categoryReleasePath(projectId, categoryId) {
  return `/projects/${projectId}/asset-categories/${categoryId}/create-release`;
}

// ID-06.3: category Release creation requires a creation ticket, so these
// apps get the app data root and CSRF pepper the creation ledger needs.
const KEYED_APP_OPTIONS = (ctx) => ({ appDataRoot: ctx.appDataRoot, authConfig: AUTH_CONFIG, authentication: installationAuthentication('7'.repeat(64)) });

// ID-06.3: category Release creation requires a creation ticket.
async function issueCategoryReleaseTicket(agent, csrfToken, projectId, categoryId) {
  const res = await agent.post('/creation-operations').set('X-CSRF-Token', csrfToken).send({
    operationType: 'releases.category-release.create',
    scope: `project:${projectId}:category:${categoryId}`,
  });
  expect(res.status, JSON.stringify(res.body)).toBe(201);
  return res.body.creation.ticket;
}

function hasNestedForms(html) {
  let depth = 0;
  for (const tag of html.match(/<\/?form\b[^>]*>/gi) || []) {
    if (tag.startsWith('</')) {
      depth -= 1;
    } else {
      if (depth > 0) return true;
      depth += 1;
    }
  }
  return depth !== 0;
}

function expectReadOnlyCategoryManagement(html, projectId, categoryId) {
  expect(html).toMatch(/read-only/i);
  expect(html).not.toContain('id="add-displayName"');
  expect(html).not.toContain('data-category-reorder-form');
  expect(html).not.toContain('data-category-reorder-list');
  expect(html).not.toContain('data-category-reorder-handle');
  expect(html).not.toContain('data-category-reorder-item');
  expect(html).not.toContain('draggable="true"');
  expect(html).not.toContain(`/projects/${projectId}/asset-categories/${categoryId}/name`);
  expect(html).not.toContain(`action="/projects/${projectId}/asset-categories/${categoryId}/enabled"`);
  expect(html).not.toContain(`/projects/${projectId}/asset-categories/${categoryId}/delete`);
}

function expectActiveCategoryManagement(html, projectId, categoryId) {
  expect(html).toContain('id="add-displayName"');
  expect(html).toContain('data-category-reorder-form');
  expect(html).toContain('data-category-reorder-list');
  expect(html).toContain('data-category-reorder-handle');
  expect(html).toContain(`/projects/${projectId}/asset-categories/${categoryId}/name`);
  expect(html).toContain(`action="/projects/${projectId}/asset-categories/${categoryId}/enabled"`);
  expect(html).toContain(`/projects/${projectId}/asset-categories/${categoryId}/delete`);
}

function findProjectPreference(db, projectId) {
  return db.prepare(`
    SELECT default_category_mode, default_category_id
    FROM project_asset_browser_preferences
    WHERE project_id = ?
  `).get(projectId);
}

// What the routes ask of CreatorCrate Core of a category's record.
function makeFakeCategoryCatalogue() {
  return {
    decide: vi.fn(async (projectId, operation) => ({ operation, project_id: projectId, outcome: 'committed', changed: true })),
    createDisabled: vi.fn(),
  };
}

// What they ask of it of a category's directory.
function makeFakeCategoryDirectories() {
  const settled = { operation_id: 'a'.repeat(32), refusal: null, fields: [], phase: 'settled', transition: null, compensation: null };
  return {
    add: vi.fn(async () => ({ ...settled, mode: 'add', category_id: 9000, outcome: 'created', directory: 'created', changed: null })),
    enable: vi.fn(async (project, { categoryId }) => ({ ...settled, mode: 'enable', category_id: categoryId, outcome: 'enabled', directory: 'created', changed: true })),
    remove: vi.fn(async (project, { categoryId }) => ({ ...settled, category_id: categoryId, outcome: 'deleted', directory: 'captured' })),
  };
}

const ofProject = (id) => expect.objectContaining({ id });

function lastAssetsRenderModel(renderSpy) {
  const call = [...renderSpy.mock.calls].reverse().find(([view]) => view === 'projects/assets.njk');
  if (!call) throw new Error('Assets page was not rendered.');
  return call[1];
}

async function getCategoryManagementPage(agent, projectId) {
  const redirect = await agent.get(`/projects/${projectId}/asset-categories`).expect(302);
  expect(redirect.headers.location).toBe(`/projects/${projectId}/assets?manage_categories=1`);
  return agent.get(redirect.headers.location).expect(200);
}

describe('project asset categories — HTTP', () => {
  let ctx;

  afterEach(() => {
    if (!ctx) return;
    try { closeDatabase(ctx.db); } catch {}
    fs.rmSync(ctx.tmpDir, { recursive: true, force: true });
    ctx = null;
  });

  // ─── Dependency injection and routing ─────────────────────────────────

  describe('dependency injection and routing', () => {
    it('redirects the legacy GET page to the Assets dialog-open URL and forwards its notice', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Legacy Category Redirect');

      const res = await agent.get(`/projects/${projectId}/asset-categories`).expect(302);
      expect(res.headers.location).toBe(`/projects/${projectId}/assets?manage_categories=1`);

      const withNotice = await agent.get(`/projects/${projectId}/asset-categories?notice=category_added`).expect(302);
      expect(withNotice.headers.location).toBe(`/projects/${projectId}/assets?manage_categories=1&notice=category_added`);
    });

    it('the GET route uses the explicitly injected service, not one constructed internally', async () => {
      ctx = setupTmp();
      const injected = { list: vi.fn(async () => []), rename: vi.fn() };
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { projectAssetCategoryService: injected, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'DI Probe');

      await getCategoryManagementPage(agent, projectId);
      expect(injected.list).toHaveBeenCalledWith(projectId);
    });

    it('an enabled Add asks Core for the directory and the category together, and writes nothing itself', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Fake DI Mutations');

      const realRowCountBefore = listProjectCategories(ctx.db, projectId).length;

      await agent
        .post(`/projects/${projectId}/asset-categories`)
        .type('form')
        .send({ displayName: 'Storyboards', directorySlug: 'storyboards', _csrf: csrfToken })
        .expect(302);

      expect(fake.add).toHaveBeenCalledExactlyOnceWith(ofProject(projectId), { displayName: 'Storyboards', slug: 'storyboards' }, expect.any(Function));
      expect(listProjectCategories(ctx.db, projectId).length).toBe(realRowCountBefore);
    });

    it('/reorder is registered as a static route and is not captured as a dynamic category ID', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const core = makeFakeCategoryCatalogue();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Reorder Static');

      await agent
        .post(`/projects/${projectId}/asset-categories/reorder`)
        .type('form')
        .send({ orderedCategoryIds: '1,2', _csrf: csrfToken })
        .expect(302);

      expect(core.decide.mock.calls).toEqual([[projectId, 'reorder', { ordered_category_ids: [1, 2] }]]);
      expect(fake.enable).not.toHaveBeenCalled();
      expect(fake.remove).not.toHaveBeenCalled();
    });

    it('every mutation route is POST-only — GET on each returns 404', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Mutation GET Guard');
      const [category] = listProjectCategories(ctx.db, projectId);

      const paths = [
        `/projects/${projectId}/asset-categories`,
        `/projects/${projectId}/asset-categories/reorder`,
        `/projects/${projectId}/asset-categories/${category.id}/create-release`,
        `/projects/${projectId}/asset-categories/${category.id}/name`,
        `/projects/${projectId}/asset-categories/${category.id}/enabled`,
        `/projects/${projectId}/asset-categories/${category.id}/move-up`,
        `/projects/${projectId}/asset-categories/${category.id}/move-down`,
        `/projects/${projectId}/asset-categories/${category.id}/delete`,
      ];
      // The first path (the legacy list page) redirects to Assets;
      // every remaining path is POST-only and must 404 on GET.
      const redirect = await agent.get(paths[0]).expect(302);
      expect(redirect.headers.location).toBe(`/projects/${projectId}/assets?manage_categories=1`);
      for (const p of paths.slice(1)) {
        await agent.get(p).expect(404);
      }
    });

    it('GET routes never mutate state', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const core = makeFakeCategoryCatalogue();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'GET No Mutation');

      await getCategoryManagementPage(agent, projectId);

      expect(fake.add).not.toHaveBeenCalled();
      expect(fake.enable).not.toHaveBeenCalled();
      expect(fake.remove).not.toHaveBeenCalled();
      expect(core.decide).not.toHaveBeenCalled();
    });
  });

  // ─── Create release from category ─────────────────────────────────────

  describe('create release from category', () => {
    it('creates one release with the category assets and redirects to asset management', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, KEYED_APP_OPTIONS(ctx));
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Release');
      const [category] = listProjectCategories(ctx.db, projectId);
      const assetRepository = createAssetRepository(ctx.db);
      const first = assetRepository.upsert(projectId, `${category.directory_slug}/first.txt`, {
        filename: 'first.txt',
        extension: 'txt',
        mimeType: 'text/plain',
        sizeBytes: 10,
        modifiedAt: null,
        categoryId: category.id,
      });
      const second = assetRepository.upsert(projectId, `${category.directory_slug}/second.txt`, {
        filename: 'second.txt',
        extension: 'txt',
        mimeType: 'text/plain',
        sizeBytes: 20,
        modifiedAt: null,
        categoryId: category.id,
      });

      const ticket = await issueCategoryReleaseTicket(agent, csrfToken, projectId, category.id);
      const res = await agent
        .post(categoryReleasePath(projectId, category.id))
        .set('Idempotency-Key', ticket)
        .type('form')
        .send({ _csrf: csrfToken })
        .expect(303);

      const releaseId = Number(res.headers.location.match(/^\/releases\/(\d+)\/assets$/)?.[1]);
      expect(Number.isInteger(releaseId)).toBe(true);
      expect(res.headers.location).toBe(`/releases/${releaseId}/assets`);
      expect(ctx.db.prepare('SELECT COUNT(*) AS count FROM releases WHERE project_id = ?').get(projectId).count).toBe(1);
      expect(listReleaseAssets(ctx.db, releaseId)).toEqual([
        { asset_id: first.id, role: 'attachment', sort_order: 0 },
        { asset_id: second.id, role: 'attachment', sort_order: 1 },
      ]);

      const assetPage = await agent.get(res.headers.location).expect(200);
      expect(assetPage.text).toContain('first.txt');
      expect(assetPage.text).toContain('second.txt');
    });

    it('maps malformed, missing, and cross-project IDs to the existing not-found response', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Release IDs');
      const otherProjectId = await createProject(agent, csrfToken, 'Other Category Release IDs');
      const [category] = listProjectCategories(ctx.db, projectId);
      const [otherCategory] = listProjectCategories(ctx.db, otherProjectId);

      await agent.post(categoryReleasePath('not-an-id', category.id)).type('form').send({ _csrf: csrfToken }).expect(404);
      await agent.post(categoryReleasePath(projectId, 'not-an-id')).type('form').send({ _csrf: csrfToken }).expect(404);
      await agent.post(categoryReleasePath(999999, category.id)).type('form').send({ _csrf: csrfToken }).expect(404);
      await agent.post(categoryReleasePath(projectId, 999999)).type('form').send({ _csrf: csrfToken }).expect(404);
      await agent.post(categoryReleasePath(projectId, otherCategory.id)).type('form').send({ _csrf: csrfToken }).expect(404);

      expect(ctx.db.prepare('SELECT COUNT(*) AS count FROM releases').get().count).toBe(0);
    });

    it('rejects archived projects with the existing controlled 409 handling', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Archived Category Release');
      const [category] = listProjectCategories(ctx.db, projectId);
      await agent.post(`/projects/${projectId}/archive`).type('form').send({ _csrf: csrfToken }).expect(302);

      const res = await agent
        .post(categoryReleasePath(projectId, category.id))
        .type('form')
        .send({ _csrf: csrfToken })
        .expect(409);

      expect(res.text).toMatch(/archived/i);
      expect(ctx.db.prepare('SELECT COUNT(*) AS count FROM releases WHERE project_id = ?').get(projectId).count).toBe(0);
    });

    it('does not create a release for GET requests to the POST-only path', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Release GET');
      const [category] = listProjectCategories(ctx.db, projectId);

      await agent.get(categoryReleasePath(projectId, category.id)).expect(404);

      expect(ctx.db.prepare('SELECT COUNT(*) AS count FROM releases WHERE project_id = ?').get(projectId).count).toBe(0);
    });

    it('allows repeated valid POSTs under separate tickets to create separate releases', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, KEYED_APP_OPTIONS(ctx));
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Repeated Category Release');
      const [category] = listProjectCategories(ctx.db, projectId);

      const post = async () => agent.post(categoryReleasePath(projectId, category.id))
        .set('Idempotency-Key', await issueCategoryReleaseTicket(agent, csrfToken, projectId, category.id))
        .type('form').send({ _csrf: csrfToken }).expect(303);
      const first = await post();
      const second = await post();
      const firstId = Number(first.headers.location.match(/^\/releases\/(\d+)\/assets$/)?.[1]);
      const secondId = Number(second.headers.location.match(/^\/releases\/(\d+)\/assets$/)?.[1]);

      expect(firstId).not.toBe(secondId);
      expect(ctx.db.prepare('SELECT COUNT(*) AS count FROM releases WHERE project_id = ?').get(projectId).count).toBe(2);
    });

    it('answers an unexpected creation failure with a controlled 500 that leaks nothing and writes nothing', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, KEYED_APP_OPTIONS(ctx));
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Release Failure');
      const [category] = listProjectCategories(ctx.db, projectId);
      const ticket = await issueCategoryReleaseTicket(agent, csrfToken, projectId, category.id);
      ctx.db.exec("CREATE TRIGGER fail_release BEFORE INSERT ON releases BEGIN SELECT RAISE(ABORT, 'internal release creation detail'); END");

      const res = await agent
        .post(categoryReleasePath(projectId, category.id))
        .set('Accept', 'text/html')
        .set('Idempotency-Key', ticket)
        .type('form')
        .send({ _csrf: csrfToken })
        .expect(500);

      expect(res.text).not.toContain('internal release creation detail');
      expect(ctx.db.prepare('SELECT COUNT(*) AS count FROM releases WHERE project_id = ?').get(projectId).count).toBe(0);
    });

    it('refuses a valid unkeyed POST with 428 and creates nothing', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Unkeyed Category Release');
      const [category] = listProjectCategories(ctx.db, projectId);

      await agent.post(categoryReleasePath(projectId, category.id)).type('form').send({ _csrf: csrfToken }).expect(428);
      const json = await agent.post(categoryReleasePath(projectId, category.id))
        .set('Accept', 'application/json').type('form').send({ _csrf: csrfToken }).expect(428);
      expect(json.body.code).toBe('CREATION_KEY_REQUIRED');
      expect(ctx.db.prepare('SELECT COUNT(*) AS count FROM releases').get().count).toBe(0);
    });
  });

  // ─── Authentication and CSRF ───────────────────────────────────────────

  describe('authentication and CSRF', () => {
    it('listing requires authentication', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Auth Probe');

      await request(app).get(`/projects/${projectId}/asset-categories`).expect(302);
    });

    it('every mutation route rejects a missing CSRF token', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'CSRF Probe');
      const [category] = listProjectCategories(ctx.db, projectId);

      await agent.post(`/projects/${projectId}/asset-categories/default`).type('form').send({ defaultCategory: 'all' }).expect(403);
      await agent.post(`/projects/${projectId}/asset-categories`).type('form').send({ displayName: 'X', directorySlug: 'x' }).expect(403);
      await agent.post(`/projects/${projectId}/asset-categories/reorder`).type('form').send({ orderedCategoryIds: String(category.id) }).expect(403);
      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/name`).type('form').send({ displayName: 'X' }).expect(403);
      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: '0' }).expect(403);
      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: ['0', '1'] }).expect(403);
      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: '0' }).expect(403);
      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/move-up`).type('form').send({}).expect(403);
      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/move-down`).type('form').send({}).expect(403);
      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/delete`).type('form').send({}).expect(403);
    });

    it('rejects an invalid CSRF token the same way as a missing one', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Invalid CSRF Probe');

      await agent
        .post(`/projects/${projectId}/asset-categories`)
        .type('form')
        .send({ displayName: 'X', directorySlug: 'x', _csrf: 'not-a-real-token' })
        .expect(403);
    });
  });

  // ─── Listing and rendering ──────────────────────────────────────────────

  describe('listing and rendering', () => {
    it('renders categories in deterministic display_order then id order, enabled and disabled both shown', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Order Probe');
      const rows = listProjectCategories(ctx.db, projectId);
      const [first] = rows;

      await agent.post(`/projects/${projectId}/asset-categories/${first.id}/enabled`).type('form').send({ enabled: '0', _csrf: csrfToken }).expect(302);

      const res = await getCategoryManagementPage(agent, projectId);
      const order = rows.map((r) => res.text.indexOf(`data-category-id="${r.id}"`));
      expect(order).toEqual([...order].sort((a, b) => a - b));
      for (const idx of order) expect(idx).toBeGreaterThan(-1);
      expect(res.text).toContain('Disabled');
      expect(res.text).toContain('Enabled');
      expect(res.text).not.toContain('<th>Position</th>');
      expect(res.text).not.toContain('>Move Up</button>');
      expect(res.text).not.toContain('>Move Down</button>');
       expect(res.text).toContain('>Save status</button>');
      expect(res.text).toMatch(/<form method="post" action="\/projects\/\d+\/asset-categories\/\d+\/enabled" class="category-enabled-form">[\s\S]*?data-autosubmit[\s\S]*?<\/form>/);
      expect((res.text.match(/Changing a display name does not rename its directory\./g) || []).length).toBe(1);
      expect(res.text).not.toContain('Changes the label only — the folder on disk is not renamed.');
    });

    it('renders the complete mutable category card contract without nested forms', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Card Markup');
      const rows = listProjectCategories(ctx.db, projectId);

      const res = await getCategoryManagementPage(agent, projectId);
      expect(res.text).toContain('data-category-reorder-list');
      expect(res.text).toContain(`data-reorder-url="/projects/${projectId}/asset-categories/reorder"`);
      expect(res.text).toContain('data-category-reorder-form');
      expect(res.text).toContain('name="orderedCategoryIds"');
      expect(res.text).toContain('data-category-reorder-live');

      const cards = res.text.match(/<article\b[^>]*data-category-reorder-item[^>]*>[\s\S]*?<\/article>/g) || [];
      expect(cards).toHaveLength(rows.length);
      expect(cards.map((card) => card.match(/data-category-id="(\d+)"/)?.[1])).toEqual(rows.map((row) => String(row.id)));
      for (const [index, card] of cards.entries()) {
        expect((card.match(/data-category-reorder-handle/g) || []).length).toBe(1);
        expect(card).toContain(`aria-label="Reorder ${rows[index].display_name}"`);
        expect(card).toContain(`aria-posinset="${index + 1}"`);
        expect(card).toContain(`aria-setsize="${rows.length}"`);
        expect(card).toContain('Save name');
        expect(card).toContain(`<code>${rows[index].directory_slug}</code>`);
        expect(card).toContain('data-autosubmit');
        expect(card).toContain('>Delete</button>');
        expect(card).toContain('Save status');
        // Outside the switch's form, where a message has the width of the card.
        expect(card.match(/<div class="category-enabled-status sr-only" data-category-enabled-status[^>]*><\/div>/g)).toHaveLength(1);
        expect(card.match(/<form[^>]*category-enabled-form[\s\S]*?<\/form>/)[0]).not.toContain('data-category-enabled-status');
      }

      const categoryDialog = res.text.match(/<dialog id="project-asset-category-management-dialog"[\s\S]*?<\/dialog>/)?.[0] || '';
      expect(categoryDialog).not.toContain('/create-release');
      expect(categoryDialog).not.toContain('Create release');

      expect(res.text).not.toContain('<th>Position</th>');
      expect(res.text).not.toContain('>Move Up</button>');
      expect(res.text).not.toContain('>Move Down</button>');
       expect(res.text).toContain('data-category-management-status');
      expect(hasNestedForms(res.text)).toBe(false);
      expect((res.text.match(/<form\b/gi) || []).length).toBe((res.text.match(/<\/form>/gi) || []).length);
    });

    it('shows an editable display name and a read-only directory slug separately', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Name Slug Probe');
      const [category] = listProjectCategories(ctx.db, projectId);

      const res = await getCategoryManagementPage(agent, projectId);
      const nameForm = res.text.match(new RegExp(
        `<form method="post" action="/projects/${projectId}/asset-categories/${category.id}/name"[^>]*>[\\s\\S]*?<\\/form>`
      ))?.[0];
      expect(nameForm).toBeDefined();
      expect(nameForm).toContain('name="_csrf"');
      expect(nameForm).toContain('name="displayName"');
      expect(nameForm).toContain(`value="${category.display_name}"`);
      expect(nameForm).toContain('>Save name</button>');
      expect(nameForm).toContain(`<label class="sr-only" for="name-${category.id}">`);
      expect(nameForm).not.toContain('directorySlug');
      expect(res.text).toContain(`<code>${category.directory_slug}</code>`);
    });

    it('renders a valid empty state when the project has zero categories', async () => {
      ctx = setupTmp();
      ctx.db.prepare('UPDATE asset_category_defaults SET enabled = 0').run();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Empty Probe');

      expect(listProjectCategories(ctx.db, projectId)).toHaveLength(0);
      const res = await getCategoryManagementPage(agent, projectId);
      expect(res.text).toContain('No categories yet');
    });

    it('uses the established dialog description without the old full-page information panel', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Explain <Probe> & Co');

      const res = await getCategoryManagementPage(agent, projectId);
      const categoryDialog = res.text.match(/<dialog id="project-asset-category-management-dialog"[\s\S]*?<\/dialog>/)?.[0] || '';
      expect(categoryDialog).toContain(
        'Manage categories and asset browser defaults for Explain &lt;Probe&gt; &amp; Co. Changes here apply only to this project.'
      );
      expect(categoryDialog).not.toMatch(/Saved:\s*Inherit global default/);
      expect(categoryDialog).not.toMatch(/Effective:\s*All Categories/);
      expect(categoryDialog).not.toContain('project-category-management-info');
      expect(categoryDialog).not.toMatch(/Disabling a category does not delete its files/i);
    });

    it('shows the directory slug separately from the editable display name', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Distinguish Probe');

      const res = await getCategoryManagementPage(agent, projectId);
      expect(res.text).toContain('Directory slug');
      expect(res.text).toContain(`<code>${listProjectCategories(ctx.db, projectId)[0].directory_slug}</code>`);
    });

    it('renders archived projects read-only with no active mutation controls', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Archived Readonly');
      await agent.post(`/projects/${projectId}/archive`).type('form').send({ _csrf: csrfToken }).expect(302);

      const res = await getCategoryManagementPage(agent, projectId);
      expect(res.text).toMatch(/read-only/i);
      expect(res.text).not.toContain('data-category-reorder-list');
      expect(res.text).not.toContain('data-category-reorder-form');
      expect(res.text).not.toContain('data-category-reorder-handle');
      expect(res.text).not.toContain('data-category-reorder-item');
      expect(res.text).not.toContain('draggable="true"');
      const [category] = listProjectCategories(ctx.db, projectId);
      expect(res.text).not.toContain(`/projects/${projectId}/asset-categories/${category.id}/delete`);
      expect(res.text).not.toContain(`/projects/${projectId}/asset-categories/${category.id}/name`);
      expect(res.text).not.toContain('category-name-form');
      expect(res.text).not.toContain(`id="name-${category.id}"`);
      expect(res.text).not.toContain(`action="/projects/${projectId}/asset-categories/${category.id}/enabled"`);
       expect(res.text).not.toContain(`/projects/${projectId}/asset-categories/${category.id}/create-release`);
       expect(res.text).not.toContain('id="add-displayName"');
      expectReadOnlyCategoryManagement(res.text, projectId, category.id);
    });

    it('renders a legacy status-only archived project with the same read-only category controls', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Legacy Archived Readonly');
      ctx.db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?").run(projectId);

      const res = await getCategoryManagementPage(agent, projectId);
      const [category] = listProjectCategories(ctx.db, projectId);
      expect(res.text).toMatch(/read-only/i);
      expect(res.text).not.toContain('data-category-reorder-list');
      expect(res.text).not.toContain('data-category-reorder-form');
      expect(res.text).not.toContain(`/projects/${projectId}/asset-categories/${category.id}/delete`);
      expect(res.text).not.toContain(`/projects/${projectId}/asset-categories/${category.id}/name`);
      expect(res.text).not.toContain(`action="/projects/${projectId}/asset-categories/${category.id}/enabled"`);
      expect(res.text).not.toContain(`/projects/${projectId}/asset-categories/${category.id}/create-release`);
      expect(res.text).not.toContain('id="add-displayName"');
      expectReadOnlyCategoryManagement(res.text, projectId, category.id);
    });

    it('keeps legacy status-only archived enhanced add, rename, and delete responses read-only', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Legacy Archived Enhanced');
      const before = listProjectCategories(ctx.db, projectId);
      const [category] = before;
      ctx.db.prepare("UPDATE projects SET status = 'archived', archived_at = NULL WHERE id = ?").run(projectId);

      const attempts = [
        {
          path: `/projects/${projectId}/asset-categories`,
          body: { displayName: 'Rejected Add', directorySlug: 'rejected-add' },
        },
        {
          path: `/projects/${projectId}/asset-categories/${category.id}/name`,
          body: { displayName: 'Rejected Rename' },
        },
        {
          path: `/projects/${projectId}/asset-categories/${category.id}/delete`,
          body: {},
        },
      ];

      for (const attempt of attempts) {
        const response = await agent
          .post(attempt.path)
          .set('Accept', 'application/json')
          .type('form')
          .send({ ...attempt.body, _csrf: csrfToken })
          .expect(409);

        expect(response.body).toMatchObject({
          status: 'error',
          message: expect.stringMatching(/archived/i),
        });
        expectReadOnlyCategoryManagement(response.body.html, projectId, category.id);
      }

      expect(listProjectCategories(ctx.db, projectId)).toEqual(before);
    });

    it('keeps timestamp-archived enhanced responses read-only', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Timestamp Archived Enhanced');
      const [category] = listProjectCategories(ctx.db, projectId);
      await agent.post(`/projects/${projectId}/archive`).type('form').send({ _csrf: csrfToken }).expect(302);

      const response = await agent
        .post(`/projects/${projectId}/asset-categories`)
        .set('Accept', 'application/json')
        .type('form')
        .send({ displayName: 'Rejected Add', directorySlug: 'rejected-add', _csrf: csrfToken })
        .expect(409);

      expect(response.body).toMatchObject({
        status: 'error',
        message: expect.stringMatching(/archived/i),
      });
      expectReadOnlyCategoryManagement(response.body.html, projectId, category.id);
    });
  });

  describe('project asset-browser default control', () => {
    it('uses the shared option semantics and shows enabled categories only', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Default Inherit');
      const categories = listProjectCategories(ctx.db, projectId);
      const disabled = categories[0];
      const enabled = categories[1];
      await agent.post(`/projects/${projectId}/asset-categories/${disabled.id}/enabled`)
        .type('form').send({ enabled: '0', _csrf: csrfToken }).expect(302);

      const res = await getCategoryManagementPage(agent, projectId);
      expect(res.text).toContain('data-cc-dropdown data-cc-dropdown-mode="single"');
      expect(res.text).toMatch(
        /<select id="project-asset-categories-default-category" name="defaultCategory" class="cc-dropdown-native-select form-control" data-cc-dropdown-native-select/
      );
      expect((res.text.match(/name="defaultCategory"/g) || [])).toHaveLength(1);
      expect(res.text).not.toMatch(/<input[^>]*name="defaultCategory"/);
      expect(res.text).not.toContain('aria-invalid');
      expect(res.text).toContain('type="radio" value="inherit" checked');
      expect(res.text).toMatch(/<option value="inherit" selected>Inherit global default/);
      expect(res.text).toContain(`<option value="category:${enabled.id}"`);
      expect(res.text).not.toContain(`<option value="category:${disabled.id}"`);
      expect(res.text).toContain('Add a category');
       expect(res.text).toContain('asset-browser-default-section--project');
       expect(res.text).toContain('asset-browser-default-control-row');
       expect(res.text).toContain('name="defaultCategory" class="cc-dropdown-native-select form-control"');
       expect(res.text).toContain('data-asset-browser-default-live');
       expect(res.text).toContain('data-asset-browser-default-status');
       expect(res.text).not.toContain('>Save default</button>');
     });

    it('keeps Add immediately after its fields without the enabled-default helper copy', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Add Layout');

       const res = await getCategoryManagementPage(agent, projectId);
      const addForm = res.text.match(new RegExp(
        `<form method="post" action="/projects/${projectId}/asset-categories" class="[^"]*project-category-management-form[^"]*"[^>]*>[\\s\\S]*?<\\/form>`
      ))?.[0];

      expect(addForm).toBeDefined();
      expect(addForm).toContain('data-category-slug-autofill-form');
      expect(addForm).toMatch(/id="add-displayName"[^>]*data-category-slug-autofill-display-name[^>]*aria-describedby="add-displayName-help"/);
      expect(addForm).toContain('Press Tab to fill Directory slug from Display name.');
      expect(addForm).toMatch(/id="add-directorySlug"[^>]*data-category-slug-autofill-directory-slug/);
      expect(addForm).toContain('class="project-category-management-add-row"');
      expect(addForm).toContain('class="project-category-management-add-submit form-actions"');
      expect(addForm.indexOf('project-category-management-add-row')).toBeLessThan(addForm.indexOf('project-category-management-add-submit'));
       expect(addForm).toContain('>Add</button>');
      expect(addForm).toMatch(/id="add-enabled"[\s\S]*?checked/);
      expect(addForm).not.toContain('New categories are enabled by default.');
    });

    it('persists a project default through the enhanced JSON contract without navigation', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Default Enhanced');
      const [category] = listProjectCategories(ctx.db, projectId);

      const response = await agent
        .post(`/projects/${projectId}/asset-categories/default`)
        .set('Accept', 'application/json')
        .type('form')
        .send({ defaultCategory: `category:${category.id}`, _csrf: csrfToken })
        .expect(200);

      expect(response.body).toEqual({
        status: 'success',
        message: 'Project asset default saved.',
        values: { defaultCategory: `category:${category.id}` },
        fallbackExplanation: null,
      });
      expect(findProjectPreference(ctx.db, projectId)).toEqual({
        default_category_mode: 'category',
        default_category_id: category.id,
      });
    });

    it('returns enhanced validation errors without changing the stored project default', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Default Enhanced Invalid');
      const before = findProjectPreference(ctx.db, projectId);

      const response = await agent
        .post(`/projects/${projectId}/asset-categories/default`)
        .set('Accept', 'application/json')
        .type('form')
        .send({ defaultCategory: 'unexpected', _csrf: csrfToken })
        .expect(422);

      expect(response.body.status).toBe('error');
      expect(response.body.values).toEqual({ defaultCategory: 'unexpected' });
      expect(response.body.errors.value).toMatch(/inherit, all, or category/i);
      expect(findProjectPreference(ctx.db, projectId)).toEqual(before);
    });

    it('saves inherit, all, and a valid project category without filesystem or manifest mutation', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Default Saves');
      const beforeFiles = fs.readdirSync(ctx.projectsRoot, { recursive: true }).sort();
      const categories = listProjectCategories(ctx.db, projectId);

      for (const [value, mode, categoryId] of [
        ['inherit', 'inherit', null],
        ['all', 'all', null],
        [`category:${categories[0].id}`, 'category', categories[0].id],
      ]) {
        const res = await agent.post(`/projects/${projectId}/asset-categories/default`).type('form')
          .send({ defaultCategory: value, _csrf: csrfToken }).expect(302);
        expect(res.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=project_default_saved`);
        expect(findProjectPreference(ctx.db, projectId)).toEqual({
          default_category_mode: mode,
          default_category_id: categoryId,
        });
      }

      expect(fs.readdirSync(ctx.projectsRoot, { recursive: true }).sort()).toEqual(beforeFiles);
    });

    it('retains submitted invalid values with 422 and leaves the stored preference unchanged', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const renderSpy = vi.spyOn(app, 'render');
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Default Invalid');
      const otherProjectId = await createProject(agent, csrfToken, 'Category Default Other');
      const ownCategory = listProjectCategories(ctx.db, projectId)[0];
      const otherCategory = listProjectCategories(ctx.db, otherProjectId)[0];
      const before = findProjectPreference(ctx.db, projectId);

      const wrongProject = await agent.post(`/projects/${projectId}/asset-categories/default`).type('form')
        .send({ defaultCategory: `category:${otherCategory.id}`, _csrf: csrfToken }).expect(422);
      const wrongProjectModel = lastAssetsRenderModel(renderSpy);
      expect(wrongProjectModel.categoryManagementDialogOpen).toBe(true);
      expect(wrongProjectModel.categoryManagement.assetBrowserPreference.selectedValue)
        .toBe(`category:${otherCategory.id}`);
      expect(wrongProjectModel.categoryManagement.assetBrowserPreference.errorMessage)
        .toMatch(/belong to this project/i);

      await agent.post(`/projects/${projectId}/asset-categories/${ownCategory.id}/enabled`)
        .type('form').send({ enabled: '0', _csrf: csrfToken }).expect(302);
      const disabled = await agent.post(`/projects/${projectId}/asset-categories/default`).type('form')
        .send({ defaultCategory: `category:${ownCategory.id}`, _csrf: csrfToken }).expect(422);
      expect(lastAssetsRenderModel(renderSpy).categoryManagement.assetBrowserPreference.selectedValue)
        .toBe(`category:${ownCategory.id}`);

      const malformed = await agent.post(`/projects/${projectId}/asset-categories/default`).type('form')
        .send({ defaultCategory: 'unexpected', _csrf: csrfToken }).expect(422);
      expect(lastAssetsRenderModel(renderSpy).categoryManagement.assetBrowserPreference.selectedValue)
        .toBe('unexpected');
      expect(findProjectPreference(ctx.db, projectId)).toEqual(before);
    });

    it('requires CSRF and keeps archived preference controls read-only while rejecting direct POSTs', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Category Default Archived');
      const [category] = listProjectCategories(ctx.db, projectId);
      await agent.post(`/projects/${projectId}/archive`).type('form').send({ _csrf: csrfToken }).expect(302);

      await agent.post(`/projects/${projectId}/asset-categories/default`).type('form')
        .send({ defaultCategory: 'all' }).expect(403);
       const page = await getCategoryManagementPage(agent, projectId);
      expect(page.text).toMatch(/shown read-only/i);
      expect(page.text).not.toContain(`action="/projects/${projectId}/asset-categories/default"`);

      const rejected = await agent.post(`/projects/${projectId}/asset-categories/default`).type('form')
        .send({ defaultCategory: `category:${category.id}`, _csrf: csrfToken }).expect(409);
      expect(rejected.text).toMatch(/archived/i);
      expect(rejected.text).not.toContain(`action="/projects/${projectId}/asset-categories/default"`);
      expect(findProjectPreference(ctx.db, projectId)).toEqual({
        default_category_mode: 'inherit',
        default_category_id: null,
      });
    });
  });

  // ─── Add ─────────────────────────────────────────────────────────────

  describe('add', () => {
    // A disabled category is created only through its keyed type
    // (project-disabled-category-creation-http.test.js); unkeyed it is 428.
    it('adds an enabled category with a real boolean and refuses an unkeyed disabled one before the service', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Add Booleans');

      await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: 'Raw', directorySlug: 'raw', enabled: 'on', _csrf: csrfToken }).expect(302);
      await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: 'Drafts', directorySlug: 'drafts', enabled: '0', _csrf: csrfToken }).expect(428);

      expect(fake.add).toHaveBeenCalledExactlyOnceWith(ofProject(projectId), { displayName: 'Raw', slug: 'raw' }, expect.any(Function));
    });

    it('defaults an omitted enabled field to enabled', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Add Default Enabled');

      await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: 'Drafts', directorySlug: 'drafts', _csrf: csrfToken }).expect(302);

      expect(ctx.db.prepare(`
        SELECT enabled FROM project_asset_categories
        WHERE project_id = ? AND directory_slug = ?
      `).get(projectId, 'drafts').enabled).toBe(1);
    });

    // The unchecked draft of a keyed refusal is retained by the keyed answer
    // (project-disabled-category-creation-http.test.js).
    it('renders the initial switch checked, retains it on validation failure and refuses an unkeyed unchecked Add', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const renderSpy = vi.spyOn(app, 'render');
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Add Switch State');

       const initial = await getCategoryManagementPage(agent, projectId);
      expect(initial.text).toMatch(/<input\s+type="checkbox"\s+id="add-enabled"[\s\S]*?checked/);

      await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: '', directorySlug: 'unchecked', enabled: '0', _csrf: csrfToken }).expect(428);
      expect(listProjectCategories(ctx.db, projectId).some((row) => row.directory_slug === 'unchecked')).toBe(false);

      const checked = await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: '', directorySlug: 'checked', enabled: ['0', '1'], _csrf: csrfToken }).expect(422);
      expect(lastAssetsRenderModel(renderSpy).categoryManagement.addValues.enabled).toBe(true);
    });

    it('rejects a malformed enabled value with 422 and does not create a category', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const renderSpy = vi.spyOn(app, 'render');
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Add Malformed Enabled');

      const res = await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: 'Malformed', directorySlug: 'malformed', enabled: 'maybe', _csrf: csrfToken }).expect(422);
      const model = lastAssetsRenderModel(renderSpy);
      expect(model.categoryManagement.addValues).toEqual({
        displayName: 'Malformed',
        directorySlug: 'malformed',
        enabled: true,
      });
      expect(model.categoryManagement.addErrors.enabled).toMatch(/enabled value must be/i);
      expect(listProjectCategories(ctx.db, projectId).some((row) => row.directory_slug === 'malformed')).toBe(false);
    });

    it('rejects invalid input with a controlled 422 response', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const renderSpy = vi.spyOn(app, 'render');
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Add Invalid');

      const res = await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: '', directorySlug: 'raw', _csrf: csrfToken }).expect(422);
      expect(lastAssetsRenderModel(renderSpy).categoryManagement.addErrors.displayName)
        .toMatch(/required/i);
    });

    it('rejects a slug conflict with a controlled 422 response', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const renderSpy = vi.spyOn(app, 'render');
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Add Slug Conflict');
      const [existing] = listProjectCategories(ctx.db, projectId);

      const res = await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: 'Dup', directorySlug: existing.directory_slug, _csrf: csrfToken }).expect(422);
      expect(lastAssetsRenderModel(renderSpy).categoryManagement.addErrors.directorySlug)
        .toMatch(/already exists/i);
      expect(res.text).not.toContain('SQLITE');
    });

    it('redirects with a success notice', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Add Success');

      const res = await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: 'Raw', directorySlug: 'raw', _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=category_added`);
    });

    it('returns the updated server-rendered dialog state for an enhanced add', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Enhanced Add');

      const response = await agent
        .post(`/projects/${projectId}/asset-categories`)
        .set('Accept', 'application/json')
        .type('form')
        .send({ displayName: 'Storyboards', directorySlug: 'storyboards', _csrf: csrfToken })
        .expect(200);

      expect(response.headers.location).toBeUndefined();
      expect(response.body).toMatchObject({
        status: 'success',
        message: 'Category added.',
        focus: 'add-displayName',
      });
      expect(response.body.html).toContain('data-category-management-status');
      expect(response.body.html).toContain('data-category-label="Storyboards"');
      expect(response.body.html).toContain('<code>storyboards</code>');
      expect(response.body.html).toContain('data-category-reorder-list');
      const activeCategory = listProjectCategories(ctx.db, projectId)[0];
      expectActiveCategoryManagement(response.body.html, projectId, activeCategory.id);
    });

    it('returns submitted add values and field errors for an enhanced validation failure', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Enhanced Add Invalid');

      const response = await agent
        .post(`/projects/${projectId}/asset-categories`)
        .set('Accept', 'application/json')
        .type('form')
        .send({ displayName: '', directorySlug: 'drafts', enabled: '1', _csrf: csrfToken })
        .expect(422);

      expect(response.body).toMatchObject({
        status: 'error',
        values: { displayName: '', directorySlug: 'drafts', enabled: true },
        errors: { displayName: 'Display name is required.' },
        focus: 'add-displayName',
      });
      expect(response.body.html).toMatch(/id="add-displayName"[^>]*aria-describedby="add-displayName-help add-displayName-error"[^>]*aria-invalid="true"/);
      expect(response.body.html).toContain('value="drafts"');
      expect(listProjectCategories(ctx.db, projectId).some((row) => row.directory_slug === 'drafts')).toBe(false);
    });

    it('preserves the supplied Assets filter/view context and requests dialog reopening', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const renderSpy = vi.spyOn(app, 'render');
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Add Context');
      const returnTo = `/projects/${projectId}/assets?${[
        'category=all',
        'search=hero',
        'presence=present',
        'usage=unused',
        'sort=size',
        'order=desc',
        'page=2',
        'pageSize=50',
        'view=list',
      ].join('&')}`;

      const res = await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({
          displayName: 'Context Category',
          directorySlug: 'context-category',
          returnTo,
          _csrf: csrfToken,
        })
        .expect(302);

      expect(res.headers.location).toBe(
        `/projects/${projectId}/assets?category=all&search=hero&presence=present&usage=unused&sort=size&order=desc&page=2&pageSize=50&view=list&manage_categories=1&notice=category_added`
      );

      await agent.get(res.headers.location).expect(200);
      const assetsModel = lastAssetsRenderModel(renderSpy);
      expect(assetsModel.categoryManagementDialogOpen).toBe(true);
      expect(assetsModel.categoryManagement.notice).toEqual({
        variant: 'success',
        text: 'Category added.',
      });
      expect(assetsModel.categoryManagementReturnUrl).toBe(
        `/projects/${projectId}/assets?category=all&search=hero&presence=present&usage=unused&sort=size&order=desc&pageSize=50&view=list`
      );
    });
  });

  // ─── Display-name editing ──────────────────────────────────────────────

  describe('display-name editing', () => {
    it('does not submit or mutate the directory slug', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const core = makeFakeCategoryCatalogue();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Name Only');
      const [category] = listProjectCategories(ctx.db, projectId);

      await agent
        .post(`/projects/${projectId}/asset-categories/${category.id}/name`)
        .type('form')
        .send({ displayName: 'Renamed Label', directorySlug: 'attempted-hijack', _csrf: csrfToken })
        .expect(302);

      expect(core.decide.mock.calls).toEqual([[projectId, 'rename', { category: category.id, display_name: 'Renamed Label' }]]);
    });

    it('handles success and validation failure safely', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const renderSpy = vi.spyOn(app, 'render');
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Name Edit Behavior');
      const categoriesBefore = listProjectCategories(ctx.db, projectId);
      const [category] = categoriesBefore;
      const preferenceBefore = findProjectPreference(ctx.db, projectId);
      const project = ctx.db.prepare('SELECT * FROM projects WHERE id = ?').get(projectId);
      const projectDir = resolveProjectDir(ctx.projectsRoot, project.project_dir);
      const directoriesBefore = fs.readdirSync(projectDir).sort();

      const okRes = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/name`).type('form')
        .send({ displayName: 'New Label', _csrf: csrfToken }).expect(302);
      expect(okRes.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=category_name_updated`);

      const afterSuccess = listProjectCategories(ctx.db, projectId);
      expect(afterSuccess.find((row) => row.id === category.id).display_name).toBe('New Label');
      expect(afterSuccess.find((row) => row.id === category.id).directory_slug).toBe(category.directory_slug);
      expect(afterSuccess.map((row) => ({ id: row.id, enabled: row.enabled })))
        .toEqual(categoriesBefore.map((row) => ({ id: row.id, enabled: row.enabled })));
      expect(findProjectPreference(ctx.db, projectId)).toEqual(preferenceBefore);
      expect(fs.readdirSync(projectDir).sort()).toEqual(directoriesBefore);

      const invalidValue = '   ';
      const failRes = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/name`).type('form')
        .send({ displayName: invalidValue, _csrf: csrfToken }).expect(422);
      expect(failRes.text).toContain('Assets — Name Edit Behavior');
      expect(lastAssetsRenderModel(renderSpy).categoryManagement.nameEdit).toEqual({
        categoryId: category.id,
        values: { displayName: invalidValue },
        errors: { displayName: 'Display name is required.' },
      });

      const afterFailure = listProjectCategories(ctx.db, projectId);
      expect(afterFailure.find((row) => row.id === category.id).display_name).toBe('New Label');
      expect(afterFailure.map((row) => ({ id: row.id, enabled: row.enabled })))
        .toEqual(categoriesBefore.map((row) => ({ id: row.id, enabled: row.enabled })));
      expect(findProjectPreference(ctx.db, projectId)).toEqual(preferenceBefore);
      expect(fs.readdirSync(projectDir).sort()).toEqual(directoriesBefore);
    });

    it('returns server-rendered state for enhanced rename success and validation failure', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Enhanced Rename');
      const [category] = listProjectCategories(ctx.db, projectId);

      const success = await agent
        .post(`/projects/${projectId}/asset-categories/${category.id}/name`)
        .set('Accept', 'application/json')
        .type('form')
        .send({ displayName: 'Renamed Live', _csrf: csrfToken })
        .expect(200);
      expect(success.body).toMatchObject({
        status: 'success',
        message: 'Display name updated.',
        categoryId: category.id,
        focus: `name-${category.id}`,
      });
      expect(success.body.html).toContain('value="Renamed Live"');
      expect(success.body.html).toContain('data-category-label="Renamed Live"');

      const failure = await agent
        .post(`/projects/${projectId}/asset-categories/${category.id}/name`)
        .set('Accept', 'application/json')
        .type('form')
        .send({ displayName: '   ', _csrf: csrfToken })
        .expect(422);
      expect(failure.body).toMatchObject({
        status: 'error',
        values: { displayName: '   ' },
        errors: { displayName: 'Display name is required.' },
        categoryId: category.id,
        focus: `name-${category.id}`,
      });
      expect(failure.body.html).toContain('role="alert"');
      expect(failure.body.html).toContain('value="   "');
    });
  });

  // ─── Enable and disable ─────────────────────────────────────────────────

  describe('enable and disable', () => {
    it('unified switch route parses unchecked and hidden-plus-checked values', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const core = makeFakeCategoryCatalogue();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Unified Switch Ops');
      const [category] = listProjectCategories(ctx.db, projectId);

      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form')
        .send({ enabled: '0', _csrf: csrfToken }).expect(302);
      expect(core.decide.mock.calls).toEqual([[projectId, 'disable', { category: category.id }]]);
      expect(fake.enable).not.toHaveBeenCalled();

      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form')
        .send({ enabled: ['0', '1'], _csrf: csrfToken }).expect(302);
      expect(fake.enable).toHaveBeenCalledExactlyOnceWith(ofProject(projectId), { categoryId: category.id, slug: category.directory_slug }, expect.any(Function));
      expect(core.decide).toHaveBeenCalledTimes(1);
    });

    it('rejects malformed switch values with 422 and preserves the category', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const renderSpy = vi.spyOn(app, 'render');
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Malformed Switch');
      const [category] = listProjectCategories(ctx.db, projectId);

      const res = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form')
        .send({ enabled: ['0', '1', '1'], _csrf: csrfToken }).expect(422);
      expect(lastAssetsRenderModel(renderSpy).categoryManagement.enabledControl).toEqual({
        categoryId: category.id,
        submitted: null,
        errorMessage: expect.stringMatching(/enabled value must be/i),
      });
      expect(ctx.db.prepare('SELECT enabled FROM project_asset_categories WHERE id = ?').get(category.id).enabled).toBe(1);
    });

    it('unified switch route invokes the correct service operation for each state', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const core = makeFakeCategoryCatalogue();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Enable Disable Ops');
      const [category] = listProjectCategories(ctx.db, projectId);

      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: '0', _csrf: csrfToken }).expect(302);
      expect(core.decide.mock.calls).toEqual([[projectId, 'disable', { category: category.id }]]);
      expect(fake.enable).not.toHaveBeenCalled();

      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: ['0', '1'], _csrf: csrfToken }).expect(302);
      expect(fake.enable).toHaveBeenCalledExactlyOnceWith(ofProject(projectId), { categoryId: category.id, slug: category.directory_slug }, expect.any(Function));
      expect(core.decide).toHaveBeenCalledTimes(1);
    });

    it('disabled-state copy communicates that files remain', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Disable Copy');
      const [category] = listProjectCategories(ctx.db, projectId);

      const res = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: '0', _csrf: csrfToken }).expect(302);
      const page = await agent.get(`/projects/${projectId}/assets?manage_categories=1&notice=category_disabled`).expect(200);
      expect(page.text).toMatch(/files were not touched|files remain/i);
    });

    it('rejects mutation on an archived project', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Enable Archived');
      const [category] = listProjectCategories(ctx.db, projectId);
      await agent.post(`/projects/${projectId}/archive`).type('form').send({ _csrf: csrfToken }).expect(302);

      const res = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: '0', _csrf: csrfToken }).expect(409);
      expect(res.text).toMatch(/archived/i);
      const unchanged = ctx.db.prepare('SELECT enabled FROM project_asset_categories WHERE id = ?').get(category.id);
      expect(unchanged.enabled).toBe(1);

      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form')
        .send({ enabled: '0', _csrf: csrfToken }).expect(409);
    });

    it('renders a controlled error, with no stack trace, when enabling fails', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      fake.enable.mockImplementationOnce(async () => ({
        mode: 'enable', category_id: null, operation_id: null, outcome: 'failed', directory: null, refusal: null, phase: null, failure: 'the project directory at internal path could not be reached',
      }));
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Enable Failure');
      const [category] = listProjectCategories(ctx.db, projectId);

      const res = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: ['0', '1'], _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=category_enable_failed`);
      const page = await agent.get(`/projects/${projectId}/assets?manage_categories=1&notice=category_enable_failed`).expect(200);
      expect(page.text).not.toContain('internal path');
    });

    it('tells a refused disablement as not saved, and nothing of a directory it does not reach for', async () => {
      ctx = setupTmp();
      const core = makeFakeCategoryCatalogue();
      core.decide.mockImplementation(async () => ({ outcome: 'failed', refusal: null, phase: null, failure: 'internal' }));
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Disable Failure');
      const [category] = listProjectCategories(ctx.db, projectId);

      const res = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: '0', _csrf: csrfToken }).expect(302);
      expect(new URL(res.headers.location, 'http://localhost').searchParams.get('notice')).toBe('category_mutation_failed');
    });
  });

  // ─── Reorder and move ───────────────────────────────────────────────────

  describe('reorder and move', () => {
    it('a complete reorder passes the full ID permutation', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const core = makeFakeCategoryCatalogue();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Reorder Full');

      await agent.post(`/projects/${projectId}/asset-categories/reorder`).type('form')
        .send({ orderedCategoryIds: '3,1,2', _csrf: csrfToken }).expect(302);
      expect(core.decide.mock.calls).toEqual([[projectId, 'reorder', { ordered_category_ids: [3, 1, 2] }]]);
    });

    it('persists a valid arbitrary order, redirects with a controlled notice, and renders it on the following GET', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Reorder Success');
      const rows = listProjectCategories(ctx.db, projectId);
      const orderedRows = [rows[2], rows[0], rows[4], rows[1], rows[3]];
      const orderedCategoryIds = orderedRows.map((row) => row.id).join(',');

      const res = await agent.post(`/projects/${projectId}/asset-categories/reorder`).type('form')
        .send({ orderedCategoryIds, _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=category_reordered`);
      expect(listProjectCategories(ctx.db, projectId).map((row) => row.id)).toEqual(orderedRows.map((row) => row.id));
      expect(listProjectCategories(ctx.db, projectId).map((row) => row.display_order)).toEqual([0, 1, 2, 3, 4]);

      const page = await agent.get(`/projects/${projectId}/assets?manage_categories=1&notice=category_reordered`).expect(200);
      expect(page.text).toContain('Category order updated.');
      const positions = orderedRows.map((row) => page.text.indexOf(`id="name-${row.id}"`));
      expect(positions).toEqual([...positions].sort((a, b) => a - b));
    });

    it('duplicate, malformed, and unknown IDs are controlled, not thrown to the client', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Reorder Bad Input');
      const [category] = listProjectCategories(ctx.db, projectId);
      const before = listProjectCategories(ctx.db, projectId);

      const res = await agent.post(`/projects/${projectId}/asset-categories/reorder`).type('form')
        .send({ orderedCategoryIds: `${category.id},${category.id},not-a-number`, _csrf: csrfToken }).expect(422);
      expect(res.text).toContain('Assets — Reorder Bad Input');
      expect(listProjectCategories(ctx.db, projectId)).toEqual(before);
    });

    it('rejects missing, empty, decimal, partial, negative, and unsafe payload values with 422', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Reorder Strict Input');
      const [first] = listProjectCategories(ctx.db, projectId);
      const before = listProjectCategories(ctx.db, projectId);
      const payloads = [
        {},
        { orderedCategoryIds: '' },
        { orderedCategoryIds: `${first.id}.5` },
        { orderedCategoryIds: `${first.id}abc` },
        { orderedCategoryIds: '0' },
        { orderedCategoryIds: '-1' },
        { orderedCategoryIds: '9007199254740992' },
        { orderedCategoryIds: `${first.id}, ${first.id}` },
      ];

      for (const payload of payloads) {
        const res = await agent.post(`/projects/${projectId}/asset-categories/reorder`).type('form')
          .send({ ...payload, _csrf: csrfToken }).expect(422);
        expect(res.text).toContain('Assets — Reorder Strict Input');
      }

      expect(listProjectCategories(ctx.db, projectId)).toEqual(before);
    });

    it('rejects duplicate, missing, extra, and cross-project IDs with 422 and no mutation', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Reorder Exact Set');
      const otherProjectId = await createProject(agent, csrfToken, 'Reorder Other Project');
      const ownRows = listProjectCategories(ctx.db, projectId);
      const otherRows = listProjectCategories(ctx.db, otherProjectId);
      const ids = ownRows.map((row) => row.id);
      const invalidOrders = [
        [...ids.slice(0, -1), ids[0], ids[0]],
        ids.slice(0, -1),
        [...ids.slice(0, -1), 999999],
        [otherRows[0].id, ...ids.slice(1)],
      ];

      for (const orderedCategoryIds of invalidOrders) {
        const res = await agent.post(`/projects/${projectId}/asset-categories/reorder`).type('form')
          .send({ orderedCategoryIds: orderedCategoryIds.join(','), _csrf: csrfToken }).expect(422);
        expect(res.text).toContain('Assets — Reorder Exact Set');
      }

      expect(listProjectCategories(ctx.db, projectId)).toEqual(ownRows);
      expect(listProjectCategories(ctx.db, otherProjectId)).toEqual(otherRows);
    });

    it('maps an unexpected reorder failure to a controlled notice without exposing raw error text', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const core = makeFakeCategoryCatalogue();
      core.decide.mockImplementationOnce(() => {
        throw new Error('internal reorder detail at a private path');
      });
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Reorder Failure');

      const res = await agent.post(`/projects/${projectId}/asset-categories/reorder`).type('form')
        .send({ orderedCategoryIds: '1', _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=category_reorder_failed`);

      const page = await agent.get(`/projects/${projectId}/assets?manage_categories=1&notice=category_reorder_failed`).expect(200);
      expect(page.text).toContain('Could not update the order. No changes were made.');
      expect(page.text).not.toContain('internal reorder detail');
    });

    it('returns controlled 409 for an archived project and leaves its order unchanged', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Reorder Archived');
      const before = listProjectCategories(ctx.db, projectId);
      await agent.post(`/projects/${projectId}/archive`).type('form').send({ _csrf: csrfToken }).expect(302);

      const res = await agent.post(`/projects/${projectId}/asset-categories/reorder`).type('form')
        .send({ orderedCategoryIds: before.map((row) => row.id).reverse().join(','), _csrf: csrfToken }).expect(409);

      expect(res.text).toMatch(/archived/i);
      expect(res.text).not.toContain('Category order updated.');
      expect(listProjectCategories(ctx.db, projectId)).toEqual(before);
    });

    it('Move Up asks for the move alone: the order it is made in is Core\'s to read', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const core = makeFakeCategoryCatalogue();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Move Up');
      const rows = listProjectCategories(ctx.db, projectId);
      const second = rows[1];

      await agent.post(`/projects/${projectId}/asset-categories/${second.id}/move-up`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(core.decide.mock.calls).toEqual([[projectId, 'move', { category: second.id, direction: 'up' }]]);
    });

    it('Move Down asks for the move alone: the order it is made in is Core\'s to read', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      const core = makeFakeCategoryCatalogue();
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, categoryCatalogueClient: core, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Move Down');
      const rows = listProjectCategories(ctx.db, projectId);
      const first = rows[0];

      await agent.post(`/projects/${projectId}/asset-categories/${first.id}/move-down`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(core.decide.mock.calls).toEqual([[projectId, 'move', { category: first.id, direction: 'down' }]]);
    });

    it('moving the first category up is a controlled no-op', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Boundary Up');
      const before = listProjectCategories(ctx.db, projectId);

      await agent.post(`/projects/${projectId}/asset-categories/${before[0].id}/move-up`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(listProjectCategories(ctx.db, projectId)).toEqual(before);
    });

    it('moving the last category down is a controlled no-op', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Boundary Down');
      const before = listProjectCategories(ctx.db, projectId);

      await agent.post(`/projects/${projectId}/asset-categories/${before[before.length - 1].id}/move-down`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(listProjectCategories(ctx.db, projectId)).toEqual(before);
    });

    it('a category ID from another project returns a controlled not-found response, not a cross-project mutation', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectA = await createProject(agent, csrfToken, 'Scope A');
      const projectB = await createProject(agent, csrfToken, 'Scope B');
      const [categoryB] = listProjectCategories(ctx.db, projectB);

      await agent.post(`/projects/${projectA}/asset-categories/${categoryB.id}/move-up`).type('form').send({ _csrf: csrfToken }).expect(404);
      await agent.post(`/projects/${projectA}/asset-categories/${categoryB.id}/name`).type('form')
        .send({ displayName: 'Hijack', _csrf: csrfToken }).expect(404);
      await agent.post(`/projects/${projectA}/asset-categories/${categoryB.id}/enabled`).type('form')
        .send({ enabled: '0', _csrf: csrfToken }).expect(404);

      const untouched = ctx.db.prepare('SELECT * FROM project_asset_categories WHERE id = ?').get(categoryB.id);
      expect(untouched.project_id).toBe(projectB);
      expect(untouched.display_name).not.toBe('Hijack');
    });
  });

  // ─── Delete ──────────────────────────────────────────────────────────────

  describe('delete', () => {
    it('safe deletion succeeds, including deleting the final category', async () => {
      ctx = setupTmp();
      ctx.db.prepare('UPDATE asset_category_defaults SET enabled = 0 WHERE directory_slug != ?').run('final');
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Delete Final');
      const rows = listProjectCategories(ctx.db, projectId);
      expect(rows).toHaveLength(1);
      expect(rows[0].directory_slug).toBe('final');

      const res = await agent.post(`/projects/${projectId}/asset-categories/${rows[0].id}/delete`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=category_deleted`);
      expect(listProjectCategories(ctx.db, projectId)).toHaveLength(0);
    });

    it('returns updated list/default state for an enhanced delete and preserves protections on failure', async () => {
      ctx = setupTmp();
      ctx.db.prepare('UPDATE asset_category_defaults SET enabled = 0 WHERE directory_slug != ?').run('final');
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Enhanced Delete');
      const [category] = listProjectCategories(ctx.db, projectId);
      const assetRepository = createAssetRepository(ctx.db);
      assetRepository.upsert(projectId, `${category.directory_slug}/a.png`, {
        filename: 'a.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null, categoryId: category.id,
      });

      const failure = await agent
        .post(`/projects/${projectId}/asset-categories/${category.id}/delete`)
        .set('Accept', 'application/json')
        .type('form')
        .send({ _csrf: csrfToken })
        .expect(409);
      expect(failure.body).toMatchObject({
        status: 'error',
        message: expect.stringMatching(/disable/i),
        categoryId: category.id,
      });
      expect(failure.body.html).toContain(`data-category-id="${category.id}"`);

      ctx.db.prepare('DELETE FROM assets WHERE project_id = ?').run(projectId);
      const success = await agent
        .post(`/projects/${projectId}/asset-categories/${category.id}/delete`)
        .set('Accept', 'application/json')
        .type('form')
        .send({ _csrf: csrfToken })
        .expect(200);
      expect(success.body).toMatchObject({
        status: 'success',
        message: 'Category deleted.',
        categoryId: category.id,
      });
      expect(success.body.html).toContain('No categories yet');
      expect(success.body.html).toContain('id="project-asset-categories-default-category"');
      expect(listProjectCategories(ctx.db, projectId)).toHaveLength(0);
    });

    it('HAS_ASSETS instructs disabling instead of deleting', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Delete Has Assets');
      const [category] = listProjectCategories(ctx.db, projectId);
      const assetRepository = createAssetRepository(ctx.db);
      assetRepository.upsert(projectId, `${category.directory_slug}/a.png`, {
        filename: 'a.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null, categoryId: category.id,
      });

      const res = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/delete`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=category_delete_disable_instead`);
      const page = await agent.get(`/projects/${projectId}/assets?manage_categories=1&notice=category_delete_disable_instead`).expect(200);
      expect(page.text).toMatch(/disable/i);
      const stillThere = ctx.db.prepare('SELECT * FROM project_asset_categories WHERE id = ?').get(category.id);
      expect(stillThere).toBeTruthy();
    });

    it('NOT_EMPTY instructs disabling instead of deleting', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Delete Not Empty');
      const [category] = listProjectCategories(ctx.db, projectId);
      const project = ctx.db.prepare('SELECT * FROM projects WHERE id = ?').get(projectId);
      const absPath = resolveProjectDir(ctx.projectsRoot, project.project_dir);
      fs.writeFileSync(path.join(absPath, category.directory_slug, 'stray.txt'), 'stray');

      const res = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/delete`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=category_delete_disable_instead`);
    });

    it('an unsafe-path failure is reported safely, with no internal path or SQL detail', async () => {
      ctx = setupTmp();
      const fake = makeFakeCategoryDirectories();
      fake.remove.mockImplementationOnce(async (project, { categoryId }) => ({
        category_id: categoryId, operation_id: 'a'.repeat(32), outcome: 'refused', refusal: 'link', phase: 'settled', detail: 'C:\\internal\\path is a symbolic link',
      }));
      const app = createApp(
        { appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot },
        { categoryDirectoryClient: fake, authConfig: AUTH_CONFIG }
      );
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Delete Unsafe Path');
      const [category] = listProjectCategories(ctx.db, projectId);

      const res = await agent.post(`/projects/${projectId}/asset-categories/${category.id}/delete`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe(`/projects/${projectId}/assets?category=all&manage_categories=1&notice=category_delete_failed`);
      const page = await agent.get(`/projects/${projectId}/assets?manage_categories=1&notice=category_delete_failed`).expect(200);
      expect(page.text).not.toContain('C:\\internal\\path');
      expect(page.text).not.toContain('SQLITE');
    });

    it('no destructive GET route exists for delete', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'No GET Delete');
      const before = listProjectCategories(ctx.db, projectId);

      await agent.get(`/projects/${projectId}/asset-categories/${before[0].id}/delete`).expect(404);
      expect(listProjectCategories(ctx.db, projectId)).toEqual(before);
    });
  });

  // ─── Integration: real service through HTTP ─────────────────────────────

  describe('integration behavior (real service)', () => {
    it('a successful name edit updates SQLite only, without renaming the directory or writing a manifest', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Manifest Name Edit');
      const [category] = listProjectCategories(ctx.db, projectId);
      const project = ctx.db.prepare('SELECT * FROM projects WHERE id = ?').get(projectId);
      const absPath = resolveProjectDir(ctx.projectsRoot, project.project_dir);
      const dirsBefore = fs.readdirSync(absPath).sort();

      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/name`).type('form')
        .send({ displayName: 'Renamed Label', _csrf: csrfToken }).expect(302);

      expect(fs.readdirSync(absPath).sort()).toEqual(dirsBefore);
      expect(ctx.db.prepare('SELECT display_name FROM project_asset_categories WHERE id = ?').get(category.id))
        .toEqual({ display_name: 'Renamed Label' });
      expect(fs.existsSync(path.join(absPath, MANIFEST_FILENAME))).toBe(false);
    });

    it('disable writes no manifest', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Manifest Mutations');
      const [category] = listProjectCategories(ctx.db, projectId);
      const project = ctx.db.prepare('SELECT * FROM projects WHERE id = ?').get(projectId);
      const absPath = resolveProjectDir(ctx.projectsRoot, project.project_dir);

      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: '0', _csrf: csrfToken }).expect(302);
      expect(ctx.db.prepare('SELECT enabled FROM project_asset_categories WHERE id = ?').get(category.id))
        .toEqual({ enabled: 0 });
      expect(fs.existsSync(path.join(absPath, category.directory_slug))).toBe(true);
      expect(fs.existsSync(path.join(absPath, MANIFEST_FILENAME))).toBe(false);
    });

    it('archived projects remain immutable through every mutation route', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Archived Immutable');
      const before = listProjectCategories(ctx.db, projectId);
      await agent.post(`/projects/${projectId}/archive`).type('form').send({ _csrf: csrfToken }).expect(302);

      await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: 'X', directorySlug: 'x', _csrf: csrfToken }).expect(409);
      await agent.post(`/projects/${projectId}/asset-categories/${before[0].id}/name`).type('form')
        .send({ displayName: 'X', _csrf: csrfToken }).expect(409);
      await agent.post(`/projects/${projectId}/asset-categories/${before[0].id}/delete`).type('form').send({ _csrf: csrfToken }).expect(409);

      expect(listProjectCategories(ctx.db, projectId)).toEqual(before);
    });

    it('mutating a project category never changes the global asset category defaults', async () => {
      ctx = setupTmp();
      const app = createApp({ appName: APP_NAME, db: ctx.db, projectsRoot: ctx.projectsRoot }, { authConfig: AUTH_CONFIG });
      const { agent, csrfToken } = await authenticate(app);
      const projectId = await createProject(agent, csrfToken, 'Defaults Untouched');
      const [category] = listProjectCategories(ctx.db, projectId);
      const defaultsBefore = ctx.db.prepare('SELECT * FROM asset_category_defaults ORDER BY id').all();

      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/name`).type('form')
        .send({ displayName: 'Project Only Name', _csrf: csrfToken }).expect(302);
      await agent.post(`/projects/${projectId}/asset-categories/${category.id}/enabled`).type('form').send({ enabled: '0', _csrf: csrfToken }).expect(302);
      await agent.post(`/projects/${projectId}/asset-categories`).type('form')
        .send({ displayName: 'New Project Category', directorySlug: 'new-project-category', _csrf: csrfToken }).expect(302);

      const defaultsAfter = ctx.db.prepare('SELECT * FROM asset_category_defaults ORDER BY id').all();
      expect(defaultsAfter).toEqual(defaultsBefore);
    });
  });
});
