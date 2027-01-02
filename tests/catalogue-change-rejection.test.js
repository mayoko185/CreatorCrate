/**
 * What a request answers when CreatorCrate Core cannot be asked, or cannot
 * tell what a catalogue change did: an answer always, a change that was made
 * never told as failed, and one of unknown outcome told as exactly that.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp } from './helpers/app.js';
import { getDisabledModeCsrf } from './helpers/auth.js';
import { isCatalogueRequest } from './helpers/catalogue-core.js';
import { openTestDatabase } from './helpers/database.js';
import { installationAuthentication, issuingConnection } from './helpers/native-authentication-double.js';
import { closeDatabase } from '../src/db.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { assetTagReviewToken } from '../src/services/asset-tag-service.js';
import { catalogueRecords } from './helpers/catalogue-records.js';
import { releaseRecords } from './helpers/release-records.js';

const UNCONFIRMED = 'could not be confirmed';
// A request left unanswered must fail its test long before the runner does.
// The jobs that change the catalogue alone.
const CHANGING_JOBS = ['catalogue_change', 'category_catalogue'];
const ANSWER_MS = 10_000;

describe('a catalogue change without an answer', () => {
  let tmpDir;
  let db;
  let records;
  let agent;
  let csrfToken;
  let project;
  let asset;
  let tag;
  let release;
  // `submissions` are refused, `outcomes` are given as unknown, `reads` fail, or only `settings` or `releases`; `readsAfterChange` do once one was made.
  let faults;
  const unhandled = [];
  const onUnhandled = (reason) => { unhandled.push(reason); };

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-change-rejection-'));
    const appDataRoot = path.join(tmpDir, 'app');
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    records = catalogueRecords(db);
    faults = {};
    const authentication = installationAuthentication(appDataRoot);
    const connection = issuingConnection(authentication, { database: () => db });
    const { jobRequest } = connection;
    const refused = () => new WorkerErrorResponse({ code: 'read_unavailable', message: 'internal detail', id: null });
    connection.jobRequest = async function faultyJobRequest(type, fields, { consume = (reply) => reply, ...options } = {}) {
      if (faults.reads && type.startsWith('catalogue_') && isCatalogueRequest(type)) throw refused();
      if (faults.settings && type === 'catalogue_settings') throw refused();
      if (faults.releases && type === 'catalogue_releases') throw refused();
      if (faults.submissions && type === 'job_submit' && CHANGING_JOBS.includes(fields.job?.kind)) throw refused();
      return jobRequest.call(this, type, fields, {
        ...options,
        consume(reply) {
          const kind = CHANGING_JOBS.find((each) => reply.result?.[each]);
          if (!kind) return consume(reply);
          const summary = reply.result[kind];
          if (faults.readsAfterChange) faults.reads = true;
          return consume(faults.outcomes
            ? { ...reply, result: { [kind]: { ...summary, outcome: 'uncertain', applied: null, preference: null, failure: 'internal detail' } } }
            : reply);
        },
      });
    };
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot, appDataRoot }, { authentication, nativeConnection: connection });
    ({ agent, csrfToken } = await getDisabledModeCsrf(app, appDataRoot));
    project = Number(db.prepare(`INSERT INTO projects (title, slug, status, project_type, project_dir)
      VALUES ('Unanswered', 'unanswered', 'planned', 'comic', '000001-unanswered')`).run().lastInsertRowid);
    asset = Number(db.prepare(`INSERT INTO assets (project_id, relative_path, filename, extension, mime_type)
      VALUES (?, 'a.png', 'a.png', 'png', 'image/png')`).run(project).lastInsertRowid);
    tag = records.createTag({ name: 'Existing' }).id;
    release = releaseRecords(db).create(project, { title: 'Unanswered release' }).id;
    vi.spyOn(console, 'error').mockImplementation(() => {});
    unhandled.length = 0;
    process.on('unhandledRejection', onUnhandled);
  });

  afterEach(async () => {
    // Node reports a rejection without a handler once the turn it happened in ended.
    await new Promise((resolve) => { setImmediate(resolve); });
    process.off('unhandledRejection', onUnhandled);
    expect(unhandled).toEqual([]);
    vi.restoreAllMocks();
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const stored = () => ({
    tags: records.list().map(({ display_name: name }) => name),
    projectTags: records.listProjectTags(project).length,
    assetTags: records.listAssetTags(asset).length,
    releases: db.prepare(`SELECT id, title, planned_date, published_date IS NOT NULL AS published, archived_at IS NOT NULL AS archived
      FROM releases ORDER BY id`).all(),
    members: db.prepare('SELECT release_id, asset_id, role FROM release_assets ORDER BY release_id, sort_order').raw().all(),
    primary: db.prepare('SELECT asset_id FROM project_primary_images WHERE project_id = ?').pluck().get(project),
    archived: db.prepare('SELECT status FROM projects WHERE id = ?').pluck().get(project) === 'archived',
    statuses: records.getStatusCatalogue(),
    meta: Object.fromEntries(db.prepare('SELECT key, value FROM app_meta').raw().all()),
    own: Object.fromEntries(db.prepare(`
      SELECT page_key || '.' || option_key, value FROM project_page_defaults WHERE project_id = ?
    `).raw().all(project)),
    preference: db.prepare('SELECT default_category_mode FROM project_asset_browser_preferences WHERE project_id = ?').pluck().get(project),
    categories: db.prepare('SELECT directory_slug, display_name, enabled FROM asset_category_defaults ORDER BY display_order, id').raw().all(),
  });
  const reviewed = () => assetTagReviewToken({ projectId: project, assetId: asset, tagIds: [] });

  const attach = () => releaseRecords(db).addAsset(release, asset, 'attachment', 0);
  const CHANGES = [
    {
      name: 'editing a release',
      request: () => [`/releases/${release}`, { title: 'Renamed', expectedPatreonUrl: '' }, 'application/json'],
      changed: (now) => now.releases[0].title === 'Renamed',
      afterwards: 200,
    },
    { name: 'publishing a release', request: () => [`/releases/${release}/publish`], changed: (now) => now.releases[0].published === 1 },
    { name: 'archiving a release', request: () => [`/releases/${release}/archive`], changed: (now) => now.releases[0].archived === 1 },
    { name: 'deleting a release', request: () => [`/releases/${release}/delete`], changed: (now) => now.releases.length === 0 },
    {
      name: 'scheduling a release',
      request: () => [`/releases/${release}/schedule`, { plannedDate: '2031-02-03', plannedTime: '', expectedPlannedDate: '', expectedPlannedTime: '' }],
      changed: (now) => now.releases[0].planned_date === '2031-02-03',
      afterwards: 200,
    },
    { name: "saving a release's assets", request: () => [`/releases/${release}/assets`, { selectedAssetIds: String(asset) }], changed: (now) => now.members.length === 1 },
    { name: "removing a release's asset", prepare: attach, request: () => [`/releases/${release}/assets/${asset}/remove-selected`], changed: (now) => now.members.length === 0 },
    {
      name: "choosing a release asset's role",
      prepare: attach,
      request: () => [`/releases/${release}/assets/${asset}/role`, { role: 'primary' }],
      changed: (now) => now.members[0][2] === 'primary',
    },
    {
      name: 'adding assets to a release from their project',
      request: () => [`/projects/${project}/assets/add-to-release`, { releaseId: String(release), selectedAssetIds: String(asset), category: 'all' }],
      changed: (now) => now.members.length === 1,
    },
    { name: 'renaming a tag', request: () => [`/settings/tags/${tag}/edit`, { name: 'Renamed' }], changed: (now) => now.tags[0] === 'Renamed' },
    { name: 'deleting a tag', request: () => [`/settings/tags/${tag}/delete`], changed: (now) => now.tags.length === 0 },
    { name: "saving a project's tags", request: () => [`/projects/${project}/tags`, { tagIds: String(tag) }], changed: (now) => now.projectTags === 1 },
    {
      name: "saving an asset's tags",
      request: () => [`/projects/${project}/assets/${asset}/tags`, { origin: 'asset-edit', tagIds: String(tag), tagReview: reviewed() }],
      changed: (now) => now.assetTags === 1,
    },
    { name: 'archiving a project', request: () => [`/projects/${project}/archive`], changed: (now) => now.archived },
    {
      name: "changing an option's color",
      request: () => ['/settings/defaults/project-options/status/ready/color', { color: '#010203' }],
      changed: (now) => now.statuses.some(({ color }) => color === '#010203'),
    },
    {
      name: 'reordering options',
      request: () => ['/settings/defaults/project-options/status/reorder', { orderedValues: ['completed', 'ready', 'in-progress', 'planned', 'tbd'] }],
      changed: (now) => now.statuses[0].value === 'completed',
    },
    {
      name: 'deleting an option in use',
      request: () => ['/settings/defaults/project-options/status/planned/delete', { replacement: 'ready' }],
      changed: (now) => now.statuses.every(({ value }) => value !== 'planned'),
    },
    { name: 'turning the blur filter on', request: () => ['/projects/nsfw-filter', { enabled: '1' }], changed: (now) => now.tags.includes('NSFW') },
    {
      name: 'saving the defaults of the projects page',
      request: () => ['/projects/defaults', { ...LIST, status: 'all', projectType: 'all', tag: 'all' }],
      changed: (now) => now.meta['page_defaults.projects.sort'] === 'title',
    },
    {
      name: 'resetting the defaults of the projects page',
      prepare: () => setMeta('page_defaults.projects.view', 'list'),
      request: () => ['/projects/defaults/reset', { defaultsGeneration: '0' }],
      changed: (now) => now.meta['page_defaults.projects.view'] === undefined,
    },
    {
      name: 'saving the defaults of the releases page',
      request: () => ['/releases/defaults', { sort: 'title', order: 'desc', defaultsGeneration: '0' }],
      changed: (now) => now.meta['page_defaults.releases.sort'] === 'title',
    },
    {
      name: 'resetting the defaults of the releases page',
      prepare: () => setMeta('page_defaults.releases.order', 'asc'),
      request: () => ['/releases/defaults/reset', { defaultsGeneration: '0' }],
      changed: (now) => now.meta['page_defaults.releases.order'] === undefined,
    },
    {
      name: 'saving the defaults of the calendar',
      request: () => ['/calendar/defaults', { view: 'list', status: 'all', weekStart: 'monday', defaultsGeneration: '0' }],
      changed: (now) => now.meta['page_defaults.calendar.view'] === 'list',
    },
    {
      name: 'resetting the defaults of the calendar',
      prepare: () => setMeta('page_defaults.calendar.view', 'list'),
      request: () => ['/calendar/defaults/reset', { defaultsGeneration: '0' }],
      changed: (now) => now.meta['page_defaults.calendar.view'] === undefined,
    },
    {
      name: 'saving the defaults of the asset library',
      request: () => ['/asset-viewer/defaults', {
        ...LIST, sort: 'filename', pageSize: '25', extension: 'all', category: 'all', presence: 'all', tag: 'all',
      }],
      changed: (now) => now.meta['page_defaults.asset_viewer.sort'] === 'filename',
    },
    {
      name: 'resetting the defaults of the asset library',
      prepare: () => setMeta('page_defaults.asset_viewer.sort', 'filename'),
      request: () => ['/asset-viewer/defaults/reset', { defaultsGeneration: '0' }],
      changed: (now) => now.meta['page_defaults.asset_viewer.sort'] === undefined,
    },
    {
      name: "saving a project's own defaults of its assets",
      request: () => [`/projects/${project}/assets/defaults`, { ...ASSETS, scope: 'project', loadedScope: 'project' }],
      changed: (now) => now.own['projectAssets.sort'] === 'modified',
    },
    {
      name: "resetting a project's own defaults of its assets",
      prepare: () => db.prepare("INSERT INTO project_page_defaults (project_id, page_key, option_key, value) VALUES (?, 'projectAssets', 'sort', 'modified')").run(project),
      request: () => [`/projects/${project}/assets/defaults/reset`, { scope: 'project', defaultsGeneration: '0' }],
      changed: (now) => now.own['projectAssets.sort'] === undefined,
    },
    {
      name: 'saving the settings',
      request: () => ['/settings/defaults', { clockFormat: '24h' }],
      changed: (now) => Object.values(now.meta).includes('24h'),
    },
    {
      name: 'saving the Windows projects path',
      request: () => ['/settings/open-locally', { windowsProjectsPath: 'X:\\Projects' }],
      changed: (now) => Object.values(now.meta).includes('X:\\Projects'),
    },
    {
      name: 'saving the asset browser default',
      request: () => ['/settings/asset-categories/browser-default', { defaultCategory: category().directory_slug }],
      prepare: () => setMeta('asset_browser.default_category', 'all'),
      changed: (now) => now.meta['asset_browser.default_category'] !== 'all',
    },
    {
      name: "choosing a project's primary image",
      request: () => [`/projects/${project}/assets/${asset}/primary-image`],
      changed: (now) => now.primary === asset,
      afterwards: 503,
    },
    {
      name: "clearing a project's primary image",
      prepare: () => db.prepare('INSERT INTO project_primary_images (project_id, asset_id) VALUES (?, ?)').run(project, asset),
      request: () => [`/projects/${project}/assets/${asset}/primary-image/remove`],
      changed: (now) => now.primary === undefined,
      // Its redirect names the place of the asset, which it reads.
      afterwards: 503,
    },
    {
      name: "saving a project's asset browser default",
      request: () => [`/projects/${project}/asset-categories/default`, { defaultCategory: 'all' }],
      changed: (now) => now.preference === 'all',
      // Its redirect shows the project's categories, which it reads.
      afterwards: 503,
    },
    {
      name: 'turning a default category off',
      request: () => [`/settings/asset-categories/${category().id}/enabled`, { enabled: '0' }],
      changed: (now) => now.categories[0][2] === 0,
    },
    {
      name: 'editing a default category',
      request: () => [`/settings/asset-categories/${category().id}`, {
        displayName: 'Edited', directorySlug: category().directory_slug,
        reviewedDisplayName: category().display_name, reviewedDirectorySlug: category().directory_slug,
      }],
      changed: (now) => now.categories[0][1] === 'Edited',
    },
    {
      name: 'deleting a default category',
      request: () => [`/settings/asset-categories/${category().id}/delete`],
      changed: (now) => now.categories.length === categories - 1,
    },
    {
      name: 'moving a default category',
      request: () => [`/settings/asset-categories/${category().id}/move-down`],
      changed: (now) => now.categories[1][0] === firstSlug,
      // An order that was not saved is told by a notice of its own.
      notice: { failed: 'category_reorder_failed', unknown: 'category_mutation_unconfirmed' },
    },
  ];
  const LIST = { view: 'list', gridStyle: 'cropped', sort: 'title', order: 'asc', defaultsGeneration: '0' };
  const ASSETS = {
    view: 'list', gridStyle: 'cropped', gridSize: 'large', listSize: 'compact', sort: 'modified', order: 'desc',
    pageSize: '25', extension: 'all', tag: 'all', defaultsGeneration: '0',
  };
  const setMeta = (key, value) => db.prepare('INSERT OR REPLACE INTO app_meta (key, value) VALUES (?, ?)').run(key, value);
  const category = () => db.prepare('SELECT * FROM asset_category_defaults ORDER BY display_order, id').get();
  // The default categories before the change.
  let categories;
  let firstSlug;
  const arrange = (prepare) => {
    prepare?.();
    ({ length: categories, 0: [firstSlug] } = stored().categories);
  };
  const noticeOf = (response) => new URL(response.headers.location, 'http://localhost').searchParams.get('notice');
  const post = (url, fields = {}, accept = 'text/html') => agent.post(url).timeout(ANSWER_MS).set('Accept', accept).type('form')
    .send({ ...fields, _csrf: csrfToken });

  it.each(CHANGES)('$name: tells that Core could not be asked, changing nothing', async ({ request, prepare, notice }) => {
    arrange(prepare);
    const before = stored();
    faults.submissions = true;
    const response = await post(...request());
    if (notice) expect(noticeOf(response)).toBe(notice.failed);
    else expect(response.status).toBeGreaterThanOrEqual(500);
    expect(response.text).not.toContain('internal detail');
    expect(response.text).not.toContain(UNCONFIRMED);
    expect(stored()).toEqual(before);
  });

  it.each(CHANGES)('$name: never tells a change of unknown outcome as failed', async ({ request, changed, prepare, notice }) => {
    arrange(prepare);
    faults.outcomes = true;
    const response = await post(...request());
    if (notice) expect(noticeOf(response)).toBe(notice.unknown);
    else expect(response.status).toBe(500);
    expect(response.text).not.toContain('internal detail');
    expect(response.text).not.toMatch(/nothing (was|has been) (changed|archived|saved)|previous setting was kept|no changes were made/i);
    expect(changed(stored())).toBe(true);
  });

  it.each(CHANGES)('$name: answers a change that was made with its own redirect, whatever can be read afterwards', async ({ request, changed, prepare, afterwards = 302 }) => {
    arrange(prepare);
    expect(changed(stored())).toBe(false);
    faults.readsAfterChange = true;
    const response = await post(...request());
    expect(response.status, response.text.slice(0, 200)).toBe(afterwards);
    expect(response.text).not.toMatch(/could not be saved|no changes were made/i);
    expect(changed(stored())).toBe(true);
  });

  it('tells how many assets were added to a release, though the page to return to cannot be read', async () => {
    faults.readsAfterChange = true;
    const response = await post(`/projects/${project}/assets/add-to-release`, {
      releaseId: String(release), selectedAssetIds: String(asset), category: 'all', sort: 'size',
    });
    expect(response.status).toBe(302);
    expect(response.headers.location).toBe(`/projects/${project}/assets?bulk_added=1&bulk_already=0`);
    expect(stored().members).toEqual([[release, asset, 'attachment']]);
  });

  it('answers every view of releases that cannot be read, and refuses a change that needs one', async () => {
    faults.releases = true;
    const before = stored();
    for (const url of ['/', '/calendar', '/releases', `/releases/${release}`, `/releases/${release}/edit`,
      `/releases/${release}/publish`, `/projects/${project}`, `/projects/${project}/assets`]) {
      const response = await agent.get(url).timeout(ANSWER_MS);
      if (response.status === 302) continue;
      expect(response.status, url).toBe(503);
      expect(response.text, url).not.toContain('internal detail');
    }
    expect(stored()).toEqual(before);
  });

  it('acknowledges an enhanced save of defaults that was made, though they cannot be read again', async () => {
    faults.readsAfterChange = true;
    const response = await post('/calendar/defaults', {
      view: 'list', status: 'all', weekStart: 'monday', defaultsGeneration: '0', defaultsOperation: 'op-1',
    }, 'application/json');
    expect(stored().meta['page_defaults.calendar.view']).toBe('list');
    expect(response.body.operation?.committed, JSON.stringify(response.body)).not.toBe(false);
    expect(response.text).not.toMatch(/no changes were made|internal detail/i);
  });

  it('answers a request whose settings cannot be read, whatever it asks for, changing nothing', async () => {
    faults.settings = true;
    const before = stored();
    for (const url of ['/', '/projects', '/calendar', '/settings/defaults', '/settings/asset-categories']) {
      const response = await agent.get(url).timeout(ANSWER_MS);
      expect(response.status, url).toBe(503);
      expect(response.text).not.toContain('internal detail');
    }
    expect((await post(...CHANGES[0].request())).status).toBe(503);
    expect(stored()).toEqual(before);
    await agent.get('/health').timeout(ANSWER_MS).expect(200);
  });

  describe('of the processing configuration', () => {
    const convert = () => db.prepare("SELECT * FROM processing_presets WHERE system_key = 'convert-webp-85-move-originals'").get();
    const configuration = () => ({
      presets: db.prepare('SELECT id, display_name, config_json FROM processing_presets ORDER BY id').all(),
      maps: db.prepare('SELECT id, definition_json FROM watermark_scale_maps ORDER BY id').all(),
      chosen: db.prepare("SELECT value FROM app_meta WHERE key = 'processing.watermark.default_id'").pluck().get() ?? null,
    });
    const send = (url, body) => agent.post(url).timeout(ANSWER_MS).set('X-CSRF-Token', csrfToken).set('Accept', 'application/json').send(body);
    const PROCESSING = [
      ['renaming a preset', () => [`/processing/presets/${convert().id}/rename`, { displayName: 'Renamed' }]],
      ['replacing a preset', () => [`/processing/presets/${convert().id}/replace`, { config: { format: 'gif', originalHandling: 'keep' } }]],
      ['deleting a preset', () => [`/processing/presets/${convert().id}/delete`, {}]],
      ['replacing the scale map', () => ['/processing/scale-map/replace', { definition: { default: 0.5 } }]],
      ['choosing the default Watermark', () => ['/processing/watermarks/default', { watermarkId: 1 }]],
    ];
    beforeEach(() => {
      const root = path.join(tmpDir, 'projects', 'watermarks');
      fs.mkdirSync(root, { recursive: true });
      fs.writeFileSync(path.join(root, 'mark.png'), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
      db.prepare(`INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height, source_relative_path, source_present)
        VALUES (1, 'mark', 'mark', ?, 1, 1, 'mark.png', 1)`).run('a'.repeat(64));
    });

    it.each(PROCESSING)('%s: tells that Core could not be asked, changing nothing', async (_name, request) => {
      const before = configuration();
      faults.submissions = true;
      const response = await send(...request());
      expect(response.status).toBe(503);
      expect(response.body).toMatchObject({ ok: false, error: { code: 'PROCESSING_CONFIGURATION_UNAVAILABLE', message: expect.stringContaining('Nothing was changed') } });
      expect(configuration()).toEqual(before);
    });

    it.each(PROCESSING)('%s: never tells a change of unknown outcome as failed', async (_name, request) => {
      const before = configuration();
      faults.outcomes = true;
      const response = await send(...request());
      expect(response.status).toBe(500);
      expect(response.body).toMatchObject({ ok: false, error: { code: 'PROCESSING_CONFIGURATION_UNCONFIRMED', message: expect.stringContaining(UNCONFIRMED) } });
      expect(response.text).not.toMatch(/nothing was changed|internal detail/i);
      expect(configuration()).not.toEqual(before);
    });

    it.each(PROCESSING)('%s: answers a change that was made, whatever can be read afterwards', async (_name, request) => {
      const before = configuration();
      faults.readsAfterChange = true;
      const response = await send(...request());
      expect(response.status, response.text).toBe(200);
      expect(response.body.ok).toBe(true);
      expect(configuration()).not.toEqual(before);
    });

    it('answers every read of it that fails, and still tells what a keyed creation committed', async () => {
      faults.reads = true;
      for (const url of ['/processing/presets', '/processing/scale-map', '/processing/watermarks', '/processing/watermarks/default']) {
        faults.settings = false;
        const response = await agent.get(url).timeout(ANSWER_MS).set('Accept', 'application/json');
        expect(response.status, url).toBe(503);
        expect(response.text).not.toContain('internal detail');
      }
      faults = {};
      const issued = await send('/creation-operations', { operationType: 'processing.preset.create', scope: 'processing-presets:convert' });
      faults.readsAfterChange = true;
      const created = await send('/processing/presets', {
        operationType: 'convert', displayName: 'Kept', config: { format: 'png', originalHandling: 'keep' },
      }).set('Idempotency-Key', issued.body.creation.ticket);
      expect(created.status, created.text).toBe(201);
      const { id } = db.prepare("SELECT id FROM processing_presets WHERE display_name = 'Kept'").get();
      expect(created.body.preset).toEqual({ id, operationType: 'convert', displayName: 'Kept' });
    });
  });

  it('answers an enhanced archive and tag save by what is established', async () => {
    const json = async (url, fields) => (await post(url, fields, 'application/json')).body;
    faults.submissions = true;
    expect(await json(`/projects/${project}/archive`)).toMatchObject({ code: 'PROJECT_ARCHIVE_FAILED', outcome: 'failed' });
    const tagSave = [`/projects/${project}/assets/${asset}/tags`, { origin: 'asset-edit', tagIds: String(tag), tagReview: reviewed() }];
    expect(await json(...tagSave)).toMatchObject({ status: 'error', outcome: 'refused' });
    expect(stored()).toMatchObject({ archived: false, assetTags: 0 });
    faults = { outcomes: true };
    expect(await json(...tagSave)).toMatchObject({ status: 'error', outcome: 'unknown' });
    expect(await json(`/projects/${project}/archive`)).toMatchObject({ code: 'PROJECT_ARCHIVE_UNKNOWN', outcome: 'unknown' });
    expect(stored()).toMatchObject({ archived: true, assetTags: 1 });
  });

  it('answers an enhanced change of a primary image by what is established', async () => {
    const json = async (url, fields) => (await post(url, fields, 'application/json')).body;
    const set = [`/projects/${project}/assets/${asset}/primary-image`];
    const clear = [`/projects/${project}/assets/${asset}/primary-image/remove`];
    faults.submissions = true;
    expect(await json(...set)).toMatchObject({ code: 'PRIMARY_IMAGE_FAILED', outcome: 'refused' });
    expect(stored().primary).toBeUndefined();
    faults = { outcomes: true };
    expect(await json(...set)).toMatchObject({ code: 'PRIMARY_IMAGE_FAILED', outcome: 'unknown' });
    expect(stored().primary).toBe(asset);
    faults = { submissions: true };
    expect(await json(...clear)).toMatchObject({ code: 'PRIMARY_IMAGE_FAILED', outcome: 'refused' });
    expect(stored().primary).toBe(asset);
    faults = { outcomes: true };
    expect(await json(...clear)).toMatchObject({ code: 'PRIMARY_IMAGE_FAILED', outcome: 'unknown' });
    expect(stored().primary).toBeUndefined();
  });

  it.each([
    '/', '/projects', '/projects/new', '/settings/tags', '/settings/defaults', '/asset-viewer', '/calendar', '/releases',
  ])('GET %s answers a failed read of the catalogue', async (url) => {
    faults.reads = true;
    const response = await agent.get(url).timeout(ANSWER_MS);
    expect([503, 302]).toContain(response.status);
    expect(response.text).not.toContain('internal detail');
  });

  it('answers a failed read on the pages of one tag, project and asset', async () => {
    faults.reads = true;
    for (const url of [
      `/settings/tags/${tag}/edit`, `/settings/tags/${tag}/delete`, `/projects/${project}`, `/projects/${project}/tags`,
      `/projects/${project}/assets/${asset}`, `/projects/${project}/assets/${asset}/tags`,
    ]) {
      const response = await agent.get(url).timeout(ANSWER_MS);
      expect(response.status, url).toBe(503);
    }
  });
});
