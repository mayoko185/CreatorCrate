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
 * options are passed on unchanged.
 */
import crypto from 'node:crypto';
import { createApp as createProductionApp } from '../../src/app.js';
import { createApplicationContext as createProductionContext } from '../../src/app-context.js';
import { installationAuthentication, TEST_PASSWORD, TEST_USERNAME } from './native-authentication-double.js';

export { ASSET_MODES, resolveAssetMode } from '../../src/app.js';

/** The browser settings of the enabled mode (config.auth). */
export const AUTH_SETTINGS = Object.freeze({ sessionTtlHours: 24, cookieSecure: false });

const VISITOR = 'test-browser-visitor';
// The installation of each graph whose requests are sent as one browser's, by
// its authority, so a graph rebuilt from the same options keeps doing so.
const browsing = new WeakMap();
const transitionsOf = new WeakMap();

function compose({ authentication, ...opts }, database) {
  if (opts.nativeAuthority) return opts;
  const installation = authentication ?? installationAuthentication(crypto.randomUUID());
  installation.establish({ enabled: Boolean(opts.authConfig) });
  const composed = {
    authSettings: opts.authConfig ?? AUTH_SETTINGS,
    ...installation.composition({ database, now: opts.creationOperationNow, connection: opts.nativeConnection }),
    ...opts,
  };
  if (!authentication && !opts.authConfig) browsing.set(composed.nativeAuthority, installation);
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
  const opts = compose(options, () => base.db);
  return asBrowser(createProductionApp(base, opts), browsing.get(opts.nativeAuthority));
}

export function createApplicationContext({ appOpts = {}, ...base }, initialDb, appFactory = createApp) {
  let context = null;
  let transitions = null;
  const opts = compose(appOpts, () => context?.db ?? initialDb);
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
