/**
 * Browser transport of CSRF protection: the pre-login cookie, the
 * disabled-mode visitor cookie and the token a request submits. Every token is
 * derived and verified by the native authentication owner
 * (middleware/native-auth.js, routes/native-auth.js); this module holds no key
 * and decides nothing. Tokens are never placed in URLs and never logged.
 */
const ANON_CSRF_PREFIX = 'cc_csrf';

/**
 * Parse the anonymous CSRF cookie (cc_csrf=<secret>).
 * Returns the secret string or null if missing/malformed.
 *
 * @param {import('node:http').IncomingMessage} req
 * @returns {string|null}
 */
export function getAnonCsrfSecret(req) {
  return getCookie(req, ANON_CSRF_PREFIX);
}

/**
 * Set the anonymous CSRF cookie on the response. HttpOnly, SameSite=Lax,
 * short maxAge (5 minutes), path=/login only.
 *
 * @param {import('node:http').ServerResponse} res
 * @param {string} secret
 * @param {{secure?: boolean}} cookieOptions
 */
export function setAnonCsrfCookie(res, secret, cookieOptions) {
  res.cookie(ANON_CSRF_PREFIX, secret, {
    httpOnly: true,
    sameSite: 'Lax',
    secure: !!cookieOptions.secure,
    path: '/login',
    maxAge: 5 * 60 * 1000,
  });
}

/**
 * Clear the anonymous CSRF cookie.
 *
 * @param {import('node:http').ServerResponse} res
 * @param {{secure?: boolean}} cookieOptions
 */
export function clearAnonCsrfCookie(res, cookieOptions) {
  res.clearCookie(ANON_CSRF_PREFIX, {
    httpOnly: true,
    sameSite: 'Lax',
    secure: !!cookieOptions.secure,
    path: '/login',
  });
}

const DISABLED_CSRF_COOKIE = 'cc_csrf_anon';

/**
 * Read the submitted CSRF token from a request. Forms submit it as a
 * `_csrf` body field, but that doesn't work for every mutating request:
 * JSON API bodies with a closed field allowlist (e.g. the processing
 * routes) reject an extra `_csrf` key. The `X-CSRF-Token` header covers
 * that case without weakening the check — it still has to match the
 * request's own token.
 */
export function extractSubmittedCsrfToken(req) {
  const fromBody = typeof req.body === 'object' && req.body !== null ? req.body._csrf : undefined;
  if (typeof fromBody === 'string') return fromBody;
  const header = req.headers['x-csrf-token'];
  return typeof header === 'string' ? header : undefined;
}

function getCookie(req, name) {
  const header = req.headers.cookie;
  if (!header) return null;
  for (const part of header.split(';')) {
    const idx = part.indexOf('=');
    if (idx === -1) continue;
    const key = part.slice(0, idx).trim();
    if (key === name) {
      const rawValue = part.slice(idx + 1).trim();
      if (rawValue.length === 0) return null;
      try {
        return decodeURIComponent(rawValue);
      } catch {
        return rawValue;
      }
    }
  }
  return null;
}

// A visitor secret minted for this very response (the browser's first
// request) is that visitor's secret for the rest of the request too:
// this response's CSRF token is already derived from it, and the browser sends
// it from its next request on. A server-rendered form can then carry an
// owner-bound identity (a native creation ticket) on a first visit.
const mintedVisitorSecrets = new WeakMap();

/** The browser identity disabled-mode CSRF is bound to, or null before it is issued. */
export function readDisabledModeVisitorSecret(req) {
  return getCookie(req, DISABLED_CSRF_COOKIE) ?? mintedVisitorSecrets.get(req) ?? null;
}

/** Records a visitor secret the native owner minted for this response. */
export function rememberMintedVisitorSecret(req, secret) {
  mintedVisitorSecrets.set(req, secret);
}
