/**
 * Shared test helpers for authentication and CSRF.
 *
 * These helpers authenticate through the real login route, extract CSRF tokens
 * from rendered HTML, and preserve cookie jars, over the in-memory stand-in of
 * the native authentication owner (native-authentication-double.js).
 */
import request from 'supertest';
import { AUTH_SETTINGS } from './app.js';
import { installationAuthentication, TEST_PASSWORD, TEST_USERNAME } from './native-authentication-double.js';

/** The enabled mode's browser settings; the operator is the test installation's. */
export const AUTH_CONFIG = AUTH_SETTINGS;

export { TEST_PASSWORD, TEST_USERNAME };

/**
 * Extract the CSRF token value from a rendered HTML page.
 * Looks for `<input type="hidden" name="_csrf" value="...">`.
 */
export function extractCsrfToken(html) {
  const match = html.match(/name="_csrf"\s+value="([^"]+)"/);
  if (!match) {
    const match2 = html.match(/value="([^"]+)"[^>]+name="_csrf"/);
    if (!match2) {
      throw new Error('Could not extract CSRF token from HTML. Page may not contain a form with _csrf.');
    }
    return match2[1];
  }
  return match[1];
}

/**
 * Request the login page, extract its CSRF token and anonymous CSRF cookie.
 * Returns { agent, csrfToken }.
 */
export async function requestLoginPage(app) {
  const agent = request.agent(app);
  const res = await agent.get('/login').expect(200);
  const csrfToken = extractCsrfToken(res.text);
  return { agent, csrfToken };
}

/**
 * Authenticate through the real login route.
 * Returns an authenticated supertest agent with a valid session cookie
 * and the current CSRF token available from the session.
 *
 * Usage:
 *   const { agent, csrfToken } = await authenticate(app);
 *   // agent now has a valid session cookie
 *   // csrfToken can be used in form submissions
 */
export async function authenticate(app, username = TEST_USERNAME, password = TEST_PASSWORD) {
  const agent = request.agent(app);
  const loginPage = await agent.get('/login').expect(200);
  const csrfToken = extractCsrfToken(loginPage.text);

  await agent
    .post('/login')
    .type('form')
    .send({ username, password, _csrf: csrfToken })
    .expect(302);

  // After successful login, fetch any authenticated page that has a form to
  // get a fresh CSRF token from the session. Use /projects/new as it always
  // renders a form with a CSRF field.
  const pageRes = await agent.get('/projects/new').expect(200);
  const authenticatedCsrf = extractCsrfToken(pageRes.text);
  return { agent, csrfToken: authenticatedCsrf };
}

/**
 * Disabled-mode CSRF. Any response sets the anonymous `cc_csrf_anon` cookie;
 * the expected token is the installation's for that cookie, so this does not
 * depend on any page happening to render a form field, unlike the
 * authenticated-session helpers above.
 *
 * Requires the app to have been created with
 * `authentication: installationAuthentication(appDataRoot)` for the same
 * `appDataRoot`.
 *
 * Usage:
 *   const { agent, csrfToken } = await getDisabledModeCsrf(app, appDataRoot);
 *   await agent.post('/projects').type('form').send({ ..., _csrf: csrfToken });
 */
export async function getDisabledModeCsrf(app, appDataRoot, path = '/health') {
  const agent = request.agent(app);
  const res = await agent.get(path);
  const setCookie = res.headers['set-cookie'] || [];
  const cookieHeader = setCookie.find((c) => c.startsWith('cc_csrf_anon='));
  if (!cookieHeader) {
    throw new Error(`No cc_csrf_anon cookie was set by GET ${path}. Did createApp get the \`authentication\` option?`);
  }
  const visitor = decodeURIComponent(cookieHeader.split(';')[0].split('=')[1]);
  return { agent, csrfToken: installationAuthentication(appDataRoot).visitorToken(visitor) };
}

/**
 * Count total _csrf inputs across all forms in the page.
 */
export function countTotalCsrfInputs(html) {
  return (html.match(/name="_csrf"/g) || []).length;
}
