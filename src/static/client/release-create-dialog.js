import {
  appDialogFeedback, clearAppDialogFormErrors, setAppDialogBaseline, showAppDialogFormErrors, vetoAppDialogReturn,
} from './app-dialogs.js';
import {
  captureFormIntent,
  creationIntentsEqual,
  creationOperationRegistry,
  renderCreationRecovery,
  runCreationAction,
} from './creation-operation.js';
import { DASHBOARD_RELEASE_CREATED_EVENT, refreshDashboard } from './dashboard.js';
import { initializeCreatorCrateDropdown } from './dropdowns.js';
import { beginReleasesDefaultsLiveRefresh, refreshReleasesLiveRegion } from './live-regions.js';
import { bindProjectAssetsReleaseSync, syncProjectAssetsReleaseHost } from './project-assets-release-sync.js';
import { PROJECT_EDIT_SAVED_EVENT } from './project-edit-dialog.js';
import { removeStatusRetry, showStatusRetry } from './status-retry.js';

// The Dashboard, Releases and Project Assets New Release dialog, saved through
// the shared async dialog binder. A created release leaves the user on the host page:
// the binder closes the dialog and shows its message in the page feedback,
// this module adds a View Release link to it, and the host refreshes its own
// release content with a GET (filters, view and scroll stay as they were).
// The create POST is never repeated: a failed refresh offers Retry refresh,
// which only refreshes again. On Project Assets the dialog creates the release
// from the assets selected when it opened and adopts only the page's release
// information (project-assets-release-sync.js), so selections, pending order
// and filters stay exactly as they were. The Releases handoff dialog keeps its
// native form, which enhanceReleaseCreateHandoff (below) takes over.
export const RELEASE_CREATE_DIALOG_ID = 'release-create-dialog';

const DASHBOARD_REFRESH_FAILURE_MESSAGE = 'The dashboard could not refresh. Reload the page to see it.';
const RELEASES_REFRESH_FAILURE_MESSAGE = 'Releases could not refresh.';
const RELEASES_UNAVAILABLE_MESSAGE = 'Releases could not refresh. Refresh the page to see it.';
const RELEASES_REFRESHING_MESSAGE = 'Refreshing Releases…';
const PROJECT_PLACEHOLDER = 'Select a project';
const RETRY_KEY = 'releaseCreateRetryButton';
const BASELINE_EXCLUDED_FIELDS = new Set([
  'description', 'plannedDate', 'plannedTime', 'noSetReleaseDate', 'retainedPlannedDate', 'retainedPlannedTime',
]);
const SELECTION_FORM_ATTRIBUTE = 'data-release-create-selection-form';
const SELECTION_SUMMARY_SELECTOR = '[data-release-create-selection-summary]';
const SELECTION_INPUT_SELECTOR = 'input[type="hidden"][name="selectedAssetIds"]';
const NO_SELECTION_MESSAGE = 'No assets selected. Close this dialog and select the assets for this release.';
const TOOLBAR_TRIGGER_SELECTOR =`.page-heading [data-dialog-open="${RELEASE_CREATE_DIALOG_ID}"]`;

// ID-06.1: the created Release a creation answer names. A delivery carries
// the dialog's existing `release` field; a result recovered through status,
// Close or recovery carries only the shared `creation.result` (the Release
// adapter's resolved result), which names the same Release.
function createdRelease(payload) {
  if (payload?.release && typeof payload.release === 'object') return payload.release;
  const result = payload?.creation?.result;
  return result?.state === 'available' && result.result && typeof result.result === 'object' ? result.result : null;
}

function createdReleaseUrl(payload) {
  const url = createdRelease(payload)?.url;
  return typeof url === 'string' && /^\/releases\/\d+$/.test(url) ? url : null;
}

function createdReleaseMessage(payload) {
  const title = createdRelease(payload)?.title;
  return typeof title === 'string' && title ? `Release “${title}” created.` : 'Release created.';
}

// ID-06.2: also a recovered selected-asset result (`creation.result`).
function createdReleaseManageAssetsUrl(payload) {
  const url = createdRelease(payload)?.manageAssetsUrl;
  return typeof url === 'string' && /^\/releases\/\d+\/assets$/.test(url) ? url : null;
}

// ID-06.2: a refused selection is said in the route's own words (which asset,
// and to update the selection on Project Assets), as before keyed creation;
// the shared refusal description of the operation names only its outcome.
function selectionRefusalMessage(payload) {
  const errors = payload?.errors;
  const selection = errors && typeof errors === 'object' ? (errors.assetIds || errors.assets) : null;
  return selection && typeof payload?.message === 'string' && payload.message ? payload.message : null;
}

function feedbackText(document) {
  return document.querySelector('[data-dialog-feedback] [data-dialog-feedback-text]');
}

// Runs after the binder writes the success message, so the link sits inside
// the feedback text and goes with it on the next write.
function appendLink(document, url, label, attribute) {
  const text = feedbackText(document);
  if (!text || !url) return;
  const link = document.createElement('a');
  link.href = url;
  link.textContent = label;
  link.setAttribute(attribute, '');
  text.append(' ', link);
}

function appendViewLink(document, url) {
  appendLink(document, url, 'View Release', 'data-release-create-view');
}

// The page keeps its scroll position, so the confirmation stays in view until
// the user dismisses it.
function pinFeedback(document) {
  const feedback = document.querySelector('[data-dialog-feedback]');
  const text = feedbackText(document);
  if (!feedback || !text) return;
  feedback.classList.add('app-dialog-feedback--pinned');
  const dismiss = document.createElement('button');
  dismiss.type = 'button';
  dismiss.className = 'button button-small button-secondary';
  dismiss.textContent = 'Dismiss';
  dismiss.setAttribute('data-release-create-dismiss', '');
  dismiss.addEventListener('click', () => {
    feedback.classList.remove('app-dialog-feedback--pinned');
    feedback.hidden = true;
    feedback.setAttribute('hidden', '');
    text.textContent = '';
    document.querySelector(`[data-dialog-open="${RELEASE_CREATE_DIALOG_ID}"]`)?.focus?.({ preventScroll: true });
  });
  text.append(' ', dismiss);
}

// The selected ids exactly as a native submission of the selection form would
// send them: every checked control it owns, in document order (a pending
// reorder included), whether or not it is currently shown. The server decides
// whether they are valid.
function selectedAssetIds(document, selectionFormId) {
  const selectionForm = document.getElementById(selectionFormId);
  const windowObject = document.defaultView || globalThis;
  if (!selectionForm || typeof windowObject.FormData !== 'function') return [];
  return new windowObject.FormData(selectionForm).getAll('selectedAssetIds').map(String);
}

function clearSelection(form) {
  form.querySelectorAll(SELECTION_INPUT_SELECTOR).forEach((input) => input.remove());
}

function loadSelection(document, form, dialog, selectionFormId) {
  showSelection(form, dialog, selectedAssetIds(document, selectionFormId));
}

function showSelection(form, dialog, ids) {
  clearSelection(form);
  ids.forEach((id) => {
    const input = document.createElement('input');
    input.type = 'hidden';
    input.name = 'selectedAssetIds';
    input.value = id;
    form.append(input);
  });
  const summary = form.querySelector(SELECTION_SUMMARY_SELECTOR);
  if (summary) {
    summary.textContent = ids.length === 0
      ? NO_SELECTION_MESSAGE
      : `Creating a release from ${ids.length} selected asset${ids.length === 1 ? '' : 's'}.`;
  }
  // Nothing to send yet; the server still refuses an empty selection.
  dialog.querySelectorAll('[data-dialog-submit]').forEach((control) => {
    control.disabled = ids.length === 0;
  });
}

// A refresh note has its own span so a retry can replace it; an empty
// message removes it. Returns the Retry refresh button when one is offered.
function setRefreshNote(document, dialogState, message, onRetry = null) {
  removeStatusRetry(dialogState, RETRY_KEY);
  const text = feedbackText(document);
  let note = text?.querySelector('[data-release-create-refresh-note]');
  if (!message) {
    note?.remove();
    return null;
  }
  if (!text) return null;
  if (!note) {
    note = document.createElement('span');
    note.setAttribute('data-release-create-refresh-note', '');
    text.append(note);
  }
  note.textContent = ` ${message} `;
  if (!onRetry) return null;
  return showStatusRetry({
    state: dialogState,
    status: text,
    attribute: 'data-release-create-refresh-retry',
    key: RETRY_KEY,
    onRetry,
  });
}

// The empty-state New Release lives in the refreshed region; when it took
// focus with it, the heading's New Release takes over.
function restoreLostFocus(document) {
  const active = document.activeElement;
  if (active && active !== document.body && active.isConnected) return;
  document.querySelector(TOOLBAR_TRIGGER_SELECTOR)?.focus?.({ preventScroll: true });
}

function refreshReleases(document, dialogState, { focusRetry = false } = {}) {
  const fail = () => {
    const retry = setRefreshNote(document, dialogState, RELEASES_REFRESH_FAILURE_MESSAGE, ({ wasFocused }) => {
      setRefreshNote(document, dialogState, RELEASES_REFRESHING_MESSAGE);
      refreshReleases(document, dialogState, { focusRetry: wasFocused });
    });
    if (focusRetry) retry?.focus?.();
  };
  const generation = beginReleasesDefaultsLiveRefresh(document);
  const result = generation === null ? 'unavailable' : refreshReleasesLiveRegion(document, null, generation, {
    // The feedback notice reports the outcome; the region stays quiet.
    failureMessage: '',
    onError: fail,
    onSuccess: () => {
      setRefreshNote(document, dialogState, '');
      restoreLostFocus(document);
    },
  });
  if (result === 'unavailable') setRefreshNote(document, dialogState, RELEASES_UNAVAILABLE_MESSAGE);
}

function refreshHost(document, dialogState, releaseId) {
  if (document.querySelector('[data-dashboard]')) {
    // The Dashboard's scheduling recovery refreshes and, on failure, offers
    // its own Retry refresh; without it, refresh once and report a dashboard
    // left stale.
    const windowObject = document.defaultView || globalThis;
    const handled = !document.dispatchEvent(new windowObject.CustomEvent(DASHBOARD_RELEASE_CREATED_EVENT, {
      cancelable: true,
      detail: { releaseId },
    }));
    if (handled) return;
    refreshDashboard(document).then((outcome) => {
      if (outcome.status !== 'refreshed' && outcome.status !== 'superseded') {
        setRefreshNote(document, dialogState, DASHBOARD_REFRESH_FAILURE_MESSAGE);
      }
    });
    return;
  }
  if (document.querySelector('[data-releases-live-region]')) refreshReleases(document, dialogState);
}

// The Project dropdown keeps its last summary when no project is checked, so
// a reset to "no project" restores the rendered placeholder itself.
function syncProjectSummary(form) {
  const dropdown = form.querySelector('[data-dialog-field="projectId"] [data-cc-dropdown]');
  if (!dropdown) return;
  initializeCreatorCrateDropdown(dropdown);
  if (dropdown.querySelector('input[name="projectId"]:checked')) return;
  const current = dropdown.querySelector('[data-cc-dropdown-summary-current]');
  if (current) current.textContent = PROJECT_PLACEHOLDER;
  const summary = dropdown.querySelector('summary');
  summary?.setAttribute('title', PROJECT_PLACEHOLDER);
  const ariaLabel = summary?.getAttribute('aria-label') || '';
  const separator = ariaLabel.indexOf(':');
  if (separator >= 0) summary.setAttribute('aria-label', `${ariaLabel.slice(0, separator + 1)} ${PROJECT_PLACEHOLDER}`);
}

// Project Assets' dialog defaults its title to the page's project title (see
// buildProjectAssetsReleaseCreateFormModel). A confirmed rename replaces that
// default in the baseline alone, which the binder applies on the next open or
// dismissal, so a draft in the form is never written to. The fixed project's
// option label follows it, as a fresh render would show it.
function adoptSavedProjectTitle(form, dialogState, detail) {
  const projectInput = form.querySelector('input[name="projectId"]');
  const title = detail?.project?.title;
  if (!projectInput || String(detail?.projectId) !== projectInput.value
    || typeof title !== 'string' || !title || !dialogState.savedValues) return;
  dialogState.savedValues = { ...dialogState.savedValues, title };
  const label = projectInput.closest('label')?.querySelector('span');
  const previous = label?.textContent;
  if (label) label.textContent = title;
  form.querySelectorAll('[data-dialog-field="projectId"] .asset-filter-multiselect-summary-width span').forEach((span) => {
    if (span.textContent === previous) span.textContent = title;
  });
  syncProjectSummary(form);
}

export function enhanceReleaseCreateDialog(scope = globalThis.document) {
  const document = scope?.nodeType === 9 ? scope : scope?.ownerDocument;
  const dialog = document?.getElementById?.(RELEASE_CREATE_DIALOG_ID);
  const dialogState = dialog?.__creatorCrateAppDialogState;
  const form = dialogState?.form;
  if (!form || form.getAttribute('data-dialog-async') !== 'true' || dialogState.releaseCreateBound) return null;
  dialogState.releaseCreateBound = true;
  const selectionFormId = form.getAttribute(SELECTION_FORM_ATTRIBUTE);
  if (selectionFormId) {
    bindProjectAssetsReleaseSync(document);
    document.addEventListener(PROJECT_EDIT_SAVED_EVENT, (event) => adoptSavedProjectTitle(form, dialogState, event.detail));
    const previousFailure = dialogState.onFailedSubmit;
    dialogState.onFailedSubmit = (payload, response) => {
      const message = selectionRefusalMessage(payload);
      if (message) {
        showAppDialogFormErrors(dialog, form, payload.errors, message);
        const status = dialog.querySelector('[data-dialog-status]');
        if (status) status.textContent = message;
      }
      return previousFailure?.(payload, response);
    };
  }

  // A refused create keeps exactly what the user entered (schedule,
  // platforms, link and project included).
  dialogState.preserveValuesOnError = true;
  // The rendered New Release defaults are the confirmed baseline, so a
  // dismissal also clears a refused create's errors and status, and each
  // success replaces it with the server's fresh defaults. The schedule and
  // Description are left out: release-schedule-defaults.js and
  // release-signatures.js reset them on the form's reset, exactly as for a
  // dismissal. A dialog rendered open with a native draft keeps its own reset
  // values instead.
  if (!form.hasAttribute('data-dialog-reset-values') && dialogState.savedValues) {
    setAppDialogBaseline(document, RELEASE_CREATE_DIALOG_ID, Object.fromEntries(
      Object.entries(dialogState.savedValues).filter(([name]) => !BASELINE_EXCLUDED_FIELDS.has(name)),
    ));
  }

  // ID-06-F2 (F1): whether the selection the form holds was re-entered from
  // the page for an operation recovered after a reload, rather than being the
  // selection this page submitted or opened with. Only a re-entered selection
  // follows the page: each retained open takes the page's current selection
  // again, so a mistaken one can be corrected on Project Assets, and Discard
  // draft removes it. The original submission stays in the operation itself.
  let selectionReentered = false;
  const previousOnOpen = dialogState.onOpen;
  dialogState.onOpen = (...args) => {
    const result = previousOnOpen?.(...args);
    syncProjectSummary(form);
    selectionReentered = false;
    if (selectionFormId) loadSelection(document, form, dialog, selectionFormId);
    return result;
  };
  // ID-06-F1 (F1): while an operation needs the user the binder keeps the
  // draft and skips onOpen. A draft this page submitted (or opened) keeps the
  // selection it holds. An operation recovered after a reload has no such
  // draft: the form holds no selection yet, so it takes the page's current
  // one exactly as a fresh open does, and Verify re-entered values sends it.
  // ID-06-F2 (F1): a re-entered selection is taken from the page again at
  // every retained open, so a correction made there is what is sent.
  const previousOnOpenRetained = dialogState.onOpenRetained;
  dialogState.onOpenRetained = (...args) => {
    const result = previousOnOpenRetained?.(...args);
    syncProjectSummary(form);
    if (selectionFormId && (selectionReentered || !form.querySelector(SELECTION_INPUT_SELECTOR))) {
      loadSelection(document, form, dialog, selectionFormId);
      selectionReentered = true;
    }
    return result;
  };
  const previousOnClose = dialogState.onClose;
  dialogState.onClose = (...args) => {
    syncProjectSummary(form);
    selectionReentered = false;
    if (selectionFormId) clearSelection(form);
    return previousOnClose?.(...args);
  };
  // ID-06-F2 (F1): Discard draft returns the form to its untouched baseline,
  // which for a recovered operation holds no selection, so the re-entered
  // one goes with the rest of the draft (the next open re-enters the page's).
  // A selection this page submitted or opened with stays, as before.
  const previousOnCreationDiscard = dialogState.onCreationDiscard;
  dialogState.onCreationDiscard = (...args) => {
    const result = previousOnCreationDiscard?.(...args);
    if (selectionFormId && selectionReentered) {
      showSelection(form, dialog, []);
      selectionReentered = false;
    }
    return result;
  };

  // A create in flight may already have written the release, so the dialog
  // stays open until its outcome is known rather than resetting the draft.
  const previousBeforeClose = dialogState.beforeClose;
  dialogState.beforeClose = (context) => {
    if (dialogState.submitting) return false;
    return previousBeforeClose ? previousBeforeClose(context) : true;
  };

  const previousSuccess = dialogState.onSuccessfulSubmit;
  dialogState.onSuccessfulSubmit = (payload) => {
    const result = previousSuccess?.(payload);
    if (result === true) return true;
    const url = createdReleaseUrl(payload);
    const releaseId = createdRelease(payload)?.id ?? null;
    // After the binder records the fresh defaults, shows the message and
    // closes the dialog.
    Promise.resolve().then(() => {
      removeStatusRetry(dialogState, RETRY_KEY);
      // ID-06.1: a result recovered by status, Close or recovery carries no
      // message of its own; it is presented as the created Release it is.
      if (typeof payload?.message !== 'string' || !payload.message) appDialogFeedback(document, createdReleaseMessage(payload));
      appendViewLink(document, url);
      if (selectionFormId) {
        appendLink(document, createdReleaseManageAssetsUrl(payload), 'Manage Release Assets', 'data-release-create-manage-assets');
        pinFeedback(document);
        syncProjectAssetsReleaseHost(document);
        return;
      }
      refreshHost(document, dialogState, releaseId);
    });
    return result;
  };
  return dialogState;
}

// ── ID-06.1 / ID-06.2: native New Release forms taken over by script ───────
//
// Project Detail's "Create release record" opens the standalone New Release
// page (/releases/new), and the selected-assets 307 preparation
// (POST /projects/:id/assets/create-release → POST /releases?new=assets)
// opens the Releases handoff dialog. Both are native forms. With script
// (fetch available) their Create goes through the shared creation controller
// (creation-operation.js): ticket first, then the exact captured submission
// with `Idempotency-Key`, the shared recovery panel for an unconfirmed
// outcome, and discovery of earlier unresolved submissions on load (so a
// reopened form never starts a second creation beside one that may still
// complete). Their presentation is the page's own: a created Release is
// opened exactly where the native submission redirects (the standalone form:
// /releases/:id; the handoff: Manage Release Assets, /releases/:id/assets); a
// refusal shows the field messages in place, as the native rerender does.
// Both operation types require a key, so where the controller cannot run (no
// fetch, or no session) Create sends nothing and keeps the draft; an unkeyed
// native submission would only be answered 428.
const STANDALONE_FORM_SELECTOR = 'form[data-release-create-standalone][data-creation-operation][data-creation-scope]';
const HANDOFF_FORM_SELECTOR = 'form[data-release-create-handoff][data-creation-operation][data-creation-scope]';
const STANDALONE_SESSION_KEY = 'releases:create';
const SELECTED_ASSETS_SESSION_PREFIX = 'releases:selected-assets:';
const STANDALONE_PENDING_MESSAGE = 'Creating release…';
const STANDALONE_REFUSED_MESSAGE = 'Release could not be created.';
const STANDALONE_UNDISPATCHED = Object.freeze({
  noTransport: 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.',
  serializeFailed: 'The submission could not be prepared. Nothing was sent; your draft is still here.',
  issueFailed: 'The submission could not be started. Nothing was sent; your draft is still here.',
  issuanceUnresolved: 'An earlier submission here is not resolved yet and may still create it, so nothing new was started. Your draft is still here; review the earlier submission first.',
});

function nativeFormRecoveryPanel(document, form) {
  const container = form.parentNode;
  const existing = container?.querySelector?.(':scope > [data-creation-recovery][data-release-create-recovery]');
  if (existing) return existing;
  const panel = document.createElement('div');
  panel.setAttribute('data-creation-recovery', '');
  panel.setAttribute('data-release-create-recovery', '');
  panel.setAttribute('role', 'status');
  panel.setAttribute('aria-live', 'polite');
  panel.setAttribute('hidden', '');
  panel.className = 'creation-recovery-panel';
  container?.insertBefore(panel, form);
  return panel;
}

// `scopeFor` (optional) names the creation scope the form's current values
// target; when it differs from the attached session's, and that session holds
// nothing that still needs the user, the submission moves to that scope's
// session. Only the scope the page was rendered for runs discovery.
// The binder's error presentation reads the summary through this scope.
function nativeFormErrorScope(summary) {
  return {
    querySelector: (selector) => (summary?.matches?.(selector) ? summary : summary?.querySelector?.(selector) ?? null),
  };
}

function refuseUnkeyedReleaseCreate(form, summary) {
  form.__creatorCrateReleaseCreateNative = true;
  const errorScope = nativeFormErrorScope(summary);
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    showAppDialogFormErrors(errorScope, form, {}, STANDALONE_UNDISPATCHED.noTransport);
  });
  return null;
}

function bindNativeReleaseCreateForm(document, form, {
  summary, status, sessionKeyFor, scopeFor = null, successUrl, dialogState = null,
}) {
  const windowObject = document.defaultView || globalThis;
  if (typeof windowObject.fetch !== 'function' || typeof windowObject.FormData !== 'function') {
    return refuseUnkeyedReleaseCreate(form, summary);
  }
  const operationType = form.getAttribute('data-creation-operation');
  const renderedScope = form.getAttribute('data-creation-scope');
  let registry;
  let session;
  const sessionOf = (scope) => registry.session(sessionKeyFor(scope), { operationType, scope });
  try {
    registry = creationOperationRegistry(windowObject);
    session = sessionOf(renderedScope);
  } catch {
    return refuseUnkeyedReleaseCreate(form, summary);
  }
  form.__creatorCrateReleaseCreateNative = true;

  const errorScope = nativeFormErrorScope(summary);
  const panel = nativeFormRecoveryPanel(document, form);
  const setStatus = (message) => { if (status) status.textContent = message || ''; };
  const clearErrors = () => clearAppDialogFormErrors(errorScope, form);
  const showErrors = (fields, message) => showAppDialogFormErrors(errorScope, form, fields || {}, message);
  const submitControls = () => [
    ...document.querySelectorAll(`button[type="submit"][form="${form.id}"]`),
    ...form.querySelectorAll('button[type="submit"]'),
  ];
  const serialize = () => captureFormIntent(form, { FormData: windowObject.FormData });
  // The untouched form (its rendered defaults), so a recovered operation whose
  // original values are gone can tell newer edits from an untouched form.
  let baseline = null;
  const captureBaseline = () => {
    try { baseline = serialize(); } catch { baseline = null; }
  };
  captureBaseline();
  let retired = false;
  const discovers = form.hasAttribute('data-creation-discover');

  const host = {
    serialize,
    get requiresDiscovery() { return discovers && session.scope === renderedScope; },
    draftDirty: () => {
      if (!baseline) return true;
      try {
        return !creationIntentsEqual(baseline, serialize());
      } catch {
        return true;
      }
    },
    csrfToken: () => form.querySelector('input[name="_csrf"]')?.value || '',
    onCreated: (payload) => {
      setStatus('');
      clearErrors();
      // The created Release opens where the native submission redirects. The
      // submitted draft is retired first, so a page restored by Back offers
      // the fresh form, not the Release just created.
      form.reset();
      captureBaseline();
      retired = true;
      const url = successUrl(payload);
      if (url) {
        try { windowObject.location.assign(url); } catch { /* The recovery panel still links the Release. */ }
      }
      return { refreshed: true };
    },
    formRetired: () => retired,
    refresh: () => ({ refreshed: true }),
    reviewChanges: null,
    allowCreateAnother: false,
    resetDraft: () => {
      form.reset();
      clearErrors();
      captureBaseline();
    },
    onRejected: (outcome, payload) => {
      setStatus('');
      showErrors(outcome?.fields, selectionRefusalMessage(payload)
        || outcome?.message || payload?.message || STANDALONE_REFUSED_MESSAGE);
    },
    onUnresolved: () => setStatus(''),
    onUndispatched: (reason) => {
      setStatus('');
      showErrors({}, STANDALONE_UNDISPATCHED[reason] || STANDALONE_UNDISPATCHED.issueFailed);
    },
    render: (view) => renderCreationRecovery(panel, view, (id) => runCreationAction(session, id)),
  };

  const sessionHoldsNothing = () => {
    try {
      return !session.busy() && !session.unresolved() && !session.retainsDraft();
    } catch {
      return false;
    }
  };
  const followScope = () => {
    if (!scopeFor) return;
    const wanted = scopeFor();
    if (!wanted || wanted === session.scope || !sessionHoldsNothing()) return;
    let next;
    try { next = sessionOf(wanted); } catch { return; }
    session.detach(host);
    session = next;
    session.attach(host);
  };

  let submitting = false;
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    if (submitting) return;
    submitting = true;
    retired = false;
    clearErrors();
    setStatus(STANDALONE_PENDING_MESSAGE);
    form.setAttribute('aria-busy', 'true');
    const controls = submitControls().filter((control) => !control.disabled);
    controls.forEach((control) => { control.disabled = true; });
    const settle = (outcome) => {
      submitting = false;
      form.removeAttribute('aria-busy');
      controls.forEach((control) => { control.disabled = false; });
      if (outcome?.kind === 'refused' || outcome?.kind === 'terminal' || outcome?.kind === 'unresolved') setStatus('');
      if (outcome?.kind === 'rejected' || outcome?.kind === 'undispatched') {
        form.querySelector('[aria-invalid="true"]')?.focus?.({ preventScroll: true });
      }
    };
    followScope();
    // session.submit() captures the intent synchronously, before any await.
    let pending;
    try {
      pending = session.submit();
    } catch {
      pending = Promise.resolve({ kind: 'undispatched', reason: 'serialization-failed' });
    }
    Promise.resolve(pending).then(settle, () => settle(null));
  });

  if (dialogState) {
    // A create in flight may already have written the release, so the
    // dialog stays open until its outcome is known; while its operation
    // still needs the user, a close keeps the whole draft (the original
    // attachment payload included) for the reopened dialog.
    const previousBeforeClose = dialogState.beforeClose;
    dialogState.beforeClose = (context) => {
      if (submitting) return false;
      return previousBeforeClose ? previousBeforeClose(context) : true;
    };
    const previousRetainsDraft = dialogState.retainsDraft;
    dialogState.retainsDraft = () => {
      try {
        if (session.retainsDraft() === true) return true;
      } catch { /* the host's own answer */ }
      return previousRetainsDraft?.() === true;
    };
    // ID-06-F1 (F2): the handoff dialog's dismissal returns to the page the
    // selection came from. While its operation is unresolved (or otherwise
    // keeps the draft), the dismissal only closes the dialog, so the retained
    // draft and recovery come back when it is reopened here; otherwise the
    // return navigation is unchanged.
    vetoAppDialogReturn(document, dialogState.dialog?.id || RELEASE_CREATE_DIALOG_ID, () => (
      session.busy() || session.unresolved() || session.retainsDraft() === true
    ));
  }

  session.attach(host);
  // A changed draft changes what the recovery panel says (never the operation).
  const rerender = () => { if (session.current) host.render(session.view()); };
  form.addEventListener('input', rerender);
  form.addEventListener('change', rerender);
  if (discovers) session.discover().catch(() => {});
  return session;
}

export function enhanceReleaseCreateStandalone(scope = globalThis.document) {
  const document = scope?.nodeType === 9 ? scope : scope?.ownerDocument;
  const form = document?.querySelector?.(STANDALONE_FORM_SELECTOR);
  if (!form || form.__creatorCrateReleaseCreateNative) return null;
  const session = bindNativeReleaseCreateForm(document, form, {
    summary: document.querySelector('[data-release-create-error-summary]'),
    status: document.querySelector('[data-release-create-status]'),
    sessionKeyFor: () => form.getAttribute('data-creation-session') || STANDALONE_SESSION_KEY,
    successUrl: createdReleaseUrl,
  });
  // ID-06.1's bound marker of the standalone form.
  if (session) form.__creatorCrateReleaseCreateStandalone = true;
  return session;
}

// ID-06.2 — the Releases handoff dialog of the selected-assets flow, under
// the project-scoped selected-asset type. Its Project stays selectable as
// before; a submission for another Project goes to that Project's scope, so
// the domain decides it exactly as the native submission's rerender did.
export function enhanceReleaseCreateHandoff(scope = globalThis.document) {
  const document = scope?.nodeType === 9 ? scope : scope?.ownerDocument;
  const dialog = document?.getElementById?.(RELEASE_CREATE_DIALOG_ID);
  const form = dialog?.querySelector?.(HANDOFF_FORM_SELECTOR);
  if (!form || form.__creatorCrateReleaseCreateNative) return null;
  const projectScope = () => {
    const checked = form.querySelector('input[name="projectId"]:checked')?.value
      ?? form.querySelector('select[name="projectId"]')?.value ?? '';
    return /^[1-9][0-9]*$/.test(checked) ? `project:${checked}` : null;
  };
  return bindNativeReleaseCreateForm(document, form, {
    summary: dialog.querySelector('[data-release-create-error-summary]'),
    status: dialog.querySelector('[data-dialog-status]'),
    sessionKeyFor: (creationScope) => `${SELECTED_ASSETS_SESSION_PREFIX}${creationScope}`,
    scopeFor: projectScope,
    successUrl: createdReleaseManageAssetsUrl,
    dialogState: dialog.__creatorCrateAppDialogState || null,
  });
}
