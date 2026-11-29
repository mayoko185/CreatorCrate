import {
  appDialogFeedback,
  clearAppDialogFormErrors,
  recaptureAppDialogCreationBaseline,
  setAppDialogBaseline,
  showAppDialogFormErrors,
} from './app-dialogs.js';
import {
  captureFormIntent,
  creationIntentsEqual,
  creationOperationRegistry,
  renderCreationRecovery,
  runCreationAction,
} from './creation-operation.js';
import { adoptBookTransferSnapshot } from './book-transfer.js';
import { adoptBookReorderSnapshot } from './dedicated-reorder.js';
import { beginNotesBooksLiveRefresh, installNotesBooksLiveRegionSnapshot } from './live-regions.js';
import { removeStatusRetry, showStatusRetry } from './status-retry.js';

// The Books shelf New Book dialog, saved through the shared async dialog binder
// as multipart so an optional cover travels with it. A created Book leaves the
// user on the shelf: the binder closes the dialog and shows its message in the
// page feedback, this module adds a View Book link to it, and the shelf and the
// Book lists beside it refresh with a GET. The create POST is never repeated:
// a failed refresh offers Retry refresh, which only refreshes again. A directly
// visited /notes/books/new renders its form native; with script its coverless
// Create is taken over by enhanceBookCreateStandalone (below).
//
// ID-07.1a: a coverless Create goes through the shared creation controller
// (creation-operation.js, type notes.book.create, scope `books`): ticket
// first, then the exact captured submission with `Idempotency-Key`, the shared
// recovery panel for an unconfirmed outcome and discovery of earlier
// unresolved submissions on load. A Create with a cover image selected keeps
// the existing unkeyed submission and its own unconfirmed-outcome handling;
// it is sent only while no earlier submission here may still complete.
export const BOOK_CREATE_DIALOG_ID = 'book-create-dialog';
export const BOOK_CREATE_SESSION_KEY = 'notes:books:create';

const SHELF_SELECTOR = '[data-notes-books-live-region]';
const TOOLBAR_TRIGGER_SELECTOR = `.page-heading [data-dialog-open="${BOOK_CREATE_DIALOG_ID}"]`;
const ORDER_TRIGGER_SELECTOR = '.page-heading [data-dialog-open="books-order-dialog"]';
const TRANSFER_TRIGGER_SELECTOR = '.page-heading [data-dialog-open="book-transfer-dialog"]';
const RETRY_KEY = 'bookCreateRetryButton';
const REFRESH_FAILURE_MESSAGE = 'Books could not refresh.';
const REFRESHING_MESSAGE = 'Refreshing Books…';
const UNCONFIRMED_MESSAGE = 'Could not confirm whether the Book was created. It may already exist, so check the Books shelf before trying again.';

// ID-07.1a: the created Book a creation answer names. A delivery carries the
// dialog's existing `book` field; a result recovered through status, Close or
// recovery carries only the shared `creation.result`, which names the same Book.
function createdBook(payload) {
  if (payload?.book && typeof payload.book === 'object') return payload.book;
  const result = payload?.creation?.result;
  return result?.state === 'available' && result.result && typeof result.result === 'object' ? result.result : null;
}

function createdBookUrl(payload) {
  const url = createdBook(payload)?.url;
  return typeof url === 'string' && /^\/notes\/books\/\d+$/.test(url) ? url : null;
}

function createdBookMessage(payload) {
  const title = createdBook(payload)?.title;
  return typeof title === 'string' && title ? `Book “${title}” created.` : 'Book created.';
}

function coverSelected(form) {
  return (form.querySelector('input[type="file"][name="cover"]')?.files?.length ?? 0) > 0;
}

// An unselected cover input contributes a fresh empty file to every FormData,
// so the creation intent never holds it: a coverless submission is its title
// (and the create form's fixed fields) alone, and stays exactly comparable.
function dropEmptyCover(formData) {
  const cover = formData.get?.('cover');
  if (cover && typeof cover === 'object' && cover.size === 0 && !cover.name) formData.delete('cover');
}

function feedbackText(document) {
  return document.querySelector('[data-dialog-feedback] [data-dialog-feedback-text]');
}

// Runs after the binder writes the success message, so the link and Dismiss sit
// inside the feedback text and go with it on the next write. The shelf keeps
// its scroll position, so the confirmation stays in view until dismissed.
export function decorateFeedback(document, url) {
  const feedback = document.querySelector('[data-dialog-feedback]');
  const text = feedbackText(document);
  if (!feedback || !text) return;
  if (url) {
    const link = document.createElement('a');
    link.href = url;
    link.textContent = 'View Book';
    link.setAttribute('data-book-create-view', '');
    text.append(' ', link);
  }
  feedback.classList.add('app-dialog-feedback--pinned');
  const dismiss = document.createElement('button');
  dismiss.type = 'button';
  dismiss.className = 'button button-small button-secondary';
  dismiss.textContent = 'Dismiss';
  dismiss.setAttribute('data-book-create-dismiss', '');
  dismiss.addEventListener('click', () => {
    feedback.classList.remove('app-dialog-feedback--pinned');
    feedback.hidden = true;
    feedback.setAttribute('hidden', '');
    text.textContent = '';
    document.querySelector(TOOLBAR_TRIGGER_SELECTOR)?.focus?.({ preventScroll: true });
  });
  text.append(' ', dismiss);
}

// A refresh note has its own span so a retry can replace it; an empty message
// removes it. Returns the Retry refresh button when one is offered.
function setRefreshNote(document, dialogState, message, onRetry = null) {
  removeStatusRetry(dialogState, RETRY_KEY);
  const text = feedbackText(document);
  let note = text?.querySelector('[data-book-create-refresh-note]');
  if (!message) {
    note?.remove();
    return null;
  }
  if (!text) return null;
  if (!note) {
    note = document.createElement('span');
    note.setAttribute('data-book-create-refresh-note', '');
    text.append(note);
  }
  note.textContent = ` ${message} `;
  if (!onRetry) return null;
  return showStatusRetry({
    state: dialogState,
    status: text,
    attribute: 'data-book-create-refresh-retry',
    key: RETRY_KEY,
    onRetry,
  });
}

// The empty-state New Book lives in the refreshed region; when it took focus
// with it, the heading's New Book takes over.
function restoreLostFocus(document) {
  const active = document.activeElement;
  if (active && active !== document.body && active.isConnected) return;
  document.querySelector(TOOLBAR_TRIGGER_SELECTOR)?.focus?.({ preventScroll: true });
}

// The heading's Change book order appears once there are two Books to order.
function syncOrderTrigger(document, parsed) {
  const replacement = parsed.querySelector(ORDER_TRIGGER_SELECTOR);
  const transfer = document.querySelector(TRANSFER_TRIGGER_SELECTOR);
  if (!transfer) return;
  const replacementTransfer = parsed.querySelector(TRANSFER_TRIGGER_SELECTOR);
  if (replacementTransfer) transfer.className = replacementTransfer.className;
  const trigger = document.querySelector(ORDER_TRIGGER_SELECTOR);
  if (replacement && !trigger) transfer.after(replacement);
  if (trigger && !replacement) {
    if (document.activeElement === trigger) transfer.focus({ preventScroll: true });
    trigger.remove();
  }
}

// The shelf as the server renders it now, read but not yet shown.
export async function fetchBooksShelf(document) {
  const windowObject = document.defaultView || globalThis;
  const authority = beginNotesBooksLiveRefresh(document);
  if (authority === null) throw new Error('Live refresh is unavailable.');
  const response = await windowObject.fetch('/notes', {
    method: 'GET',
    headers: { Accept: 'text/html' },
    credentials: 'same-origin',
    redirect: 'error',
  });
  if (!response?.ok) throw new Error('Books response failed.');
  const parsed = new windowObject.DOMParser().parseFromString(await response.text(), 'text/html');
  return { authority, parsed };
}

// Shows a fetched shelf and the Book lists beside it. False when it has no
// region or a newer refresh has already been shown.
export function installBooksShelf(document, { authority, parsed }) {
  const shelf = parsed.querySelector(SHELF_SELECTOR);
  if (!shelf || installNotesBooksLiveRegionSnapshot(document, authority, shelf) !== 'installed') return false;
  adoptBookTransferSnapshot(document, parsed);
  adoptBookReorderSnapshot(document, parsed);
  syncOrderTrigger(document, parsed);
  return true;
}

async function fetchAndInstallShelf(document, dialogState, request) {
  const snapshot = await fetchBooksShelf(document);
  // A later refresh has already taken over and reports its own outcome.
  if (dialogState.bookCreateRefresh !== request) return false;
  if (!installBooksShelf(document, snapshot)) throw new Error('Books response could not be installed.');
  return true;
}

function refreshShelf(document, dialogState, { focusRetry = false } = {}) {
  const request = {};
  dialogState.bookCreateRefresh = request;
  return fetchAndInstallShelf(document, dialogState, request).then((installed) => {
    if (!installed) return;
    setRefreshNote(document, dialogState, '');
    restoreLostFocus(document);
  }).catch(() => {
    if (dialogState.bookCreateRefresh !== request) return;
    const retry = setRefreshNote(document, dialogState, REFRESH_FAILURE_MESSAGE, ({ wasFocused }) => {
      setRefreshNote(document, dialogState, REFRESHING_MESSAGE);
      refreshShelf(document, dialogState, { focusRetry: wasFocused });
    });
    if (focusRetry) retry?.focus?.();
  });
}

function showUnconfirmed(document, dialog, dialogState) {
  const errorText = dialog.querySelector('[data-dialog-error-text]');
  if (errorText) errorText.textContent = UNCONFIRMED_MESSAGE;
  const status = dialog.querySelector('[data-dialog-status]');
  if (status) status.textContent = '';
  // Only reads: a Book that did commit is on the shelf when the dialog closes.
  const request = {};
  dialogState.bookCreateRefresh = request;
  fetchAndInstallShelf(document, dialogState, request).catch(() => {});
}

// What the application itself refused is known not to have created a Book: a
// client error, maintenance, or a coded cover failure. Anything else (an
// unhandled 500, a login page, an unreadable answer) leaves the outcome unknown.
function refusedWithoutCreating(payload, response) {
  if (payload?.status !== 'error') return false;
  const status = response?.status;
  return (status >= 400 && status < 500) || status === 503 || Boolean(payload.code);
}

export function enhanceBookCreateDialog(scope = globalThis.document) {
  const document = scope?.nodeType === 9 ? scope : scope?.ownerDocument;
  const dialog = document?.getElementById?.(BOOK_CREATE_DIALOG_ID);
  const dialogState = dialog?.__creatorCrateAppDialogState;
  const form = dialogState?.form;
  if (!form || form.getAttribute('data-dialog-async') !== 'true' || dialogState.bookCreateBound) return null;
  dialogState.bookCreateBound = true;

  // A refused create keeps the title and the selected cover file.
  dialogState.preserveValuesOnError = true;
  // Only the title is restorable: reset clears the file input by itself, and a
  // dismissal also clears a refused create's errors and status.
  setAppDialogBaseline(document, BOOK_CREATE_DIALOG_ID, { title: '' });

  const coverDisclosure = form.querySelector('[data-dialog-field="cover"]')?.closest('details');
  const previousOnClose = dialogState.onClose;
  dialogState.onClose = (...args) => {
    if (coverDisclosure) coverDisclosure.open = false;
    return previousOnClose?.(...args);
  };

  // A create in flight may already have written the Book, so the dialog stays
  // open until its outcome is known rather than resetting the draft.
  const previousBeforeClose = dialogState.beforeClose;
  dialogState.beforeClose = (context) => {
    if (dialogState.submitting) return false;
    return previousBeforeClose ? previousBeforeClose(context) : true;
  };

  // ID-07.1a: whether the latest Create was the cover upload, sent outside the
  // creation controller. Only that submission keeps the earlier unconfirmed
  // handling; a keyed Create's unresolved outcome is the recovery panel's.
  let coverSubmission = false;
  const previousPrepare = dialogState.prepareRequestData;
  dialogState.prepareRequestData = (formData) => {
    previousPrepare?.(formData);
    dropEmptyCover(formData);
  };
  recaptureAppDialogCreationBaseline(document, BOOK_CREATE_DIALOG_ID);
  dialogState.creationBypass = () => {
    coverSubmission = coverSelected(form);
    return coverSubmission;
  };

  dialogState.onUnconfirmedSubmit = () => {
    if (coverSubmission) showUnconfirmed(document, dialog, dialogState);
  };

  const previousFailure = dialogState.onFailedSubmit;
  dialogState.onFailedSubmit = (payload, response) => {
    previousFailure?.(payload, response);
    if (coverSubmission && !refusedWithoutCreating(payload, response)) {
      showUnconfirmed(document, dialog, dialogState);
      return;
    }
    // The cover's error sits in a disclosure the user may have closed, or in one
    // that hides the invalid control from the binder's focus. A title error
    // takes focus first, as the binder already gave it.
    if (payload?.errors?.cover && !payload?.errors?.title && coverDisclosure) {
      coverDisclosure.open = true;
      form.querySelector('[name="cover"]')?.focus?.({ preventScroll: true });
    }
  };

  const previousSuccess = dialogState.onSuccessfulSubmit;
  dialogState.onSuccessfulSubmit = (payload) => {
    const result = previousSuccess?.(payload);
    if (result === true) return true;
    const url = createdBookUrl(payload);
    // After the binder records the fresh defaults, shows the message and
    // closes the dialog.
    Promise.resolve().then(() => {
      removeStatusRetry(dialogState, RETRY_KEY);
      // ID-07.1a: a result recovered by status, Close or recovery carries no
      // message of its own; it is presented as the created Book it is.
      if (typeof payload?.message !== 'string' || !payload.message) appDialogFeedback(document, createdBookMessage(payload));
      decorateFeedback(document, url);
      refreshShelf(document, dialogState);
    });
    return result;
  };
  return dialogState;
}

// ── The standalone New Book form taken over by script ──────────────────────
//
// A directly visited /notes/books/new (and its cover validation render) shows the
// New Book dialog open with a native form. With script (fetch available) its
// coverless Create goes through the shared creation controller under the
// shelf dialog's session key, so either surface recovers an earlier
// submission of the other. Its presentation is the page's own: a created Book
// opens where the native submission redirects (/notes/books/:id); a refusal
// shows the field messages in place, as the native rerender does; an
// unconfirmed outcome uses the shared recovery panel. A Create with a cover
// image selected is sent natively and unkeyed, exactly as before, but only
// while no earlier submission here may still complete. Where the controller
// cannot be used (no fetch, or no session), a coverless Create sends nothing
// and keeps the draft: the server answers an unkeyed one 428.
const STANDALONE_PENDING_MESSAGE = 'Creating Book…';
const STANDALONE_REFUSED_MESSAGE = 'Book could not be created.';
const STANDALONE_COVER_REFUSED = 'An earlier submission here is not resolved yet and may still complete, so nothing new was sent. Your draft is still here; review the earlier submission first.';
const STANDALONE_UNDISPATCHED = Object.freeze({
  noTransport: 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.',
  serializeFailed: 'The submission could not be prepared. Nothing was sent; your draft is still here.',
  issueFailed: 'The submission could not be started. Nothing was sent; your draft is still here.',
  issuanceUnresolved: 'An earlier submission here is not resolved yet and may still create it, so nothing new was started. Your draft is still here; review the earlier submission first.',
});

function standaloneRecoveryPanel(document, form) {
  const existing = form.querySelector(':scope > [data-creation-recovery]');
  if (existing) return existing;
  const panel = document.createElement('div');
  panel.setAttribute('data-creation-recovery', '');
  panel.setAttribute('role', 'status');
  panel.setAttribute('aria-live', 'polite');
  panel.setAttribute('hidden', '');
  panel.className = 'creation-recovery-panel';
  const anchor = form.querySelector(':scope > [data-dialog-status]') || form.querySelector(':scope > .app-dialog-footer');
  if (anchor) form.insertBefore(panel, anchor);
  else form.append(panel);
  return panel;
}

// The standalone form without the controller: only a cover upload is sent.
function refuseStandaloneCoverless(dialog, form) {
  form.__creatorCrateBookCreateStandalone = true;
  form.addEventListener('submit', (event) => {
    if (event.submitter?.getAttribute?.('formmethod') === 'dialog') return;
    if (coverSelected(form)) return;
    event.preventDefault();
    showAppDialogFormErrors(dialog, form, {}, STANDALONE_UNDISPATCHED.noTransport);
  });
}

export function enhanceBookCreateStandalone(scope = globalThis.document) {
  const document = scope?.nodeType === 9 ? scope : scope?.ownerDocument;
  const dialog = document?.getElementById?.(BOOK_CREATE_DIALOG_ID);
  const form = dialog?.querySelector?.('form[data-creation-operation][data-creation-scope][data-dialog-async="false"]');
  if (!form || form.__creatorCrateBookCreateStandalone) return null;
  const windowObject = document.defaultView || globalThis;
  if (typeof windowObject.fetch !== 'function' || typeof windowObject.FormData !== 'function') {
    refuseStandaloneCoverless(dialog, form);
    return null;
  }
  let session;
  try {
    session = creationOperationRegistry(windowObject).session(
      form.getAttribute('data-creation-session') || BOOK_CREATE_SESSION_KEY,
      { operationType: form.getAttribute('data-creation-operation'), scope: form.getAttribute('data-creation-scope') },
    );
  } catch {
    refuseStandaloneCoverless(dialog, form);
    return null;
  }
  form.__creatorCrateBookCreateStandalone = true;
  const dialogState = dialog.__creatorCrateAppDialogState || null;
  const status = form.querySelector('[data-dialog-status]');
  const panel = standaloneRecoveryPanel(document, form);
  const setStatus = (message) => { if (status) status.textContent = message || ''; };
  const clearErrors = () => {
    clearAppDialogFormErrors(dialog, form);
    // The native validation render's own summary goes with the first retry.
    form.querySelectorAll('.app-dialog-body > .error-summary:not([data-dialog-error])').forEach((summary) => summary.remove());
  };
  const showErrors = (fields, message) => showAppDialogFormErrors(dialog, form, fields || {}, message);
  const serialize = () => captureFormIntent(form, { FormData: windowObject.FormData, prepare: dropEmptyCover });
  // The untouched form (its rendered values), so a recovered operation whose
  // original values are gone can tell newer edits from an untouched form.
  let baseline = null;
  const captureBaseline = () => {
    try { baseline = serialize(); } catch { baseline = null; }
  };
  captureBaseline();
  let retired = false;
  const resetForm = () => {
    form.reset();
    // A validation render's draft is the input's default value; the reset
    // form is the blank New Book.
    const title = form.querySelector('input[name="title"]');
    if (title) { title.defaultValue = ''; title.value = ''; }
  };

  const host = {
    serialize,
    requiresDiscovery: form.hasAttribute('data-creation-discover'),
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
      // The submitted draft is retired first, so a page restored by Back
      // offers the blank form, not the Book just created.
      resetForm();
      captureBaseline();
      retired = true;
      const url = createdBookUrl(payload);
      if (url) {
        try { windowObject.location.assign(url); } catch { /* The recovery panel still links the Book. */ }
      } else if (typeof payload?.message === 'string') {
        setStatus(payload.message);
      }
      return { refreshed: true };
    },
    formRetired: () => retired,
    refresh: () => ({ refreshed: true }),
    reviewChanges: null,
    allowCreateAnother: false,
    resetDraft: () => {
      resetForm();
      clearErrors();
      captureBaseline();
    },
    onRejected: (outcome, payload) => {
      setStatus('');
      showErrors(outcome?.fields, outcome?.message || payload?.message || STANDALONE_REFUSED_MESSAGE);
    },
    onUnresolved: () => setStatus(''),
    onUndispatched: (reason) => {
      setStatus('');
      showErrors({}, STANDALONE_UNDISPATCHED[reason] || STANDALONE_UNDISPATCHED.issueFailed);
    },
    render: (view) => renderCreationRecovery(panel, view, (id) => runCreationAction(session, id)),
  };

  let submitting = false;
  form.addEventListener('submit', (event) => {
    const submitter = event.submitter;
    if (submitter?.getAttribute?.('formmethod') === 'dialog') return;
    if (coverSelected(form)) {
      // The existing native cover upload, unkeyed and unchanged.
      let allowed = false;
      try { allowed = session.nativeFallbackAllowed() === true; } catch { allowed = false; }
      if (allowed && !submitting) return;
      event.preventDefault();
      if (!submitting) showErrors({}, STANDALONE_COVER_REFUSED);
      return;
    }
    event.preventDefault();
    if (submitting) return;
    submitting = true;
    retired = false;
    clearErrors();
    setStatus(STANDALONE_PENDING_MESSAGE);
    form.setAttribute('aria-busy', 'true');
    const controls = Array.from(form.querySelectorAll('button[type="submit"]')).filter((control) => !control.disabled);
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
    // A create in flight may already have written the Book, so the dialog
    // stays open until its outcome is known; while its operation still needs
    // the user, a close keeps the draft for the reopened dialog.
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
  }

  session.attach(host);
  // A changed draft changes what the recovery panel says (never the operation).
  const rerender = () => { if (session.current) host.render(session.view()); };
  form.addEventListener('input', rerender);
  form.addEventListener('change', rerender);
  if (host.requiresDiscovery) session.discover().catch(() => {});
  return session;
}
