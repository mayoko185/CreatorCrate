// ID-F2 — browser fixture for the creation recovery corrections: the same
// disposable widget domain, production bundle and CSP as the dedicated ID-03
// spec, plus a *server-side* request barrier (the domain route awaits
// `hooks.beforeDelivery(req)` before admission), so an original request is
// genuinely held inside the server while the browser reloads and recovers.
import { expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import express from 'express';
import nunjucks from 'nunjucks';
import { createApp } from './app.js';
import { createAssetManifest, VITE_ENTRY_KEY } from '../../src/asset-manifest.js';
import { closeDatabase } from '../../src/db.js';
import { prepareNativeCreationForm, runCreationDelivery } from '../../src/routes/creation-operations.js';
import { separateCreationTransport } from '../../src/middleware/creation-operation-transport.js';
import { AUTH_CONFIG, TEST_PASSWORD, TEST_USERNAME } from './auth.js';
import { addShelf, createWidgetAdapter, installFixtureSchema, shelfScope, WIDGET_TYPE } from './creation-fixture-domain.js';
import { graphCreation, installationAuthentication } from './native-authentication-double.js';
import { openTestDatabase } from './database.js';

export const PRODUCTION_CSP = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; style-src-attr 'unsafe-inline'; "
  + "script-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'";
export const RECOVERY_LOCATION = `/creation-operations/recovery?operationType=${encodeURIComponent(WIDGET_TYPE)}&scope=${encodeURIComponent(shelfScope(1))}`;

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

const HOST_SCRIPT = `
const dialogOf = () => document.getElementById('widget-create-dialog');
async function refreshList() {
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
`;

function fixtureRouter(getApp, hooks) {
  const router = express.Router();
  const widgets = (db) => db.prepare('SELECT id, title FROM fixture_widgets ORDER BY id').all();
  router.get('/fixture/host.js', (_req, res) => res.type('text/javascript').send(HOST_SCRIPT));
  router.get('/fixture/shelves/1', (req, res) => {
    const app = getApp();
    res.type('html').send(nunjucks.renderString(PAGE_TEMPLATE, { ...app.locals, ...res.locals, widgets: widgets(app.locals.fixtureDb) }));
  });
  router.get('/fixture/shelves/1/widgets.json', (_req, res) => res.json({ widgets: widgets(getApp().locals.fixtureDb) }));
  router.post('/fixture/shelves/1/widgets', async (req, res) => {
    const native = !req.get('Idempotency-Key') && req.is('application/x-www-form-urlencoded') === 'application/x-www-form-urlencoded';
    await hooks.beforeDelivery?.(req);
    const result = await runCreationDelivery({
      orchestrator: getApp().locals.creationOperationOrchestrator, req, res, operationType: WIDGET_TYPE, scope: shelfScope(1),
      input: separateCreationTransport(req.body),
      native: native ? { fallbackLocation: '/fixture/shelves/1' } : null,
      legacy: () => res.status(400).json({ status: 'error', message: 'Unkeyed fixture creation is not supported.' }),
    });
    hooks.afterDelivery?.(req, res);
    return result;
  });
  router.get('/fixture/widgets/:id', (req, res) => {
    const app = getApp();
    const widget = app.locals.fixtureDb.prepare('SELECT id, title FROM fixture_widgets WHERE id = ?').get(Number(req.params.id));
    if (!widget) return res.status(404).send('missing');
    return res.type('html').send(nunjucks.renderString(`{% extends "layout.njk" %}{% set page_title = "Widget" %}{% block content %}<h2 data-widget-page="{{ id }}">{{ title }}</h2>{% endblock %}`, { ...app.locals, ...res.locals, ...widget }));
  });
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
          <button class="button button-primary" type="submit">{{ 'Verify and create' if verification else 'Create' }}</button></form>`
      : `<div class="notice notice--warning" data-native-outcome="{{ outcome }}" data-native-unverifiable="{{ unverifiable }}"><p>{{ 'The original submission may still complete. Its values are not recorded, so it cannot be resumed here. Check it or cancel it from the submissions page.' if unverifiable else 'This submission cannot be resumed.' }}</p><p><a href="${RECOVERY_LOCATION}">Submissions</a></p></div>`;
    res.status(prepared.ok ? 200 : 409).type('html').send(nunjucks.renderString(`{% extends "layout.njk" %}{% set page_title = "Native widget" %}{% block content %}${body}{% endblock %}`, {
      ...app.locals, ...res.locals, ticket: prepared.ticket, resumed: prepared.resumed, verification: prepared.verification,
      outcome: prepared.disposition?.disposition, unverifiable: prepared.unverifiable === true,
    }));
  });
  return router;
}

/** A server-side barrier holding the first delivery whose title matches. */
export function serverBarrier(title) {
  let arrive;
  let release;
  let finish;
  const arrived = new Promise((resolve) => { arrive = resolve; });
  const released = new Promise((resolve) => { release = resolve; });
  const finished = new Promise((resolve) => { finish = resolve; });
  let held = false;
  let heldRequest = null;
  return {
    arrived, finished, release: () => release(),
    hooks: {
      async beforeDelivery(req) {
        if (held || req.body?.title !== title) return;
        held = true;
        heldRequest = req;
        arrive();
        await released;
      },
      afterDelivery(req, res) {
        if (req === heldRequest) finish(res.statusCode);
      },
    },
  };
}

export async function login(page, origin) {
  await page.goto(`${origin}/login`);
  await page.fill('input[name="username"]', TEST_USERNAME);
  await page.fill('input[name="password"]', TEST_PASSWORD);
  await Promise.all([page.waitForURL((url) => !url.pathname.startsWith('/login')), page.locator('form button[type="submit"]').first().click()]);
}

export async function withCreationFixture(page, run, { hooks = {}, shots, evidence, failures = null } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id-f2-'));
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
    const adapter = createWidgetAdapter({ ...(failures ? { failures } : {}) }, {
      label: 'Fixture widget',
      describeScope: () => 'Shelf 1',
      nativeFormLocation: ({ operationId }) => `/fixture/shelves/1/widgets/new?resumeOperation=${operationId}`,
    });
    const authentication = installationAuthentication('e'.repeat(64));
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot,
      authConfig: AUTH_CONFIG,
      authentication,
      assetMode: 'production',
      assetManifest: createAssetManifest({ requiredEntries: [VITE_ENTRY_KEY] }),
      creationOperationAdapters: [adapter],
      creationOperationIntegrationRouter: fixtureRouter(() => app, hooks),
    });
    app.locals.fixtureDb = db;
    server = app.listen(0, '127.0.0.1');
    await new Promise((resolve) => server.once('listening', resolve));
    const origin = `http://127.0.0.1:${server.address().port}`;

    const errors = [];
    const consoleErrors = [];
    const posts = [];
    const navigations = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('console', (message) => { if (message.type() === 'error') consoleErrors.push(message.text()); });
    page.on('request', (request) => {
      if (request.method() === 'POST') posts.push(new URL(request.url()).pathname);
      if (request.isNavigationRequest()) navigations.push(new URL(request.url()).pathname);
    });
    await page.addInitScript(() => {
      window.__policyViolations = [];
      document.addEventListener('securitypolicyviolation', (event) => {
        window.__policyViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });
    const network = { mode: 'pass' };
    await page.route(/\/fixture\/shelves\/1\/widgets$/, async (route) => {
      if (route.request().method() !== 'POST') return route.continue();
      if (network.mode === 'drop-before') return route.abort('connectionreset');
      return route.continue();
    });

    const dialog = page.locator('#widget-create-dialog');
    const panel = dialog.locator('[data-creation-recovery]');
    const t = {
      app, db, creation: graphCreation(app, { database: db, installation: authentication }), origin, page, posts, navigations, errors, consoleErrors, network, dialog, panel,
      title: dialog.locator('#widget-title'),
      part1: dialog.locator('#widget-part-1'),
      part2: dialog.locator('#widget-part-2'),
      create: dialog.getByRole('button', { name: 'Create', exact: true }),
      action: (name) => panel.getByRole('button', { name, exact: true }),
      trigger: page.getByRole('button', { name: 'New widget' }),
      hint: page.locator('[data-creation-hint="widget-create-dialog"]'),
      feedback: page.locator('[data-dialog-feedback]'),
      widgetRows: () => db.prepare('SELECT id, shelf_id, title, creation_key FROM fixture_widgets ORDER BY id').all(),
      partRows: () => db.prepare('SELECT widget_id, position, label FROM fixture_widget_parts ORDER BY widget_id, position').all(),
      operations: () => db.prepare(`SELECT operation_id, state, outcome_code, result_refs, payload_fingerprint
        FROM creation_operations ORDER BY issued_at, operation_id`).all(),
      operation: (id) => db.prepare('SELECT operation_id, state, payload_fingerprint, result_refs FROM creation_operations WHERE operation_id = ?').get(id),
      async open() {
        await page.goto(`${origin}/fixture/shelves/1`);
        await expect(page.locator('html')).toHaveAttribute('lang', 'en');
        await page.waitForFunction(() => document.getElementById('widget-create-dialog')?.__creatorCrateAppDialogState?.fixtureBound === true);
      },
      async openDialog() {
        if (await dialog.evaluate((node) => node.open)) return;
        if (await t.hint.isVisible()) await t.hint.getByRole('button', { name: 'Review submission' }).click();
        else await t.trigger.click();
        await expect(dialog).toHaveAttribute('open', '');
      },
      async fill(title, parts = ['', '']) {
        await t.openDialog();
        await t.title.fill(title);
        await t.part1.fill(parts[0] ?? '');
        await t.part2.fill(parts[1] ?? '');
      },
      async shot(name, target = page) {
        fs.mkdirSync(shots, { recursive: true });
        await target.screenshot({ path: path.join(shots, name) });
      },
      evidence(name, data) {
        fs.mkdirSync(evidence, { recursive: true });
        fs.writeFileSync(path.join(evidence, `${name}.json`), `${JSON.stringify(data, null, 2)}\n`);
      },
      domainPosts: () => posts.filter((p) => p === '/fixture/shelves/1/widgets').length,
      issuePosts: () => posts.filter((p) => p === '/creation-operations').length,
      async nativeContext(browser) {
        const context = await browser.newContext({ javaScriptEnabled: false });
        const native = await context.newPage();
        await login(native, origin);
        return { context, native };
      },
      async clean() {
        expect(errors).toEqual([]);
        expect(consoleErrors.filter((text) => !/Failed to load resource|ERR_CONNECTION_RESET|net::ERR_FAILED|status of 500|status of 409|status of 410|status of 422/.test(text))).toEqual([]);
        expect(await page.evaluate(() => window.__policyViolations)).toEqual([]);
      },
    };
    await login(page, origin);
    const headers = (await page.request.get(`${origin}/fixture/shelves/1`)).headers();
    expect(headers['content-security-policy']).toBe(PRODUCTION_CSP);
    await run(t);
  } finally {
    await new Promise((resolve) => (server ? server.close(resolve) : resolve()));
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}
