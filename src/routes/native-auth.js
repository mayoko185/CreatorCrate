// Login and logout: the form, cookies, notices, redirects and refusal
// responses. The native owner verifies the pre-login CSRF token and the
// credentials, applies throttling and issues and revokes sessions; nothing
// here checks a credential or keeps a throttle.

import net from 'node:net';
import express from 'express';
import { isSafeRedirectTarget, getSessionToken, setSessionCookie, clearSessionCookie } from '../middleware/auth.js';
import { setAnonCsrfCookie, clearAnonCsrfCookie, getAnonCsrfSecret } from '../middleware/csrf.js';
import { NativeAuthorityUnavailableError } from '../auth/native-authority.js';
import { sendAuthenticationUnavailable } from '../middleware/native-auth.js';

function normalizeAddress(value) {
  if (typeof value !== 'string') return 'unknown';
  const candidate = value.trim();
  if (!candidate) return 'unknown';
  if (candidate.startsWith('::ffff:') && net.isIP(candidate.slice(7))) return candidate.slice(7);
  if (net.isIP(candidate)) return candidate;
  return 'unknown';
}

/**
 * The client address the native owner's login throttle is keyed by. The
 * forwarded address is believed only behind a configured trusted proxy.
 */
export function getClientAddress(req, { trustProxy = false } = {}) {
  if (trustProxy) {
    const forwarded = req.headers['x-forwarded-for'];
    const first = Array.isArray(forwarded) ? forwarded[0] : forwarded;
    if (typeof first === 'string') {
      const address = normalizeAddress(first.split(',')[0]);
      if (address !== 'unknown') return address;
    }
  }
  return normalizeAddress(req.socket?.remoteAddress || req.ip);
}

/**
 * Validate a next path for safe redirect after login.
 *
 * Accepts local application paths (starting with /) but rejects:
 *   - /login and /logout (would create loops)
 *   - protocol-relative URLs, absolute URLs, backslash variants,
 *     and control characters
 */
export function isSafeReturnPath(target) {
  if (!isSafeRedirectTarget(target)) return false;
  if (target === '/login' || target.startsWith('/login?') || target === '/logout' || target.startsWith('/logout?')) return false;
  return true;
}

function sanitizeNext(value) {
  return typeof value === 'string' && isSafeReturnPath(value) ? value : '';
}

const LOGIN_NOTICES = {
  password_rotated: { variant: 'success', text: 'Password changed. Sign in again with the new password.' },
  authentication_enabled: { variant: 'success', text: 'Authentication has been enabled. Sign in to continue.' },
  authentication_observed_enabled: {
    variant: 'warning',
    text: 'The change could not be confirmed, but authentication now reads as enabled, and CreatorCrate is using that setting. Sign in with the operator credentials now in effect.',
  },
};

function resolveLoginNotice(code) {
  return Object.prototype.hasOwnProperty.call(LOGIN_NOTICES, code) ? LOGIN_NOTICES[code] : null;
}

/**
 * @param {object} opts
 * @param {string} opts.appName
 * @param {ReturnType<import('../auth/native-authority.js').createNativeAuthority>} opts.authority
 * @param {{ name: string, path: string, secure: boolean, maxAgeMs: number }} opts.cookieOptions
 */
export function createNativeAuthRouter({ appName, authority, cookieOptions, trustProxy = false, applicationLogger = null }) {
  const router = express.Router();

  function logAuth(level, event, kind) {
    try {
      applicationLogger?.[level]?.({ event, kind, subsystem: 'authentication', message: 'Authentication outcome recorded.' });
    } catch {
      // Audit persistence must never alter authentication behavior.
    }
  }

  // A fresh pre-login secret and its form token for a (re-)rendered form.
  async function freshForm(res) {
    const minted = await authority.preLoginCsrf({ cookie: undefined, submitted: undefined });
    setAnonCsrfCookie(res, minted.secret, cookieOptions);
    return minted.token;
  }

  function failed(req, res, next, error) {
    if (error instanceof NativeAuthorityUnavailableError) return sendAuthenticationUnavailable(req, res);
    return next(error);
  }

  router.get('/login', async (req, res, next) => {
    if (res.locals.auth && res.locals.auth.authenticated) return res.redirect('/');
    try {
      const token = await freshForm(res);
      return res.render('login.njk', {
        appName, error: null, notice: resolveLoginNotice(req.query.notice), next: sanitizeNext(req.query.next), _csrf: token,
      });
    } catch (error) {
      return failed(req, res, next, error);
    }
  });

  router.post('/login', async (req, res, next) => {
    const body = req.body || {};
    const { username, password } = body;
    const nextPath = sanitizeNext(body.next);
    try {
      const cookie = getAnonCsrfSecret(req);
      const submitted = body._csrf;
      const checked = cookie && typeof submitted === 'string' && submitted.length > 0
        ? await authority.preLoginCsrf({ cookie, submitted })
        : null;
      if (checked?.verified !== true) {
        const token = await freshForm(res);
        res.status(403);
        return res.render('login.njk', {
          appName, error: 'Invalid or expired form submission. Please try again.', notice: null, next: nextPath, _csrf: token,
        });
      }

      // The owner decides every input, a non-string one included; the
      // address is the throttle's client key.
      const result = await authority.login({ username, password, address: getClientAddress(req, { trustProxy }) });
      if (!result.ok) {
        if (result.code === 'uncertain') throw new NativeAuthorityUnavailableError('login: the session issuance could not be confirmed');
        logAuth('warn', result.code === 'throttled' ? 'auth.login.throttled' : 'auth.login.failed', 'diagnostic');
        const token = await freshForm(res);
        const retainedUsername = typeof username === 'string' ? username.trim().toLowerCase() : '';
        res.status(401);
        return res.render('login.njk', {
          appName, error: 'Invalid username or password.', notice: null, next: nextPath, _csrf: token, retainedUsername,
        });
      }

      clearAnonCsrfCookie(res, cookieOptions);
      setSessionCookie(res, result.token, cookieOptions);
      logAuth('info', 'auth.login.succeeded', 'activity');
      return res.redirect(nextPath || '/');
    } catch (error) {
      return failed(req, res, next, error);
    }
  });

  router.post('/logout', async (req, res, next) => {
    const token = getSessionToken(req, cookieOptions);
    try {
      const loggedOut = token ? await authority.logout(token) : { revoked: false };
      clearSessionCookie(res, cookieOptions);
      if (loggedOut.uncertain) {
        // The cookie is cleared either way; the revocation could not be
        // confirmed, which the operator can settle with global invalidation.
        logAuth('warn', 'auth.logout.unconfirmed', 'diagnostic');
      } else if (loggedOut.revoked) {
        logAuth('info', 'auth.logout', 'activity');
      }
      return res.redirect('/login');
    } catch (error) {
      return failed(req, res, next, error);
    }
  });

  return router;
}
