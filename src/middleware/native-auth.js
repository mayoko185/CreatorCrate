// Session resolution and CSRF protection of the Rust-led connected
// composition, the counterparts of middleware/auth.js and
// middleware/csrf.js over the native authentication owner
// (auth/native-authority.js). The browser contract is unchanged: cookie
// names, scopes, lifetimes and security attributes, CSRF extraction (`_csrf`
// body field or `X-CSRF-Token` header), redirects and refusal responses.
//
// Enabled mode: each request with a session cookie is resolved by the owner;
// the session's CSRF token it returns (a browser-visible derived value, the
// one rendered into forms) is what a state-changing request must present.
// The session's CSRF secret never reaches this process. Disabled mode: the
// visitor token is derived, and a state-changing request's token verified,
// by the owner from the visitor cookie. Pre-login CSRF is derived and
// verified by the owner (routes/native-auth.js).
//
// A request the owner cannot answer is refused as unavailable (503), never
// treated as anonymous and never served by another authority.

import { isExemptPath, isSafeRedirectTarget, clearSessionCookie, getSessionToken } from './auth.js';
import { extractSubmittedCsrfToken, readDisabledModeVisitorSecret, rememberMintedVisitorSecret } from './csrf.js';
import { NativeAuthorityUnavailableError, requestEvidence } from '../auth/native-authority.js';

const DISABLED_CSRF_COOKIE = 'cc_csrf_anon';
const DISABLED_CSRF_COOKIE_MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000;
const ANON_CSRF_COOKIE = 'cc_csrf';
const SAFE_METHODS = new Set(['GET', 'HEAD', 'OPTIONS']);

/** Constant-shape comparison of a submitted token with an expected one; non-strings and any byte-length difference fail closed. */
export function tokensMatch(submitted, expected) {
  if (typeof submitted !== 'string' || typeof expected !== 'string' || expected.length === 0) return false;
  const a = Buffer.from(submitted, 'utf8');
  const b = Buffer.from(expected, 'utf8');
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i += 1) diff |= a[i] ^ b[i];
  return diff === 0;
}

/** The existing-style unavailability response for a request the owner could not decide. */
export function sendAuthenticationUnavailable(req, res) {
  res.status(503);
  res.set('Retry-After', '5');
  res.set('Cache-Control', 'no-store');
  const wantsHtml = req.method === 'GET' && req.accepts(['html', 'json']) === 'html';
  if (wantsHtml) {
    return res.render('error.njk', {
      status: 503,
      message: 'Authentication is temporarily unavailable. Nothing was changed. Try again in a moment.',
    });
  }
  return res.json({ status: 'error', message: 'Authentication is temporarily unavailable. Try again in a moment.' });
}

function handled(req, res, next, error) {
  if (error instanceof NativeAuthorityUnavailableError) return sendAuthenticationUnavailable(req, res);
  return next(error);
}

/**
 * The evidence of `req` for a native request-bound authorization or
 * fixed-purpose derivation, read when used.
 */
export function nativeRequestEvidence(req, cookieOptions) {
  return requestEvidence(req, {
    sessionCookieName: cookieOptions.name,
    visitorSecret: readDisabledModeVisitorSecret,
    submittedCsrf: extractSubmittedCsrfToken,
  });
}

/**
 * @param {object} opts
 * @param {ReturnType<import('../auth/native-authority.js').createNativeAuthority>} opts.authority
 * @param {{ name: string, path: string, secure: boolean, maxAgeMs?: number }} opts.cookieOptions
 * @param {boolean} opts.enabled - the mode this graph was built for
 * @param {boolean} [opts.cookieSecure] - the visitor cookie's Secure attribute
 */
export function createNativeAuthMiddleware({ authority, cookieOptions, enabled, cookieSecure = false }) {
  async function resolveEnabled(req, res, next) {
    const token = getSessionToken(req, cookieOptions);
    if (!token) {
      res.locals.auth = { enabled: true, authenticated: false };
      return next();
    }
    let session;
    try {
      session = await authority.resolveSession(token);
    } catch (error) {
      return handled(req, res, next, error);
    }
    if (!session) {
      clearSessionCookie(res, cookieOptions);
      res.locals.auth = { enabled: true, authenticated: false };
      return next();
    }
    // Only the browser-visible CSRF token is exposed, never a secret.
    res.locals.auth = { enabled: true, authenticated: true, username: session.username, csrfToken: session.csrfToken };
    return next();
  }

  async function resolveDisabled(req, res, next) {
    res.locals.auth = { enabled: false, authenticated: false };
    return next();
  }

  function requireAuth(req, res, next) {
    if (!enabled) return next();
    if (isExemptPath(req.path)) return next();
    if (res.locals.auth && res.locals.auth.authenticated) return next();
    const wantsHtml = req.method === 'GET' && req.accepts(['html', 'json']) === 'html';
    if (wantsHtml) {
      const nextPath = isSafeRedirectTarget(req.originalUrl) ? req.originalUrl : null;
      const query = nextPath ? `?next=${encodeURIComponent(nextPath)}` : '';
      return res.redirect(`/login${query}`);
    }
    return res.status(401).json({ status: 'error', message: 'Authentication required.' });
  }

  async function exposeEnabled(req, res, next) {
    const auth = res.locals.auth;
    if (auth && auth.authenticated && auth.csrfToken) {
      res.locals._csrf = auth.csrfToken;
      return next();
    }
    // The pre-login cookie is scoped to /login, so only the login pages
    // carry it.
    const cookie = readCookie(req, ANON_CSRF_COOKIE);
    if (!cookie) {
      res.locals._csrf = '';
      return next();
    }
    try {
      const derived = await authority.preLoginCsrf({ cookie, submitted: undefined });
      res.locals._csrf = derived.token;
    } catch (error) {
      return handled(req, res, next, error);
    }
    return next();
  }

  async function exposeDisabled(req, res, next) {
    const visitor = readCookie(req, DISABLED_CSRF_COOKIE);
    let derived;
    try {
      derived = await authority.visitorCsrf({ visitor: visitor ?? undefined, submitted: undefined });
    } catch (error) {
      return handled(req, res, next, error);
    }
    if (derived === null) {
      // The owner's mode is no longer this graph's: a committed transition
      // this graph has not adopted. Nothing is admitted on it.
      return sendAuthenticationUnavailable(req, res);
    }
    if (!visitor && typeof derived.secret === 'string') {
      rememberMintedVisitorSecret(req, derived.secret);
      res.cookie(DISABLED_CSRF_COOKIE, derived.secret, {
        httpOnly: true,
        sameSite: 'lax',
        secure: !!cookieSecure,
        path: '/',
        maxAge: DISABLED_CSRF_COOKIE_MAX_AGE_MS,
      });
    }
    res.locals._csrf = derived.token;
    return next();
  }

  function requireEnabled(req, res, next) {
    if (SAFE_METHODS.has(req.method)) return next();
    // Login verifies its own pre-login CSRF (routes/native-auth.js).
    if (req.method === 'POST' && req.path === '/login') return next();
    const auth = res.locals.auth;
    if (!auth || !auth.authenticated || !auth.csrfToken) {
      return res.status(401).json({ status: 'error', message: 'Authentication required.' });
    }
    if (!tokensMatch(extractSubmittedCsrfToken(req), auth.csrfToken)) {
      return res.status(403).json({ status: 'error', message: 'Invalid or missing CSRF token.' });
    }
    return next();
  }

  async function requireDisabled(req, res, next) {
    if (SAFE_METHODS.has(req.method)) return next();
    // Only a visitor cookie the browser itself sent is evidence; one minted
    // for this very response is not.
    const visitor = readCookie(req, DISABLED_CSRF_COOKIE);
    const submitted = extractSubmittedCsrfToken(req);
    if (!visitor || typeof submitted !== 'string') {
      return res.status(403).json({ status: 'error', message: 'Invalid or missing CSRF token.' });
    }
    let derived;
    try {
      derived = await authority.visitorCsrf({ visitor, submitted });
    } catch (error) {
      return handled(req, res, next, error);
    }
    if (derived === null) return sendAuthenticationUnavailable(req, res);
    if (derived.verified !== true) {
      return res.status(403).json({ status: 'error', message: 'Invalid or missing CSRF token.' });
    }
    return next();
  }

  return {
    resolveSession: enabled ? resolveEnabled : resolveDisabled,
    requireAuth,
    exposeCsrfToken: enabled ? exposeEnabled : exposeDisabled,
    requireCsrf: enabled ? requireEnabled : requireDisabled,
  };
}

function readCookie(req, name) {
  const header = req.headers.cookie;
  if (!header) return null;
  for (const part of header.split(';')) {
    const idx = part.indexOf('=');
    if (idx === -1) continue;
    if (part.slice(0, idx).trim() !== name) continue;
    const raw = part.slice(idx + 1).trim();
    if (raw.length === 0) return null;
    try {
      return decodeURIComponent(raw);
    } catch {
      return raw;
    }
  }
  return null;
}
