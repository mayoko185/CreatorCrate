import { appDialogFeedback, closeAppDialogById, enhanceAppDialogs, openAppDialogById, setAppDialogBaseline } from './app-dialogs.js';
import { enhanceAppConfirmationControls, requestAppConfirmation } from './confirm-dialog.js';
import {
  adoptBookHierarchySnapshot,
  adoptChapterPageOrder,
  applyChapterPageOrder,
  chapterPageOrderDragging,
  chapterPageOrderIds,
  renderedChapterPageOrderIds,
} from './dedicated-reorder.js';
import { bindRecordDelete, readPageDeletionStatus, refusedWithoutWriting } from './dialog-record-delete.js';
import { enhanceDropdowns, syncCreatorCrateDropdownFromNative } from './dropdowns.js';
import { beginBookDetailDefaultsLiveRefresh, supersedeBookDetailLiveRefresh } from './live-regions.js';
import { enhanceNoteConnections } from './note-connections.js';
import {
  describeNoteDialogSubmission,
  enhanceNoteDialogUnsavedChanges,
  noteDialogBodyIsDraft,
  noteDialogChangedSince,
  noteDialogIsDirty,
  noteDialogSubmissionSaved,
  readCompleteNoteDialogBaseline,
  readNoteDialogBaseline,
  resetNoteDialogBody,
  resetNoteDialogToBaseline,
  setNoteDialogBaseline,
} from './note-dialog-dirty.js';
import { enhanceNotesCodeBlocks, enhanceNotesEditor } from './notes-editor.js';
import { bindPageMove } from './page-move-dialog.js';
import { enhancePreviewMedia } from './preview.js';
import { removeStatusRetry, showStatusRetry } from './status-retry.js';

// New Chapter on Book Detail, Edit Chapter and Change order on Chapter Detail,
// New Page on both, and Edit Page on Page Detail, saved through the shared async
// dialog binder. A save leaves the user on the host page: the binder closes the
// dialog and shows its message in the page feedback, and this module updates only
// what names the Chapter or lists its Pages, or on Page Detail what shows the
// Page. Everything else on the host (a New Page draft, the other dialogs' drafts)
// is left alone. The POST is never repeated: a failed refresh offers Retry
// refresh, which only reads again. A directly visited /chapters/new, /edit or
// /notes/order URL renders its form native. WP04A-4: a directly visited
// /notes/new or /notes/:id/edit is its host page with New Page or Edit Page
// open, saved in place like any other; with script it goes where its native
// submission would (the Page) once saved.
const RETRY_KEY = 'chapterRefreshRetryButton';
const REFRESHING_MESSAGE = 'Refreshing Book contents…';
// WP02-F3 (B): nothing was sent, so nothing about the saved Page has changed.
const NATIVE_SUBMIT_REFUSED_MESSAGE = 'Could not save: this browser cannot send the change from here. Nothing was sent, and your draft is kept here.';
const NAVIGATOR_SELECTOR = '.notes-book-nav';
const NAV_CHAPTER_ATTRIBUTE = 'data-book-nav-chapter';
const BOOK_ORDER_TRIGGER_SELECTOR = '[data-book-detail-toolbar] [data-dialog-open="book-order-dialog"]';
const BOOK_EDIT_TRIGGER_SELECTOR = '[data-book-detail-toolbar] [data-dialog-open="book-edit-dialog"]';
const CHAPTER_TITLE_FIELD_SELECTOR = '#chapter-edit-title';
const CHAPTER_PAGES_SELECTOR = '.notes-chapter-pages';
const CHAPTER_ORDER_TRIGGER_SELECTOR = '.page-heading [data-dialog-open="chapter-order-dialog"]';
const CHAPTER_EDIT_TRIGGER_SELECTOR = '.page-heading [data-dialog-open="chapter-edit-dialog"]';
const BOOK_PAGE_PREVIEWS_SELECTOR = '.notes-page-previews';
const BOOK_DETAILS_SELECTOR = '.notes-detail-details';
const PREVIEW_PAGE_CHOICES_SELECTOR = '#book-preview-pages';
// Edit Page mounted on Project Detail (project-related-note-editor.js) sits in
// this host. There is no Page Detail around it, so its reads of /notes/:id
// adopt only the dialog's own saved values and Move destinations.
const PROJECT_DETAIL_NOTE_EDITOR_SELECTOR = '[data-project-related-note-editor]';
// ID-05: where Review changes mounts a created Page's Edit Page dialog on Book
// and Chapter Detail. As on Project Detail, its reads adopt only the dialog's
// own saved values and Move destinations (there is no Page Detail around it).
const CREATION_REVIEW_HOST_ATTRIBUTE = 'data-note-creation-review';
const EMBEDDED_NOTE_EDITOR_SELECTOR = `${PROJECT_DETAIL_NOTE_EDITOR_SELECTOR}, [${CREATION_REVIEW_HOST_ATTRIBUTE}]`;
const NOTE_EDIT_DIALOG_ID = 'note-edit-dialog';
// Dispatched (bubbling) on that dialog once a save or Move is acknowledged.
export const NOTE_EDIT_COMMITTED_EVENT = 'creatorcrate:note-edit-committed';
// Dispatched (bubbling) once, after a save whose answer was lost or unconfirmed,
// when the read that followed it installed the Page's saved values and they are
// exactly the draft that save sent: the server holds it, though no answer said
// so. Not a commit: detail { noteId } only, and the dialog keeps its message.
export const NOTE_EDIT_RECONCILED_EVENT = 'creatorcrate:note-edit-reconciled';
// Create Note mounted in the same host (WP6.4): dispatched (bubbling) on its
// dialog once the binder has closed it after an acknowledged HTTP 201, with
// detail { noteId, projectId, payload } taken from the response.
export const NOTE_CREATE_COMMITTED_EVENT = 'creatorcrate:note-create-committed';
const PROJECT_NOTE_CREATE_ACTION = /^\/notes\/projects\/([1-9]\d*)$/;
const PROJECT_NOTE_CREATE_TRIGGER_SELECTOR = '[data-project-related-note-create]';
const PAGE_DELETED_URL = /^\/notes\/(?:books|chapters)\/[1-9]\d*\?notice=page_deleted&undo=[0-9a-f]{64}$/;
const PAGE_PARENT_URL = /^\/notes\/(?:books|chapters)\/[1-9]\d*$/;
const PAGE_CONTENT_SELECTOR = '.notes-page-detail-content';
const PAGE_HISTORY_SELECTOR = '.notes-revision-history';
const PAGE_BOOK_COVER_SELECTOR = '.notes-page-detail-sidebar .notes-book-cover';
const NOTE_FORM_SELECTOR = '#note-form';
const ORDER_FIELD = 'orderedNoteIds';
const ORDER_SECTION_SELECTOR = '#notes-chapter-order-form [data-notes-chapter-order-page]';
const ORDER_RETRY_KEY = 'orderCheckRetryButton';
const ORDER_CHECKING_MESSAGE = 'Checking the current Page order…';
const ORDER_CHECK_FAILED_MESSAGE = 'The current Page order could not be confirmed, so it cannot be saved yet. The order shown may be out of date.';
const ORDER_CONFLICT_MESSAGE = 'The saved Page order has changed since this order was arranged, so it cannot be saved. Close this dialog to see the current order.';

// What the dialogs of one document share: every read reconciles the same host,
// so only the newest may show its result, whichever dialog started it.
const hosts = new WeakMap();

function hostFor(document) {
  if (!hosts.has(document)) hosts.set(document, { refresh: null, latestRead: null, edit: null, order: null });
  return hosts.get(document);
}

function feedbackParts(document) {
  const feedback = document.querySelector('[data-dialog-feedback]');
  return { feedback, text: feedback?.querySelector('[data-dialog-feedback-text]') };
}

function openerFor(ctrl) {
  return ctrl.document.querySelector(`[data-dialog-open="${ctrl.dialog.id}"]`) || ctrl.fallbackOpener?.() || null;
}

// Runs after the binder writes the success message, so the link and Dismiss sit
// inside the feedback text and go with it on the next write.
function decorateFeedback(ctrl, url) {
  const { document } = ctrl;
  const { feedback, text } = feedbackParts(document);
  if (!feedback || !text) return;
  if (url) {
    const link = document.createElement('a');
    link.href = url;
    link.textContent = ctrl.viewLabel;
    link.setAttribute(ctrl.viewAttribute, '');
    text.append(' ', link);
  }
  feedback.classList.add('app-dialog-feedback--pinned');
  const dismiss = document.createElement('button');
  dismiss.type = 'button';
  dismiss.className = 'button button-small button-secondary';
  dismiss.textContent = 'Dismiss';
  dismiss.setAttribute('data-chapter-feedback-dismiss', '');
  dismiss.addEventListener('click', () => {
    feedback.classList.remove('app-dialog-feedback--pinned');
    feedback.hidden = true;
    text.textContent = '';
    openerFor(ctrl)?.focus?.({ preventScroll: true });
  });
  text.append(' ', dismiss);
}

// A refresh note has its own span so a retry can replace it; an empty message
// removes it. Returns the Retry refresh button when one is offered.
function setRefreshNote(ctrl, message, onRetry = null) {
  removeStatusRetry(ctrl.host, RETRY_KEY);
  const { feedback, text } = feedbackParts(ctrl.document);
  let note = text?.querySelector('[data-chapter-refresh-note]');
  if (!message) {
    note?.remove();
    return null;
  }
  if (!text) return null;
  if (!note) {
    note = ctrl.document.createElement('span');
    note.setAttribute('data-chapter-refresh-note', '');
    text.append(note);
  }
  note.textContent = ` ${message} `;
  // A confirmation dismissed before the refresh failed still reports it.
  feedback.classList.add('app-dialog-feedback--pinned');
  feedback.hidden = false;
  if (!onRetry) return null;
  return showStatusRetry({
    state: ctrl.host,
    status: text,
    attribute: 'data-chapter-refresh-retry',
    key: RETRY_KEY,
    onRetry,
  });
}

function focusKey(navigator, active) {
  if (!active || !navigator.contains(active)) return null;
  const href = active.getAttribute('href');
  if (href) return { selector: `a[href="${href}"]` };
  const chapter = active.querySelector(`[${NAV_CHAPTER_ATTRIBUTE}]`)?.getAttribute(NAV_CHAPTER_ATTRIBUTE);
  return chapter ? { selector: `summary:has([${NAV_CHAPTER_ATTRIBUTE}="${chapter}"])` } : null;
}

// A page has its sidebar navigator and one more in the New Page dialog. Neither
// holds a control, so swapping them keeps every draft; which Chapters are open
// and where focus was carry over to the new markup.
function installNavigators(ctrl, parsed) {
  const { document } = ctrl;
  // ID-05: a mounted creation review editor's navigator is no part of the host.
  const current = [...document.querySelectorAll(NAVIGATOR_SELECTOR)]
    .filter((navigator) => !navigator.closest(`[${CREATION_REVIEW_HOST_ATTRIBUTE}]`));
  const next = [...parsed.querySelectorAll(NAVIGATOR_SELECTOR)];
  if (current.length === 0 || current.length !== next.length) throw new Error('Book contents could not be matched.');
  current.forEach((navigator, index) => {
    const replacement = next[index];
    navigator.querySelectorAll(`[${NAV_CHAPTER_ATTRIBUTE}]`).forEach((item) => {
      const chapter = item.getAttribute(NAV_CHAPTER_ATTRIBUTE);
      const details = replacement.querySelector(`[${NAV_CHAPTER_ATTRIBUTE}="${chapter}"]`)?.closest('details');
      const previous = item.closest('details');
      // A Page moved into this Chapter opens it, as the server rendered it.
      const pageArrived = details?.querySelector('[aria-current="page"]') && !previous?.querySelector('[aria-current="page"]');
      if (details && !pageArrived) details.open = previous?.open === true;
    });
    const focus = focusKey(navigator, document.activeElement);
    navigator.replaceWith(replacement);
    if (focus) {
      (replacement.querySelector(focus.selector) || openerFor(ctrl))?.focus?.({ preventScroll: true });
    }
  });
}

// Reordering appears once a Book has enough contents; the trigger is outside
// what a refresh replaces.
function syncBookOrderTrigger(document, parsed) {
  const replacement = parsed.querySelector(BOOK_ORDER_TRIGGER_SELECTOR);
  if (!replacement || document.querySelector(BOOK_ORDER_TRIGGER_SELECTOR)) return;
  document.querySelector(BOOK_EDIT_TRIGGER_SELECTOR)?.after(replacement);
}

function installBookDetail(ctrl, parsed) {
  installNavigators(ctrl, parsed);
  adoptBookHierarchySnapshot(ctrl.document, parsed);
  syncBookOrderTrigger(ctrl.document, parsed);
}

function replaceKeepingFocus(ctrl, current, replacement) {
  const focus = focusKey(current, ctrl.document.activeElement);
  current.replaceWith(replacement);
  if (focus) (replacement.querySelector(focus.selector) || openerFor(ctrl))?.focus?.({ preventScroll: true });
}

// A random sample is drawn anew on every read, so it is adopted only when
// nothing on screen would vanish. Otherwise the user keeps what they are
// reading, and the Page is reachable through the navigator and View Page.
function syncPagePreviews(ctrl, parsed) {
  const current = ctrl.document.querySelector(BOOK_PAGE_PREVIEWS_SELECTOR);
  const replacement = parsed.querySelector(BOOK_PAGE_PREVIEWS_SELECTOR);
  if (!current || !replacement) return;
  const shownPages = (section) => Array.from(section.querySelectorAll('a[href]'), (link) => link.getAttribute('href'));
  const nextPages = new Set(shownPages(replacement));
  if (!shownPages(current).every((href) => nextPages.has(href))) return;
  replaceKeepingFocus(ctrl, current, replacement);
  enhancePreviewMedia(replacement);
  enhanceNotesCodeBlocks(replacement);
}

// Book defaults lists every Page as a preview choice; its selection stays.
function syncPreviewPageChoices(document, parsed) {
  const native = document.querySelector(PREVIEW_PAGE_CHOICES_SELECTOR);
  const next = parsed.querySelector(PREVIEW_PAGE_CHOICES_SELECTOR);
  if (!native || !next) return;
  const choices = (select) => Array.from(select.options, (option) => [option.value, option.textContent]);
  if (JSON.stringify(choices(native)) === JSON.stringify(choices(next))) return;
  const selected = new Set(Array.from(native.selectedOptions, (option) => option.value));
  const known = new Set(Array.from(native.options, (option) => option.value));
  // A Page new to this list (one restored by Undo) comes with its saved selection.
  next.querySelectorAll('option').forEach((option) => {
    if (option.selected && !known.has(option.value)) selected.add(option.value);
  });
  const options = Array.from(next.options);
  native.replaceChildren(...options);
  options.forEach((option) => { option.selected = selected.has(option.value); });
  syncCreatorCrateDropdownFromNative(native);
  const empty = native.closest('[data-dialog-field]')
    ?.querySelector('.asset-filter-multiselect-empty:not([data-cc-dropdown-no-results])');
  if (empty) empty.hidden = options.length > 0;
}

function installBookDetailPages(ctrl, parsed) {
  installBookDetail(ctrl, parsed);
  syncPagePreviews(ctrl, parsed);
  syncPreviewPageChoices(ctrl.document, parsed);
  const details = ctrl.document.querySelector(BOOK_DETAILS_SELECTOR);
  const nextDetails = parsed.querySelector(BOOK_DETAILS_SELECTOR);
  if (details && nextDetails) details.replaceWith(nextDetails);
}

function showChapterTitle(document, title) {
  const heading = `Notes — ${title}`;
  document.title = `CreatorCrate — ${heading}`;
  document.querySelectorAll('h1.app-section-title, .mobile-nav-section').forEach((element) => {
    element.textContent = heading;
  });
  document.querySelectorAll('.notes-book-nav-item--current .notes-book-nav-chapter-title').forEach((element) => {
    element.textContent = title;
  });
  document.querySelectorAll('[aria-label^="Pages in "]').forEach((element) => {
    element.setAttribute('aria-label', `Pages in ${title}`);
  });
}

// The title as last read from the server: shown now, or once the open dialog
// holding a draft has closed.
function adoptChapterTitle(ctrl, title) {
  if (ctrl.dialog.open || ctrl.dialogState.submitting) {
    ctrl.pendingTitle = title;
    return;
  }
  ctrl.pendingTitle = null;
  setAppDialogBaseline(ctrl.document, ctrl.dialog.id, { title });
  showChapterTitle(ctrl.document, title);
}

function savedPageOrder(ctrl) {
  return String(ctrl.dialogState.savedValues?.[ORDER_FIELD] || '').split(',').filter(Boolean);
}

function publishPageOrder(ctrl, parsed) {
  ctrl.pendingOrder = null;
  const value = adoptChapterPageOrder(ctrl.dialogState.form, parsed);
  if (value !== null) ctrl.dialogState.savedValues = { [ORDER_FIELD]: value };
}

// What the rendered order is worth to Save: 'unverified' while closed, 'checking'
// during the opening read, 'rechecking' during Check again, 'failed' after a read
// that did not answer, 'conflict' when a draft was overtaken, and 'verified'. Save
// takes the binder's submit lock from this, so every way of submitting is refused,
// and a failed read also freezes the order that could not be confirmed.
function syncOrderCheck(ctrl) {
  const { document, dialog, dialogState } = ctrl;
  const verified = ctrl.orderCheck === 'verified';
  dialog.querySelectorAll('[data-dialog-submit]').forEach((save) => {
    if (!verified && dialog.open && document.activeElement === save) {
      dialog.querySelector('[data-dialog-close]')?.focus?.({ preventScroll: true });
    }
    save.disabled = !verified || dialogState.submitting;
  });
  dialog.querySelector('[data-notes-chapter-order-page]')
    ?.toggleAttribute('inert', ctrl.orderCheck === 'failed' || ctrl.orderCheck === 'rechecking');
}

function setOrderCheck(ctrl, check) {
  ctrl.orderCheck = check;
  syncOrderCheck(ctrl);
}

function setOrderStatus(ctrl, message) {
  const status = ctrl.dialog.querySelector('[data-dialog-status]');
  if (status) status.textContent = message;
}

function setOrderError(ctrl, message) {
  const error = ctrl.dialog.querySelector('[data-dialog-error]');
  if (error) error.hidden = !message;
  const errorText = ctrl.dialog.querySelector('[data-dialog-error-text]');
  if (errorText) errorText.textContent = message;
}

// Only the check's own messages go: an answer to a read leaves a refused Save's
// explanation standing.
function settleOrderCheck(ctrl, conflict) {
  const checkOpen = ctrl.orderCheck !== 'verified' && ctrl.orderCheck !== 'conflict';
  if (checkOpen) {
    removeStatusRetry(ctrl, ORDER_RETRY_KEY);
    setOrderStatus(ctrl, '');
    setOrderError(ctrl, '');
  }
  if (conflict) {
    const standing = ctrl.dialog.querySelector('[data-dialog-error-text]')?.textContent || '';
    if (!standing.includes(ORDER_CONFLICT_MESSAGE)) setOrderError(ctrl, `${standing} ${ORDER_CONFLICT_MESSAGE}`.trim());
  }
  setOrderCheck(ctrl, conflict ? 'conflict' : 'verified');
}

// A draft in the open dialog stays until the user has decided about it: the
// read waits behind it and takes over when the dialog closes. Only a sequence
// comparison can tell a draft was overtaken: the server refuses a change of
// membership, but would accept this draft over an order the user never saw.
function installPageOrder(ctrl, parsed) {
  const { form, submitting } = ctrl.dialogState;
  const saved = savedPageOrder(ctrl).join();
  const draft = chapterPageOrderIds(form).join();
  const draftInUse = submitting || chapterPageOrderDragging(form) || (ctrl.dialog.open && draft !== saved);
  const rendered = renderedChapterPageOrderIds(form, parsed);
  const overtaken = draftInUse && rendered.join() !== saved && rendered.join() !== draft
    && [...rendered].sort().join() === chapterPageOrderIds(form).sort().join();
  if (draftInUse) ctrl.pendingOrder = parsed;
  else publishPageOrder(ctrl, parsed);
  // Opening supersedes every older read, so one answering now began after it.
  if (ctrl.dialog.open) settleOrderCheck(ctrl, overtaken);
  else syncOrderCheck(ctrl);
}

function installPageList(ctrl, parsed) {
  const current = ctrl.document.querySelector(CHAPTER_PAGES_SELECTOR);
  const replacement = parsed.querySelector(CHAPTER_PAGES_SELECTOR);
  if (current.isEqualNode(replacement)) return;
  replaceKeepingFocus(ctrl, current, replacement);
}

// The server decides when Change order is offered, and the Edit trigger's
// tooltip side follows it; both sit outside what a refresh replaces.
function syncChapterOrderTrigger(document, parsed) {
  const edit = document.querySelector(CHAPTER_EDIT_TRIGGER_SELECTOR);
  const nextEdit = parsed.querySelector(CHAPTER_EDIT_TRIGGER_SELECTOR);
  if (!edit || !nextEdit) return;
  edit.className = nextEdit.className;
  const trigger = document.querySelector(CHAPTER_ORDER_TRIGGER_SELECTOR);
  const replacement = parsed.querySelector(CHAPTER_ORDER_TRIGGER_SELECTOR);
  if (replacement && !trigger) edit.after(replacement);
  if (trigger && !replacement) {
    if (document.activeElement === trigger) edit.focus({ preventScroll: true });
    trigger.remove();
  }
}

function installChapterDetail(ctrl, parsed) {
  const title = parsed.querySelector(CHAPTER_TITLE_FIELD_SELECTOR)?.value;
  if (typeof title !== 'string' || !title) throw new Error('Chapter response did not include its title.');
  if (!parsed.querySelector(CHAPTER_PAGES_SELECTOR) || !ctrl.document.querySelector(CHAPTER_PAGES_SELECTOR)) {
    throw new Error('Chapter response did not include its Pages.');
  }
  if (ctrl.host.order && !parsed.querySelector(ORDER_SECTION_SELECTOR)) {
    throw new Error('Chapter response did not include its Page order.');
  }
  installNavigators(ctrl, parsed);
  installPageList(ctrl, parsed);
  syncChapterOrderTrigger(ctrl.document, parsed);
  if (ctrl.host.edit) adoptChapterTitle(ctrl.host.edit, title);
  if (ctrl.host.order) installPageOrder(ctrl.host.order, parsed);
}

function showPageTitle(document, title) {
  const heading = `Notes — Page — ${title}`;
  document.title = `CreatorCrate — ${heading}`;
  document.querySelectorAll('h1.app-section-title, .mobile-nav-section').forEach((element) => {
    element.textContent = heading;
  });
  document.querySelectorAll('#notes-detail-content-heading, .notes-book-nav-page-link[aria-current="page"]')
    .forEach((element) => { element.textContent = title; });
}

// The saved values follow every read. A draft stays as typed and is compared with
// them, so one the server already holds no longer counts as unsaved; a form with
// no draft shows them.
//
// WP02-F1 (F1): with a source-preserving editor the body is judged on its own. A
// body that is no draft (the saved one, untouched or edited back) shows the newly
// read one even where the title or connections are a draft, so an old body is
// never left behind looking like an edit, for a later save to send over a newer
// one. A body changed since the last saved values stays as typed.
//
// WP02-F2 (A): a request whose outcome this read settles (ctrl.awaitingRead,
// showUnconfirmed) also judges by the draft it captured. A field changed since
// that request was built (an Undo back to the old saved values included) is a
// newer draft, kept whatever it equals; a body unchanged since then follows the
// rules above. Title and connections, and the body, are judged apart. The read
// also fulfils an outstanding exact write it holds exactly (notes-editor.js).
function adoptPageBaseline(ctrl, baseline) {
  const { form, submitting } = ctrl.dialogState;
  const previous = readNoteDialogBaseline(form);
  const since = noteDialogChangedSince(form, ctrl.awaitingRead);
  ctrl.awaitingRead = null;
  const draftHeld = submitting || since.body || since.fields || noteDialogIsDirty(form, previous);
  const bodyHeld = submitting || since.body || noteDialogBodyIsDraft(form, previous);
  form.__creatorCrateNotesEditor?.fulfilExactWrite?.(baseline.content);
  // WP02-F3 (A): this read began once every earlier write's outcome was
  // settled on the server (a newer read supersedes an older one before it can
  // install), so the source it holds is what those writes left: the draft is
  // judged against it alone from here.
  form.__creatorCrateNotesEditor?.settleUnresolvedWrites?.();
  setNoteDialogBaseline(form, baseline);
  ctrl.dialogState.savedValues = baseline;
  if (!draftHeld && noteDialogIsDirty(form, baseline)) resetNoteDialogToBaseline(form);
  else if (!bodyHeld && noteDialogBodyIsDraft(form, baseline)) resetNoteDialogBody(form, baseline);
}

function installPageHistory(ctrl, parsed) {
  const current = ctrl.document.querySelector(PAGE_HISTORY_SELECTOR);
  const replacement = parsed.querySelector(PAGE_HISTORY_SELECTOR);
  if (!current || !replacement) return;
  const summary = current.querySelector('summary');
  const summaryFocused = Boolean(summary) && ctrl.document.activeElement === summary;
  const disclosure = replacement.querySelector('details');
  if (disclosure) disclosure.open = current.querySelector('details')?.open === true;
  replaceKeepingFocus(ctrl, current, replacement);
  if (summaryFocused) replacement.querySelector('summary')?.focus?.({ preventScroll: true });
}

// The cover names the Book, so it follows a move; otherwise an image already on
// screen is left alone rather than loaded again.
function installPageBookCover(ctrl, parsed) {
  const current = ctrl.document.querySelector(PAGE_BOOK_COVER_SELECTOR);
  const replacement = parsed.querySelector(PAGE_BOOK_COVER_SELECTOR);
  if (!current || !replacement) return;
  const bookUrl = (cover) => cover.querySelector('a[href]')?.getAttribute('href');
  if (bookUrl(current) === bookUrl(replacement)) return;
  current.replaceWith(replacement);
  enhancePreviewMedia(replacement.parentElement);
}

function installPageDetail(ctrl, parsed) {
  const nextForm = parsed.querySelector(NOTE_FORM_SELECTOR);
  const sameForm = nextForm?.getAttribute('action') === ctrl.dialogState.form.getAttribute('action');
  const baseline = sameForm ? readNoteDialogBaseline(nextForm) : null;
  const content = ctrl.document.querySelector(PAGE_CONTENT_SELECTOR);
  const nextContent = parsed.querySelector(PAGE_CONTENT_SELECTOR);
  if (!baseline || !content || !nextContent) throw new Error('Page response did not include this Page.');
  installNavigators(ctrl, parsed);
  replaceKeepingFocus(ctrl, content, nextContent);
  enhancePreviewMedia(nextContent);
  enhanceNotesCodeBlocks(nextContent);
  const details = ctrl.document.querySelector(BOOK_DETAILS_SELECTOR);
  const nextDetails = parsed.querySelector(BOOK_DETAILS_SELECTOR);
  if (details && nextDetails) details.replaceWith(nextDetails);
  installPageHistory(ctrl, parsed);
  installPageBookCover(ctrl, parsed);
  showPageTitle(ctrl.document, baseline.title);
  adoptPageBaseline(ctrl, baseline);
  ctrl.move?.adoptTargets(parsed);
}

// Where the dialog was bound, fixed for its lifetime: a Project Detail dialog
// replaced by another Page's is detached, and its late reads must still adopt
// only its own state, never fall through to the Page Detail installer.
function onProjectDetail(ctrl) {
  ctrl.projectDetail ??= Boolean(ctrl.dialog.closest?.(EMBEDDED_NOTE_EDITOR_SELECTOR));
  return ctrl.projectDetail;
}

// The same read as on Page Detail, installing only what the dialog itself holds.
// Its saved values must be whole: an incomplete read is a failed one, so it is
// neither adopted nor able to confirm an unconfirmed save (reconcilePageSave).
function installPageEditorState(ctrl, parsed) {
  const nextForm = parsed.querySelector(NOTE_FORM_SELECTOR);
  const sameForm = nextForm?.getAttribute('action') === ctrl.dialogState.form.getAttribute('action');
  const baseline = sameForm ? readCompleteNoteDialogBaseline(nextForm) : null;
  if (!baseline) throw new Error('Page response did not include this Page.');
  adoptPageBaseline(ctrl, baseline);
  ctrl.move?.adoptTargets(parsed);
}

// Tells the Project Detail host what the server acknowledged. Nothing here
// changes that page: whoever listens reads it again.
function announcePageCommitted(ctrl, kind, payload) {
  if (!onProjectDetail(ctrl)) return;
  const windowObject = ctrl.document.defaultView || globalThis;
  ctrl.dialog.dispatchEvent(new windowObject.CustomEvent(NOTE_EDIT_COMMITTED_EVENT, {
    bubbles: true,
    detail: { kind, noteId: ctrl.hostUrl.split('/').pop(), payload },
  }));
}

// A dialog replaced since (by another Page's) is detached, so it is announced
// from the host it was mounted in, which is still Project Detail's.
function announcePageReconciled(ctrl) {
  if (!onProjectDetail(ctrl)) return;
  const target = ctrl.dialog.isConnected
    ? ctrl.dialog
    : ctrl.document.querySelector(PROJECT_DETAIL_NOTE_EDITOR_SELECTOR);
  if (!target) return;
  const windowObject = ctrl.document.defaultView || globalThis;
  target.dispatchEvent(new windowObject.CustomEvent(NOTE_EDIT_RECONCILED_EVENT, {
    bubbles: true,
    detail: { noteId: ctrl.hostUrl.split('/').pop() },
  }));
}

// The unconfirmed save as its own request sent it (WP02-F1: the record its entry
// list was built with, describeNoteDialogSubmission), not the form as it is now.
// Answers what to run once the read after it has installed: an announcement when
// the saved values read are what that request sent (a body it sent matched
// exactly; a body it left out not compared), and nothing else. A request never
// sent (its entries could not be built) has no record, and confirms nothing.
function reconcilePageSave(ctrl, submission) {
  if (!onProjectDetail(ctrl) || !submission) return null;
  return () => {
    if (noteDialogSubmissionSaved(submission, readNoteDialogBaseline(ctrl.dialogState.form))) announcePageReconciled(ctrl);
  };
}

function canonicalId(value) {
  if (typeof value === 'number') return Number.isSafeInteger(value) && value > 0 ? String(value) : null;
  return typeof value === 'string' && /^[1-9]\d*$/.test(value) ? value : null;
}

// The Page and Project a Create Note acknowledgement names (WP6.2's 201), or
// null unless it is that answer whole: a canonical Page id with its own URL, and
// the Project this form creates for. Anything less confirms nothing.
function createdNoteIdentity(ctrl, payload, response) {
  if (response?.status !== 201 || payload?.status !== 'success') return null;
  const noteId = canonicalId(payload.page?.id);
  const projectId = canonicalId(payload.project?.id);
  const formProjectId = ctrl.dialogState.form.getAttribute('action').match(PROJECT_NOTE_CREATE_ACTION)?.[1];
  if (!noteId || !projectId || projectId !== formProjectId
    || payload.page.url !== `/notes/${noteId}`
    || payload.project.url !== `/projects/${projectId}`) return null;
  return { noteId, projectId };
}

// A creation whose outcome is unknown keeps its dialog, draft and message, with
// Save locked so nothing is sent twice. WP6-F4: it may be closed for a while
// (retainsDraft, bindDialog) without its draft, message or lock being reset,
// and the next Create new note reopens this same dialog; replacing it would
// drop the draft, so project-related-note-editor.js holds it, open or closed.
// Nothing here can confirm the outcome; a reload of the page shows whether the
// Note exists.
function holdUnresolvedOutcome(ctrl) {
  ctrl.dialogState.unresolvedOutcome = true;
  const error = ctrl.dialog.querySelector('[data-dialog-error]');
  if (error) error.hidden = false;
  ctrl.dialog.querySelectorAll('[data-dialog-submit]').forEach((control) => { control.disabled = true; });
}

// Tells Project Detail which Page the server created: the identity its
// acknowledgement was confirmed with.
function announcePageCreated(ctrl) {
  const { created } = ctrl;
  if (!created) return;
  const { noteId, projectId, payload } = created;
  const windowObject = ctrl.document.defaultView || globalThis;
  ctrl.dialog.dispatchEvent(new windowObject.CustomEvent(NOTE_CREATE_COMMITTED_EVENT, {
    bubbles: true,
    detail: { noteId, projectId, payload },
  }));
}

function createdNoteMessage(payload) {
  const title = createdPageOf(payload)?.title;
  return typeof title === 'string' && title ? `Note “${title}” created.` : 'Note created.';
}

// ID-05: the created Page a creation answer names. A delivery carries the
// dialogs' existing `page` field; a result recovered through status, Close or
// recovery carries only the shared `creation.result` (the Notes adapter's
// resolved result), which names the same Page. Null unless canonical.
function createdPageOf(payload) {
  const page = payload?.page;
  const resolved = payload?.creation?.result?.state === 'available' ? payload.creation.result.result : null;
  const source = page && canonicalId(page.id) ? page : resolved;
  const id = canonicalId(source?.id);
  if (!id || source.url !== `/notes/${id}`) return null;
  const ids = (list) => (Array.isArray(list) ? list.map(canonicalId).filter(Boolean) : null);
  return {
    id,
    title: typeof source.title === 'string' ? source.title : '',
    url: source.url,
    bookId: canonicalId(source.bookId),
    chapterId: canonicalId(source.chapterId),
    projectIds: ids(source.projectIds),
    assetIds: ids(source.assetIds),
  };
}

function orderLinkedItems(list, ids) {
  if (!list) return;
  const items = new Map(Array.from(list.children).map((item) => [
    item.querySelector('a[href]')?.getAttribute('href').split('/').pop(),
    item,
  ]));
  if (items.size !== ids.length || ids.some((id) => !items.has(id))) return;
  ids.forEach((id) => list.append(items.get(id)));
}

// The acknowledged order shows at once, even if the refresh after it fails.
function showSavedPageOrder(ctrl, payload) {
  ctrl.pendingOrder = null;
  if (!Array.isArray(payload?.orderedNoteIds)) return;
  const ids = payload.orderedNoteIds.map(String);
  applyChapterPageOrder(ctrl.dialogState.form, ids);
  orderLinkedItems(ctrl.document.querySelector(`${CHAPTER_PAGES_SELECTOR} .notes-page-nav-list`), ids);
  ctrl.document.querySelectorAll('.notes-book-nav-item--current .notes-book-nav-pages')
    .forEach((list) => orderLinkedItems(list, ids));
}

// Dismissal returns to the saved order, or to a newer one read in the meantime.
function discardPageOrderDraft(ctrl) {
  const { document, dialog, dialogState } = ctrl;
  if (ctrl.pendingOrder) publishPageOrder(ctrl, ctrl.pendingOrder);
  else applyChapterPageOrder(dialogState.form, savedPageOrder(ctrl));
  setAppDialogBaseline(document, dialog.id, dialogState.savedValues);
  removeStatusRetry(ctrl, ORDER_RETRY_KEY);
  setOrderCheck(ctrl, 'unverified');
}

// Only the newest refresh shows its result, so an older answer cannot overwrite
// what a later save has already shown. A Book save refreshing Book Detail meanwhile
// (its defaults, say) may be missing from this answer, so it reads again.
async function fetchAndInstallHost(ctrl, request) {
  const windowObject = ctrl.document.defaultView || globalThis;
  const detailGeneration = beginBookDetailDefaultsLiveRefresh(ctrl.document);
  const response = await windowObject.fetch(ctrl.hostUrl, {
    method: 'GET',
    headers: { Accept: 'text/html' },
    credentials: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
  });
  if (!response?.ok) throw new Error('Host response failed.');
  const parsed = new windowObject.DOMParser().parseFromString(await response.text(), 'text/html');
  if (ctrl.host.refresh !== request) return false;
  if (beginBookDetailDefaultsLiveRefresh(ctrl.document) !== detailGeneration) return fetchAndInstallHost(ctrl, request);
  ctrl.installHost(ctrl, parsed);
  return true;
}

// Every read of the host starts here, so the newest one can be waited for.
function startHostRead(ctrl, settle) {
  const request = {};
  ctrl.host.refresh = request;
  const settled = settle(fetchAndInstallHost(ctrl, request), request);
  ctrl.host.latestRead = settled;
  return settled;
}

async function hostReadsSettled(host) {
  let awaited;
  while (awaited !== host.latestRead) {
    awaited = host.latestRead;
    await awaited;
  }
}

// A read a write depends on. A newer read taking its turn does not discharge it: that
// one may fail unreported or install less, so this one reads again once the newest
// has settled. Answers true once installed and false if it failed.
async function readHostAfterWrite(ctrl) {
  for (;;) {
    const outcome = await startHostRead(ctrl, (read, request) => read
      .then((installed) => (installed ? true : undefined))
      .catch(() => (ctrl.host.refresh === request ? false : undefined)));
    if (outcome !== undefined) return outcome;
    await hostReadsSettled(ctrl.host);
  }
}

async function refreshHost(ctrl, {
  focusRetry = false, refocus = false, failureMessage = ctrl.refreshFailureMessage, retried = false,
} = {}) {
  if (await readHostAfterWrite(ctrl)) {
    setRefreshNote(ctrl, '');
    if (refocus) openerFor(ctrl)?.focus?.({ preventScroll: true });
    // ID-05: a Retry refresh that succeeded settles a confirmed creation whose
    // own refresh had failed (only reads were repeated).
    if (retried) ctrl.onHostRefreshed?.();
    return true;
  }
  const retry = setRefreshNote(ctrl, failureMessage, ({ wasFocused }) => {
    setRefreshNote(ctrl, REFRESHING_MESSAGE);
    refreshHost(ctrl, {
      focusRetry: wasFocused, refocus: wasFocused, failureMessage, retried: true,
    });
  });
  if (focusRetry) retry?.focus?.();
  return false;
}

// Brings a Book or Chapter up to date after Undo restored a Page into it, with no
// dialog of its own: the same reads, the same turns. Answers as readHostAfterWrite
// does and reports nothing itself, since the Undo alert says what happened.
export async function refreshPageDeletionParent(document, parentUrl) {
  const ctrl = {
    document,
    host: hostFor(document),
    hostUrl: parentUrl,
    dialog: { id: 'note-create-dialog' },
    installHost: /^\/notes\/chapters\//.test(parentUrl) ? installChapterDetail : installBookDetailPages,
  };
  supersedeBookDetailLiveRefresh(document);
  const installed = await readHostAfterWrite(ctrl);
  if (installed) setRefreshNote(ctrl, '');
  return installed;
}

// A read nobody is waiting on: it reports nothing if it fails. onInstalled runs
// once, only if this read installed (a superseded or failed one never does).
function readHostQuietly(ctrl, onInstalled = null) {
  startHostRead(ctrl, (read) => read.then((installed) => {
    if (!installed) return;
    setRefreshNote(ctrl, '');
    onInstalled?.();
  }).catch(() => {}));
}

function showOrderCheckFailed(ctrl, focusRetry) {
  const { document, dialog } = ctrl;
  const active = document.activeElement;
  const focusLost = focusRetry || dialog.querySelector('[data-notes-chapter-order-page]')?.contains(active);
  setOrderStatus(ctrl, '');
  setOrderError(ctrl, ORDER_CHECK_FAILED_MESSAGE);
  setOrderCheck(ctrl, 'failed');
  const retry = showStatusRetry({
    state: ctrl,
    status: dialog.querySelector('[data-dialog-error]'),
    attribute: 'data-chapter-order-recheck',
    key: ORDER_RETRY_KEY,
    label: 'Check again',
    onRetry: ({ wasFocused }) => {
      // The button is gone with its click, so Close holds focus for the read.
      if (wasFocused) dialog.querySelector('[data-dialog-close]')?.focus?.({ preventScroll: true });
      setOrderError(ctrl, '');
      setOrderStatus(ctrl, ORDER_CHECKING_MESSAGE);
      setOrderCheck(ctrl, 'rechecking');
      checkPageOrder(ctrl, wasFocused);
    },
  });
  if (focusLost) retry?.focus?.();
}

// The read an open dialog's Save depends on. It writes nothing, and it reports
// only while it is the newest read and its dialog is still open.
function checkPageOrder(ctrl, focusRetry = false) {
  startHostRead(ctrl, (read, request) => read.then((installed) => {
    if (installed) setRefreshNote(ctrl, '');
  }).catch(() => {
    if (ctrl.host.refresh === request && ctrl.dialog.open) showOrderCheckFailed(ctrl, focusRetry);
  }));
}

function beginOrderCheck(ctrl) {
  setOrderStatus(ctrl, ORDER_CHECKING_MESSAGE);
  setOrderCheck(ctrl, 'checking');
  checkPageOrder(ctrl);
}

// Only reads: whatever the write did is already settled on the server, and the
// draft stays in the dialog for the user to decide.
// The record of the request just answered, taken so that no later outcome can
// read it: each request's outcome reads only its own (WP02-F1).
function takeSubmission(ctrl) {
  const { submission } = ctrl;
  ctrl.submission = null;
  return submission ?? null;
}

function showUnconfirmed(ctrl, submission = takeSubmission(ctrl)) {
  const errorText = ctrl.dialog.querySelector('[data-dialog-error-text]');
  if (errorText) errorText.textContent = ctrl.unconfirmedMessage;
  const status = ctrl.dialog.querySelector('[data-dialog-status]');
  if (status) status.textContent = '';
  if (ctrl.holdsUnresolved) holdUnresolvedOutcome(ctrl);
  // WP02-F2 (B): a body this request sent exactly stays owed until something
  // shows it saved exactly (notes-editor.js holdExactWrite).
  // WP02-F3 (A): and, whatever the body becomes meanwhile, the server may hold
  // that body rather than the saved values the form last read, until a read
  // installs them or a save is confirmed (adoptPageBaseline, onSuccessfulSubmit).
  if (submission?.contentIncluded === true) {
    const editor = ctrl.dialogState.form?.__creatorCrateNotesEditor;
    editor?.holdExactWrite?.(submission.content);
    editor?.holdUnresolvedWrite?.(submission.content);
  }
  // A dialog with no host of its own to read (Project Detail's Create Note)
  // keeps the draft and the message, and reads nothing.
  if (!ctrl.installHost) return;
  // WP02-F2 (A): the read below settles this request, so it judges the form
  // by the draft this request captured (adoptPageBaseline).
  ctrl.awaitingRead = submission;
  supersedeBookDetailLiveRefresh(ctrl.document);
  readHostQuietly(ctrl, ctrl.reconciles?.(ctrl, submission));
}

// A Chapter that is gone has no detail page left, so it returns to its Book. The
// section names the Book for an outcome only a read could confirm.
function bindChapterDelete(ctrl) {
  const { document, dialog, dialogState } = ctrl;
  const bookUrl = dialog.querySelector('[data-chapter-book-url]')?.getAttribute('data-chapter-book-url');
  if (!/^\/notes\/books\/[1-9]\d*$/.test(bookUrl || '')) return;
  bindRecordDelete({
    dialog,
    dialogState,
    form: dialog.querySelector('#chapter-delete-form'),
    label: 'Chapter',
    validDestination: (url) => url === bookUrl,
    onGone: () => (document.defaultView || globalThis).location.assign(bookUrl),
  });
}

// A lost Delete answer is settled by the recovery record this form named: an owned
// record proves the deletion committed. Without one, nothing is known from it, and
// the Page's existence is read instead.
async function readPageDeleteOutcome(document, form) {
  const deletionId = form.querySelector('[name="deletionId"]')?.value;
  if (!/^[0-9a-f]{64}$/.test(deletionId || '')) return null;
  const { state, payload } = await readPageDeletionStatus(
    document.defaultView || globalThis,
    `/notes/page-deletions/${deletionId}`,
  );
  if (state === 'unavailable') return null;
  if (state === 'restored') {
    return { refusal: 'This Page was deleted and has since been restored. Reload it before making further changes.' };
  }
  const parentUrl = payload?.parent?.url;
  if (state === 'available' && PAGE_DELETED_URL.test(`${parentUrl}?notice=page_deleted&undo=${deletionId}`)) {
    return { redirectUrl: `${parentUrl}?notice=page_deleted&undo=${deletionId}` };
  }
  if (state === 'expired' && PAGE_PARENT_URL.test(parentUrl || '')) {
    return { redirectUrl: `${parentUrl}?notice=page_unavailable` };
  }
  return { unknown: true };
}

// A Page that is gone has no detail page left, so it returns to its parent: the one
// the server names when this request deleted it, or else the last one read, whose
// notice says only that the Page has gone. Save waits while the outcome is open.
function bindPageDelete(ctrl) {
  const { document, dialog, dialogState } = ctrl;
  const form = dialog.querySelector('#note-delete-form');
  const remove = bindRecordDelete({
    dialog,
    dialogState,
    form,
    label: 'Page',
    validDestination: (url) => PAGE_DELETED_URL.test(url || ''),
    readOutcome: () => readPageDeleteOutcome(document, form),
    onGone: ({ redirectUrl }) => {
      const [kind, id] = (ctrl.move?.savedContainer() || '').split(':');
      const parentUrl = kind === 'chapter' ? `/notes/chapters/${id}` : kind === 'book' ? `/notes/books/${id}` : '/notes';
      (document.defaultView || globalThis).location.assign(redirectUrl || `${parentUrl}?notice=page_unavailable`);
    },
  });
  if (remove) dialogState.submitLocked = remove.holdsRecord;
}

// The locator and notice a Page's parent was reached with leave the URL, whatever
// the server made of them, so a reload or Back does not repeat a claim about an
// earlier moment.
function clearPageDeletionUrl(document) {
  if (!document?.querySelector?.('[data-page-deletion-recovery]')) return;
  const windowObject = document.defaultView || globalThis;
  const url = new URL(windowObject.location.href);
  const notice = url.searchParams.get('notice');
  if (notice !== 'page_deleted' && notice !== 'page_unavailable' && !url.searchParams.has('undo')) return;
  if (notice === 'page_deleted' || notice === 'page_unavailable') url.searchParams.delete('notice');
  url.searchParams.delete('undo');
  windowObject.history?.replaceState?.(windowObject.history.state, '', `${url.pathname}${url.search}${url.hash}`);
}

// The notice a Page's parent rendered on arrival. It stays in the page feedback, so
// a later save replaces it. Actions on it (Dismiss) sit in the feedback text.
export function enhancePageDeletionNotice(scope = globalThis.document) {
  const document = scope?.nodeType === 9 ? scope : scope?.ownerDocument;
  clearPageDeletionUrl(document);
  const feedback = document?.querySelector?.('[data-page-deletion-notice]');
  const text = feedback?.querySelector('[data-dialog-feedback-text]');
  if (!text || text.querySelector('[data-chapter-feedback-dismiss]')) return;
  feedback.classList.add('app-dialog-feedback--pinned');
  const dismiss = document.createElement('button');
  dismiss.type = 'button';
  dismiss.className = 'button button-small button-secondary';
  dismiss.textContent = 'Dismiss';
  dismiss.setAttribute('data-chapter-feedback-dismiss', '');
  dismiss.addEventListener('click', () => {
    feedback.classList.remove('app-dialog-feedback--pinned');
    feedback.hidden = true;
    text.textContent = '';
    document.querySelector('.page-heading [data-dialog-open], [data-book-detail-toolbar] [data-dialog-open]')
      ?.focus?.({ preventScroll: true });
  });
  text.append(' ', dismiss);
}

// ID-07.1b: the created Chapter a creation answer names. A delivery carries
// the dialog's existing `chapter` field; a result recovered through status,
// Close or recovery carries only the shared `creation.result`, which names the
// same Chapter.
function createdChapterOf(payload) {
  if (payload?.chapter && typeof payload.chapter === 'object') return payload.chapter;
  const result = payload?.creation?.result;
  return result?.state === 'available' && result.result && typeof result.result === 'object' ? result.result : null;
}

function createdChapterUrl(payload) {
  const url = createdChapterOf(payload)?.url;
  return typeof url === 'string' && /^\/notes\/chapters\/\d+$/.test(url) ? url : null;
}

function createdChapterMessage(payload) {
  if (typeof payload?.message === 'string' && payload.message && payload.chapter) return payload.message;
  const title = createdChapterOf(payload)?.title;
  return typeof title === 'string' && title ? `Chapter “${title}” created.` : 'Chapter created.';
}

function createdPageUrl(payload) {
  const url = createdPageOf(payload)?.url;
  return typeof url === 'string' && /^\/notes\/\d+$/.test(url) ? url : null;
}

function navigateTo(document, url) {
  try {
    document.defaultView?.location?.assign?.(url);
  } catch { /* The Page exists; its feedback link still leads there. */ }
}

function newPageHostUrl(form) {
  const chapterId = form.querySelector('[name="chapterId"]')?.value;
  if (/^[1-9]\d*$/.test(chapterId || '')) return `/notes/chapters/${chapterId}`;
  const bookId = form.querySelector('[name="bookId"]')?.value;
  return /^[1-9]\d*$/.test(bookId || '') ? `/notes/books/${bookId}` : null;
}

// The editor copies its Markdown to the textarea from a listener added when it
// finishes loading, after the binder's, whose request reads the form first. A
// capture listener runs ahead of both.
function syncEditorBeforeSubmit(ctrl) {
  const { form } = ctrl.dialogState;
  form.addEventListener('submit', () => {
    const markdown = form.__creatorCrateNotesEditor?.getMarkdown?.();
    const source = form.querySelector('[data-notes-editor-source]');
    if (source && typeof markdown === 'string') source.value = markdown;
  }, true);
  // WP02-F1: the Notes editor shapes this request's own entry list (an unchanged
  // body left out), and what it sent is kept as the request's record, for its
  // outcome alone to read (takeSubmission).
  //
  // WP02-F2 (C): the record is only staged while the request is shaped, and
  // becomes the request's own (eligible for its outcome, and so for
  // reconciliation) once its body has been serialized and the request issued
  // (app-dialogs.js onRequestDispatched). A request that never got that far
  // (onUndispatchedSubmit) leaves no record, confirms nothing and reads nothing;
  // its draft, and any outstanding exact write, stay as they are.
  ctrl.dialogState.prepareRequestData = (entries) => {
    ctrl.submission = null;
    ctrl.stagedSubmission = null;
    ctrl.stagedSubmission = describeNoteDialogSubmission(form, entries);
  };
  ctrl.dialogState.onRequestDispatched = () => {
    ctrl.submission = ctrl.stagedSubmission ?? null;
    ctrl.stagedSubmission = null;
  };
  ctrl.dialogState.onUndispatchedSubmit = () => {
    ctrl.stagedSubmission = null;
    ctrl.submission = null;
    focusAfterNewPageFailure(ctrl);
  };
  // WP02-F3 (B): a source-preserving editor's form is never submitted natively
  // (notes-editor.js refusesNativeSubmission); the binder sends nothing and
  // says so. Any other Notes form keeps its native fallback.
  //
  // WP04A-1-F1: this holds for every dialog migrated to a source-preserving
  // editor, Page Detail's Edit Page included: the browser's own form encoding
  // would send an edited LF body as CRLF, so the draft is kept here instead.
  ctrl.dialogState.refusesNativeSubmit = () => {
    const editor = form.__creatorCrateNotesEditor;
    return editor?.refusesNativeSubmission === true ? NATIVE_SUBMIT_REFUSED_MESSAGE : null;
  };
}

// A move leaves the dialog and its draft open and updates only the saved location
// from a read, which also ends the turn of any read begun before it. The way to the
// destination sits in the page feedback, reached once the dialog's own guard has
// settled the draft.
//
// WP04A-F2: the direct /notes/:id/edit entry (its form data-notes-standalone)
// keeps the destination contract its native move always had: once the move is
// acknowledged, the browser goes to the destination the server answered. A
// move saves nothing of the draft, so a dirty draft is put to the user before
// anything is sent (Keep Editing sends nothing); the in-place dialogs, Page
// Detail's own and one opened by Review changes, are unchanged.
// Direct only while the address is still the /edit entry: once a Save there
// has replaced it with the Page's own (onSaved), this is Page Detail and its
// Move stays in place.
function directMoveOptions(ctrl) {
  const form = ctrl.dialogState.form;
  if (!form?.hasAttribute?.('data-notes-standalone')) return {};
  const { document } = ctrl;
  const direct = () => {
    try { return document.defaultView?.location?.pathname === `${ctrl.hostUrl}/edit`; } catch { return false; }
  };
  return {
    confirmMove: ({ opener }) => (direct() && noteDialogIsDirty(form, readNoteDialogBaseline(form))
      ? requestAppConfirmation(document, {
        title: 'Move Page and discard changes?',
        message: 'Moving does not save your title, content or connections. You will go to the Page’s new location, and your unsaved changes will be lost.',
        confirmLabel: 'Move and discard',
        cancelLabel: 'Keep Editing',
        opener,
      })
      : true),
    navigate: (payload) => {
      const windowObject = document.defaultView;
      if (!direct() || typeof windowObject?.location?.assign !== 'function') return false;
      // The draft was given up before the move was sent; a copy of this page
      // the browser keeps for Back is read again rather than shown frozen.
      try { resetNoteDialogToBaseline(form); } catch { /* the page is being left */ }
      windowObject.addEventListener?.('pageshow', (event) => {
        if (event.persisted) windowObject.location.reload();
      }, { once: true });
      windowObject.location.assign(payload.destination.url);
      return true;
    },
  };
}

function bindPageMoveToHost(ctrl) {
  ctrl.move = bindPageMove({
    ...directMoveOptions(ctrl),
    dialog: ctrl.dialog,
    dialogState: ctrl.dialogState,
    refresh: (options) => refreshHost(ctrl, options),
    readQuietly: () => readHostQuietly(ctrl),
    showMoved: (payload) => {
      announcePageCommitted(ctrl, 'moved', payload);
      removeStatusRetry(ctrl.host, RETRY_KEY);
      appDialogFeedback(ctrl.document, payload.message);
      decorateFeedback({
        ...ctrl,
        viewLabel: payload.destination.kind === 'chapter' ? 'View Chapter' : 'View Book',
        viewAttribute: 'data-page-move-destination',
      }, payload.destination.url);
    },
  });
}

// The binder focused the first invalid control without scrolling; a refusal no
// field holds leaves focus on Save, which lost it while disabled.
function focusAfterNewPageFailure(ctrl) {
  const invalid = ctrl.dialog.querySelector('[aria-invalid="true"]');
  if (invalid) {
    invalid.scrollIntoView?.({ block: 'nearest' });
    return;
  }
  ctrl.dialog.querySelector('[data-dialog-submit]')?.focus?.({ preventScroll: true });
}

function bindDialog(document, config) {
  const dialog = document.getElementById(config.dialogId);
  const dialogState = dialog?.__creatorCrateAppDialogState;
  const form = dialogState?.form;
  if (!form || form.getAttribute('data-dialog-async') !== 'true' || dialogState.chapterDialogBound) return;
  const hostUrl = config.hostUrl(form);
  if (!hostUrl) return;
  dialogState.chapterDialogBound = true;
  // ID-05: a creation dialog opted into the shared creation controller.
  const creation = Boolean(config.creationRefresh) && form.hasAttribute('data-creation-operation')
    && Boolean(dialogState.creation);

  const ctrl = {
    document,
    dialog,
    dialogState,
    hostUrl,
    host: hostFor(document),
    pendingTitle: null,
    pendingOrder: null,
    installHost: config.installHost,
    viewLabel: config.viewLabel || 'View Chapter',
    viewAttribute: config.viewAttribute || 'data-chapter-view',
    refreshFailureMessage: config.refreshFailureMessage,
    unconfirmedMessage: config.unconfirmedMessage,
    holdsUnresolved: Boolean(config.holdsUnresolved) && !creation,
    reconciles: config.reconciles,
  };
  if (config.role) ctrl.host[config.role] = ctrl;
  if (ctrl.holdsUnresolved) {
    dialogState.submitLocked = () => dialogState.unresolvedOutcome === true;
    // Closing an unresolved creation only hides it: the binder neither resets
    // the form nor runs onClose, and reopening applies no saved values.
    dialogState.retainsDraft = () => dialogState.unresolvedOutcome === true;
  }

  dialogState.preserveValuesOnError = true;
  // Dismissal restores this baseline, and each save replaces it, rather than
  // the title the page was rendered with.
  setAppDialogBaseline(document, config.dialogId, config.baseline(form));

  // A save in flight may already have written, so the dialog stays open until
  // its outcome is known. A settled unknown outcome closes only where its draft
  // is retained across the close.
  dialogState.beforeClose = () => !dialogState.submitting
    && (!dialogState.unresolvedOutcome || dialogState.retainsDraft?.() === true);

  dialogState.onUnconfirmedSubmit = () => {
    showUnconfirmed(ctrl);
    config.onFailed?.(ctrl);
  };
  dialogState.onFailedSubmit = (payload, response) => {
    if (!refusedWithoutWriting(payload, response)) showUnconfirmed(ctrl);
    else {
      takeSubmission(ctrl);
      config.onRefused?.(ctrl, payload);
    }
    config.onFailed?.(ctrl);
  };
  config.onBind?.(ctrl);
  if (config.onOpen) dialogState.onOpen = () => config.onOpen(ctrl);
  if (config.onClose) dialogState.onClose = () => config.onClose(ctrl);

  dialogState.onSuccessfulSubmit = (payload, response) => {
    // An acknowledgement the host cannot confirm is no success: the dialog,
    // draft and message stay, as for an answer that never arrived.
    if (config.confirmsSuccess && !config.confirmsSuccess(ctrl, payload, response)) {
      showUnconfirmed(ctrl);
      config.onFailed?.(ctrl);
      return true;
    }
    // WP02-F2 (B): a confirmed save that sent the outstanding exact body fulfils it.
    const submission = takeSubmission(ctrl);
    const editor = dialogState.form?.__creatorCrateNotesEditor;
    if (submission?.contentIncluded === true) editor?.fulfilExactWrite?.(submission.content);
    // WP02-F3 (A): a confirmed save sent the body unless it was exactly every
    // unresolved write and the saved source, so the server holds that body.
    editor?.settleUnresolvedWrites?.();
    ctrl.awaitingRead = null;
    ctrl.pendingTitle = null;
    config.onSaved?.(ctrl, payload);
    // After the binder records the saved values, shows the message and closes
    // the dialog.
    Promise.resolve().then(() => {
      removeStatusRetry(ctrl.host, RETRY_KEY);
      if (config.successMessage) appDialogFeedback(ctrl.document, config.successMessage(payload));
      decorateFeedback(ctrl, config.viewUrl?.(payload));
      config.onCommitted?.(ctrl, payload);
      // Without a host to read, whoever listens for the commit brings the page
      // up to date.
      if (!ctrl.installHost) return;
      supersedeBookDetailLiveRefresh(ctrl.document);
      refreshHost(ctrl);
    });
    return false;
  };

  dialog.addEventListener('close', () => {
    if (dialog.open || ctrl.pendingTitle === null) return;
    adoptChapterTitle(ctrl, ctrl.pendingTitle);
  });
  if (creation) (config.bindCreation || bindCreation)(ctrl, config);
}

// ── ID-05: idempotent Notes creation dialogs ─────────────────────────────
//
// Book/Chapter New Page and Project Detail's Create Note opt into the shared
// creation controller (creation-operation.js, through app-dialogs.js) with
// data-creation-operation and data-creation-scope (notes/form.njk). The
// controller owns the operation: its ticket, the immutable submitted intent,
// exact retries, Check result, the atomic Close and the recovery panel. This
// module supplies only what the Notes hosts own: the exact editor source in
// each captured intent, the existing success presentation, the host's own
// read-only refresh, native-submission refusal and the explicit Review
// changes handoff to the created Page's existing Edit Page dialog. Its
// earlier unconfirmed-creation machinery (showUnconfirmed, the unresolved
// lock and retention of Create Note) is not used by these dialogs.
const CREATION_NATIVE_REFUSED_UNRESOLVED = 'This browser cannot send the submission from here, so nothing was sent this time. The earlier submission may still have completed: check its result before submitting again. Your draft is kept here.';
const CREATION_NATIVE_REFUSED_CREATED = 'This browser cannot send the submission from here, so nothing was sent this time. The original submission was created; your newer changes are still here and have not been saved.';
const CREATION_NATIVE_REFUSED_UNCHECKED = 'This browser cannot send the submission from here, so nothing was sent this time. Earlier submissions here could not be checked, and one may still complete. Your draft is kept here.';
const REVIEW_OPENING_MESSAGE = 'Opening the created Page to review your newer changes…';
const REVIEW_FAILED_MESSAGE = 'The created Page could not be opened for review. Your newer changes are still here and have not been saved.';
const REVIEW_UNAVAILABLE_FEEDBACK = 'The created Page could not be opened for review. Your newer changes are kept and have not been saved: use Review submission to return to them.';
const REVIEW_HELD_MESSAGE = 'Another Page’s editor still holds an unsettled change. Settle it before reviewing these changes; your newer changes are still here.';
const REVIEW_EDITOR_RELEASE_DELAY_MS = 1000;

function creationSession(ctrl) {
  return ctrl.dialogState.creation?.session ?? null;
}

// Whether the controller still holds an operation of this dialog: being
// prepared or sent, unresolved, or created beside newer unsaved edits.
function creationHolds(ctrl) {
  const session = creationSession(ctrl);
  if (!session) return false;
  try {
    return session.busy() || session.unresolved() || session.retainsDraft();
  } catch {
    return true;
  }
}

// The captured request's own entry list: the body is the editor's Markdown,
// exactly and always (a new Page has no stored body to leave unchanged, so the
// update path's omission rule never applies, an empty body included). It is
// read from the editor itself, never from a textarea copy that the editor
// writes only on submit.
function prepareCreationEntries(form, entries) {
  const editor = form.__creatorCrateNotesEditor;
  const name = form.querySelector('[data-notes-editor-source]')?.name;
  if (!editor || !name || typeof entries?.has !== 'function' || !entries.has(name)) return;
  if (editor.createsContent === true && typeof editor.prepareSubmission === 'function') {
    editor.prepareSubmission(entries);
    return;
  }
  entries.set(name, String(editor.getMarkdown?.() ?? entries.get(name) ?? ''));
}

function createdPageMessage(payload) {
  const page = createdPageOf(payload);
  if (typeof payload?.message === 'string' && payload.message && payload.page) return payload.message;
  return page?.title ? `Page “${page.title}” created.` : 'Page created.';
}

function createdProjectNoteMessage(payload) {
  if (typeof payload?.message === 'string' && payload.message && payload.page) return payload.message;
  return createdNoteMessage(payload);
}

// The Page and Project a confirmed Create Note names: the created Page (from
// the delivery or the recovered result) and the Project this form creates for.
function createdProjectNoteIdentity(ctrl, page) {
  const projectId = ctrl.dialogState.form.getAttribute('action').match(PROJECT_NOTE_CREATE_ACTION)?.[1];
  if (!page || !projectId) return null;
  if (Array.isArray(page.projectIds) && !page.projectIds.includes(projectId)) return null;
  return { noteId: page.id, projectId };
}

// Project Detail refreshes its Related Notes from the commit's listener
// (project-detail-refresh.js), which owns that read and its own retry.
function announceProjectNoteCreated(ctrl, page) {
  const identity = createdProjectNoteIdentity(ctrl, page);
  if (!identity) return;
  // ID-Notes-F1 (N-F1): a Create Note set aside by the Review changes
  // handoff (its Edit Page dialog now in the host) announces from that host.
  const replacedBy = !ctrl.dialog.isConnected && ctrl.reviewing
    ? ctrl.document.querySelector(PROJECT_DETAIL_NOTE_EDITOR_SELECTOR)
    : null;
  const target = ctrl.dialog.isConnected
    ? ctrl.dialog
    : ctrl.document.querySelector(`${PROJECT_DETAIL_NOTE_EDITOR_SELECTOR} #${ctrl.dialog.id}`) || replacedBy;
  if (!target) return;
  const windowObject = ctrl.document.defaultView || globalThis;
  target.dispatchEvent(new windowObject.CustomEvent(NOTE_CREATE_COMMITTED_EVENT, {
    bubbles: true,
    // The Page as the server names it (numeric id), as the 201 carried it.
    detail: {
      ...identity,
      payload: { page: { ...page, id: Number(page.id) } },
      ...(target === replacedBy ? { dialogId: ctrl.dialog.id } : {}),
    },
  }));
}

function bindCreation(ctrl, config) {
  const { dialogState: state } = ctrl;
  const { form } = state;
  // No lock, retention or outcome of its own: the controller holds those.
  state.submitLocked = null;
  state.retainsDraft = null;
  state.unresolvedOutcome = false;
  state.prepareRequestData = (entries) => prepareCreationEntries(form, entries);
  state.onRequestDispatched = null;
  state.onUndispatchedSubmit = () => focusAfterNewPageFailure(ctrl);
  // The recovery panel (role=status) says what is known; the draft stays.
  state.onUnconfirmedSubmit = () => {};
  state.onFailedSubmit = () => focusAfterNewPageFailure(ctrl);
  // Native submission is never a fallback for a creation the controller
  // still holds: it would be an unkeyed second creation. A source-preserving
  // editor's form is refused natively anyway (WP02-F3). The message keeps the
  // earlier submission's uncertainty apart from this attempt.
  //
  // ID-Notes-F1 (N-F2): nor before the dialog's recovery discovery has
  // completed and found nothing unresolved: an empty local record proves
  // nothing about the server, and a discovery that failed, is pending or
  // never ran cannot show that no earlier submission may still complete.
  state.refusesNativeSubmit = () => {
    if (creationHolds(ctrl)) {
      return creationSession(ctrl)?.current?.state === 'created'
        ? CREATION_NATIVE_REFUSED_CREATED
        : CREATION_NATIVE_REFUSED_UNRESOLVED;
    }
    const session = creationSession(ctrl);
    let allowed = false;
    try { allowed = !session || session.nativeFallbackAllowed() === true; } catch { allowed = false; }
    if (!allowed) {
      let discovery = null;
      try { discovery = session.discoveryState(); } catch { discovery = null; }
      return discovery === 'unresolved' ? CREATION_NATIVE_REFUSED_UNRESOLVED : CREATION_NATIVE_REFUSED_UNCHECKED;
    }
    return form.__creatorCrateNotesEditor?.refusesNativeSubmission === true ? NATIVE_SUBMIT_REFUSED_MESSAGE : null;
  };
  // A confirmed creation, delivered or recovered: the existing presentation,
  // read from either answer shape. The host refresh is onCreationRefresh's.
  state.onSuccessfulSubmit = (payload) => {
    const page = createdPageOf(payload);
    ctrl.pendingTitle = null;
    // WP04A-4: the standalone New Page (/notes/new) goes where its native
    // submission goes, the created Page, once the dialog has closed; its
    // host is not read again (creationRefresh). Only this ordinary success
    // path does so: a created original beside newer edits stays here, and so
    // does one completed by Review changes (ctrl.reviewing), whose Edit Page
    // dialog on this page now holds the newer draft.
    ctrl.standaloneDestination = form.hasAttribute?.('data-notes-standalone') && !ctrl.reviewing
      ? createdPageUrl(payload) : null;
    Promise.resolve().then(() => {
      removeStatusRetry(ctrl.host, RETRY_KEY);
      appDialogFeedback(ctrl.document, config.creationMessage(payload));
      decorateFeedback(ctrl, page?.url ?? null);
    });
    return false;
  };
  state.onCreationRefresh = (context) => config.creationRefresh(ctrl, context);
  state.onCreationReview = (context) => reviewCreatedPage(ctrl, context);
  state.onCreationDiscard = () => resetNoteDialogToBaseline(form);
  state.onCreationRetire = () => retireCreationForm(ctrl, config);
  ctrl.onHostRefreshed = () => {
    const session = creationSession(ctrl);
    if (session?.current?.state === 'created' && session.current.hostCompleted === true
      && !session.busy() && !session.retainsDraft()) session.acknowledge();
  };
}

// WP04A-F5 — retiring a completed creation form. The standalone New Page may
// be rendered holding a draft (a native preparation, validation outcome or
// replayed copy): its title and body controls carry that draft as their
// rendered defaults, and its dialog baseline (the binder's saved values)
// reads them, so the form can recover it while its operation is recovered.
// Once the creation has completed (ordinary success, Discard newer changes,
// a Review changes handoff the Edit Page dialog acquired, Create another),
// that draft is not this form's any more: the form becomes a genuinely new
// one. Its native association and notice go, every control's rendered
// default becomes the fresh value (so a reset, a reopen, or this document
// restored for Back shows nothing of it), the dialog baseline is re-read
// from those, and the editor and Connections are reset to the server's
// fresh baseline (a clean editor history). The parent placement (hidden
// fields) is untouched. Only a form demonstrably holding its fresh
// baseline counts as retired; otherwise the controller keeps it guarded.
// A hosted dialog's baseline is already its blank defaults.
function retireCreationForm(ctrl, config) {
  const { form } = ctrl.dialogState;
  if (!form?.hasAttribute?.('data-notes-standalone')) return true;
  const fresh = readNoteDialogBaseline(form);
  if (!fresh) return false;
  form.querySelectorAll('input[data-native-creation-operation]').forEach((node) => node.remove());
  ctrl.dialog.querySelectorAll('[data-native-creation-notice]').forEach((node) => node.remove());
  resetNoteDialogToBaseline(form);
  const source = form.querySelector('[data-notes-editor-source]');
  if (source && !form.__creatorCrateNotesEditor) source.value = fresh.content;
  form.querySelectorAll('input, textarea, select').forEach((control) => {
    if (control.type === 'hidden' || control.type === 'file') return;
    if (control.type === 'checkbox' || control.type === 'radio') control.defaultChecked = control.checked;
    else if (control.tagName === 'SELECT') Array.from(control.options).forEach((option) => { option.defaultSelected = option.selected; });
    else control.defaultValue = control.value;
  });
  if (!setAppDialogBaseline(ctrl.document, config.dialogId, config.baseline(form))) return false;
  const title = form.querySelector('[name="title"]');
  if ((title && title.value !== fresh.title) || (source && source.defaultValue !== fresh.content)) return false;
  return noteDialogIsDirty(form, readNoteDialogBaseline(form)) === false;
}

// ── ID-07.1b: idempotent New Chapter ──────────────────────────────────────
//
// Book Detail's New Chapter dialog and the standalone New Chapter form
// (/notes/books/:id/chapters/new, Book Detail with this dialog rendered open,
// data-chapter-standalone) opt into the shared creation controller with
// data-creation-operation="notes.chapter.create" and the Book scope, under
// one session per Book. The controller owns the operation (ticket, the
// immutable submitted title, exact retries, Check result, Close and the
// recovery panel); this module supplies the existing success presentation and
// the host's own read-only refresh. The standalone form goes where its native
// submission redirects, the created Chapter. The earlier unconfirmed-creation
// handling (showUnconfirmed) is not used by this dialog any more. Native
// submission refusal is the binder's (appDialogCreationNativeRefusal).
function bindChapterCreation(ctrl, config) {
  const { dialogState: state } = ctrl;
  const { form } = state;
  // No lock, retention or outcome of its own: the controller holds those.
  state.submitLocked = null;
  state.retainsDraft = null;
  state.unresolvedOutcome = false;
  state.onRequestDispatched = null;
  state.onUndispatchedSubmit = () => focusAfterNewPageFailure(ctrl);
  // The recovery panel (role=status) says what is known; the draft stays.
  state.onUnconfirmedSubmit = () => {};
  state.onFailedSubmit = () => focusAfterNewPageFailure(ctrl);
  state.onSuccessfulSubmit = (payload) => {
    const url = createdChapterUrl(payload);
    ctrl.pendingTitle = null;
    ctrl.standaloneDestination = form.hasAttribute?.('data-chapter-standalone') ? url : null;
    Promise.resolve().then(() => {
      removeStatusRetry(ctrl.host, RETRY_KEY);
      appDialogFeedback(ctrl.document, createdChapterMessage(payload));
      decorateFeedback(ctrl, url);
    });
    return false;
  };
  state.onCreationRefresh = (context) => config.creationRefresh(ctrl, context);
  state.onCreationRetire = () => retireChapterCreationForm(ctrl, config);
  ctrl.onHostRefreshed = () => {
    const session = creationSession(ctrl);
    if (session?.current?.state === 'created' && session.current.hostCompleted === true
      && !session.busy() && !session.retainsDraft()) session.acknowledge();
  };
}

// A hosted dialog's baseline is already blank. The standalone form may have
// been rendered holding a draft (its native validation render): once the
// creation has completed, that draft is not this form's any more, so its
// rendered default and the dialog baseline become the blank New Chapter.
function retireChapterCreationForm(ctrl, config) {
  const { form } = ctrl.dialogState;
  if (!form?.hasAttribute?.('data-chapter-standalone')) return true;
  const title = form.querySelector('[name="title"]');
  if (title) {
    title.defaultValue = '';
    title.value = '';
  }
  return setAppDialogBaseline(ctrl.document, config.dialogId, config.baseline(form)) !== false
    && (!title || title.value === '');
}

// ── Review changes: the created Page's existing Edit Page dialog ──
//
// After an original whose answer was lost is confirmed created while the
// dialog holds newer edits, Review changes reads the created Page as it is
// now (GET /notes/:id, its closed Edit Page dialog with the authoritative
// baseline) and mounts that dialog in place, with the newer changes applied
// on top as an unsaved draft: only fields changed since the original
// submission (the title, the exact Markdown, Connections added or removed),
// so an independent later edit of the Page is kept. Nothing is saved until
// the user saves there, through the ordinary update path (revision and
// source-preservation rules unchanged); closing it asks Discard as for any
// draft. A changed Note location is not an edit: the Move Page destination is
// preselected and explained, never submitted. The creation itself is then
// complete, so the creation dialog is reset (its draft lives in Edit Page).

function creationFields(entries) {
  const fields = { title: '', content: '', projectIds: [], assetIds: [], targetContainer: null };
  (entries || []).forEach(([name, value]) => {
    if (typeof value !== 'string') return;
    if (name === 'title') fields.title = value;
    else if (name === 'content') fields.content = value;
    else if (name === 'targetContainer') fields.targetContainer = value;
    else if ((name === 'projectIds[]' || name === 'projectIds') && value) fields.projectIds.push(value);
    else if ((name === 'assetIds[]' || name === 'assetIds') && value) fields.assetIds.push(value);
  });
  fields.projectIds = [...new Set(fields.projectIds)].sort();
  fields.assetIds = [...new Set(fields.assetIds)].sort();
  return fields;
}

function setChange(from, to) {
  return { added: to.filter((id) => !from.includes(id)), removed: from.filter((id) => !to.includes(id)) };
}

function mergeSet(base, change) {
  return [...new Set([...base.map(String), ...change.added])].filter((id) => !change.removed.includes(id)).sort();
}

function reviewChanges(ctrl, op) {
  const draft = creationFields(ctrl.dialogState.creation?.host?.serialize?.()?.entries);
  // The original's values when they are still held; after a reload they are
  // not, and the dialog's untouched baseline is what the edits started from.
  const rendered = readNoteDialogBaseline(ctrl.dialogState.form) || {};
  const original = op?.intent?.entries
    ? creationFields(op.intent.entries)
    : {
      title: rendered.title ?? '',
      content: rendered.content ?? '',
      projectIds: (rendered.projectIds || []).map(String).sort(),
      assetIds: (rendered.assetIds || []).map(String).sort(),
      targetContainer: typeof rendered.targetContainer === 'string' ? rendered.targetContainer : null,
    };
  const location = ctrl.dialogState.form.querySelector('#note-location-target');
  const placementChanged = draft.targetContainer !== null && draft.targetContainer !== original.targetContainer;
  return {
    title: draft.title !== original.title ? draft.title : undefined,
    content: draft.content !== original.content ? draft.content : undefined,
    projects: setChange(original.projectIds, draft.projectIds),
    assets: setChange(original.assetIds, draft.assetIds),
    placement: placementChanged ? draft.targetContainer : undefined,
    placementLabel: placementChanged
      ? Array.from(location?.options || []).find((option) => option.value === draft.targetContainer)?.textContent?.trim() || ''
      : '',
    assetDetails: ctrl.dialogState.form.querySelector('[data-note-connections]')
      ?.__creatorCrateNoteConnections?.describeAssets?.(draft.assetIds) || [],
  };
}

// The closed Edit Page dialog of exactly this Page, saving in place, with its
// whole authoritative baseline.
function reviewSourceFrom(parsed, noteId) {
  const dialog = parsed.getElementById(NOTE_EDIT_DIALOG_ID);
  if (!dialog?.matches('dialog[data-app-dialog]') || dialog.hasAttribute('open')) return null;
  const form = dialog.querySelector('form#note-form[data-dialog-form][data-notes-editor-form][data-note-dialog-dirty]');
  if (form?.getAttribute('action') !== `/notes/${noteId}`
    || form.getAttribute('data-dialog-async') !== 'true'
    || !readCompleteNoteDialogBaseline(form)) return null;
  return dialog;
}

// Shows the newer changes in the opened Edit Page dialog, over its saved
// values (applied after opening, which shows the saved values first).
function applyReviewChanges(dialog, changes) {
  const form = dialog.querySelector('[data-notes-editor-form]');
  const baseline = readNoteDialogBaseline(form);
  if (!form || !baseline) return;
  if (changes.title !== undefined) {
    const title = form.querySelector('[name="title"]');
    if (title) title.value = changes.title;
  }
  if (changes.content !== undefined) form.__creatorCrateNotesEditor?.resetMarkdown?.(changes.content);
  const connections = form.querySelector('[data-note-connections]')?.__creatorCrateNoteConnections;
  const touched = [changes.projects, changes.assets].some((change) => change.added.length + change.removed.length > 0);
  if (connections && touched) {
    const known = new Set(baseline.assets.map((asset) => String(asset.id)));
    connections.resetState({
      projectIds: mergeSet(baseline.projectIds, changes.projects),
      assetIds: mergeSet(baseline.assetIds, changes.assets),
      assets: [...baseline.assets, ...changes.assetDetails.filter((asset) => !known.has(String(asset.id)))],
    });
  }
  const document = dialog.ownerDocument;
  const notice = document.createElement('div');
  notice.className = 'notice notice--info notes-creation-review-notice';
  notice.setAttribute('data-note-creation-review-notice', '');
  const text = document.createElement('p');
  text.textContent = 'Your newer changes are shown here but have not been saved. Save updates this Page; closing without saving discards them.';
  notice.append(text);
  dialog.querySelector('.app-dialog-body')?.prepend(notice);
  if (changes.placement === undefined) return;
  const move = dialog.querySelector('#note-move-target');
  if (!move || move.value === changes.placement
    || !Array.from(move.options).some((option) => option.value === changes.placement)) return;
  move.value = changes.placement;
  syncCreatorCrateDropdownFromNative(move);
  const disclosure = dialog.querySelector('.notes-workspace-disclosure--move');
  if (disclosure) disclosure.open = true;
  const placement = document.createElement('p');
  placement.setAttribute('data-note-creation-review-placement', '');
  placement.textContent = `Your newer changes also chose another location${changes.placementLabel ? ` (${changes.placementLabel})` : ''}. Saving does not move the Page: use Move Page to move it there.`;
  disclosure?.querySelector('.notes-workspace-disclosure-content')?.prepend(placement);
  text.textContent = `${text.textContent} Moving it is a separate action.`;
}

function reviewEditorHeld(state) {
  return Boolean(state) && Boolean(state.open || state.dialog.open || state.submitting
    || state.submitLocked?.() === true
    || state.dialog.querySelector('[data-page-move-check-retry]'));
}

function unmountReviewEditor(dialog) {
  if (dialog.__creatorCrateReviewReleased) return;
  dialog.__creatorCrateReviewReleased = true;
  const editor = dialog.querySelector('[data-notes-editor-form]')?.__creatorCrateNotesEditor;
  dialog.remove();
  if (editor?.destroy) (dialog.ownerDocument.defaultView || globalThis).setTimeout(() => editor.destroy(), REVIEW_EDITOR_RELEASE_DELAY_MS);
}

// Book and Chapter Detail: mounted just ahead of the New Page dialog, its form
// renamed so that the page's own #note-form stays New Page's. Unmounted once
// closed and settled. A save or Move made there refreshes the host.
//
// ID-Notes-F1 (N-F1): answers the review handoff (reviewCreatedPage): null
// when it was refused before anything was opened, else the opened dialog with
// `restore` (removes it again) and `release` (nothing to release here: New
// Page stays on the page, closed, holding its draft until the handoff ends).
function mountReviewEditor(ctrl, source, opener, prepare) {
  const { document } = ctrl;
  let host = document.querySelector(`[${CREATION_REVIEW_HOST_ATTRIBUTE}]`);
  const previous = host?.querySelector(`#${NOTE_EDIT_DIALOG_ID}`);
  if (previous) {
    if (reviewEditorHeld(previous.__creatorCrateAppDialogState)) return null;
    unmountReviewEditor(previous);
  }
  if (!ctrl.dialog.isConnected) return null;
  if (!host) {
    host = document.createElement('div');
    host.setAttribute(CREATION_REVIEW_HOST_ATTRIBUTE, '');
    ctrl.dialog.before(host);
  }
  const dialog = document.importNode(source, true);
  const form = dialog.querySelector('form#note-form');
  form.id = 'note-review-form';
  dialog.querySelectorAll('[form="note-form"]').forEach((control) => control.setAttribute('form', 'note-review-form'));
  host.append(dialog);
  enhanceNotesEditor(dialog);
  enhanceNoteConnections(dialog);
  enhanceDropdowns(document);
  enhanceAppDialogs(document);
  enhanceChapterDialogs(document);
  enhanceNoteDialogUnsavedChanges(dialog);
  enhanceAppConfirmationControls(dialog);
  // WP04A-F2: on the standalone New Page (/notes/new), an explicit Save
  // acknowledged for the reviewed Page goes to that Page's own address, as
  // a standalone Save does; nothing earlier in the handoff navigates, and a
  // Move (kind 'moved') stays in place like any other move from here.
  const standalone = ctrl.dialogState.form?.hasAttribute?.('data-notes-standalone') === true;
  const reviewedUrl = form.getAttribute('action');
  dialog.addEventListener(NOTE_EDIT_COMMITTED_EVENT, (event) => {
    const detail = event.detail || {};
    if (standalone && detail.kind === 'saved' && /^\/notes\/[1-9]\d*$/.test(reviewedUrl || '')
      && detail.payload?.page?.url === reviewedUrl && `/notes/${detail.noteId}` === reviewedUrl) {
      navigateTo(document, reviewedUrl);
      return;
    }
    supersedeBookDetailLiveRefresh(document);
    refreshHost(ctrl);
  });
  dialog.addEventListener('close', () => {
    (document.defaultView || globalThis).setTimeout(() => {
      if (dialog.isConnected && !reviewEditorHeld(dialog.__creatorCrateAppDialogState)) unmountReviewEditor(dialog);
    }, 0);
  });
  const restore = () => unmountReviewEditor(dialog);
  if (!openAppDialogById(document, NOTE_EDIT_DIALOG_ID, opener)) {
    restore();
    return null;
  }
  prepare(dialog);
  return { dialog, restore, release: () => {} };
}

// The receiving host, resolved when the handoff is about to mount (a host
// resolved before the created Page was read may be obsolete by then).
function reviewMounter(ctrl) {
  const projectHost = ctrl.dialog.closest?.(PROJECT_DETAIL_NOTE_EDITOR_SELECTOR);
  if (projectHost) {
    const editor = projectHost.__creatorCrateProjectRelatedNoteEditor;
    return {
      // Only this Create Note is mounted there; the handoff detaches it (kept
      // whole, never released) while the Edit Page dialog takes its place.
      ready: () => projectHost.isConnected && typeof editor?.beginReview === 'function'
        && projectHost.querySelectorAll('dialog').length === 1
        && projectHost.contains(ctrl.dialog),
      begin: (source, opener, prepare) => editor.beginReview(source, { opener, prepare, replacing: ctrl.dialog }),
    };
  }
  return {
    ready: () => ctrl.dialog.isConnected
      && !reviewEditorHeld(ctrl.document.querySelector(`[${CREATION_REVIEW_HOST_ATTRIBUTE}] #${NOTE_EDIT_DIALOG_ID}`)?.__creatorCrateAppDialogState),
    begin: (source, opener, prepare) => mountReviewEditor(ctrl, source, opener, prepare),
  };
}

function setCreationStatus(ctrl, message) {
  const status = ctrl.dialog.querySelector('[data-dialog-status]');
  if (status) status.textContent = message;
}

function waitForClosed(state) {
  if (!state.open && !state.dialog.open) return Promise.resolve();
  const windowObject = state.document.defaultView || globalThis;
  return new Promise((resolve) => {
    const done = () => windowObject.setTimeout(resolve, 0);
    state.dialog.addEventListener('close', done, { once: true });
    windowObject.setTimeout(resolve, 250);
  });
}

function sameIdSet(left, right) {
  const a = [...new Set((left || []).map(String))].sort();
  const b = [...new Set((right || []).map(String))].sort();
  return a.length === b.length && a.every((id, index) => id === b[index]);
}

// ID-Notes-F1 (N-F1): stage C, whether the receiving Edit Page dialog now
// owns the complete newer draft. Not that its read succeeded, nor that it was
// mounted, nor that an editor promise settled: the dialog is open and bound
// (its unsaved-changes guard and Save in place), and the form's established
// draft owners hold exactly the newer values. The Notes editor controller is
// that owner for the body whether or not its engine has attached yet (an
// engine starts from it; one that never loads leaves it as the textarea, which
// saves the same way); the Connections controller for Projects and Assets.
function reviewDraftAcquired(dialog, changes) {
  const state = dialog?.__creatorCrateAppDialogState;
  const form = dialog?.querySelector?.('[data-notes-editor-form]');
  const editor = form?.__creatorCrateNotesEditor;
  if (!dialog?.isConnected || !dialog.open || state?.open !== true || state.dialog !== dialog || !form?.isConnected) return false;
  if (typeof state.beforeClose !== 'function' || state.submitting || state.submitLocked?.() === true) return false;
  if (!editor || editor.destroyed?.() === true || typeof editor.getMarkdown !== 'function'
    || typeof editor.resetMarkdown !== 'function') return false;
  if (!dialog.querySelector('[data-note-creation-review-notice]')) return false;
  const baseline = readNoteDialogBaseline(form);
  if (!baseline) return false;
  if (changes.title !== undefined && form.querySelector('[name="title"]')?.value !== changes.title) return false;
  if (changes.content !== undefined && String(editor.getMarkdown()) !== changes.content) return false;
  const touched = [changes.projects, changes.assets].some((change) => change.added.length + change.removed.length > 0);
  if (touched) {
    const held = form.querySelector('[data-note-connections]')?.__creatorCrateNoteConnections?.getState?.();
    if (!held || !sameIdSet(held.projectIds, mergeSet(baseline.projectIds, changes.projects))
      || !sameIdSet(held.assetIds, mergeSet(baseline.assetIds, changes.assets))) return false;
  }
  if (changes.placement !== undefined) {
    // The Move Page destination is preselected where the Page offers it; a
    // Page already there, or one offering no such destination, has none to hold.
    const move = dialog.querySelector('#note-move-target');
    const offered = Array.from(move?.options || []).some((option) => option.value === changes.placement);
    if (offered && move.value !== changes.placement) return false;
  }
  return true;
}

// Gives up a receiving dialog that did not acquire the draft. It never owned
// the user's work (the source still holds the draft), so its unsaved-changes
// guard is set aside rather than asked (a dialog whose editor never took the
// body would otherwise look changed and ask to discard): its applied changes
// are reset, it is closed through the binder (focus, page lock) and then
// removed, putting back what it replaced.
async function abandonReview(ctrl, handoff) {
  const dialog = handoff.dialog;
  const state = dialog?.__creatorCrateAppDialogState;
  const form = dialog?.querySelector?.('[data-notes-editor-form]');
  try { if (form) resetNoteDialogToBaseline(form); } catch { /* removed below */ }
  if (state) state.beforeClose = null;
  if (state && (state.open || dialog.open)) {
    try {
      if (!closeAppDialogById(ctrl.document, dialog.id)) dialog.close?.();
    } catch { /* removed below */ }
    await waitForClosed(state);
    if (dialog.open) {
      try { dialog.close(); } catch { /* removed below */ }
      await waitForClosed(state);
    }
  }
  try { handoff.restore(); } catch { /* the creation dialog is reopened below if it can be */ }
}

// The source creation dialog back in front, holding its draft (the session
// retains it, so opening applies no saved values), with what happened.
function reopenReviewSource(ctrl, opener, message) {
  let reopened = false;
  if (ctrl.dialog.isConnected) {
    try { reopened = openAppDialogById(ctrl.document, ctrl.dialog.id, opener); } catch { reopened = false; }
  }
  setCreationStatus(ctrl, message);
  if (!reopened) appDialogFeedback(ctrl.document, REVIEW_UNAVAILABLE_FEEDBACK, true);
}

// ID-Notes-F1 (N-F1): Review changes is an ownership handoff that fails safe.
// The creation session keeps the newer draft (retainsDraft: the operation is
// created beside newer unsaved edits) until the receiving Edit Page dialog
// has demonstrably acquired it; only then is the original completed and the
// source's copy released. A: the newer draft is captured from the source
// form, which keeps it. B: the created Page is read and validated, the Edit
// Page dialog mounted, opened and given the changes over its own saved
// baseline. C: reviewDraftAcquired. Where the host shows one dialog at a time
// (Project Detail), the source is detached whole meanwhile, never released.
// A temporary close is never a discard: the session retains the draft across
// it. Any failure puts the source back with its draft, its created original
// and Review changes, and sends nothing: no creation, no update.
async function reviewCreatedPage(ctrl, { op, result } = {}) {
  const session = creationSession(ctrl);
  const noteId = createdPageOf({ creation: { result } })?.id;
  if (!session || !noteId) return undefined;
  // One handoff at a time: a repeated activation joins the one under way.
  if (ctrl.reviewing) return ctrl.reviewing;
  ctrl.reviewing = runReviewHandoff(ctrl, session, op, noteId).finally(() => { ctrl.reviewing = null; });
  return ctrl.reviewing;
}

async function runReviewHandoff(ctrl, session, op, noteId) {
  const stillCurrent = () => session.current === op && op?.state === 'created' && session.retainsDraft() === true;
  if (!reviewMounter(ctrl).ready()) {
    setCreationStatus(ctrl, REVIEW_HELD_MESSAGE);
    return;
  }
  setCreationStatus(ctrl, REVIEW_OPENING_MESSAGE);
  const windowObject = ctrl.document.defaultView || globalThis;
  let source = null;
  try {
    const response = await windowObject.fetch(`/notes/${noteId}`, {
      method: 'GET',
      headers: { Accept: 'text/html' },
      credentials: 'same-origin',
      redirect: 'error',
      cache: 'no-store',
    });
    const html = response?.ok && /^text\/html\b/i.test(response.headers?.get?.('content-type') || '') ? await response.text() : '';
    source = html ? reviewSourceFrom(new windowObject.DOMParser().parseFromString(html, 'text/html'), noteId) : null;
  } catch {
    source = null;
  }
  // Only for the same created original, still beside newer edits.
  if (!stillCurrent()) {
    setCreationStatus(ctrl, '');
    return;
  }
  if (!source) {
    setCreationStatus(ctrl, REVIEW_FAILED_MESSAGE);
    return;
  }
  // The receiving host as it is now; an obsolete one is not used.
  const mounter = reviewMounter(ctrl);
  if (!mounter.ready()) {
    setCreationStatus(ctrl, ctrl.dialog.isConnected ? REVIEW_HELD_MESSAGE : REVIEW_FAILED_MESSAGE);
    return;
  }
  // A: the newer changes as the dialog holds them now (edits made while the
  // Page loaded included). The source form keeps holding them.
  const changes = reviewChanges(ctrl, op);
  const opener = ctrl.document.querySelector(`[data-dialog-open="${ctrl.dialog.id}"]`) || ctrl.fallbackOpener?.() || null;
  setCreationStatus(ctrl, '');
  // The source steps aside (closing keeps its whole draft while the session
  // retains it), since the Edit Page dialog is modal too.
  const state = ctrl.dialogState;
  if (state.open || ctrl.dialog.open) {
    closeAppDialogById(ctrl.document, ctrl.dialog.id);
    await waitForClosed(state);
  }
  if (state.open || ctrl.dialog.open || !stillCurrent()) {
    if (!state.open && !ctrl.dialog.open) reopenReviewSource(ctrl, opener, stillCurrent() ? REVIEW_FAILED_MESSAGE : '');
    else setCreationStatus(ctrl, stillCurrent() ? REVIEW_FAILED_MESSAGE : '');
    return;
  }
  // B: mounted, opened and given the newer changes.
  let handoff = null;
  try {
    handoff = mounter.begin(source, opener, (dialog) => applyReviewChanges(dialog, changes)) || null;
  } catch {
    handoff = null;
  }
  // C: only an acquired draft (and the same created original) completes it.
  let acquired = false;
  try { acquired = Boolean(handoff) && reviewDraftAcquired(handoff.dialog, changes) && stillCurrent(); } catch { acquired = false; }
  if (!acquired) {
    if (handoff) await abandonReview(ctrl, handoff);
    reopenReviewSource(ctrl, opener, stillCurrent() ? REVIEW_FAILED_MESSAGE : '');
    return;
  }
  // The Edit Page dialog owns the draft: the creation completes (its existing
  // success presentation and host refresh), the source's copy is reset, and
  // whatever the host kept aside for a failure is released.
  try {
    await session.discardDraft();
  } finally {
    handoff.release();
  }
}

export function enhanceChapterDialogs(scope = globalThis.document) {
  const document = scope?.nodeType === 9 ? scope : scope?.ownerDocument;
  if (!document?.getElementById) return;
  bindDialog(document, {
    dialogId: 'chapter-create-dialog',
    hostUrl: (form) => form.getAttribute('action').match(/^(\/notes\/books\/[1-9]\d*)\/chapters$/)?.[1],
    // ID-07.1b: the standalone form may arrive holding the draft its native
    // validation render returned; a hosted dialog starts blank.
    baseline: (form) => ({
      title: form.hasAttribute?.('data-chapter-standalone')
        ? form.querySelector('[name="title"]')?.defaultValue ?? ''
        : '',
    }),
    installHost: installBookDetail,
    viewUrl: createdChapterUrl,
    refreshFailureMessage: 'The Chapter was created, but Book contents could not refresh.',
    unconfirmedMessage: 'Could not confirm whether the Chapter was created. It may already exist, so check Book contents before trying again.',
    // ID-07.1b: the shared creation controller (notes.chapter.create). The
    // host's own read-only refresh, retried on its own (Retry refresh); a
    // creation is never repeated to refresh the page.
    bindCreation: bindChapterCreation,
    creationRefresh: async (ctrl) => {
      const destination = ctrl.standaloneDestination;
      ctrl.standaloneDestination = null;
      if (destination) {
        navigateTo(ctrl.document, destination);
        return { refreshed: true };
      }
      supersedeBookDetailLiveRefresh(ctrl.document);
      return { refreshed: await refreshHost(ctrl) };
    },
  });
  bindDialog(document, {
    dialogId: 'chapter-edit-dialog',
    role: 'edit',
    hostUrl: (form) => form.getAttribute('action').match(/^\/notes\/chapters\/[1-9]\d*$/)?.[0],
    baseline: (form) => ({ title: form.querySelector('[name="title"]').defaultValue }),
    installHost: installChapterDetail,
    onBind: bindChapterDelete,
    // The save is acknowledged, so its title shows even if the refresh fails.
    onSaved: (ctrl, payload) => {
      if (typeof payload?.chapter?.title === 'string') showChapterTitle(ctrl.document, payload.chapter.title);
    },
    refreshFailureMessage: 'The Chapter was saved, but Book contents could not refresh.',
    unconfirmedMessage: 'Could not confirm whether the Chapter change was saved. Check the Chapter before trying again.',
  });
  bindDialog(document, {
    dialogId: 'chapter-order-dialog',
    role: 'order',
    hostUrl: (form) => form.getAttribute('action').match(/^(\/notes\/chapters\/[1-9]\d*)\/notes\/reorder$/)?.[1],
    baseline: (form) => ({ [ORDER_FIELD]: chapterPageOrderIds(form).join(',') }),
    installHost: installChapterDetail,
    onBind: (ctrl) => {
      ctrl.dialogState.submitLocked = () => ctrl.orderCheck !== 'verified';
      setOrderCheck(ctrl, 'unverified');
    },
    onSaved: showSavedPageOrder,
    // Pages may have changed since this page was read, here or in another tab, so
    // what the page rendered cannot be saved until a read has confirmed it.
    onOpen: beginOrderCheck,
    onClose: discardPageOrderDraft,
    onRefused: (ctrl, payload) => {
      if (payload?.code === 'ORDER_STALE') readHostQuietly(ctrl);
    },
    // No field holds the error, and Save lost focus while it was disabled.
    onFailed: (ctrl) => ctrl.dialog.querySelector('[data-dialog-submit]')?.focus?.({ preventScroll: true }),
    refreshFailureMessage: 'The Page order was saved, but this page could not refresh.',
    unconfirmedMessage: 'Could not confirm whether the Page order was saved. Your order is kept here; close this dialog to see the current order before trying again.',
  });
  // Its unsaved-changes guard replaces the close check set here, and keeps a
  // save in flight open the same way.
  bindDialog(document, {
    dialogId: 'note-create-dialog',
    hostUrl: newPageHostUrl,
    // WP04A-F1: the standalone form (/notes/new and its native re-renders)
    // may arrive holding a draft the server rendered back (a native outcome,
    // a preparation, a stale copy). Applying a blank baseline at bind would
    // erase that draft while its operation is still being recovered, so its
    // baseline is what it was rendered with; a hosted dialog starts blank.
    baseline: (form) => (form.hasAttribute?.('data-notes-standalone')
      ? {
        title: form.querySelector('[name="title"]')?.defaultValue ?? '',
        content: form.querySelector('[name="content"]')?.defaultValue ?? '',
      }
      : { title: '', content: '' }),
    installHost: (ctrl, parsed) => (ctrl.dialogState.form.querySelector('[name="chapterId"]')
      ? installChapterDetail(ctrl, parsed)
      : installBookDetailPages(ctrl, parsed)),
    onBind: syncEditorBeforeSubmit,
    onClose: (ctrl) => resetNoteDialogToBaseline(ctrl.dialogState.form),
    onFailed: focusAfterNewPageFailure,
    viewUrl: createdPageUrl,
    viewLabel: 'View Page',
    viewAttribute: 'data-page-view',
    refreshFailureMessage: 'The Page was created, but this page could not refresh.',
    unconfirmedMessage: 'Could not confirm whether the Page was created. It may already exist, so check the Pages listed in Book contents before trying again. Your draft is kept here.',
    // ID-05: the host's own read-only refresh, retried on its own (Retry
    // refresh); a creation is never repeated to refresh the page.
    creationMessage: createdPageMessage,
    creationRefresh: async (ctrl) => {
      const destination = ctrl.standaloneDestination;
      ctrl.standaloneDestination = null;
      if (destination) {
        navigateTo(ctrl.document, destination);
        return { refreshed: true };
      }
      supersedeBookDetailLiveRefresh(ctrl.document);
      return { refreshed: await refreshHost(ctrl) };
    },
  });
  // Create Note on Project Detail (project-related-note-editor.js): the New Page
  // lifecycle above, with its chosen Note location in the saved values, and no
  // host read. The binder closes the dialog and its close resets it to the
  // rendered baseline (nothing chosen, no Assets, the locked Project), so a
  // created Note leaves no draft or location behind; the next Create mounts a
  // fresh dialog. Refreshing Project Detail is left to the commit's listener.
  // Only a whole 201 (createdNoteIdentity) confirms the creation; an outcome
  // left unknown, by a lost answer or an incomplete one, holds the dialog.
  bindDialog(document, {
    dialogId: 'project-note-create-dialog',
    hostUrl: (form) => {
      const projectId = form.getAttribute('action').match(PROJECT_NOTE_CREATE_ACTION)?.[1];
      return projectId ? `/projects/${projectId}` : null;
    },
    baseline: (form) => {
      const { title, content, targetContainer } = readNoteDialogBaseline(form) || {};
      return { title: title ?? '', content: content ?? '', targetContainer: targetContainer ?? '' };
    },
    installHost: null,
    holdsUnresolved: true,
    confirmsSuccess: (ctrl, payload, response) => {
      const identity = createdNoteIdentity(ctrl, payload, response);
      ctrl.created = identity && { ...identity, payload };
      return Boolean(identity);
    },
    onBind: (ctrl) => {
      ctrl.fallbackOpener = () => ctrl.document.querySelector(PROJECT_NOTE_CREATE_TRIGGER_SELECTOR);
      syncEditorBeforeSubmit(ctrl);
    },
    onClose: (ctrl) => resetNoteDialogToBaseline(ctrl.dialogState.form),
    onFailed: focusAfterNewPageFailure,
    successMessage: createdNoteMessage,
    viewUrl: createdPageUrl,
    viewLabel: 'View Note',
    viewAttribute: 'data-page-view',
    onCommitted: announcePageCreated,
    // ID-05: after the success presentation, Project Detail is told which
    // Page was created; its listener reads Related Notes (and retries that read).
    creationMessage: createdProjectNoteMessage,
    creationRefresh: async (ctrl, context) => {
      await Promise.resolve();
      announceProjectNoteCreated(ctrl, createdPageOf({ creation: { result: context?.result } }));
      return { refreshed: true };
    },
    unconfirmedMessage: 'Could not confirm whether the Note was created. It may already exist, so check this project’s Related Notes (reload the page if needed) before trying again. Your draft is kept here.',
  });
  bindDialog(document, {
    dialogId: 'note-edit-dialog',
    hostUrl: (form) => form.getAttribute('action').match(/^\/notes\/[1-9]\d*$/)?.[0],
    baseline: readNoteDialogBaseline,
    installHost: (ctrl, parsed) => (onProjectDetail(ctrl)
      ? installPageEditorState(ctrl, parsed)
      : installPageDetail(ctrl, parsed)),
    // On Project Detail, an unconfirmed save the read after it shows was saved
    // is announced (NOTE_EDIT_RECONCILED_EVENT) so Related Notes read again.
    reconciles: reconcilePageSave,
    onBind: (ctrl) => {
      if (onProjectDetail(ctrl)) {
        const noteId = ctrl.hostUrl.split('/').pop();
        ctrl.fallbackOpener = () => ctrl.document.querySelector(`[data-project-related-note-edit="${noteId}"]`);
        ctrl.refreshFailureMessage = 'The Page was saved, but its saved version could not be read again.';
        ctrl.unconfirmedMessage = 'Could not confirm whether the Page was saved. Your draft is kept here; check the Page before trying again.';
      }
      syncEditorBeforeSubmit(ctrl);
      bindPageMoveToHost(ctrl);
      bindPageDelete(ctrl);
    },
    // Acknowledged, so the dialog's saved values and the title change even if the
    // refresh fails. Project Detail is told once the binder has closed the dialog.
    onSaved: (ctrl, payload) => {
      if (payload?.values) setNoteDialogBaseline(ctrl.dialogState.form, payload.values);
      if (onProjectDetail(ctrl)) {
        Promise.resolve().then(() => announcePageCommitted(ctrl, 'saved', payload));
        return;
      }
      if (typeof payload?.page?.title === 'string') showPageTitle(ctrl.document, payload.page.title);
      // WP04A-4: the standalone /notes/:id/edit is Page Detail with this
      // dialog open; once saved, the address is the Page's own, as after its
      // native save, without reloading the Page Detail just refreshed.
      if (ctrl.dialogState.form.hasAttribute?.('data-notes-standalone') && payload?.page?.url === ctrl.hostUrl) {
        const history = ctrl.document.defaultView?.history;
        try { history?.replaceState?.(history.state, '', ctrl.hostUrl); } catch { /* the address only */ }
      }
    },
    onClose: (ctrl) => {
      ctrl.awaitingRead = null;
      resetNoteDialogToBaseline(ctrl.dialogState.form);
      ctrl.move?.reset();
    },
    onFailed: focusAfterNewPageFailure,
    refreshFailureMessage: 'The Page was saved, but this page could not refresh.',
    unconfirmedMessage: 'Could not confirm whether the Page was saved. Your draft is kept here, and this page shows the saved Page once it can be read.',
  });
}
