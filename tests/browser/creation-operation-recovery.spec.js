import { expect, test } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import nunjucks from 'nunjucks';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createApp } from '../helpers/app.js';
import { createAssetManifest, VITE_ENTRY_KEY } from '../../src/asset-manifest.js';
import { closeDatabase } from '../../src/db.js';
import { prepareNativeCreationForm, runCreationDelivery } from '../../src/routes/creation-operations.js';
import { separateCreationTransport } from '../../src/middleware/creation-operation-transport.js';
import { AUTH_CONFIG, TEST_PASSWORD, TEST_USERNAME } from '../helpers/auth.js';
import { addShelf, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE } from '../helpers/creation-fixture-domain.js';
import { installationAuthentication } from '../helpers/native-authentication-double.js';
import { openTestDatabase } from '../helpers/database.js';

// ID-03 — the shared creation controller and recovery interface in a real
// browser, against the production bundle and CSP, with a disposable widget
// domain registered only through isolated app construction (never in
// production wiring). Request loss and delay are produced with Playwright
// request barriers around the real server: no timers decide an outcome.

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.CREATION_ID03_SHOTS
  ? path.resolve(process.env.CREATION_ID03_SHOTS)
  : fileURLToPath(new URL('../../test-results/creation-id-03/screens/', import.meta.url));
const EVIDENCE = path.resolve(SHOTS, '..', 'sqlite');

const PRODUCTION_CSP = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; style-src-attr 'unsafe-inline'; "
  + "script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";
const UNCONFIRMED = "We couldn't confirm whether your submission was completed. Your draft is still here.";
const CHANGED = 'You have newer unsaved changes. The original submission needs to be resolved separately.';
const CREATED_CHANGED = 'The original submission was created. Your newer changes are still here and have not been saved.';
const CLOSED = 'The original submission was cancelled and will not run. You can submit your current draft as a new creation.';
const TRANSPORT = 'The latest retry could not be sent from this browser.';
const REFRESH_FAILED = 'Created, but this page could not refresh to show it.';
// ID-F2 supersession: the reloaded-intent wording no longer offers to resend
// the current draft "as the original" (ID-R1 F1); it states only what is known.
const INTENT_UNAVAILABLE = 'The original submission may still complete. Its submitted values are no longer available in this browser session.';
const VERIFY_REENTERED = 'CreatorCrate recorded the values it received, so it can check values you re-enter.';
const VERIFICATION_MISMATCH = 'The values you re-entered do not match the original submission. Nothing was created or changed, and your draft is still here.';
const RECOVERY_LOCATION = `/creation-operations/recovery?operationType=${encodeURIComponent(WIDGET_TYPE)}&scope=${encodeURIComponent(shelfScope(1))}`;

const PAGE_TEMPLATE = `{% extends "layout.njk" %}
{% import "partials/dialog.njk" as dialog %}
{% set page_title = "Fixture shelf" %}
{% block body_class %}refined-page{% endblock %}
{% block content %}
  <div class="notice notice--success app-dialog-feedback" data-dialog-feedback role="status" hidden><p data-dialog-feedback-text></p></div>
  <p class="notice notice--info" data-fixture-review hidden></p>
  <p>
    <button class="button button-primary" type="button" data-dialog-open="widget-create-dialog">New widget</button>
    <a class="button button-secondary" href="${RECOVERY_LOCATION}">Submissions</a>
  </p>
  <ul data-widget-list>{% for w in widgets %}<li data-widget-id="{{ w.id }}">{{ w.title }}</li>{% endfor %}</ul>
  {% call dialog.render('widget-create-dialog', 'New widget', false, '', 'widget-create-form', 'project-form-dialog app-dialog--refined') %}
    <div class="app-dialog-body project-edit-dialog-body">
      <form id="widget-create-form" method="post" action="/fixture/shelves/1/widgets" class="app-dialog-form project-form project-edit-dialog-form"
            data-dialog-form data-dialog-async="true" data-dialog-reset-on-close
            data-creation-operation="${WIDGET_TYPE}" data-creation-scope="${shelfScope(1)}" data-creation-discover data-creation-allow-another
            data-dialog-pending-message="Creating widget…" data-dialog-success-message="Widget created."
            data-dialog-error-message="The widget could not be created." novalidate>
        <input type="hidden" name="_csrf" value="{{ _csrf }}">
        <div class="error-summary" role="alert" data-dialog-error hidden><p data-dialog-error-text></p><ul data-dialog-error-list></ul></div>
        <div class="form-field" data-dialog-field="title"><label for="widget-title">Text</label><textarea id="widget-title" name="title" rows="3"></textarea></div>
        <div class="form-field"><label for="widget-part-1">First part</label><input id="widget-part-1" name="parts"></div>
        <div class="form-field"><label for="widget-part-2">Second part</label><input id="widget-part-2" name="parts"></div>
      </form>
    </div>
    <div class="app-dialog-status" data-dialog-status role="status" aria-live="polite"></div>
    <footer class="app-dialog-footer">
      <button class="button button-primary" type="submit" form="widget-create-form" data-dialog-submit>Create</button>
    </footer>
  {% endcall %}
  <script type="module" src="/fixture/host.js"></script>
{% endblock %}`;

// The fixture host: its own refresh, review and DOM replacement, through the
// documented app-dialog state hooks.
const HOST_SCRIPT = `
const dialogOf = () => document.getElementById('widget-create-dialog');
async function refreshList() {
  if (window.__fixtureFailRefresh) return { refreshed: false };
  const response = await fetch('/fixture/shelves/1/widgets.json', { headers: { Accept: 'application/json' } });
  if (!response.ok) return { refreshed: false };
  const { widgets } = await response.json();
  document.querySelector('[data-widget-list]').replaceChildren(...widgets.map((w) => {
    const li = document.createElement('li');
    li.dataset.widgetId = String(w.id);
    li.textContent = w.title;
    return li;
  }));
  return { refreshed: true };
}
function bind() {
  const state = dialogOf()?.__creatorCrateAppDialogState;
  if (!state || state.fixtureBound) return;
  state.fixtureBound = true;
  state.onCreationRefresh = () => refreshList();
  state.onCreationReview = ({ result }) => {
    const note = document.querySelector('[data-fixture-review]');
    note.hidden = false;
    note.textContent = 'Reviewing newer changes against widget ' + (result?.result?.widgetId ?? '?') + '.';
  };
}
document.addEventListener('DOMContentLoaded', bind);
document.addEventListener('click', bind);
// Host replacement: the dialog's DOM is re-rendered (server-shaped copy,
// enhancement markers and typed values gone).
window.__fixtureReplaceDialog = () => {
  const old = dialogOf();
  const fresh = old.cloneNode(true);
  fresh.querySelectorAll('[data-creation-recovery]').forEach((node) => node.remove());
  fresh.querySelector('form').reset();
  [fresh, ...fresh.querySelectorAll('*')].forEach((node) => {
    [...node.attributes].filter((a) => /^data-.*bound$/i.test(a.name)).forEach((a) => node.removeAttribute(a.name));
  });
  fresh.removeAttribute('open');
  fresh.removeAttribute('data-creation-state');
  old.replaceWith(fresh);
};
`;

function fixtureRouter(getApp) {
  const router = express.Router();
  const widgets = (db) => db.prepare('SELECT id, title FROM fixture_widgets ORDER BY id').all();
  router.get('/fixture/host.js', (_req, res) => res.type('text/javascript').send(HOST_SCRIPT));
  router.get('/fixture/shelves/1', (req, res) => {
    const app = getApp();
    res.type('html').send(nunjucks.renderString(PAGE_TEMPLATE, { ...app.locals, ...res.locals, widgets: widgets(app.locals.fixtureDb) }));
  });
  router.get('/fixture/shelves/1/widgets.json', (_req, res) => res.json({ widgets: widgets(getApp().locals.fixtureDb) }));
  router.post('/fixture/shelves/1/widgets', (req, res) => {
    const native = !req.get('Idempotency-Key') && req.is('application/x-www-form-urlencoded') === 'application/x-www-form-urlencoded';
    return runCreationDelivery({
      orchestrator: getApp().locals.creationOperationOrchestrator, req, res, operationType: WIDGET_TYPE, scope: shelfScope(1),
      input: separateCreationTransport(req.body),
      native: native ? { fallbackLocation: '/fixture/shelves/1' } : null,
      legacy: () => res.status(400).json({ status: 'error', message: 'Unkeyed fixture creation is not supported.' }),
    });
  });
  router.get('/fixture/widgets/:id', (req, res) => {
    const app = getApp();
    const widget = app.locals.fixtureDb.prepare('SELECT id, title FROM fixture_widgets WHERE id = ?').get(Number(req.params.id));
    if (!widget) return res.status(404).send('missing');
    return res.type('html').send(nunjucks.renderString(`{% extends "layout.njk" %}{% set page_title = "Widget" %}{% block content %}<h2 data-widget-page="{{ id }}">{{ title }}</h2>{% endblock %}`, { ...app.locals, ...res.locals, ...widget }));
  });
  // Native keyed create form (works without JavaScript).
  // Core issues only to a CSRF-verified request, so a fresh form is prepared by POST.
  router.get('/fixture/shelves/1/widgets/new', (req, res, next) => {
    if (typeof req.query.resumeOperation === 'string') return next();
    return res.type('html').send(nunjucks.renderString(`{% extends "layout.njk" %}{% set page_title = "Native widget" %}{% block content %}<form method="post" action="/fixture/shelves/1/widgets/new"><input type="hidden" name="_csrf" value="{{ _csrf }}"><button class="button button-primary" type="submit">Start</button></form>{% endblock %}`, { ...getApp().locals, ...res.locals }));
  });
  router.all('/fixture/shelves/1/widgets/new', async (req, res) => {
    const app = getApp();
    const prepared = await prepareNativeCreationForm({
      orchestrator: app.locals.creationOperationOrchestrator, req, res, operationType: WIDGET_TYPE, scope: shelfScope(1),
      resumeOperationId: typeof req.query.resumeOperation === 'string' ? req.query.resumeOperation : null,
    });
    const body = prepared.ok
      ? `<form method="post" action="/fixture/shelves/1/widgets" class="project-form" data-native-widget-form>
          <input type="hidden" name="_csrf" value="{{ _csrf }}">
          <input type="hidden" name="_creationOperation" value="{{ ticket }}">
          <p data-native-resumed="{{ resumed }}">{{ 'Re-enter the original submission. CreatorCrate will check the values against what it received and creates nothing unless they match.' if verification else 'New widget' }}</p>
          <div class="form-field"><label for="n-title">Text</label><textarea id="n-title" name="title"></textarea></div>
          <div class="form-field"><label for="n-part">Part</label><input id="n-part" name="parts"></div>
          <button class="button button-primary" type="submit">Create</button></form>`
      : `<p data-native-outcome="{{ outcome }}">This submission cannot be resumed.</p>`;
    res.type('html').send(nunjucks.renderString(`{% extends "layout.njk" %}{% set page_title = "Native widget" %}{% block content %}${body}{% endblock %}`, {
      ...app.locals, ...res.locals, ticket: prepared.ticket, resumed: prepared.resumed, verification: prepared.verification, outcome: prepared.disposition?.disposition,
    }));
  });
  return router;
}

async function withFixture(page, run, { hooks = {} } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id03-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  fs.mkdirSync(projectsRoot);
  fs.mkdirSync(appDataRoot);
  const db = openTestDatabase(path.join(root, 'test.db'));
  let server;
  try {
    installFixtureSchema(db);
    addShelf(db, 1);
    let app;
    const adapter = createWidgetAdapter(hooks, {
      label: 'Fixture widget',
      describeScope: () => 'Shelf 1',
      nativeFormLocation: ({ operationId }) => `/fixture/shelves/1/widgets/new?resumeOperation=${operationId}`,
    });
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot,
      authConfig: AUTH_CONFIG,
      authentication: installationAuthentication('e'.repeat(64)),
      assetMode: 'production',
      assetManifest: createAssetManifest({ requiredEntries: [VITE_ENTRY_KEY] }),
      creationOperationAdapters: [adapter],
      creationOperationIntegrationRouter: fixtureRouter(() => app),
    });
    app.locals.fixtureDb = db;
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const origin = `http://127.0.0.1:${server.address().port}`;

    const errors = [];
    const consoleErrors = [];
    const posts = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('console', (message) => { if (message.type() === 'error') consoleErrors.push(message.text()); });
    page.on('request', (request) => { if (request.method() === 'POST') posts.push(new URL(request.url()).pathname); });
    await page.addInitScript(() => {
      window.__policyViolations = [];
      document.addEventListener('securitypolicyviolation', (event) => {
        window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });

    // Domain-request barriers: 'pass' | 'drop-before' | 'commit-drop' | 'hold' | 'raw500'
    const network = { mode: 'pass', held: [] };
    await page.route(/\/fixture\/shelves\/1\/widgets$/, async (route) => {
      if (route.request().method() !== 'POST') return route.continue();
      const mode = network.mode;
      if (mode === 'drop-before') return route.abort('connectionreset');
      if (mode === 'raw500') return route.fulfill({ status: 500, contentType: 'text/html', body: '<h1>Internal Server Error</h1>' });
      if (mode === 'commit-drop') {
        await route.fetch();
        return route.abort('connectionreset');
      }
      if (mode === 'hold') {
        await new Promise((release) => network.held.push(release));
        return route.continue();
      }
      return route.continue();
    });

    const dialog = page.locator('#widget-create-dialog');
    const panel = dialog.locator('[data-creation-recovery]');
    const t = {
      app, db, origin, page, posts, errors, consoleErrors, network, dialog, panel,
      title: dialog.locator('#widget-title'),
      part1: dialog.locator('#widget-part-1'),
      part2: dialog.locator('#widget-part-2'),
      create: dialog.getByRole('button', { name: 'Create', exact: true }),
      action: (name) => panel.getByRole('button', { name, exact: true }),
      trigger: page.getByRole('button', { name: 'New widget' }),
      feedback: page.locator('[data-dialog-feedback]'),
      list: page.locator('[data-widget-list] li'),
      widgetRows: () => db.prepare('SELECT id, shelf_id, title, creation_key FROM fixture_widgets ORDER BY id').all(),
      partRows: () => db.prepare('SELECT widget_id, position, label FROM fixture_widget_parts ORDER BY widget_id, position').all(),
      operations: () => db.prepare('SELECT operation_id, state, outcome_code, result_refs, payload_fingerprint IS NOT NULL AS bound FROM creation_operations ORDER BY issued_at, operation_id').all(),
      async login() {
        await page.goto(`${origin}/login`);
        await page.fill('input[name="username"]', TEST_USERNAME);
        await page.fill('input[name="password"]', TEST_PASSWORD);
        await Promise.all([page.waitForURL((url) => !url.pathname.startsWith('/login')), page.locator('form button[type="submit"]').first().click()]);
      },
      async open() {
        await page.goto(`${origin}/fixture/shelves/1`);
        await expect(page.locator('html')).toHaveAttribute('lang', 'en');
        await page.waitForFunction(() => document.getElementById('widget-create-dialog')?.__creatorCrateAppDialogState?.fixtureBound === true);
      },
      async fill(title, parts = ['', '']) {
        if (!await dialog.evaluate((node) => node.open)) await t.trigger.click();
        await expect(dialog).toHaveAttribute('open', '');
        await t.title.fill(title);
        await t.part1.fill(parts[0] ?? '');
        await t.part2.fill(parts[1] ?? '');
      },
      async shot(name, target = page) {
        fs.mkdirSync(SHOTS, { recursive: true });
        await target.screenshot({ path: path.join(SHOTS, name) });
      },
      evidence(name, data) {
        fs.mkdirSync(EVIDENCE, { recursive: true });
        fs.writeFileSync(path.join(EVIDENCE, `${name}.json`), `${JSON.stringify(data, null, 2)}\n`);
      },
      domainPosts: () => posts.filter((p) => p === '/fixture/shelves/1/widgets').length,
      issuePosts: () => posts.filter((p) => p === '/creation-operations').length,
      async clean() {
        expect(errors).toEqual([]);
        expect(consoleErrors.filter((text) => !/Failed to load resource|ERR_CONNECTION_RESET|net::ERR_FAILED|status of 500|status of 409|status of 410|status of 422/.test(text))).toEqual([]);
        expect(await page.evaluate(() => window.__policyViolations)).toEqual([]);
      },
    };
    await t.login();
    const headers = (await page.request.get(`${origin}/fixture/shelves/1`)).headers();
    expect(headers['content-security-policy']).toBe(PRODUCTION_CSP);
    await run(t);
  } finally {
    await new Promise((resolve) => (server ? server.close(resolve) : resolve()));
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

test.describe('ID-03 creation recovery (disposable fixture domain)', () => {
  test('1/17: normal creation presents its result; the native keyed form redirects to it', async ({ page }) => {
    await withFixture(page, async (t) => {
      await t.open();
      await t.fill('Normal widget', ['one', 'two']);
      await t.create.click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      await expect(t.feedback).toContainText('Widget created.');
      await expect(t.list).toHaveText(['Normal widget']);
      await expect(t.panel).toBeHidden();
      expect(t.issuePosts()).toBe(1);
      expect(t.domainPosts()).toBe(1);
      expect(t.operations().map((o) => o.state)).toEqual(['committed']);
      // Reopen: a fresh intentional creation, normal UI.
      await t.trigger.click();
      await expect(t.title).toHaveValue('');
      await expect(t.panel).toBeHidden();
      await page.keyboard.press('Escape');

      // 17: native keyed form, then its 303 redirect to the established result.
      await page.goto(`${t.origin}/fixture/shelves/1/widgets/new`);
      await page.getByRole('button', { name: 'Start' }).click();
      await page.fill('#n-title', 'Native widget');
      await page.fill('#n-part', 'p');
      await Promise.all([page.waitForURL(/\/fixture\/widgets\/\d+$/), page.getByRole('button', { name: 'Create' }).click()]);
      await expect(page.locator('[data-widget-page]')).toHaveText('Native widget');
      expect(t.widgetRows().map((w) => w.title)).toEqual(['Normal widget', 'Native widget']);
      await t.clean();
    });
  });

  test('2/3/4/5: lost requests and responses keep one operation; Check and Retry recover exactly one result', async ({ page }) => {
    await withFixture(page, async (t) => {
      await t.open();
      const markdown = 'Línea uno — 日本語 🌸\n\n\t  indented  \n';
      // 2: dropped before the server ran anything.
      t.network.mode = 'drop-before';
      await t.fill(markdown, ['first', '']);
      await t.create.click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      await expect(t.action('Check result')).toBeVisible();
      await expect(t.action('Retry original submission')).toBeVisible();
      await expect(t.dialog).toHaveAttribute('open', '');
      await expect(t.title).toHaveValue(markdown);
      expect(t.operations().map((o) => o.state)).toEqual(['issued']);
      await t.shot('unknown-creation-outcome.png', t.dialog);
      // 5: Check result: one status GET, no creation POST.
      const beforeCheck = t.domainPosts();
      t.network.mode = 'pass';
      await t.action('Check result').click();
      await expect(t.panel).toContainText('CreatorCrate has not received the original submission yet.');
      expect(t.domainPosts()).toBe(beforeCheck);
      // 3: commit, then drop the response.
      t.network.mode = 'commit-drop';
      await t.action('Retry original submission').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      expect(t.operations().map((o) => o.state)).toEqual(['committed']);
      // 4: Retry the original: replayed, one entity.
      t.network.mode = 'pass';
      await t.action('Retry original submission').click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      await expect(t.feedback).toContainText('Widget created.');
      await expect(t.list).toHaveText([markdown.replace(/\s+/g, ' ').trim()]);
      const widgets = t.widgetRows();
      expect(widgets).toHaveLength(1);
      expect(widgets[0].title).toBe(markdown);
      expect(t.partRows()).toEqual([{ widget_id: widgets[0].id, position: 0, label: 'first' }, { widget_id: widgets[0].id, position: 1, label: '' }]);
      const ops = t.operations();
      expect(ops).toHaveLength(1);
      expect(ops[0]).toMatchObject({ state: 'committed', operation_id: widgets[0].creation_key });
      expect(JSON.parse(ops[0].result_refs)).toEqual([{ kind: 'fixture_widget', id: widgets[0].id, key: ops[0].operation_id }]);
      expect(t.issuePosts()).toBe(1);
      t.evidence('lost-response-recovery', { widgets, parts: t.partRows(), operations: ops, issuePosts: t.issuePosts(), domainPosts: t.domainPosts() });
      await t.clean();
    });
  });

  test('6/7/8: newer edits after an uncertain creation are kept; the original is resolved and reviewed separately', async ({ page }) => {
    await withFixture(page, async (t) => {
      await t.open();
      t.network.mode = 'commit-drop';
      await t.fill('Original text', ['a', 'b']);
      await t.create.click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      // 6: edit the draft.
      await t.title.fill('Newer text');
      await expect(t.panel).toContainText(CHANGED);
      await t.shot('changed-draft-during-uncertainty.png', t.dialog);
      // Create does not start a second operation.
      await t.create.click();
      await expect(t.panel).toContainText(CHANGED);
      expect(t.issuePosts()).toBe(1);
      // 7: Check result: the original was created; newer edits stay unsaved.
      t.network.mode = 'pass';
      await t.action('Check result').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CREATED_CHANGED);
      await expect(t.title).toHaveValue('Newer text');
      await expect(t.list).toHaveText(['Original text']);
      await expect(t.panel.getByRole('link', { name: 'View result' })).toHaveAttribute('href', /\/fixture\/widgets\/\d+$/);
      await t.shot('recovered-successful-creation.png', t.dialog);
      expect(t.widgetRows().map((w) => w.title)).toEqual(['Original text']);
      // 8: Review is a host hook; it saves nothing.
      await t.action('Review changes').click();
      await expect(page.locator('[data-fixture-review]')).toContainText('Reviewing newer changes against widget');
      // Close keeps the newer edits for later.
      await t.dialog.getByRole('button', { name: 'Close New widget' }).click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      await expect(page.locator('[data-creation-hint="widget-create-dialog"]')).toBeVisible();
      await page.getByRole('button', { name: 'Review submission' }).click();
      await expect(t.title).toHaveValue('Newer text');
      // Discard newer edits completes the original creation normally.
      await t.action('Discard newer changes').click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      await expect(t.feedback).toContainText('Widget created.');
      expect(t.widgetRows().map((w) => w.title)).toEqual(['Original text']);
      expect(t.operations().map((o) => o.state)).toEqual(['committed']);
      await t.clean();
    });
  });

  test('9/10: atomic Close, a delayed original delivery after it, then an intentional new creation', async ({ page }) => {
    await withFixture(page, async (t) => {
      await t.open();
      t.network.mode = 'drop-before';
      await t.fill('Abandoned', ['x', '']);
      await t.create.click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      await t.title.fill('Replacement');
      t.network.mode = 'pass';
      await t.action('Cancel original submission').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CLOSED);
      expect(t.operations().map((o) => o.state)).toEqual(['closed']);
      // 10: the original request, delivered late, can no longer create.
      const [original] = t.operations();
      const ticket = await page.evaluate(() => {
        const registry = window.__creatorCrateCreationOperations;
        return [...registry.operations.values()][0].ticket;
      });
      const csrf = await t.dialog.locator('input[name="_csrf"]').inputValue();
      const late = await page.request.post(`${t.origin}/fixture/shelves/1/widgets`, {
        headers: { 'Idempotency-Key': ticket, 'X-CSRF-Token': csrf, Accept: 'application/json' },
        form: { title: 'Abandoned', parts: 'x' },
      });
      expect(late.status()).toBe(409);
      expect(t.widgetRows()).toEqual([]);
      // 9: the current draft is a new creation under a new key.
      await t.create.click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      const ops = t.operations();
      expect(ops.map((o) => o.state)).toEqual(['closed', 'committed']);
      expect(ops[1].operation_id).not.toBe(original.operation_id);
      expect(t.widgetRows().map((w) => w.title)).toEqual(['Replacement']);
      expect(t.issuePosts()).toBe(2);
      await t.clean();
    });
  });

  test('11/12: close, reopen and host replacement while uncertain and while a status check is pending', async ({ page }) => {
    await withFixture(page, async (t) => {
      await t.open();
      t.network.mode = 'commit-drop';
      await t.fill('Kept across close', ['k', '']);
      await t.create.click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      // 11: an uncertain dialog closes without losing its draft or operation.
      await page.keyboard.press('Escape');
      await expect(t.dialog).not.toHaveAttribute('open', '');
      await t.trigger.click();
      await expect(t.title).toHaveValue('Kept across close');
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      // 12: host replacement while uncertain, with a status check held open.
      let releaseStatus;
      const statusHeld = new Promise((resolve) => { releaseStatus = resolve; });
      await page.route('**/creation-operations/status', async (route) => { await statusHeld; await route.continue(); });
      await t.action('Check result').click();
      await expect(t.action('Check result')).toBeDisabled();
      await page.keyboard.press('Escape');
      await expect(t.dialog).not.toHaveAttribute('open', '');
      await page.evaluate(() => window.__fixtureReplaceDialog());
      releaseStatus();
      // The replaced dialog binds on its next activation and shows the outcome.
      await expect(t.feedback).toContainText('Widget created.');
      await t.trigger.click();
      await expect(t.dialog).toHaveAttribute('open', '');
      await expect(t.panel).toBeHidden();
      await expect(t.title).toHaveValue('');
      expect(t.widgetRows().map((w) => w.title)).toEqual(['Kept across close']);
      expect(t.domainPosts()).toBe(1);
      await t.clean();
    });
  });

  test('13/14/15: reload recovery with stored metadata, with storage cleared, and with storage unavailable', async ({ page }) => {
    await withFixture(page, async (t) => {
      // An admitted original that rolled back (stays accepted) → unresolved after reload.
      t.network.mode = 'pass';
      await t.open();
      await t.fill('Survives reload', ['FAIL', '']);
      await t.create.click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      expect(t.operations().map((o) => o.state)).toEqual(['accepted']);
      const stored = await page.evaluate(() => localStorage.getItem('creatorcrate.creation-operations'));
      expect(stored).not.toContain('Survives reload');
      expect(stored).not.toContain('cco1');
      // 13: reload with metadata.
      await t.open();
      const hint = page.locator('[data-creation-hint="widget-create-dialog"]');
      await expect(hint).toContainText(UNCONFIRMED);
      await hint.getByRole('button', { name: 'Review submission' }).click();
      await expect(t.panel).toContainText(INTENT_UNAVAILABLE);
      // ID-F2: the admitted original has a bound fingerprint (case B), so
      // re-entered values may be sent for server verification.
      await expect(t.panel).toContainText(VERIFY_REENTERED);
      await expect(t.action('Verify re-entered values')).toBeVisible();
      // 14: storage cleared → server listing still finds it.
      await page.evaluate(() => localStorage.clear());
      await t.open();
      await expect(hint).toContainText(UNCONFIRMED);
      // 15: storage unavailable.
      await page.addInitScript(() => {
        Object.defineProperty(window, 'localStorage', { get() { throw new DOMException('denied', 'SecurityError'); } });
      });
      await t.open();
      await expect(hint).toContainText(UNCONFIRMED);
      await hint.getByRole('button', { name: 'Review submission' }).click();
      // Re-enter (different) content and have it verified against the original.
      await t.title.fill('Survives reload');
      await t.part1.fill('fine');
      await t.action('Verify re-entered values').click();
      // ID-F2 supersession: was the generic payload-mismatch headline.
      await expect(t.panel).toContainText(VERIFICATION_MISMATCH);
      expect(t.operations().map((o) => o.state)).toEqual(['accepted']);
      // Resolve by atomic Close; then a fresh creation is intentional.
      await t.action('Cancel original submission').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CLOSED);
      await t.create.click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      expect(t.operations().map((o) => o.state)).toEqual(['closed', 'committed']);
      expect(t.widgetRows().map((w) => w.title)).toEqual(['Survives reload']);
      await t.clean();
    });
  });

  test('16/18: native recovery without JavaScript; unauthorized recovery is refused', async ({ page, browser }) => {
    await withFixture(page, async (t) => {
      await t.open();
      t.network.mode = 'pass';
      await t.fill('Stuck natively', ['FAIL', '']);
      await t.create.click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      await page.keyboard.press('Escape');

      const nojs = await browser.newContext({ javaScriptEnabled: false });
      const native = await nojs.newPage();
      const nativePosts = [];
      native.on('request', (request) => { if (request.method() === 'POST') nativePosts.push(new URL(request.url()).pathname); });
      await native.goto(`${t.origin}/login`);
      await native.fill('input[name="username"]', TEST_USERNAME);
      await native.fill('input[name="password"]', TEST_PASSWORD);
      await Promise.all([native.waitForURL((url) => !url.pathname.startsWith('/login')), native.locator('form button[type="submit"]').first().click()]);
      await native.goto(`${t.origin}${RECOVERY_LOCATION}`);
      const [stuck] = t.operations();
      const row = native.locator(`[data-creation-recovery-operation="${stuck.operation_id}"]`);
      await expect(row).toHaveAttribute('data-creation-recovery-category', 'submitted-unresolved');
      await expect(row).toContainText('Submitted — not confirmed');
      expect(await native.content()).not.toContain('cco1');
      expect(nativePosts).toEqual(['/login']);
      await t.shot('native-recovery-interface.png', native);
      await native.setViewportSize({ width: 360, height: 760 });
      expect(await native.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
      await t.shot('native-recovery-narrow.png', native);
      await native.setViewportSize({ width: 1280, height: 800 });
      // Resume: the native form carries the original operation identity, for
      // verification only (ID-F2 supersession: link was "Resume original submission").
      await row.getByRole('link', { name: 'Re-enter and verify' }).click();
      await expect(native.locator('[data-native-resumed="true"]')).toBeVisible();
      await native.goBack();
      // Cancel natively (CSRF POST, 303), then the page re-reads the ledger.
      await row.getByRole('button', { name: 'Cancel this submission' }).click();
      await expect(native.locator('.notice')).toContainText('The submission was cancelled.');
      await expect(native.locator(`[data-creation-recovery-operation="${stuck.operation_id}"]`)).toHaveAttribute('data-creation-recovery-category', 'closed');
      expect(t.operations()[0].state).toBe('closed');
      expect(nativePosts).toEqual(['/login', '/creation-operations/recovery/close']);

      // 18: unauthorized attempts.
      const stranger = await browser.newContext();
      const anon = await stranger.newPage();
      const response = await anon.goto(`${t.origin}${RECOVERY_LOCATION}`);
      expect(new URL(anon.url()).pathname).toBe('/login');
      expect(response.status()).toBeLessThan(500);
      const forged = await anon.request.post(`${t.origin}/creation-operations/recover`, {
        data: { operationType: WIDGET_TYPE, scope: shelfScope(1), operationId: stuck.operation_id },
      });
      expect([401, 403]).toContain(forged.status());
      expect(await forged.text()).not.toContain('cco1');
      await stranger.close();
      await nojs.close();
      expect(t.widgetRows()).toEqual([]);
      await t.clean();
    });
  });

  test('19/20: missing transport after an unknown result; a confirmed creation whose host refresh failed', async ({ page }) => {
    await withFixture(page, async (t) => {
      await t.open();
      t.network.mode = 'commit-drop';
      await t.fill('Transportless', ['t', '']);
      await t.create.click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      // 19: fetch disappears; the retry cannot leave the page.
      await page.evaluate(() => { window.__savedFetch = window.fetch; delete window.fetch; window.fetch = undefined; });
      await t.action('Retry original submission').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      await expect(t.panel).toContainText(TRANSPORT);
      await page.evaluate(() => { window.fetch = window.__savedFetch; });
      // 20: the creation is confirmed but the host's refresh fails.
      await page.evaluate(() => { window.__fixtureFailRefresh = true; });
      t.network.mode = 'pass';
      await t.action('Check result').click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      await expect(t.feedback).toContainText('Widget created.');
      const hint = page.locator('[data-creation-hint="widget-create-dialog"]');
      await expect(hint).toContainText(REFRESH_FAILED);
      await expect(t.list).toHaveCount(0);
      const domainBefore = t.domainPosts();
      await page.evaluate(() => { window.__fixtureFailRefresh = false; });
      await hint.getByRole('button', { name: 'Review submission' }).click();
      await page.setViewportSize({ width: 360, height: 760 });
      await t.shot('narrow-recovery-state.png', page);
      const overflow = await t.dialog.evaluate((node) => {
        const card = node.querySelector('.app-dialog-card');
        return card.scrollWidth - card.clientWidth;
      });
      expect(overflow).toBeLessThanOrEqual(0);
      await expect(t.action('Refresh')).toBeInViewport();
      await page.setViewportSize({ width: 1280, height: 800 });
      await t.action('Refresh').click();
      await expect(t.list).toHaveText(['Transportless']);
      await expect(t.panel).toBeHidden();
      expect(t.domainPosts()).toBe(domainBefore);
      expect(t.widgetRows()).toHaveLength(1);
      await t.clean();
    });
  });
});
