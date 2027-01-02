/**
 * The production application graph over the in-memory stand-in of the native
 * authentication owner (native-authentication-double.js), which every graph
 * requires. Test options, beside production's own:
 *
 * - `authentication`: the installation the graph belongs to
 *   (`installationAuthentication(key)`). Requests must then carry their own
 *   evidence, exactly as in production (tests/helpers/auth.js).
 * - neither `authentication` nor `authConfig`: for tests that are not about
 *   authentication. The graph runs with authentication disabled, and each
 *   request without a visitor cookie is sent as one browser's, with its cookie
 *   and CSRF token (its session's, once `enableAuthentication` has enabled
 *   authentication). The protection itself stays in force.
 *
 * A non-null `authConfig` selects the enabled mode, with the test operator.
 * Explicit `nativeAuthority`, `nativeConnection` and `nativeAuthEnabled`
 * options are passed on unchanged. With `notifications` the application's own
 * notification work is served by a real Core as well, and with `observations`
 * what it logs and its health page. Managed covers are a stand-in's
 * (managed-cover-double.js), `app.locals.managedCovers.core`, and so is the
 * index of generated images (generated-image-publications.js).
 *
 * `app.locals.assetScanner` is a test's own way to index files
 * (asset-scanner.js), and `create`, `update`, `deleteProject`, `findById`,
 * `findBySlug` and `repository` of `app.locals.projectService` its own way to
 * make, change and look up projects (project-records.js), and `listForReorder`
 * and `addWithDirectory` of `app.locals.projectAssetCategoryService` its own
 * way to look up their categories and to give them one (category-records.js),
 * and `setValue` of `app.locals.appMetaRepository` to store a setting
 * (app-meta.js);
 * production's graph has none of these.
 */
import crypto from 'node:crypto';
import path from 'node:path';
import { createApp as createProductionApp } from '../../src/app.js';
import { createApplicationContext as createProductionContext } from '../../src/app-context.js';
import { createAppMetaRepository } from './app-meta.js';
import { applicationLogsOf } from './application-logs.js';
import { assetScannerOf } from './asset-scanner.js';
import { bookRecords } from './book-records.js';
import { categoryRecords } from './category-records.js';
import { managedCoversOf } from './managed-cover-double.js';
import { noteRecords } from './note-records.js';
import { createProjectRecords } from './project-records.js';
import { installationAuthentication, TEST_PASSWORD, TEST_USERNAME } from './native-authentication-double.js';
import { publicationsOf } from './generated-image-publications.js';

export { ASSET_MODES, resolveAssetMode } from '../../src/app.js';

/** The browser settings of the enabled mode (config.auth). */
export const AUTH_SETTINGS = Object.freeze({ sessionTtlHours: 24, cookieSecure: false });

const VISITOR = 'test-browser-visitor';
// The installation of each graph whose requests are sent as one browser's, by
// its authority, so a graph rebuilt from the same options keeps doing so.
const browsing = new WeakMap();
const transitionsOf = new WeakMap();
const databases = new WeakMap();
// The stand-in connections, whose graphs have a stand-in of the index of
// generated images too; over a real one it is Core's own.
const standIns = new WeakSet();

/** The Books and Chapters stored in the database of `app` (book-records.js). */
export const shelfOf = (app) => bookRecords(databases.get(app));
/** The records of its log (application-logs.js). */
export const logsOf = (app) => applicationLogsOf(databases.get(app));
/** The Pages stored there (note-records.js). */
export const pagesOf = (app) => noteRecords(databases.get(app));

function compose({
  authentication, notifications, observations, ...opts
}, database, projectsRoot) {
  if (opts.nativeAuthority) return opts;
  const installation = authentication ?? installationAuthentication(crypto.randomUUID());
  installation.establish({ enabled: Boolean(opts.authConfig) });
  const assets = () => opts.managedAssetRoot ?? path.join(opts.appDataRoot ?? path.dirname(opts.databasePath ?? database().name), 'assets');
  const composed = {
    managedCovers: managedCoversOf(database, assets),
    authSettings: opts.authConfig ?? AUTH_SETTINGS,
    ...installation.composition({
      database, projectsRoot, now: opts.creationOperationNow, connection: opts.nativeConnection, notifications, observations,
    }),
    ...opts,
  };
  if (!authentication && !opts.authConfig) browsing.set(composed.nativeAuthority, installation);
  if (!opts.nativeConnection) standIns.add(composed.nativeConnection);
  return composed;
}

// Sends every request that carries no visitor cookie as one browser's.
function asBrowser(app, installation) {
  if (!installation) return app;
  const { handle } = app;
  let login = null;
  app.handle = function handleAsBrowser(req, ...rest) {
    const cookie = req.headers.cookie ?? '';
    if (installation.enabled) {
      if (!cookie.includes('cc_session=')) {
        login ??= installation.issueSession(TEST_USERNAME);
        req.headers.cookie = `${cookie ? `${cookie}; ` : ''}cc_session=${login.token}`;
        req.headers['x-csrf-token'] ??= login.session.csrfToken;
      }
    } else if (!cookie.includes('cc_csrf_anon=')) {
      req.headers.cookie = `${cookie ? `${cookie}; ` : ''}cc_csrf_anon=${VISITOR}`;
      req.headers['x-csrf-token'] ??= installation.visitorToken(VISITOR);
    }
    return handle.call(this, req, ...rest);
  };
  return app;
}

export function createApp(base, options = {}) {
  const opts = compose(options, () => base.db, base.projectsRoot);
  // Of this graph's own database: a graph built again may have another.
  const index = standIns.has(opts.nativeConnection) && base.previewRoot ? { generatedImagePublications: publicationsOf(base.db) } : {};
  const app = asBrowser(createProductionApp(base, { ...index, ...opts }), browsing.get(opts.nativeAuthority));
  databases.set(app, base.db);
  if (app.locals.projectService) Object.assign(app.locals.projectService, createProjectRecords(base.db, base.projectsRoot));
  const settings = app.locals.appMetaRepository;
  if (settings && Object.isExtensible(settings)) settings.setValue ??= createAppMetaRepository(base.db).setValue;
  const categories = app.locals.projectAssetCategoryService;
  if (categories && Object.isExtensible(categories)) {
    categories.listForReorder = (projectId) => categoryRecords(base.db).list(projectId);
    categories.addWithDirectory = (projectId, input) => categoryRecords(base.db).add(projectId, input, base.projectsRoot);
  }
  let scanner = null;
  Object.defineProperty(app.locals, 'assetScanner', {
    configurable: true, enumerable: false, get: () => { scanner ??= assetScannerOf(app, base, opts); return scanner; },
  });
  return app;
}

export function createApplicationContext({ appOpts = {}, ...base }, initialDb, appFactory = createApp) {
  let context = null;
  let transitions = null;
  const opts = compose(appOpts, () => context?.db ?? initialDb, base.projectsRoot);
  context = createProductionContext({ ...base, appOpts: opts }, initialDb, (graph, graphOpts) => {
    transitions = graphOpts.nativeSecurityTransitions;
    return appFactory(graph, graphOpts);
  });
  transitionsOf.set(context, transitions);
  return context;
}

/**
 * Enables authentication through the context's own live transition, which
 * rebuilds its graph against the current database. Resolves with the
 * transition's outcome.
 */
export function enableAuthentication(context) {
  return transitionsOf.get(context).enable({
    username: TEST_USERNAME, password: TEST_PASSWORD, confirmation: TEST_PASSWORD,
  });
}
