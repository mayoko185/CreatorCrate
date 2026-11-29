import { isEnhancementBound, markEnhancementBound } from './dom.js';
import {
  CREATION_STATES,
  createCreationIntent,
  creationOperationRegistry,
  renderCreationRecovery,
  runCreationAction,
} from './creation-operation.js';

const COMPANION_SELECTOR = '[data-release-social-prep-companion]';
const ACTION_SELECTOR = '[data-release-social-prep-companion-action]';
const STATUS_SELECTOR = '[data-release-social-prep-companion-status]';
// Present on the companion element only while its request is in flight.
export const RELEASE_SOCIAL_PREP_COMPANION_IN_FLIGHT_ATTRIBUTE = 'data-release-social-prep-companion-in-flight';
const BOUND_KEY = 'releaseSocialPrepCompanionBound';
// Dispatched (bubbling) from the companion element once a request settles.
// detail.launchAttempted is true only when the helper URI was handed to the
// browser; it never means the helper opened, saved or posted anything.
export const RELEASE_SOCIAL_PREP_COMPANION_SETTLED_EVENT = 'release-social-prep-companion-settled';
const OPENING_MESSAGE = 'Opening publishing companion…';
const FAILURE_MESSAGE = 'Could not open publishing companion.';
const ACTIVE_MESSAGE = 'Publishing companion preparation is already active.';
const RECOVERY_LABEL = 'Refresh page to retry';
const RETRY_LABEL = 'Retry opening companion';
const UNRESOLVED_MESSAGE = 'We couldn’t confirm whether the publishing companion was prepared.';
const WITHHELD_MESSAGE = 'The publishing companion was prepared but not opened here. Use Retry opening companion to open it.';
const UNAVAILABLE_MESSAGE = 'This preparation can no longer be opened from here.';
const ACTIVATE_OPERATION = 'releases.social-prep.activate';
const REISSUE_OPERATION = 'releases.social-prep.reissue';
const SCOPE_PATTERN = /^releases\/[1-9][0-9]{0,15}\/social-prep$/u;
const PLATFORM_KEY_PATTERN = /^[a-z0-9_-]{1,64}$/u;
const SESSION_ID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u;
const INTENT_TOKEN_PATTERN = /^[A-Za-z0-9_-]{43}$/u;
const CONTROL_CHARACTER_PATTERN = /[\u0000-\u001f\u007f]/u;

function companionElements(scope) {
  if (!scope) return [];
  if (scope.matches?.(COMPANION_SELECTOR)) return [scope];
  if (typeof scope.querySelectorAll === 'function') return [...scope.querySelectorAll(COMPANION_SELECTOR)];
  const element = scope.querySelector?.(COMPANION_SELECTOR);
  return element ? [element] : [];
}

function setStatus(element, message, failed = false) {
  const status = element?.querySelector?.(STATUS_SELECTOR);
  if (!status) return;
  status.hidden = false;
  status.removeAttribute?.('hidden');
  status.setAttribute?.('role', failed ? 'alert' : 'status');
  status.textContent = message;
}

function claimPrepMarker(windowObject) {
  const url = new URL(windowObject.location.href);
  const markers = url.searchParams.getAll('prep');
  if (markers.length !== 1 || markers[0] !== '1') return false;
  url.searchParams.delete('prep');
  windowObject.history.replaceState(windowObject.history.state, '', url.href);
  return true;
}

async function readResponse(response) {
  if (!response || typeof response.json !== 'function') return { response, body: null };
  try {
    return { response, body: await response.json() };
  } catch {
    return { response, body: null };
  }
}

function cleanServerOrigin(value) {
  if (typeof value !== 'string' || CONTROL_CHARACTER_PATTERN.test(value)) return null;
  let parsed;
  try {
    parsed = new URL(value);
  } catch {
    return null;
  }
  if (!['http:', 'https:'].includes(parsed.protocol)
    || parsed.username || parsed.password || parsed.pathname !== '/'
    || parsed.search || parsed.hash) return null;
  if (value !== parsed.origin && value !== `${parsed.origin}/`) return null;
  return parsed.origin;
}

function validActivationResponse(body, expectedCurrentOrigin, targetPlatform = null) {
  if (!body || body.ok !== true || typeof body.sessionId !== 'string'
    || !SESSION_ID_PATTERN.test(body.sessionId) || typeof body.uri !== 'string'
    || body.uri !== body.uri.trim()) return false;
  if (targetPlatform !== null
    && (!Array.isArray(body.platforms) || body.platforms.length !== 1 || body.platforms[0] !== targetPlatform)) return false;

  let parsed;
  try {
    parsed = new URL(body.uri);
  } catch {
    return false;
  }
  if (parsed.protocol !== 'creatorcrate-social:' || parsed.host !== 'prepare'
    || parsed.username || parsed.password || parsed.port || parsed.pathname !== ''
    || parsed.hash || !body.uri.startsWith('creatorcrate-social://prepare?')) return false;

  const rawQuery = body.uri.slice(body.uri.indexOf('?') + 1);
  const fields = new Map();
  for (const pair of rawQuery.split('&')) {
    const separator = pair.indexOf('=');
    if (separator <= 0) return false;
    const key = pair.slice(0, separator);
    if (!['v', 'server', 'intent'].includes(key) || fields.has(key)) return false;
    fields.set(key, pair.slice(separator + 1));
  }
  if (fields.size !== 3 || fields.get('v') !== '2'
    || !INTENT_TOKEN_PATTERN.test(fields.get('intent'))) return false;

  const serverOrigin = parsed.searchParams.get('server');
  const decodedServerOrigin = cleanServerOrigin(serverOrigin);
  return decodedServerOrigin !== null
    && fields.get('server') === encodeURIComponent(serverOrigin)
    && decodedServerOrigin === expectedCurrentOrigin;
}

// The committed attempt a creation answer names (delivery or status read), or
// null. It never carries a launch secret.
function attemptOf(payload) {
  const result = payload?.creation?.result;
  return result?.state === 'available' && result.result && typeof result.result === 'object' ? result.result : null;
}

function validAttempt(attempt, targetPlatform) {
  if (!attempt || typeof attempt.sessionId !== 'string' || !SESSION_ID_PATTERN.test(attempt.sessionId)
    || typeof attempt.state !== 'string') return false;
  return targetPlatform === null
    || (Array.isArray(attempt.platforms) && attempt.platforms.length === 1 && attempt.platforms[0] === targetPlatform);
}

function createRecoveryPanel(element, document) {
  if (typeof document?.createElement !== 'function' || typeof element.append !== 'function') return null;
  const panel = document.createElement('div');
  panel.setAttribute('data-creation-recovery', '');
  panel.setAttribute('role', 'status');
  panel.setAttribute('aria-live', 'polite');
  panel.setAttribute('hidden', '');
  panel.className = 'creation-recovery-panel';
  element.append(panel);
  return panel;
}

function enhanceCompanionElement(element, scope, options) {
  if (!element || isEnhancementBound(element, BOUND_KEY)) return 0;

  const action = element.querySelector?.(ACTION_SELECTOR);
  const document = element.ownerDocument || (scope?.nodeType === 9 ? scope : globalThis.document);
  const windowObject = options.windowObject || document?.defaultView || globalThis;
  const launchProtocol = options.launchProtocol || ((uri) => windowObject.location.assign(uri));
  const activationUrl = element.getAttribute?.('data-activation-url');
  const reissueUrl = element.getAttribute?.('data-reissue-url');
  const csrfToken = element.getAttribute?.('data-csrf-token');
  const creationScope = element.getAttribute?.('data-creation-scope') ?? '';
  const targetPlatform = element.getAttribute?.('data-target-platform') ?? null;
  let mode = element.getAttribute?.('data-action-mode');
  let sessionId = element.getAttribute?.('data-session-id');
  let inFlight = false;
  let reloadRequired = false;
  // The press (or recovery action) in progress: whether it handed a URI over.
  let run = null;

  if (!action || !activationUrl || !reissueUrl || !csrfToken || !SCOPE_PATTERN.test(creationScope)
    || (targetPlatform !== null && !PLATFORM_KEY_PATTERN.test(targetPlatform))
    || typeof windowObject.fetch !== 'function' || typeof launchProtocol !== 'function') {
    return 0;
  }
  const registry = creationOperationRegistry(windowObject);
  markEnhancementBound(element, BOUND_KEY);
  const panel = createRecoveryPanel(element, document);
  const hosts = new Map();

  // One controller session per companion target and action, kept by the
  // window's registry, so a re-rendered companion (Release Detail refresh,
  // Dashboard adoption) is shown the same unresolved attempt and retries it
  // with its original ticket and payload instead of starting another.
  function sessionOf(sessionMode) {
    const operationType = sessionMode === 'reissue' ? REISSUE_OPERATION : ACTIVATE_OPERATION;
    return registry.session(`social-prep:${creationScope}:${targetPlatform ?? 'release'}:${sessionMode}`, { operationType, scope: creationScope });
  }

  function modeSession() {
    return mode === 'reissue' || mode === 'reprepare' ? mode : 'activate';
  }

  function requestBody(sessionMode) {
    if (sessionMode === 'reissue') return { sessionId };
    if (sessionMode === 'reprepare') return { ...(targetPlatform ? { platforms: [targetPlatform] } : {}), reprepare: true };
    return {};
  }

  // Refresh-only: no session here may send, check or launch again. Every
  // controller session this companion presented is released and the panel is
  // cleared at once, because the resolving answer may come from a session
  // other than the one the new mode would name (a reissue resolved by Check
  // result), whose own later renders would otherwise never reach the panel.
  function requireRefresh(message) {
    mode = 'recover';
    sessionId = null;
    reloadRequired = true;
    for (const [session, host] of hosts) session.detach(host);
    hosts.clear();
    renderCreationRecovery(panel, {
      visible: false, state: 'refresh-required', tone: 'info', busy: false, messages: [], actions: [],
    }, () => {});
    action.textContent = RECOVERY_LABEL;
    action.removeAttribute?.('aria-label');
    action.removeAttribute?.('title');
    if (!inFlight) action.disabled = true;
    setStatus(element, message, true);
  }

  // The next deliberate press reissues this exact attempt under its own ticket.
  function offerReissue(nextSessionId) {
    mode = 'reissue';
    sessionId = nextSessionId;
    action.textContent = RETRY_LABEL;
    action.removeAttribute?.('aria-label');
    action.removeAttribute?.('title');
    attach(sessionOf('reissue'));
  }

  function presentCreated(payload) {
    if (payload?.launchWithheld !== true && validActivationResponse(payload, windowObject.location.origin, targetPlatform)) {
      offerReissue(payload.sessionId);
      try {
        if (run) run.launchAttempted = true;
        launchProtocol(payload.uri);
      } catch {
        setStatus(element, FAILURE_MESSAGE, true);
      }
      return;
    }
    // A replay (`launchWithheld`) or a status read (no domain answer at all)
    // identifies the committed attempt but never carries its launch secret,
    // and nothing here mints another. Only an attempt that is still issued
    // can be reissued. A domain answer that claims a launch it cannot
    // validate is never treated as one.
    const withheld = payload?.launchWithheld === true || (payload?.ok === undefined && !Object.hasOwn(payload ?? {}, 'uri'));
    const attempt = withheld ? attemptOf(payload) : null;
    if (!validAttempt(attempt, targetPlatform)) {
      // A success that cannot be validated may already have rotated server
      // authority: neither an unvalidated replacement nor a stale ID is used.
      requireRefresh(FAILURE_MESSAGE);
      return;
    }
    if (attempt.state === 'issued') {
      offerReissue(attempt.sessionId);
      setStatus(element, WITHHELD_MESSAGE, true);
      return;
    }
    requireRefresh(UNAVAILABLE_MESSAGE);
  }

  function presentRejected(payload) {
    setStatus(element, payload?.error?.code === 'attempt_in_progress' ? ACTIVE_MESSAGE : FAILURE_MESSAGE, true);
  }

  // The shared recovery panel speaks for an attempt whose outcome is not
  // confirmed (or was cancelled); confirmed outcomes keep the status line.
  function renderPanel(view, session) {
    if (reloadRequired || session !== sessionOf(modeSession())) return;
    if (view.state === CREATION_STATES.DELETED_RESULT || view.state === CREATION_STATES.REPLACED_TIMELINE) {
      requireRefresh(UNAVAILABLE_MESSAGE);
      return;
    }
    // Nothing was prepared (cancelled, or the ticket lapsed unused): the next
    // press is a new attempt under a fresh ticket.
    if (view.state === CREATION_STATES.CLOSED || view.state === CREATION_STATES.EXPIRED_UNUSED) {
      setStatus(element, FAILURE_MESSAGE, true);
    }
    const shown = view.visible && view.state !== CREATION_STATES.CREATED && view.state !== CREATION_STATES.REJECTED;
    renderCreationRecovery(panel, shown ? view : { ...view, visible: false }, (id) => perform(() => {
      if (id === 'retry') setStatus(element, OPENING_MESSAGE);
      return runCreationAction(session, id);
    }));
  }

  function attach(session) {
    let host = hosts.get(session);
    if (!host) {
      const sessionMode = session.operationType === REISSUE_OPERATION ? 'reissue' : session.key.endsWith(':reprepare') ? 'reprepare' : 'activate';
      host = {
        serialize: () => createCreationIntent({
          action: sessionMode === 'reissue' ? reissueUrl : activationUrl,
          method: 'POST',
          encoding: 'json',
          json: JSON.stringify(requestBody(sessionMode)),
        }),
        // A companion action has no draft: the press is the whole intent.
        draftDirty: () => false,
        csrfToken: () => csrfToken,
        allowCreateAnother: false,
        onCreated: (payload) => {
          presentCreated(payload);
          return { refreshed: true };
        },
        onRejected: (_outcome, payload) => presentRejected(payload),
        onUnresolved: () => setStatus(element, UNRESOLVED_MESSAGE, true),
        onUndispatched: () => setStatus(element, FAILURE_MESSAGE, true),
        render: (view) => renderPanel(view, session),
      };
      hosts.set(session, host);
    }
    if (session.host !== host) session.attach(host);
    else renderPanel(session.view(), session);
  }

  async function perform(task) {
    if (inFlight || reloadRequired) return;
    inFlight = true;
    run = { launchAttempted: false };
    element.setAttribute?.(RELEASE_SOCIAL_PREP_COMPANION_IN_FLIGHT_ATTRIBUTE, '');
    action.disabled = true;
    try {
      await task();
    } catch {
      setStatus(element, FAILURE_MESSAGE, true);
    } finally {
      const { launchAttempted } = run;
      run = null;
      inFlight = false;
      element.removeAttribute?.(RELEASE_SOCIAL_PREP_COMPANION_IN_FLIGHT_ATTRIBUTE);
      action.disabled = reloadRequired;
      const EventConstructor = document?.defaultView?.CustomEvent || globalThis.CustomEvent;
      if (typeof EventConstructor === 'function') {
        element.dispatchEvent?.(new EventConstructor(RELEASE_SOCIAL_PREP_COMPANION_SETTLED_EVENT, {
          bubbles: true,
          detail: { launchAttempted },
        }));
      }
    }
  }

  // The controller resends an unresolved earlier press exactly (its ticket
  // and payload); a new ticket is issued only once that attempt resolved.
  const openCompanion = () => perform(() => {
    setStatus(element, OPENING_MESSAGE);
    const session = sessionOf(modeSession());
    attach(session);
    return session.submit();
  });

  attach(sessionOf(modeSession()));
  action.addEventListener?.('click', openCompanion);

  if (element.getAttribute?.('data-auto-launch') === 'true') {
    try {
      if (claimPrepMarker(windowObject)) Promise.resolve().then(openCompanion);
    } catch {
      setStatus(element, FAILURE_MESSAGE, true);
    }
  }

  return 1;
}

export function enhanceReleaseSocialPrepAutoLaunch(scope = globalThis.document, options = {}) {
  return companionElements(scope)
    .reduce((count, element) => count + enhanceCompanionElement(element, scope, options), 0);
}

/**
 * Submits the release-level companion action, as the ?prep=1 marker does on a
 * page load, for a publication that stayed on the page.
 */
export function launchReleaseSocialPrepCompanion(document) {
  const action = document?.querySelector?.(`${COMPANION_SELECTOR}:not([data-target-platform]) ${ACTION_SELECTOR}`);
  if (!action || action.disabled) return false;
  action.click();
  return true;
}
