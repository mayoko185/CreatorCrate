/**
 * What a request answers when the catalogue cannot be read while its redirect
 * is built. The redirect of a scan or a category change names the page it came
 * from, which only CreatorCrate Core can normalize, so it can fail after the
 * change itself was made. The failure is the read's: it reaches the error
 * handler as it is, is never told as a failed scan or change, and never leaves
 * the request unanswered.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp } from './helpers/app.js';
import { getDisabledModeCsrf } from './helpers/auth.js';
import { isCatalogueRequest } from './helpers/catalogue-core.js';
import { bookRecords } from './helpers/book-records.js';
import { noteRecords } from './helpers/note-records.js';
import { openTestDatabase } from './helpers/database.js';
import { installationAuthentication, issuingConnection } from './helpers/native-authentication-double.js';
import { closeDatabase } from '../src/db.js';
import { ProjectScanError } from '../src/native/scan-client.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';

const UNREADABLE = 'The catalogue cannot be read right now. Try again in a moment.';
// A request left unanswered must fail its test long before the runner does.
const ANSWER_MS = 10_000;

describe('a catalogue read that fails while a redirect is built', () => {
  let tmpDir;
  let db;
  let app;
  let agent;
  let csrfToken;
  let projectId;
  // How many of the next catalogue reads fail, the settings read before each request is routed aside,
  // and how many are answered before them.
  let failures;
  let spared;
  let failed;
  const unhandled = [];
  const onUnhandled = (reason) => { unhandled.push(reason); };

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-read-rejection-'));
    const appDataRoot = path.join(tmpDir, 'app');
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(appDataRoot);
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(appDataRoot, 'creatorcrate.db'));
    failures = 0;
    spared = 0;
    failed = 0;
    const authentication = installationAuthentication(appDataRoot);
    const connection = issuingConnection(authentication, { database: () => db, projectsRoot });
    const { jobRequest } = connection;
    connection.jobRequest = async function failingJobRequest(type, ...rest) {
      if (type.startsWith('catalogue_') && type !== 'catalogue_settings' && isCatalogueRequest(type) && failures > 0) {
        if (spared > 0) {
          spared -= 1;
          return jobRequest.call(this, type, ...rest);
        }
        failures -= 1;
        failed += 1;
        throw new WorkerErrorResponse({ code: 'read_unavailable', message: 'internal detail', id: null });
      }
      return jobRequest.call(this, type, ...rest);
    };
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot, appDataRoot }, { authentication, nativeConnection: connection });
    ({ agent, csrfToken } = await getDisabledModeCsrf(app, appDataRoot));
    const created = await post('/projects', { title: 'Read Rejection', status: 'tbd', priority: 'normal' });
    projectId = Number(created.headers.location.replace('/projects/', ''));
    unhandled.length = 0;
    process.on('unhandledRejection', onUnhandled);
  });

  afterEach(async () => {
    // Node reports a rejection without a handler once the turn it happened in ended.
    await new Promise((resolve) => { setImmediate(resolve); });
    process.off('unhandledRejection', onUnhandled);
    vi.restoreAllMocks();
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function post(url, fields = {}) {
    return agent.post(url).timeout(ANSWER_MS).type('form').send({ ...fields, _csrf: csrfToken });
  }

  // The error handler's answer to a failed read, with nothing left behind.
  async function expectReadFailure(response) {
    expect(response.status).toBe(503);
    expect(response.headers.location).toBeUndefined();
    expect(response.text).toContain(UNREADABLE);
    expect(response.text).not.toContain('internal detail');
    expect(failed).toBeGreaterThan(0);
    await new Promise((resolve) => { setImmediate(resolve); });
    expect(unhandled).toEqual([]);
  }

  const categories = () => db.prepare(`
    SELECT id, display_name, directory_slug, enabled FROM project_asset_categories
    WHERE project_id = ? ORDER BY display_order, id
  `).all(projectId);

  describe('on a page', () => {
    it.each([
      ['a Page', ({ note }) => `/notes/${note}`],
      ['the editor of a Page', ({ note }) => `/notes/${note}/edit`],
      ['a revision', ({ note, revision }) => `/notes/${note}/revisions/${revision}`],
      ['the asset picker', ({ project }) => `/notes/asset-picker/assets?projectId=${project}`],
      ['the order of related notes', ({ project }) => `/notes/projects/${project}/order`],
      ['a new note of a project', ({ project }) => `/notes/projects/${project}/new`],
      ['the Books', () => '/notes'],
      ["a project's tags", ({ project }) => `/projects/${project}/tags`],
      ["a project's categories", ({ project }) => `/projects/${project}/asset-categories`],
      ["a project's assets", ({ project }) => `/projects/${project}/assets?view=list`],
      ['an asset', ({ project, asset }) => `/projects/${project}/assets/${asset}`],
      ['a project', ({ project }) => `/projects/${project}`],
      ['the releases of an asset', ({ asset }) => `/releases?asset=${asset}`],
      ['the projects chosen', ({ project }) => `/projects?projectId=${project}`],
    ])('%s answers whichever of its reads fails', async (_name, address) => {
      const asset = Number(db.prepare(`INSERT INTO assets (project_id, relative_path, filename, extension, mime_type)
        VALUES (?, 'a.png', 'a.png', 'png', 'image/png')`).run(projectId).lastInsertRowid);
      const pages = noteRecords(db);
      const book = bookRecords(db).createBook({ title: 'Book' });
      const note = pages.createNote({ bookId: book.id, title: 'Page', projectIds: [projectId], assetIds: [asset] }).id;
      pages.updateNote(note, { title: 'Page again' });
      const revision = db.prepare('SELECT id FROM note_revisions WHERE note_id = ?').pluck().get(note);
      const url = address({ project: projectId, asset, note, revision });
      expect((await agent.get(url).timeout(ANSWER_MS)).status).toBeLessThan(400);

      let answered = 0;
      for (; answered < 30; answered += 1) {
        spared = answered;
        failures = 1;
        failed = 0;
        // eslint-disable-next-line no-await-in-loop
        const response = await agent.get(url).timeout(ANSWER_MS);
        if (failed === 0) break;
        expect([200, 302, 503]).toContain(response.status);
        expect(response.text).not.toContain('internal detail');
      }
      expect(answered).toBeGreaterThan(0);
      expect(answered).toBeLessThan(30);
      // eslint-disable-next-line no-promise-executor-return
      await new Promise((resolve) => setImmediate(resolve));
      expect(unhandled).toEqual([]);
    });
  });

  describe('after a scan', () => {
    it.each(['scan', 'scan/manual'])('answers a finished %s with the failed read, not with scan_error=filesystem', async (route) => {
      const scan = vi.spyOn(app.locals.scanClient, 'scan');
      spared = 1;
      failures = 1;
      await expectReadFailure(await post(`/projects/${projectId}/${route}`));
      expect(scan).toHaveBeenCalledTimes(1);
      expect(await scan.mock.results[0].value).toMatchObject({ total: 0 });
    });

    it('answers a scan that failed too, and a refused one of an archived project, with the failed read', async () => {
      const scan = vi.spyOn(app.locals.scanClient, 'scan').mockRejectedValue(new ProjectScanError('SCAN_UNREADABLE', { detail: 'EIO' }));
      spared = 1;
      failures = Infinity;
      await expectReadFailure(await post(`/projects/${projectId}/scan`));
      expect(scan).toHaveBeenCalledTimes(1);

      failures = 0;
      await post(`/projects/${projectId}/archive`).expect(302);
      spared = 1;
      failures = Infinity;
      await expectReadFailure(await post(`/projects/${projectId}/scan`));
      expect(scan).toHaveBeenCalledTimes(1);
    });

    it('scans nothing when the project cannot be looked up, and says so', async () => {
      const scan = vi.spyOn(app.locals.scanClient, 'scan');
      failures = 1;
      await expectReadFailure(await post(`/projects/${projectId}/scan`));
      expect(scan).not.toHaveBeenCalled();
    });

    it('still tells a scan that failed on the filesystem as one', async () => {
      vi.spyOn(app.locals.scanClient, 'scan').mockRejectedValue(new ProjectScanError('SCAN_UNREADABLE', { detail: 'EIO' }));
      const response = await post(`/projects/${projectId}/scan`).expect(302);
      expect(new URL(response.headers.location, 'http://localhost').searchParams.get('scan_error')).toBe('filesystem');
    });
  });

  // `service` and `method` make the change; `changed` tells that it was made.
  const CHANGES = [
    {
      name: 'default',
      method: 'setProjectPreference',
      request: () => ['default', { defaultCategory: 'all' }],
      changed: () => db.prepare('SELECT default_category_mode AS mode FROM project_asset_browser_preferences WHERE project_id = ?')
        .get(projectId)?.mode === 'all',
      // Any other failure of the preference goes to the error handler itself.
      redirectsFailure: false,
    },
    {
      name: 'add',
      method: 'add',
      // The project is read once more, for the directory it names.
      reads: 2,
      request: () => ['', { displayName: 'Storyboards', directorySlug: 'storyboards' }],
      changed: () => categories().some(({ directory_slug: slug }) => slug === 'storyboards'),
      redirectsFailure: false,
    },
    {
      name: 'reorder',
      method: 'reorder',
      request: ([first, second, ...rest]) => ['reorder', { orderedCategoryIds: [second, first, ...rest].map(({ id }) => id).join(',') }],
      changed: ([first, second]) => categories()[0].id === second.id && categories()[1].id === first.id,
    },
    {
      name: 'name',
      method: 'rename',
      request: ([first]) => [`${first.id}/name`, { displayName: 'Renamed' }],
      changed: () => categories()[0].display_name === 'Renamed',
      redirectsFailure: false,
    },
    {
      name: 'enabled',
      method: 'disable',
      request: ([first]) => [`${first.id}/enabled`, { enabled: '0' }],
      changed: () => categories()[0].enabled === 0,
    },
    {
      name: 'move-down',
      method: 'move',
      request: ([first]) => [`${first.id}/move-down`],
      changed: ([first]) => categories()[1].id === first.id,
    },
    {
      name: 'move-up',
      method: 'move',
      request: ([, second]) => [`${second.id}/move-up`],
      changed: ([, second]) => categories()[0].id === second.id,
    },
    {
      name: 'delete',
      method: 'delete',
      reads: 2,
      request: ([first]) => [`${first.id}/delete`],
      changed: ([first]) => !categories().some(({ id }) => id === first.id),
    },
  ];
  const address = (route) => `/projects/${projectId}/asset-categories${route === '' ? '' : `/${route}`}`;

  describe('after a category change', () => {
    it.each(CHANGES)('$name: answers the change it made with the failed read, never as a failed change', async ({ request, changed, reads = 1 }) => {
      const before = categories();
      expect(changed(before)).toBe(false);
      const [route, fields] = request(before);
      // One failure only: a second read, for a notice of failure, would succeed.
      spared = reads;
      failures = 1;
      await expectReadFailure(await post(address(route), fields));
      expect(changed(before)).toBe(true);
    });

    it.each(CHANGES.filter(({ reads }) => reads))('$name: asks for nothing where the project cannot be read, and says so', async ({ request, changed }) => {
      const before = categories();
      const [route, fields] = request(before);
      spared = 1;
      failures = Infinity;
      const response = await post(address(route), fields);
      expect([response.status, response.text]).toEqual([503, expect.stringContaining('Category changes are unavailable right now. Nothing was changed.')]);
      expect(changed(before)).toBe(false);
    });

    it.each(CHANGES.filter(({ redirectsFailure }) => redirectsFailure !== false))(
      '$name: answers a change that failed with the failed read once its notice cannot be shown either',
      async ({ method, request, changed }) => {
        const before = categories();
        const change = vi.spyOn(app.locals.projectAssetCategoryService, method).mockImplementation(() => { throw new Error('EIO'); });
        const [route, fields] = request(before);
        spared = 1;
        failures = Infinity;
        await expectReadFailure(await post(address(route), fields));
        expect(change).toHaveBeenCalledTimes(1);
        expect(changed(before)).toBe(false);
      },
    );
  });
});
