import { withBookUploadLifetime } from '../middleware/book-upload-lifetime.js';
import express from 'express';
import { createBookWithUploadedCover } from '../middleware/book-create-multipart.js';
import { updateBookWithUploadedCover } from '../middleware/book-edit-multipart.js';
import { isSafeRedirectTarget } from '../middleware/auth.js';
import { sendAuthenticationUnavailable } from '../middleware/native-auth.js';
import { NativeAuthorityUnavailableError } from '../auth/native-authority.js';
import { BookPrimaryImageError } from '../services/book-primary-image-service.js';
import { BookExportError } from '../services/book-export-service.js';
import { retainAdmittedWork } from '../services/admitted-request-work.js';
import { BookImportError, parseBookImportArchive } from '../services/book-import-service.js';
import { BookImportMultipartError } from '../services/book-import-multipart.js';
import { ManagedImageError } from '../services/managed-image-service.js';
import { AssetPickerCursorError } from '../data/asset-picker-pagination.js';
import {
  createNoteDeletionId,
  NoteDeletionUndoError,
  NoteNotFoundError,
  NoteRevisionAssociationUnavailableError,
  NoteRelatedOrderStaleError,
  NoteRevisionNotFoundError,
  NoteValidationError,
} from '../services/note-service.js';
import {
  normalizeAssetIds,
  normalizeProjectIds,
  parseId,
  parseMoveTarget,
} from '../services/note-creation-input.js';
import {
  NOTE_PAGE_CREATE_OPERATION,
  PROJECT_NOTE_CREATE_OPERATION,
  notePageCreationScope,
  projectNoteCreationScope,
} from '../services/note-creation-operations.js';
import { BOOK_CREATE_OPERATION, BOOK_CREATE_SCOPE } from '../services/book-creation-operations.js';
import { CHAPTER_CREATE_OPERATION, chapterCreationScope } from '../services/chapter-creation-operations.js';
import { extractCreationTicket, separateCreationTransport } from '../middleware/creation-operation-transport.js';
import {
  CREATION_RECOVERY_PATH,
  creationDispositionHttp,
  nativeCreationTicketOperationId,
  prepareNativeCreationForm,
  runNativeCreationDelivery,
  sendCreationDisposition,
} from './creation-operations.js';
import { CatalogueChangeError } from '../native/catalogue-changes.js';
import { CatalogueReadError } from '../native/catalogue-client.js';
import { ProjectNotFoundError } from '../services/project-service.js';
import {
  BookContentIntegrityError,
  BookNotEmptyError,
  BookNotFoundError,
  BookValidationError,
} from '../services/book-service.js';
import { ChapterNotEmptyError, ChapterNotFoundError, ChapterValidationError } from '../services/chapter-service.js';
import { buildAssetPreviewModel, buildAssetViewerUrl } from '../services/asset-presentation.js';
import { projectImagePresentationPolicy } from '../services/project-image-policy.js';
import { resolveBookPrimaryImageMedia } from '../services/primary-image-presenter.js';
import { NSFW_TAG_NAME } from '../services/nsfw-filter-settings-service.js';
import { PageDefaultValidationError } from '../services/page-defaults-service.js';
import {
  BookHierarchyValidationError,
  parseBookHierarchyPayload,
} from '../services/book-hierarchy.js';
import {
  buildPageDefaultsDialogModel,
  handlePageDefaultsPost,
} from './page-defaults.js';
import { asyncRoute } from './async-route.js';

const NOTE_EXCERPT_MAX_LENGTH = 160;
const NSFW_TAG_NORMALIZED_NAME = NSFW_TAG_NAME.toLowerCase();

function readBookEditReturnLocation(candidate) {
  if (!isSafeRedirectTarget(candidate)) return '';

  try {
    const url = new URL(candidate, 'http://creatorcrate.local');
    if (url.origin !== 'http://creatorcrate.local' || url.pathname !== '/notes') return '';
    return `${url.pathname}${url.search}${url.hash}`;
  } catch {
    return '';
  }
}

function isEnhancedBookCreateRequest(req) {
  return String(req.get?.('Accept') || '').toLowerCase().includes('application/json');
}

function chapterResponse(chapter) {
  return {
    id: chapter.id,
    title: chapter.title,
    bookId: chapter.book_id,
    url: `/notes/chapters/${chapter.id}`,
  };
}

// Sanitized outcomes for the Chapter dialogs, which save in place. Each write is
// atomic, so a failure reported here has left nothing behind, except that Core
// may not know whether a change of its own was made: its own words tell that.
function sendChapterFailure(req, res, event, message, error, code = 'CHAPTER_OPERATION_FAILED') {
  try {
    req.app.locals.applicationLogger?.error?.({
      event, kind: 'diagnostic', subsystem: 'notes',
      message, context: { code: error?.code || error?.name || 'UNKNOWN' },
    });
  } catch { /* Logging must not change the operation outcome. */ }
  if (error instanceof CatalogueChangeError) {
    return res.status(error.status).json({ status: 'error', code, message: error.message });
  }
  return res.status(error instanceof CatalogueReadError ? error.status : 500).json({
    status: 'error', code, message: `${message} No changes were made.`,
  });
}

// ID-04 — the existing created-Page JSON fields (read by the Notes dialogs)
// for a keyed delivery, merged into the shared creation body. A replay shows
// the original Page as it is now; a deleted original is never replaced.
function keyedPageCreationPresentation(disposition, presentPage) {
  if (disposition.disposition === 'committed') {
    const result = disposition.result;
    if (result?.state === 'available') return presentPage(result.result, { replayed: disposition.replayed === true });
    if (result?.state === 'deleted') return { message: 'This Page was created, but it has since been deleted.' };
    return null;
  }
  if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
    return { message: 'Fix the highlighted fields and try again.', errors: disposition.fields };
  }
  return null;
}

// ID-07.1a — the existing created-Book JSON fields (read by the New Book
// dialog) for a keyed delivery, merged into the shared creation body. A
// replay shows the original Book as it is now; a deleted original is never
// replaced.
function keyedBookCreationPresentation(disposition) {
  if (disposition.disposition === 'committed') {
    const result = disposition.result;
    if (result?.state === 'available') {
      const book = result.result;
      return {
        message: disposition.replayed === true ? `Book “${book.title}” was already created.` : `Book “${book.title}” created.`,
        book: { id: book.id, title: book.title, url: book.url },
        values: { title: '' },
      };
    }
    if (result?.state === 'deleted') return { message: 'This Book was created, but it has since been deleted.' };
    return null;
  }
  if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
    return { message: disposition.fields.general || 'Fix the highlighted fields and try again.', errors: disposition.fields };
  }
  return null;
}

// ID-07.1b — the existing created-Chapter JSON fields (read by the New Chapter
// dialog) for a keyed delivery, merged into the shared creation body. A replay
// shows the original Chapter as it is now; a deleted original is never
// replaced.
function keyedChapterCreationPresentation(disposition) {
  if (disposition.disposition === 'committed') {
    const result = disposition.result;
    if (result?.state === 'available') {
      const chapter = result.result;
      return {
        message: disposition.replayed === true ? `Chapter “${chapter.title}” was already created.` : `Chapter “${chapter.title}” created.`,
        chapter: { id: chapter.id, title: chapter.title, bookId: chapter.bookId, url: chapter.url },
        values: { title: '' },
      };
    }
    if (result?.state === 'deleted') return { message: 'This Chapter was created, but it has since been deleted.' };
    return null;
  }
  if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
    return { message: disposition.fields.general || 'Fix the highlighted fields and try again.', errors: disposition.fields };
  }
  return null;
}

function sendChapterValidation(res, err) {
  return res.status(422).json({
    status: 'error',
    code: 'VALIDATION',
    message: 'Fix the highlighted fields and try again.',
    errors: err.errors || {},
  });
}

function sendPageUnavailable(res, err = null) {
  const [code, label] = err instanceof ChapterNotFoundError ? ['CHAPTER_NOT_FOUND', 'Chapter']
    : err instanceof BookNotFoundError ? ['BOOK_NOT_FOUND', 'Book']
      : ['PAGE_NOT_FOUND', 'Page'];
  return res.status(404).json({
    status: 'error', code, message: `This ${label} is no longer available.`,
  });
}

// A Book's hierarchy as its order is submitted and compared, from the snapshot
// its page shows.
function hierarchyOfContents({ contents, unplaced }) {
  if (unplaced > 0) {
    throw new BookContentIntegrityError('Current root membership inventory is incomplete.', { code: 'HIERARCHY_INTEGRITY' });
  }
  return contents.map(({ type, id, pages }) => (
    type === 'chapter' ? { type, id, pages: pages.map((page) => page.id) } : { type, id }
  ));
}

// A well-formed list of distinct IDs was refused only because it no longer
// matches the Chapter's Pages; anything else could never have been accepted.
async function sendPageOrderFailure(req, res, noteService, chapterId, submittedIds, err) {
  try {
    if (err instanceof ChapterNotFoundError) throw err;
    if (!(err instanceof NoteValidationError)) {
      return sendChapterFailure(req, res, 'note.reorder_failed', 'The Page order could not be saved.', err);
    }
    const currentIds = (await noteService.listNotesForChapter(chapterId)).map((note) => note.id);
    const stale = Array.isArray(submittedIds) && new Set(submittedIds).size === submittedIds.length;
    return res.status(stale ? 409 : 422).json({
      status: 'error',
      code: stale ? 'ORDER_STALE' : 'ORDER_INVALID',
      message: stale
        ? 'The Pages in this Chapter have changed, so this order was not saved. Close this dialog to load the current Pages, then reorder them again.'
        : 'This Page order is invalid, so it was not saved. Every Page must appear exactly once.',
      orderedNoteIds: currentIds,
    });
  } catch (readError) {
    if (readError instanceof ChapterNotFoundError) {
      return res.status(404).json({
        status: 'error', code: 'CHAPTER_NOT_FOUND', message: 'This Chapter is no longer available.',
      });
    }
    return sendChapterFailure(req, res, 'note.reorder_failed', 'The Page order could not be saved.', readError);
  }
}

const PAGE_DELETION_TOO_LARGE = 'This Page and its revisions are too large to keep for Undo, so the Page was not deleted. Keep fewer revisions in Settings, save the Page once, and try again.';
const PAGE_DELETION_OUT_OF_DATE = 'This Delete form is out of date, so the Page was not deleted. Reload the Page and try again.';

// Every refusal a recovery response can report. A refused restore changes nothing.
const PAGE_DELETION_UNDO_MESSAGES = {
  UNDO_UNAVAILABLE: 'This Page deletion cannot be undone.',
  UNDO_EXPIRED: 'The time to undo this deletion has passed.',
  UNDO_ALREADY_RESTORED: 'This Page has already been restored.',
  UNDO_PARENT_MISSING: 'This Page cannot be restored because its Book is no longer available.',
  UNDO_PARENT_CHANGED: 'This Page cannot be restored because its Chapter is no longer available.',
  UNDO_ASSOCIATION_MISSING: 'This Page cannot be restored because a Project or Asset connected to it is no longer available.',
  UNDO_ORDER_CHANGED: 'This Page cannot be restored because the Pages around it have changed.',
  UNDO_PREVIEW_CHANGED: 'This Page cannot be restored because the Book’s Page previews have changed.',
  UNDO_ID_CONFLICT: 'This Page cannot be restored because its identity is in use again.',
  UNDO_SNAPSHOT_TOO_LARGE: 'This Page cannot be restored because it and its revisions are too large.',
};

// Page deletion recovery is scoped to one identity the native owner established
// from the request's own evidence: the session when authentication is on, the CSRF
// visitor cookie when it is off. Neither mode falls back to the other.
// Core compares it with the one it derives for the request it is used in.
function resolvePageDeletionOwnerKey(res) {
  return res.locals.pageUndoOwnerKey ?? null;
}

function pageDeletionParent({ bookId, chapterId }) {
  return chapterId === null
    ? { kind: 'book', id: bookId, bookId, url: `/notes/books/${bookId}` }
    : { kind: 'chapter', id: chapterId, bookId, url: `/notes/chapters/${chapterId}` };
}

function pageDeletionStatusUrl(deletionId) {
  return `/notes/page-deletions/${deletionId}`;
}

// Safe metadata only: never an owner key, the snapshot or, here, a token.
function pageDeletionResponse(receipt) {
  return {
    deletionId: receipt.deletionId,
    status: receipt.status,
    createdAt: receipt.createdAt,
    expiresAt: receipt.expiresAt,
    restoredAt: receipt.restoredAt,
    page: { id: receipt.noteId, url: `/notes/${receipt.noteId}` },
    parent: pageDeletionParent(receipt),
  };
}

function preventPageDeletionCaching(_req, res, next) {
  res.set('Cache-Control', 'private, no-store');
  next();
}

function sendPageDeletionFailure(req, res, err, details = {}) {
  if (err instanceof NativeAuthorityUnavailableError) return sendAuthenticationUnavailable(req, res);
  if (err instanceof NoteDeletionUndoError && PAGE_DELETION_UNDO_MESSAGES[err.code]) {
    return res.status(err.status).json({
      status: 'error', code: err.code, message: PAGE_DELETION_UNDO_MESSAGES[err.code], ...details,
    });
  }
  return sendChapterFailure(
    req, res, 'note.deletion_undo_failed', 'The Page deletion recovery could not be completed.', err, 'UNDO_OPERATION_FAILED',
  );
}

const NOTICES = {
  page_deleted: { variant: 'success', text: 'Page deleted.' },
  page_unavailable: { variant: 'warning', text: 'That Page is no longer available.' },
  book_reordered: { variant: 'success', text: 'Book order updated.' },
  book_reorder_invalid: {
    variant: 'error',
    text: 'The submitted book order is invalid. Submit every book exactly once.',
  },
  book_reorder_failed: { variant: 'error', text: 'Could not update the book order. No changes were made.' },
  note_reordered: { variant: 'success', text: 'Note order updated.' },
  note_reorder_invalid: {
    variant: 'error',
    text: 'The submitted note order is invalid. Submit every note exactly once.',
  },
  note_reorder_failed: { variant: 'error', text: 'Could not update the note order. No changes were made.' },
  chapter_reorder_invalid: {
    variant: 'error',
    text: 'The submitted chapter order is invalid. Submit every chapter exactly once.',
  },
  book_content_reorder_invalid: {
    variant: 'error',
    text: 'The submitted Book content order is invalid. Submit every Book content exactly once.',
  },
  book_hierarchy_invalid: {
    variant: 'error',
    text: 'The submitted Book hierarchy is invalid. Nothing was saved.',
  },
  book_hierarchy_stale: {
    variant: 'error',
    text: 'Nothing was saved because the Book hierarchy changed. The current hierarchy has been refreshed.',
  },
  book_detail_defaults_saved: { variant: 'success', text: 'Book defaults saved successfully.' },
};

const BOOK_DETAIL_DEFAULT_LABELS = Object.freeze({
  fields: Object.freeze({ navigation: 'Chapter navigation' }),
  options: Object.freeze({
    navigation: Object.freeze({ expanded: 'Expanded', collapsed: 'Collapsed' }),
  }),
});

const BOOK_PREVIEW_MODE_OPTIONS = Object.freeze([
  Object.freeze({ value: 'random', label: 'Random' }),
  Object.freeze({ value: 'selected', label: 'Selected' }),
]);
const BOOK_PREVIEW_COUNT_OPTIONS = Object.freeze(
  Array.from({ length: 25 }, (_, index) => Object.freeze({
    value: String(index + 1),
    label: String(index + 1),
  })),
);

function flattenBookPagePreviewOptions(book, contents) {
  return contents.flatMap((item) => {
    if (item.type === 'page') {
      return [{ value: String(item.page.id), label: `Book: ${book.title} / ${item.page.title}` }];
    }
    if (item.type === 'chapter') {
      return item.pages.map((page) => ({
        value: String(page.id),
        label: `Chapter: ${item.chapter.title} / ${page.title}`,
      }));
    }
    return [];
  });
}

export function flattenBookPagePreviewCandidates(book, contents) {
  const seenPageIds = new Set();
  const candidates = [];

  for (const item of contents) {
    const pages = item.type === 'page'
      ? [{ page: item.page, contextKind: 'book', contextTitle: book.title }]
      : item.type === 'chapter'
        ? item.pages.map((page) => ({
          page,
          contextKind: 'chapter',
          contextTitle: item.chapter.title,
        }))
        : [];

    for (const { page, contextKind, contextTitle } of pages) {
      if (seenPageIds.has(page.id)) continue;
      seenPageIds.add(page.id);
      candidates.push({
        id: page.id,
        title: page.title || 'Untitled note',
        updatedAt: page.updated_at || null,
        contextKind,
        contextTitle,
      });
    }
  }

  return candidates;
}

export function resolveBookPagePreviews(candidates, currentPageId, settings, rng = Math.random) {
  const eligible = candidates.filter(({ id }) => id !== currentPageId);

  if (settings.mode === 'selected') {
    const selectedPageIds = new Set(settings.selectedPageIds);
    return eligible.filter(({ id }) => selectedPageIds.has(id));
  }

  const count = Math.min(settings.randomCount, eligible.length);
  const indexes = eligible.map((_candidate, index) => index);
  for (let index = 0; index < count; index += 1) {
    const selectedIndex = index + Math.floor(rng() * (indexes.length - index));
    [indexes[index], indexes[selectedIndex]] = [indexes[selectedIndex], indexes[index]];
  }
  const sampledIndexes = new Set(indexes.slice(0, count));
  return eligible.filter((_candidate, index) => sampledIndexes.has(index));
}

function rawBookPagePreviewValues(rawBody) {
  const selectedPageIds = rawBody?.selectedPageIds === undefined
    ? []
    : Array.isArray(rawBody.selectedPageIds) ? rawBody.selectedPageIds : [rawBody.selectedPageIds];
  return {
    mode: rawBody?.previewMode,
    randomCount: rawBody?.randomPageCount,
    selectedPageIds,
  };
}

function validateBookPagePreviewSubmission(rawBody, candidateOptions) {
  const raw = rawBookPagePreviewValues(rawBody);
  const errors = {};
  const candidateIds = new Set(candidateOptions.map(({ value }) => value));

  if (raw.mode !== 'random' && raw.mode !== 'selected') {
    errors.previewMode = 'Preview mode must be Random or Selected.';
  }
  if (typeof raw.randomCount !== 'string' || !/^(?:[1-9]|1\d|2[0-5])$/.test(raw.randomCount)) {
    errors.randomPageCount = 'Random Page count must be an integer from 1 through 25.';
  }

  const selectedPageIds = [];
  for (const value of raw.selectedPageIds) {
    if (typeof value !== 'string' || !/^[1-9]\d*$/.test(value)
      || !Number.isSafeInteger(Number(value))) {
      errors.selectedPageIds = 'Selected Pages must contain valid Page IDs.';
      break;
    }
    if (!candidateIds.has(value)) {
      errors.selectedPageIds = 'Every selected Page must belong to this Book.';
      break;
    }
    selectedPageIds.push(Number(value));
  }

  if (Object.keys(errors).length > 0) {
    throw new PageDefaultValidationError(errors);
  }
  return {
    mode: raw.mode,
    randomCount: Number(raw.randomCount),
    selectedPageIds: [...new Set(selectedPageIds)],
  };
}

function buildBookPagePreviewDialogModel(settings, candidateOptions, submittedValues = null, errors = {}) {
  const values = submittedValues || {
    mode: settings.mode,
    randomCount: String(settings.randomCount),
    selectedPageIds: settings.selectedPageIds.map(String),
  };
  const candidateIds = new Set(candidateOptions.map(({ value }) => value));
  return {
    mode: values.mode,
    randomCount: values.randomCount,
    selectedPageIds: values.selectedPageIds.filter((value) => candidateIds.has(String(value))).map(String),
    modeOptions: BOOK_PREVIEW_MODE_OPTIONS,
    countOptions: BOOK_PREVIEW_COUNT_OPTIONS,
    pageOptions: candidateOptions,
    errors,
  };
}

function hierarchyEntityKeys(hierarchy) {
  const keys = [];
  for (const item of hierarchy) {
    if (item.type === 'page') keys.push(`page:${item.id}`);
    else {
      keys.push(`chapter:${item.id}`);
      keys.push(...item.pages.map((pageId) => `page:${pageId}`));
    }
  }
  return keys.sort();
}

function hasSameHierarchyEntities(left, right) {
  const leftKeys = hierarchyEntityKeys(left);
  const rightKeys = hierarchyEntityKeys(right);
  return leftKeys.length === rightKeys.length
    && leftKeys.every((key, index) => key === rightKeys[index]);
}

function buildBookHierarchyDialogModel(contents, currentHierarchy, targetHierarchy = null) {
  const chapterById = new Map();
  const pageById = new Map();
  for (const item of contents) {
    if (item.type === 'page') pageById.set(item.id, item.page);
    else {
      chapterById.set(item.id, item.chapter);
      for (const page of item.pages) pageById.set(page.id, page);
    }
  }

  const target = targetHierarchy && hasSameHierarchyEntities(currentHierarchy, targetHierarchy)
    ? targetHierarchy
    : currentHierarchy;
  const items = target.map((item) => (
    item.type === 'page'
      ? { type: 'page', id: item.id, page: pageById.get(item.id) }
      : {
        type: 'chapter',
        id: item.id,
        chapter: chapterById.get(item.id),
        pages: item.pages.map((pageId) => pageById.get(pageId)),
      }
  ));

  if (items.some((item) => (
    item.type === 'page' ? !item.page : !item.chapter || item.pages.some((page) => !page)
  ))) {
    throw new BookContentIntegrityError(
      'Canonical Book hierarchy is missing authoritative display entities.',
      { code: 'HIERARCHY_INTEGRITY' },
    );
  }

  return {
    items,
    submission: JSON.stringify({ version: 1, expected: currentHierarchy, target }),
  };
}

export function canChangeBookOrder(contents) {
  return contents.length >= 2
    || contents.some((item) => item.type === 'chapter' && item.pages.length > 0);
}

function resolveNotice(code) {
  return Object.prototype.hasOwnProperty.call(NOTICES, code) ? NOTICES[code] : null;
}

// What the parent of a Page that has gone says on arrival: only these two codes, so
// the parent's other notices keep their own rendering.
function resolvePageDeletionNotice(code, recovery) {
  // "Deleted" is a claim only this owner's active deletion from this parent can make.
  if (code === 'page_deleted') return recovery ? NOTICES[code] : null;
  return code === 'page_unavailable' ? NOTICES[code] : null;
}

function isNsfwTag(tag) {
  return [tag?.displayName, tag?.display_name, tag?.normalizedName, tag?.normalized_name].some((value) => (
    typeof value === 'string' && value.trim().toLowerCase() === NSFW_TAG_NORMALIZED_NAME
  ));
}

async function withBookPrimaryImageNsfwBlur(books, {
  assetReads, tags, filterEnabled,
}) {
  const availableAssetIds = [...new Set(books
    .filter((book) => book.primaryImage?.state === 'available'
      && book.primaryImage.selectedSource?.kind === 'project_asset')
    .map((book) => book.primaryImage.selectedAssetId)
    .filter((assetId) => Number.isSafeInteger(assetId) && assetId > 0))];

  if (!filterEnabled || availableAssetIds.length === 0) {
    return books.map((book) => (
      book.primaryImage?.state === 'available' ? { ...book, nsfwBlur: false } : book
    ));
  }

  const assetsById = new Map(
    (await assetReads.named(availableAssetIds)).map((asset) => [asset.id, asset]),
  );
  const nsfwAssetIds = await resolveNsfwAssetIds([...assetsById.values()], tags, filterEnabled);

  return books.map((book) => {
    if (book.primaryImage?.state !== 'available') return book;

    const asset = book.primaryImage.selectedSource?.kind === 'project_asset'
      ? assetsById.get(book.primaryImage.selectedSource.id) : null;
    return { ...book, nsfwBlur: Boolean(asset && nsfwAssetIds.has(asset.id)) };
  });
}

// Shared Notes policy for Project Assets, including inherited Project tags.
async function resolveNsfwAssetIds(assets, tags, filterEnabled) {
  if (!filterEnabled || assets.length === 0) return new Set();
  const projectIds = [...new Set(
    assets
      .map((asset) => asset.project_id)
      .filter((projectId) => Number.isSafeInteger(projectId) && projectId > 0),
  )];
  const { byAssetId, byProjectId } = await tags.assigned({ assetIds: assets.map(asset => asset.id), projectIds });
  const nsfw = (assigned) => Boolean(assigned?.some(isNsfwTag));

  return new Set(assets.filter(asset => (
    nsfw(byAssetId.get(asset.id)) || nsfw(byProjectId.get(asset.project_id))
  )).map(asset => asset.id));
}

export function createNotesRouter({
  appName, bookService, bookPrimaryImageService, bookPagePreviewSettingsService,
  bookExportService, bookImportOrchestrationService, chapterService, noteService, markdownRenderer,
  // Core's catalogue changes (src/native/catalogue-changes.js), which complete
  // the keyed creations.
  catalogueChanges,
  projectService, tags, nsfwFilterSettingsService, managedMediaService, managedCovers,
  projectImageSettingsService,
  // The catalogue reads of assets by id and of the asset picker
  // (src/native/catalogue-client.js).
  assetReads,
  assetPicker,
  // The graph's creation orchestrator, for every keyed creation here. Without
  // it nothing is created but a Book with an uploaded cover.
  creationOperationOrchestrator = null,
  // `{ ownerKey(req), token(req, receipt), verify(req, receipt, submitted) }`
  // over the native owner, the only source of Page Undo keys and tokens.
  nativePageUndo,
} = {}) {
  if (!bookService || typeof bookService.listBooks !== 'function') {
    throw new Error('createNotesRouter requires a bookService dependency.');
  }
  if (!bookExportService || typeof bookExportService.createExport !== 'function') {
    throw new Error('createNotesRouter requires a bookExportService dependency.');
  }
  if (!bookImportOrchestrationService
    || typeof bookImportOrchestrationService.importValidatedPlan !== 'function') {
    throw new Error('createNotesRouter requires a bookImportOrchestrationService dependency.');
  }
  if (!bookPrimaryImageService || typeof bookPrimaryImageService.attachPrimaryImages !== 'function') {
    throw new Error('createNotesRouter requires bookPrimaryImageService.attachPrimaryImages support.');
  }
  if (typeof bookService.getBookContents !== 'function') {
    throw new Error('createNotesRouter requires bookService.getBookContents support.');
  }
  if (!chapterService || typeof chapterService.listChapters !== 'function') {
    throw new Error('createNotesRouter requires a chapterService dependency.');
  }
  if (!noteService || typeof noteService.listNotes !== 'function') {
    throw new Error('createNotesRouter requires a noteService dependency.');
  }
  if (!projectService || typeof projectService.list !== 'function' || typeof projectService.find !== 'function'
    || typeof projectService.named !== 'function') {
    throw new Error('createNotesRouter requires a projectService dependency.');
  }
  if (!assetPicker || typeof assetPicker.projects !== 'function' || typeof assetPicker.assets !== 'function') {
    throw new Error('createNotesRouter requires the asset-picker catalogue reads.');
  }
  if (typeof assetReads?.named !== 'function') {
    throw new Error('createNotesRouter requires the catalogue reads of assets.');
  }
  if (typeof tags?.assigned !== 'function') {
    throw new Error('createNotesRouter requires a tags dependency.');
  }
  if (!nsfwFilterSettingsService || typeof nsfwFilterSettingsService.isEnabled !== 'function') {
    throw new Error('createNotesRouter requires an nsfwFilterSettingsService dependency.');
  }
  if (!markdownRenderer
    || typeof markdownRenderer.renderMarkdown !== 'function'
    || typeof markdownRenderer.renderMarkdownPreview !== 'function') {
    throw new Error('createNotesRouter requires a markdownRenderer dependency.');
  }
  if (!nativePageUndo) {
    throw new Error('createNotesRouter requires a nativePageUndo dependency.');
  }

  const router = express.Router();

  // Page deletion Undo ownership is derived by the native owner from
  // the request's own evidence, only for the requests that use it.
  router.use(asyncRoute(async (req, res, next) => {
    const uses = req.path === '/page-deletions' || req.path.startsWith('/page-deletions/')
      || (req.method === 'POST' && /^\/\d+\/delete$/.test(req.path))
      || (req.query.notice === 'page_deleted' && typeof req.query.undo === 'string');
    if (!uses) return next();
    try {
      res.locals.pageUndoOwnerKey = await nativePageUndo.ownerKey(req);
    } catch (error) {
      if (error instanceof NativeAuthorityUnavailableError) return sendAuthenticationUnavailable(req, res);
      return next(error);
    }
    return next();
  }));

  function getPageDefaultsService(req) {
    const service = req.app?.locals?.pageDefaultsService;
    if (!service) {
      throw new Error('Book detail requires app.locals.pageDefaultsService.');
    }
    return service;
  }
  if (!bookPagePreviewSettingsService
    || typeof bookPagePreviewSettingsService.getBookPagePreviewSettings !== 'function'
    || typeof bookPagePreviewSettingsService.replaceBookPagePreviewSettings !== 'function') {
    throw new Error('createNotesRouter requires a bookPagePreviewSettingsService dependency.');
  }

  // What a parent may say about the locator in its URL. Anything but this owner's
  // active deletion from this parent is treated as if no locator had been given.
  async function resolvePageDeletionRecovery(req, res, parent) {
    if (req.query.notice !== 'page_deleted' || typeof req.query.undo !== 'string') return null;
    try {
      const ownerKey = resolvePageDeletionOwnerKey(res);
      if (!ownerKey) return null;
      const receipt = await noteService.getNoteDeletionUndo(req.query.undo, { ownerKey });
      if (receipt.status !== 'available'
        || receipt.bookId !== (parent.bookId ?? receipt.bookId)
        || receipt.chapterId !== parent.chapterId) {
        return null;
      }
      return {
        deletionId: receipt.deletionId,
        expiresAt: receipt.expiresAt,
        statusUrl: pageDeletionStatusUrl(receipt.deletionId),
      };
    } catch {
      return null;
    }
  }

  // What a Page is or will be in: its Chapter, if any, and its Book.
  async function pageParent({ chapterId, bookId }) {
    return chapterId === null
      ? { chapter: null, book: await bookService.getBook(bookId) }
      : chapterService.getChapterWithBook(chapterId);
  }

  async function loadNoteHierarchy(id) {
    const note = await noteService.getNote(id);
    return { note, ...await pageParent({ chapterId: note.chapter_id, bookId: note.book_id }) };
  }

  async function moveDestinationLabel({ kind, id }) {
    if (kind === 'book') return `Book “${(await bookService.getBook(id)).title}”`;
    const { chapter, book } = await chapterService.getChapterWithBook(id);
    return `Chapter “${book.title} / ${chapter.title}”`;
  }

  async function renderBooksIndex(res, {
    appName: pageAppName, bookService: pageBookService, bookPrimaryImageService: pagePrimaryImageService,
    notice = null, status = 200, booksOrderDialogOpen = false, booksOrderNotice = null, bookCreateDialogOpen = false, values = { title: '' }, errors = {},
  }) {
    const shelf = await pageBookService.listBooks();
    const books = await withBookPrimaryImageNsfwBlur(
      await resolveBookPrimaryImageMedia(await pagePrimaryImageService.attachPrimaryImages(shelf), managedMediaService),
      {
        assetReads,
        tags,
        filterEnabled: nsfwFilterSettingsService.isEnabled(),
      },
    );
    res.status(status).render('notes/books/index.njk', {
      appName: pageAppName, books, notice, bookCreateDialogOpen, booksOrderDialogOpen, booksOrderNotice,
      bookCreateForm: buildBookFormModel({
        appName: pageAppName, book: null, values, errors, action: 'Create', submitUrl: '/notes/books',
      }),
    });
  }

  async function buildNoteCreateForm(book, chapter, bookContents) {
    return await buildNoteFormModel({
      assetReads, assetPicker, tags, nsfwFilterSettingsService, projectImageSettingsService,
      appName, book, chapter, note: null,
      values: emptyFormValues(chapter ? { chapterId: chapter.id } : { bookId: book.id }),
      projects: await listProjectOptions(projectService), errors: {},
      action: 'Create', submitUrl: '/notes', bookContents,
      navCurrentChapterId: chapter ? chapter.id : null,
    });
  }

  async function renderNoteCreate(req, res, noteCreateForm, status = 200) {
    const options = {
      appName, bookService, bookPrimaryImageService, chapterService, noteService,
      noteCreateForm, noteCreateDialogOpen: true, status,
    };
    return noteCreateForm.chapter
      ? renderChapterDetail(res, { ...options, chapterId: noteCreateForm.chapter.id })
      : await renderBookDetail(req, res, { ...options, bookId: noteCreateForm.book.id });
  }

  async function renderBookDetail(req, res, {
    appName: pageAppName, bookService: pageBookService, bookPrimaryImageService: pagePrimaryImageService,
    bookId, notice = null, pageDeletionNotice = null, pageDeletionRecovery = null, status = 200, bookEditDialogOpen = false, bookEditReturnTo = '', values, errors = {},
    noteCreateForm = null, noteCreateDialogOpen = false,
    bookOrderDialogOpen = false, bookOrderNotice = null,
    chapterCreateDialogOpen = false,
    bookDefaultsDialogOpen = req.query.defaults === '1',
    bookDefaultsSubmittedValues = null, bookDefaultsErrors = {},
    bookPreviewSubmittedValues = null, bookPreviewErrors = {},
    bookHierarchyTarget = null,
  }) {
    const pageDefaultsService = getPageDefaultsService(req);
    const { navigation: bookNavigation } = pageDefaultsService.resolvePageDefaults('bookDetail');
    const shown = await pageBookService.getBookContents(bookId);
    const { contents } = shown;
    const [book] = await withBookPrimaryImageNsfwBlur(
      await resolveBookPrimaryImageMedia(await pagePrimaryImageService.attachPrimaryImages([shown.book]), managedMediaService),
      {
        assetReads,
        tags,
        filterEnabled: nsfwFilterSettingsService.isEnabled(),
      },
    );
    const bookHierarchy = buildBookHierarchyDialogModel(contents, hierarchyOfContents(shown), bookHierarchyTarget);
    const bookPreviewPageOptions = flattenBookPagePreviewOptions(book, contents);
    const bookPreviewSettings = await bookPagePreviewSettingsService.getBookPagePreviewSettings(bookId);
    const resolvedBookPagePreviews = resolveBookPagePreviews(
      flattenBookPagePreviewCandidates(book, contents),
      undefined,
      bookPreviewSettings,
    );
    const previewTexts = await pageBookService.getPageTexts(bookId, resolvedBookPagePreviews.map(({ id }) => id));
    const bookPagePreviews = {
      mode: bookPreviewSettings.mode,
      // A Page deleted or moved to another Book since has no text here.
      items: resolvedBookPagePreviews.filter(({ id }) => previewTexts.has(id)).map((preview) => ({
        ...preview,
        ...markdownRenderer.renderMarkdownPreview(previewTexts.get(preview.id), {
          suppressLeadingH1Matching: preview.title,
        }),
      })),
    };
    const chapters = contents
      .filter(({ type }) => type === 'chapter')
      .map(({ chapter }) => chapter);
    const pages = contents
      .filter(({ type }) => type === 'page')
      .map(({ page }) => page);
    const canChangeOrder = canChangeBookOrder(contents);
    res.status(status).render('notes/books/detail.njk', {
      appName: pageAppName, book, contents, bookContents: contents, chapters, pages, canChangeOrder, notice, pageDeletionNotice, pageDeletionRecovery,
      bookOrderDialogOpen, bookOrderNotice, bookHierarchy,
      noteCreateDialogOpen,
      noteCreateForm: noteCreateForm ?? await buildNoteCreateForm(book, null, contents),
      chapterCreateDialogOpen,
      bookDetailSidebarNavigationMode: bookNavigation,
      bookDefaults: buildPageDefaultsDialogModel({
        pageDefaultsService,
        page: 'bookDetail',
        labels: BOOK_DETAIL_DEFAULT_LABELS,
        submittedValues: bookDefaultsSubmittedValues,
        errors: bookDefaultsErrors,
      }),
      bookPreviewDefaults: buildBookPagePreviewDialogModel(
        bookPreviewSettings,
        bookPreviewPageOptions,
        bookPreviewSubmittedValues,
        bookPreviewErrors,
      ),
      bookPagePreviews,
      bookDefaultsDialogOpen: Boolean(bookDefaultsDialogOpen),
      chapterCreateForm: buildChapterFormModel({
        appName: pageAppName, book, chapter: null, values: { title: '' }, errors: {},
        action: 'Create', submitUrl: `/notes/books/${bookId}/chapters`,
      }),
      bookEditDialogOpen,
      bookEditReturnTo,
      bookEditForm: buildBookFormModel({
        appName: pageAppName, book, values: values ?? { title: book.title }, errors,
        action: 'Edit', submitUrl: `/notes/books/${bookId}`,
      }),
    });
  }

  async function renderChapterDetail(res, {
    appName, bookService, bookPrimaryImageService: pagePrimaryImageService,
    chapterService, noteService, chapterId, notice = null, pageDeletionNotice = null, pageDeletionRecovery = null, status = 200,
    noteCreateForm = null, noteCreateDialogOpen = false,
    chapterOrderDialogOpen = false, chapterOrderNotice = null,
    chapterEditDialogOpen = false, chapterEditValues = null, chapterEditErrors = {},
  }) {
    const { chapter, book: ofBook } = await chapterService.getChapterWithBook(chapterId);
    const [book] = await withBookPrimaryImageNsfwBlur(
      await resolveBookPrimaryImageMedia(await pagePrimaryImageService.attachPrimaryImages([ofBook]), managedMediaService),
      {
        assetReads,
        tags,
        filterEnabled: nsfwFilterSettingsService.isEnabled(),
      },
    );
    const bookContents = await bookService.listBookContents(book.id);
    const notes = await noteService.listNotesForChapter(chapterId);
    res.status(status).render('notes/chapters/detail.njk', {
      appName, book, bookContents, navCurrentChapterId: chapter.id, chapter, notes, notice, pageDeletionNotice, pageDeletionRecovery, chapterOrderDialogOpen, chapterOrderNotice,
      noteCreateDialogOpen,
      noteCreateForm: noteCreateForm
        ? { ...noteCreateForm, book }
        : await buildNoteCreateForm(book, chapter, bookContents),
      chapterEditDialogOpen,
      chapterEditForm: buildChapterFormModel({
        appName, book, chapter,
        values: chapterEditValues ?? { title: chapter.title },
        errors: chapterEditErrors,
        action: 'Edit',
        submitUrl: `/notes/chapters/${chapter.id}`,
      }),
    });
  }

  // GET /notes — ordered Books landing
  router.get('/', asyncRoute(async (req, res, next) => {
    try {
      await renderBooksIndex(res, {
        appName,
        bookService,
        bookPrimaryImageService,
        notice: resolveNotice(req.query.notice),
      });
    } catch (err) {
      next(err);
    }
  }));

  const deliverNatively = (delivered, request) => catalogueChanges.create(delivered, request);

  // Keyed coverless Book creation (notes.book.create, fixed scope `books`;
  // the shelf New Book dialog and the standalone New Book form, through the
  // shared controller). The type requires a key: an unkeyed coverless
  // request is answered 428 CREATION_KEY_REQUIRED before any domain work. The
  // cover upload is not part of this type, so a keyed request carrying a
  // cover is refused before anything is admitted (the ticket stays unused)
  // and never falls through to the unkeyed cover path. The activity is
  // recorded after the delivery that itself committed (never on a replay,
  // status read, recovery or Close).
  function deliverBookCreation(req, res, { cover }) {
    const json = isEnhancedBookCreateRequest(req);
    const native = json ? null : { fallbackLocation: '/notes' };
    if (cover) {
      const message = 'A cover image cannot be sent with this submission.';
      return sendCreationDisposition(req, res, { disposition: 'input-invalid', fields: { cover: message } }, {
        native, presentation: () => ({ message, errors: { cover: message } }),
      });
    }
    if (!creationOperationOrchestrator) {
      return sendCreationDisposition(req, res, { disposition: 'unavailable' }, { native });
    }
    return runNativeCreationDelivery({
      orchestrator: creationOperationOrchestrator,
      req,
      res,
      operationType: BOOK_CREATE_OPERATION,
      scope: BOOK_CREATE_SCOPE,
      input: separateCreationTransport(req.body || {}),
      deliverNatively,
      native,
      presentation: keyedBookCreationPresentation,
      afterDelivery: (disposition) => {
        if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
        if (disposition.result?.state !== 'available') return;
        bookService.recordBookCreatedActivity(disposition.result.result);
      },
    });
  }

  // Book routes are registered before the legacy dynamic /:id Note routes.
  router.get('/books/new', asyncRoute(async (_req, res, next) => {
    try {
      await renderBooksIndex(res, {
        appName, bookService, bookPrimaryImageService, bookCreateDialogOpen: true,
      });
    } catch (err) {
      next(err);
    }
  }));

  router.post('/books', withBookUploadLifetime(asyncRoute(async (req, res, next) => {
    const body = req.body || {};

    try {
      const cover = res.locals.bookCoverUpload;
      delete res.locals.bookCoverUpload;
      // Only an unkeyed request with an uploaded cover is saved below, in one
      // operation with its image. The keyed creation takes no file, so every
      // keyed request (valid or not) and every coverless one is delivered.
      if (!cover || extractCreationTicket(req).present) return await deliverBookCreation(req, res, { cover });
      const book = await createBookWithUploadedCover(req, res, { bookService, managedCovers }, cover.bytes);
      if (!book) return;
      if (isEnhancedBookCreateRequest(req)) {
        // The New Book dialog stays on the shelf; the next open starts blank.
        return res.status(201).json({
          status: 'success',
          message: `Book “${book.title}” created.`,
          book: { id: book.id, title: book.title, url: `/notes/books/${book.id}` },
          values: { title: '' },
        });
      }
      return res.redirect(`/notes/books/${book.id}`);
    } catch (err) {
      if (err instanceof ManagedImageError && err.code === 'INVALID_IMAGE'
        && req.accepts(['html', 'json']) === 'html') {
        err = new BookValidationError({ general: err.message });
      }
      if (err instanceof ManagedImageError) {
        if (err.code !== 'INVALID_IMAGE') {
          try {
            req.app.locals.applicationLogger?.error?.({
              event: 'book.cover.create_failed', kind: 'diagnostic', subsystem: 'notes',
              message: 'Book cover creation failed.', context: { code: err.code },
            });
          } catch { /* Logging must not change the operation outcome. */ }
        }
        return res.status(err.code === 'INVALID_IMAGE' ? 422 : 500).json({
          status: 'error', code: err.code, message: err.message,
          ...(err.code === 'INVALID_IMAGE' ? { errors: { cover: err.message } } : {}),
        });
      }
      if (err instanceof BookValidationError) {
        if (isEnhancedBookCreateRequest(req)) {
          return res.status(422).json({
            status: 'error',
            code: 'VALIDATION',
            message: err.errors?.general || 'Fix the highlighted fields and try again.',
            errors: err.errors || {},
          });
        }
        try {
          return await renderBooksIndex(res, {
            appName, bookService, bookPrimaryImageService, status: 422, bookCreateDialogOpen: true,
            values: { title: body.title ?? '' },
            errors: err.errors || { general: err.message },
          });
        } catch (renderError) {
          return next(renderError);
        }
      }
      if (err instanceof CatalogueChangeError && isEnhancedBookCreateRequest(req)) {
        return sendChapterFailure(req, res, 'book.create_failed', 'Book could not be created.', err, 'BOOK_OPERATION_FAILED');
      }
      return next(err);
    }
  })));

  // This literal route must precede POST /books/:bookId.
  router.post('/books/export', asyncRoute(async (req, res, next) => {
    let exported;
    try {
      const bookIds = parseExportBookIds(req.body?.bookIds);
      exported = await bookExportService.createExport(bookIds);
      res.set('Cache-Control', 'no-store');
      return res.download(exported.filePath, exported.filename, (error) => {
        exported.cleanup();
        if (!error) return;
        if (!res.headersSent) next(error);
        else res.destroy(error);
      });
    } catch (error) {
      exported?.cleanup?.();
      if (error instanceof BookExportError) {
        return res.status(error.status).json({
          status: 'error',
          code: error.code,
          message: error.message,
        });
      }
      return next(error);
    }
  }));

  // Literal transfer routes must precede POST /books/:bookId.
  router.post('/books/import', withBookUploadLifetime(asyncRoute(async (req, res, next) => {
    const archiveBytes = res.locals.bookImportArchiveBytes;
    delete res.locals.bookImportArchiveBytes;
    res.set('Cache-Control', 'no-store');
    try {
      if (!archiveBytes) {
        throw new BookImportMultipartError(
          /^multipart\/form-data(?:\s*;|\s*$)/i.test(req.headers['content-type'] || '')
            ? 'MISSING_FILE' : 'CONTENT_TYPE',
        );
      }
      const validatedPlan = await parseBookImportArchive(archiveBytes);
      const result = await bookImportOrchestrationService.importValidatedPlan(validatedPlan);
      return res.json({
        success: true,
        importedBookCount: result.importedBookCount,
        destinationBookIds: result.destinationBookIds,
        books: result.books.map((book) => ({
          sourceTitle: book.sourceTitle,
          destinationBookId: book.destinationBookId,
          destinationTitle: book.destinationTitle,
          renamed: book.renamed,
          coverOutcome: book.coverOutcome,
          associations: book.associations,
        })),
        associations: result.associations,
        activity: result.activity,
        refreshUrl: '/notes',
      });
    } catch (error) {
      if (error instanceof BookImportError || error instanceof BookImportMultipartError) {
        return res.status(error.status).json({
          success: false,
          code: error.code,
          message: error.message,
        });
      }
      return next(error);
    }
  })));

  router.post('/books/reorder', asyncRoute(async (req, res, next) => {
    const wantsJson = req.accepts(['html', 'json']) === 'json';
    const currentOrder = async () => (await bookService.listBooks()).map((book) => book.id);
    let orderedIds;
    try {
      orderedIds = parseOrderedBookIds(req.body?.orderedBookIds);
      await bookService.reorderBooks(orderedIds);
    } catch (err) {
      if (err instanceof BookValidationError) {
        if (wantsJson) {
          return res.status(422).json({
            status: 'error',
            code: 'BOOK_REORDER_INVALID',
            message: resolveNotice('book_reorder_invalid').text,
            orderedBookIds: await currentOrder(),
          });
        }
        try {
          await renderBooksIndex(res, {
            status: 422,
            appName,
            bookService,
            bookPrimaryImageService,
            notice: resolveNotice('book_reorder_invalid'),
            booksOrderDialogOpen: true,
            booksOrderNotice: resolveNotice('book_reorder_invalid'),
          });
          return;
        } catch (renderError) {
          return next(renderError);
        }
      }
      // Only an order Core did not write may be told as no change.
      const unknown = err instanceof CatalogueChangeError && err.disposition === 'uncertain';
      if (wantsJson) {
        const orderedBookIds = await currentOrder().catch(() => null);
        return res.status(500).json({
          status: 'error',
          code: 'BOOK_REORDER_FAILED',
          message: unknown ? err.message : resolveNotice('book_reorder_failed').text,
          ...(orderedBookIds ? { orderedBookIds } : {}),
        });
      }
      return unknown ? next(err) : res.redirect('/notes?notice=book_reorder_failed');
    }
    // What was written is the order of every Book.
    if (wantsJson) return res.json({ status: 'success', orderedBookIds: orderedIds });
    return res.redirect('/notes?notice=book_reordered');
  }));

  // This literal route must precede the dynamic /books/:bookId routes.
  router.get('/books/order', asyncRoute(async (_req, res, next) => {
    try {
      await renderBooksIndex(res, { appName, bookService, bookPrimaryImageService, booksOrderDialogOpen: true });
      return;
    } catch (err) {
      return next(err);
    }
  }));

  router.get('/books/:bookId/edit', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.bookId);
    if (id === null) return next(createNotFound());

    try {
      await renderBookDetail(req, res, {
        appName, bookService, bookPrimaryImageService, bookId: id, bookEditDialogOpen: true,
        bookEditReturnTo: readBookEditReturnLocation(req.query.returnTo),
      });
      return;
    } catch (err) {
      if (err instanceof BookNotFoundError) return next(createNotFound());
      if (err instanceof BookNotEmptyError) return next(err);
      return next(err);
    }
  }));

  router.post('/books/:bookId/defaults', asyncRoute(async (req, res, next) => {
    const bookId = parseId(req.params.bookId);
    if (bookId === null) return next(createNotFound());
    const bookDefaultsAutosave = req.get('X-CreatorCrate-Enhancement') === 'book-defaults-autosave';

    try {
      await bookService.getBook(bookId);
      await handlePageDefaultsPost(req, res, next, {
        pageDefaultsService: getPageDefaultsService(req),
        page: 'bookDetail',
        successMessage: NOTICES.book_detail_defaults_saved.text,
        saveErrorMessage: 'Book defaults could not be saved. No changes were made.',
        validateSubmission: async ({ rawBody, submittedValues }) => {
          const { book, contents } = await bookService.getBookContents(bookId);
          const candidates = flattenBookPagePreviewOptions(book, contents);
          const previewSettings = validateBookPagePreviewSubmission(rawBody, candidates);
          submittedValues.previewMode = rawBody.previewMode;
          submittedValues.randomPageCount = rawBody.randomPageCount;
          submittedValues.selectedPageIds = rawBookPagePreviewValues(rawBody).selectedPageIds;
          return previewSettings;
        },
        save: async ({ submittedValues, submission }) => {
          await bookPagePreviewSettingsService.saveBookDefaults(bookId, {
            navigation: submittedValues.navigation, previewSettings: submission,
          });
          return {
            values: {
              previewMode: submission.mode,
              randomPageCount: String(submission.randomCount),
              selectedPageIds: submission.selectedPageIds.map(String),
            },
          };
        },
        onValidationError: ({ submittedValues, errors }) => {
          const previewValues = rawBookPagePreviewValues(req.body);
          retainAdmittedWork(req, renderBookDetail(req, res, {
            appName,
            bookService,
            bookPrimaryImageService,
            bookId,
            status: 422,
            bookDefaultsDialogOpen: true,
            bookDefaultsSubmittedValues: { navigation: submittedValues.navigation },
            bookDefaultsErrors: errors,
            bookPreviewSubmittedValues: previewValues,
            bookPreviewErrors: errors,
          }).catch((renderError) => {
            if (renderError instanceof BookNotFoundError) return next(createNotFound());
            return next(renderError);
          }));
        },
        onSuccess: () => {
          if (bookDefaultsAutosave) {
            res.json({ status: 'success', refreshUrl: `/notes/books/${bookId}` });
            return;
          }
          res.redirect(`/notes/books/${bookId}?notice=book_detail_defaults_saved`);
        },
      });
      return;
    } catch (err) {
      if (err instanceof BookNotFoundError) return next(createNotFound());
      return next(err);
    }
  }));

  router.post('/books/:bookId', withBookUploadLifetime(asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.bookId);
    if (id === null) return next(createNotFound());
    const body = req.body || {};
    const wantsJson = req.accepts(['html', 'json']) === 'json';
    const bookEditReturnTo = readBookEditReturnLocation(body.returnTo);
    // Told beside an outcome that stands whether it can be read or not; the
    // dialog reads the Book again anyway.
    const currentCover = async () => {
      try {
        const source = await bookPrimaryImageService.getPrimaryImageSource(id);
        return { currentCover: { kind: source?.kind || 'none', id: source?.id ?? '' } };
      } catch {
        return {};
      }
    };

    let book;
    try {
      const cover = res.locals.bookCoverUpload;
      delete res.locals.bookCoverUpload;
      book = cover
        ? await updateBookWithUploadedCover(req, res, { bookService, managedCovers }, id, cover.bytes)
        : await bookService.updateBook(id, { title: body.title });
    } catch (err) {
      if (err instanceof ManagedImageError && err.code === 'INVALID_IMAGE'
        && req.accepts(['html', 'json']) === 'html') {
        err = new BookValidationError({ general: err.message });
      }
      if (err instanceof ManagedImageError) {
        if (err.code !== 'INVALID_IMAGE') {
          try {
            req.app.locals.applicationLogger?.error?.({
              event: 'book.cover.update_failed', kind: 'diagnostic', subsystem: 'notes',
              message: 'Book cover update failed.', context: { code: err.code },
            });
          } catch { /* Logging must not change the operation outcome. */ }
        }
        return res.status(err.code === 'INVALID_IMAGE' ? 422 : 500).json({
          status: 'error', code: err.code, message: err.message,
        });
      }
      if (err instanceof BookPrimaryImageError) {
        return res.status(err.status).json({
          status: 'error', code: err.code, message: err.message, ...await currentCover(),
        });
      }
      if (err instanceof BookNotFoundError) return next(createNotFound());
      if (err instanceof BookValidationError) {
        if (wantsJson) {
          return res.status(422).json({
            status: 'error',
            code: 'BOOK_INVALID',
            message: err.message,
            errors: err.errors || { general: err.message },
            values: { title: body.title ?? '' },
            ...await currentCover(),
          });
        }
        try {
          await renderBookDetail(req, res, {
            appName, bookService, bookPrimaryImageService, bookId: id,
            status: 422, bookEditDialogOpen: true,
            bookEditReturnTo,
            values: { title: body.title ?? '' },
            errors: err.errors || { general: err.message },
          });
          return;
        } catch (lookupError) {
          if (lookupError instanceof BookNotFoundError) return next(createNotFound());
          return next(lookupError);
        }
      }
      if (wantsJson && err instanceof CatalogueChangeError) {
        return sendChapterFailure(req, res, 'book.update_failed', 'Book could not be saved.', err, 'BOOK_OPERATION_FAILED');
      }
      return next(err);
    }
    if (!book) return;
    if (wantsJson) {
      return res.json({
        status: 'success',
        book: { id: book.id, title: book.title },
        ...await currentCover(),
        refreshUrl: `/notes/books/${book.id}`,
      });
    }
    return res.redirect(bookEditReturnTo || `/notes/books/${book.id}`);
  })));

  router.post('/books/:bookId/delete', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.bookId);
    if (id === null) return next(createNotFound());
    const wantsJson = req.accepts(['html', 'json']) === 'json';

    let book;
    try {
      book = await bookService.deleteBook(id);
    } catch (err) {
      if (wantsJson) {
        if (err instanceof BookNotFoundError) {
          return res.status(404).json({
            status: 'error', code: 'BOOK_NOT_FOUND', message: 'This Book is no longer available.',
          });
        }
        if (err instanceof BookNotEmptyError) {
          return res.status(409).json({
            status: 'error', code: 'BOOK_NOT_EMPTY', message: 'This Book still contains Chapters or Pages, so it was not deleted. Delete them first.',
          });
        }
        return sendChapterFailure(req, res, 'book.delete_failed', 'Book could not be deleted.', err, 'BOOK_OPERATION_FAILED');
      }
      if (err instanceof BookNotFoundError) return next(createNotFound());
      return next(err);
    }
    if (wantsJson) {
      return res.json({
        status: 'success',
        message: `Book “${book.title}” deleted.`,
        book: { id: book.id, title: book.title },
        redirectUrl: '/notes',
      });
    }
    return res.redirect('/notes');
  }));

  // Keyed Chapter creation (Book Detail's New Chapter dialog and the
  // standalone New Chapter form, through the shared controller). The activity is recorded after
  // the delivery that itself committed (never on a replay, status read,
  // recovery or Close).
  function deliverChapterCreation(req, res, { bookId, wantsJson }) {
    const native = wantsJson ? null : { fallbackLocation: `/notes/books/${bookId}` };
    if (!creationOperationOrchestrator) {
      return sendCreationDisposition(req, res, { disposition: 'unavailable' }, { native });
    }
    return runNativeCreationDelivery({
      orchestrator: creationOperationOrchestrator,
      req,
      res,
      operationType: CHAPTER_CREATE_OPERATION,
      scope: chapterCreationScope(bookId),
      input: separateCreationTransport(req.body || {}),
      deliverNatively,
      native,
      presentation: keyedChapterCreationPresentation,
      afterDelivery: (disposition) => {
        if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
        if (disposition.result?.state !== 'available') return;
        chapterService.recordChapterCreatedActivity(disposition.result.result);
      },
    });
  }

  router.get('/books/:bookId/chapters/new', asyncRoute(async (req, res, next) => {
    const bookId = parseId(req.params.bookId);
    if (bookId === null) return next(createNotFound());

    try {
      return await renderBookDetail(req, res, {
        appName, bookService, bookPrimaryImageService, bookId, chapterCreateDialogOpen: true,
      });
    } catch (err) {
      if (err instanceof BookNotFoundError) return next(createNotFound());
      return next(err);
    }
  }));

  // notes.chapter.create (scope `book:<id>`) requires a creation key: an
  // unkeyed request is answered 428 CREATION_KEY_REQUIRED before any domain
  // work. The parent Book is checked inside the creation transaction, so its
  // removal is a definitive refusal.
  router.post('/books/:bookId/chapters', asyncRoute(async (req, res, next) => {
    const bookId = parseId(req.params.bookId);
    if (bookId === null) return next(createNotFound());
    const wantsJson = req.accepts(['html', 'json']) === 'json';
    return deliverChapterCreation(req, res, { bookId, wantsJson });
  }));

  router.post('/books/:bookId/chapters/reorder', asyncRoute(async (req, res, next) => {
    const bookId = parseId(req.params.bookId);
    if (bookId === null) return next(createNotFound());

    try {
      const orderedIds = parseOrderedChapterIds(req.body?.orderedChapterIds);
      await chapterService.reorderChapters(bookId, orderedIds);
    } catch (err) {
      if (err instanceof BookNotFoundError) return next(createNotFound());
      if (err instanceof ChapterValidationError) {
        try {
          await renderBookDetail(req, res, {
            status: 422,
            appName,
            bookService,
            bookPrimaryImageService,
            chapterService,
            noteService,
            bookId,
            notice: resolveNotice('chapter_reorder_invalid'),
          });
          return;
        } catch (renderError) {
          if (renderError instanceof BookNotFoundError) return next(createNotFound());
          return next(renderError);
        }
      }
      return next(err);
    }
    return res.redirect(`/notes/books/${bookId}`);
  }));

  router.post('/books/:bookId/contents/reorder', asyncRoute(async (req, res, next) => {
    const bookId = parseId(req.params.bookId);
    if (bookId === null) return next(createNotFound());

    try {
      const orderedItems = parseOrderedBookItems(req.body?.orderedItems);
      await bookService.reorderBookContents(bookId, orderedItems);
    } catch (err) {
      if (err instanceof BookNotFoundError) return next(createNotFound());
      if (err instanceof BookValidationError) {
        try {
          await renderBookDetail(req, res, {
            status: 422,
            appName,
            bookService,
            bookPrimaryImageService,
            bookId,
            notice: resolveNotice('book_content_reorder_invalid'),
            bookOrderDialogOpen: true,
            bookOrderNotice: resolveNotice('book_content_reorder_invalid'),
          });
          return;
        } catch (renderError) {
          if (renderError instanceof BookNotFoundError) return next(createNotFound());
          return next(renderError);
        }
      }
      return next(err);
    }
    return res.redirect(`/notes/books/${bookId}`);
  }));

  router.post('/books/:bookId/hierarchy/reorder', asyncRoute(async (req, res, next) => {
    const bookId = parseId(req.params.bookId);
    if (bookId === null) return next(createNotFound());
    const wantsJson = req.accepts(['html', 'json']) === 'json';

    let submission = null;
    let outcome;
    try {
      submission = parseBookHierarchyPayload(req.body?.hierarchy);
      outcome = await noteService.reorderBookHierarchy(bookId, submission);
    } catch (err) {
      if (err instanceof BookNotFoundError) return next(createNotFound());
      if (err instanceof BookHierarchyValidationError) {
        const stale = err.code === 'HIERARCHY_STALE';
        const notice = resolveNotice(stale ? 'book_hierarchy_stale' : 'book_hierarchy_invalid');
        if (wantsJson) {
          try {
            return res.status(stale ? 409 : 422).json({
              status: 'error',
              code: stale ? 'HIERARCHY_STALE' : 'HIERARCHY_INVALID',
              message: notice.text,
              hierarchy: await noteService.getBookHierarchy(bookId),
              refreshUrl: `/notes/books/${bookId}`,
            });
          } catch (readError) {
            if (readError instanceof BookNotFoundError) return next(createNotFound());
            return next(readError);
          }
        }
        try {
          await renderBookDetail(req, res, {
            status: stale ? 409 : 422,
            appName,
            bookService,
            bookPrimaryImageService,
            bookId,
            bookOrderDialogOpen: true,
            bookOrderNotice: notice,
            bookHierarchyTarget: stale ? null : submission?.target,
          });
          return;
        } catch (renderError) {
          if (renderError instanceof BookNotFoundError) return next(createNotFound());
          return next(renderError);
        }
      }
      return next(err);
    }
    if (wantsJson) {
      return res.json({
        status: 'success',
        hierarchy: outcome.hierarchy,
        refreshUrl: `/notes/books/${bookId}`,
      });
    }
    return res.redirect(`/notes/books/${bookId}`);
  }));

  // GET /notes/books/:bookId/order — Book detail with mixed content ordering dialog
  router.get('/books/:bookId/order', asyncRoute(async (req, res, next) => {
    const bookId = parseId(req.params.bookId);
    if (bookId === null) return next(createNotFound());

    try {
      await renderBookDetail(req, res, {
        appName, bookService, bookPrimaryImageService, bookId, bookOrderDialogOpen: true,
      });
      return;
    } catch (err) {
      if (err instanceof BookNotFoundError) return next(createNotFound());
      return next(err);
    }
  }));

  router.get('/books/:bookId', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.bookId);
    if (id === null) return next(createNotFound());

    try {
      const pageDeletionRecovery = await resolvePageDeletionRecovery(req, res, { bookId: id, chapterId: null });
      await renderBookDetail(req, res, {
        appName, bookService, bookPrimaryImageService, chapterService, noteService, bookId: id,
        pageDeletionNotice: resolvePageDeletionNotice(req.query.notice, pageDeletionRecovery),
        pageDeletionRecovery,
      });
      return;
    } catch (err) {
      if (err instanceof BookNotFoundError) return next(createNotFound());
      return next(err);
    }
  }));

  router.get('/chapters/:chapterId', asyncRoute(async (req, res, next) => {
    const chapterId = parseId(req.params.chapterId);
    if (chapterId === null) return next(createNotFound());

    try {
      const pageDeletionRecovery = await resolvePageDeletionRecovery(req, res, { chapterId });
      await renderChapterDetail(res, {
        appName, bookService, bookPrimaryImageService, chapterService, noteService, chapterId,
        pageDeletionNotice: resolvePageDeletionNotice(req.query.notice, pageDeletionRecovery),
        pageDeletionRecovery,
      });
      return;
    } catch (err) {
      if (err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) return next(createNotFound());
      return next(err);
    }
  }));

  // GET /notes/chapters/:chapterId/notes/order — ordering screen shell
  router.get('/chapters/:chapterId/notes/order', asyncRoute(async (req, res, next) => {
    const chapterId = parseId(req.params.chapterId);
    if (chapterId === null) return next(createNotFound());

    try {
      await renderChapterDetail(res, {
        appName, bookService, bookPrimaryImageService, chapterService, noteService, chapterId, chapterOrderDialogOpen: true,
      });
      return;
    } catch (err) {
      if (err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) return next(createNotFound());
      return next(err);
    }
  }));

  // Keep this literal hierarchy route before the dynamic /:id Note routes.
  router.post('/chapters/:chapterId/notes/reorder', asyncRoute(async (req, res, next) => {
    const chapterId = parseId(req.params.chapterId);
    if (chapterId === null) return next(createNotFound());
    const wantsJson = req.accepts(['html', 'json']) === 'json';

    let orderedIds = null;
    try {
      orderedIds = parseOrderedNoteIds(req.body?.orderedNoteIds);
      await noteService.reorderNotes(chapterId, orderedIds);
    } catch (err) {
      if (wantsJson) return await sendPageOrderFailure(req, res, noteService, chapterId, orderedIds, err);
      if (err instanceof ChapterNotFoundError) return next(createNotFound());
      if (err instanceof NoteValidationError) {
        try {
          await renderChapterDetail(res, {
            status: 422,
            appName,
            bookService,
            bookPrimaryImageService,
            chapterService,
            noteService,
            chapterId,
            notice: resolveNotice('note_reorder_invalid'),
            chapterOrderDialogOpen: true,
            chapterOrderNotice: resolveNotice('note_reorder_invalid'),
          });
          return;
        } catch (renderError) {
          if (renderError instanceof ChapterNotFoundError || renderError instanceof BookNotFoundError) {
            return next(createNotFound());
          }
          return next(renderError);
        }
      }
      return next(err);
    }
    // What was written is the order of every Page of the Chapter.
    if (wantsJson) {
      return res.json({
        status: 'success',
        message: 'Page order saved.',
        orderedNoteIds: orderedIds,
        values: { orderedNoteIds: orderedIds.join(',') },
      });
    }
    return res.redirect(`/notes/chapters/${chapterId}`);
  }));

  router.get('/chapters/:chapterId/edit', asyncRoute(async (req, res, next) => {
    const chapterId = parseId(req.params.chapterId);
    if (chapterId === null) return next(createNotFound());

    try {
      return await renderChapterDetail(res, {
        appName, bookService, bookPrimaryImageService, chapterService, noteService, chapterId,
        chapterEditDialogOpen: true,
      });
    } catch (err) {
      if (err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) return next(createNotFound());
      return next(err);
    }
  }));

  router.post('/chapters/:chapterId', asyncRoute(async (req, res, next) => {
    const chapterId = parseId(req.params.chapterId);
    if (chapterId === null) return next(createNotFound());
    const body = req.body || {};
    const wantsJson = req.accepts(['html', 'json']) === 'json';

    let chapter;
    try {
      chapter = await chapterService.updateChapter(chapterId, { title: body.title });
    } catch (err) {
      if (err instanceof ChapterNotFoundError) {
        if (wantsJson) {
          return res.status(404).json({
            status: 'error', code: 'CHAPTER_NOT_FOUND', message: 'This Chapter is no longer available.',
          });
        }
        return next(createNotFound());
      }
      if (err instanceof ChapterValidationError) {
        if (wantsJson) return sendChapterValidation(res, err);
        try {
          return await renderChapterDetail(res, {
            appName, bookService, bookPrimaryImageService, chapterService, noteService, chapterId,
            status: 422,
            chapterEditDialogOpen: true,
            chapterEditValues: { title: body.title ?? '' },
            chapterEditErrors: err.errors || { general: err.message },
          });
        } catch (lookupError) {
          if (lookupError instanceof ChapterNotFoundError || lookupError instanceof BookNotFoundError) {
            return next(createNotFound());
          }
          return next(lookupError);
        }
      }
      if (wantsJson) return sendChapterFailure(req, res, 'chapter.update_failed', 'Chapter could not be saved.', err);
      return next(err);
    }
    if (wantsJson) {
      return res.json({
        status: 'success',
        message: `Chapter “${chapter.title}” saved.`,
        chapter: chapterResponse(chapter),
        values: { title: chapter.title },
      });
    }
    return res.redirect(`/notes/chapters/${chapter.id}`);
  }));

  router.post('/chapters/:chapterId/delete', asyncRoute(async (req, res, next) => {
    const chapterId = parseId(req.params.chapterId);
    if (chapterId === null) return next(createNotFound());
    const wantsJson = req.accepts(['html', 'json']) === 'json';

    let chapter;
    try {
      chapter = await chapterService.deleteChapter(chapterId);
    } catch (err) {
      if (wantsJson) {
        if (err instanceof ChapterNotFoundError) {
          return res.status(404).json({
            status: 'error', code: 'CHAPTER_NOT_FOUND', message: 'This Chapter is no longer available.',
          });
        }
        if (err instanceof ChapterNotEmptyError) {
          return res.status(409).json({
            status: 'error', code: err.code, message: 'This Chapter still contains Pages, so it was not deleted. Move or delete its Pages first.',
          });
        }
        return sendChapterFailure(req, res, 'chapter.delete_failed', 'Chapter could not be deleted.', err);
      }
      if (err instanceof ChapterNotFoundError) return next(createNotFound());
      return next(err);
    }
    if (wantsJson) {
      return res.json({
        status: 'success',
        message: `Chapter “${chapter.title}” deleted.`,
        chapter: { id: chapter.id, title: chapter.title, bookId: chapter.book_id },
        redirectUrl: `/notes/books/${chapter.book_id}`,
      });
    }
    return res.redirect(`/notes/books/${chapter.book_id}`);
  }));

  // GET /notes/asset-picker/projects — bounded project search for the future
  // browser picker. Keep this before /:id so asset-picker is never a note ID.
  router.get('/asset-picker/projects', asyncRoute(async (req, res, next) => {
    try {
      const query = parseRequiredPickerQuery(req.query.q);
      const limit = parsePickerLimit(req.query.limit, { defaultValue: 20, max: 20 });
      const cursor = parsePickerCursor(req.query.cursor);
      const result = await assetPicker.projects({ query, limit, cursor });
      return res.json({
        items: result.rows.map(toPickerProject),
        nextCursor: result.nextCursor,
      });
    } catch (err) {
      return handlePickerError(err, res, next);
    }
  }));

  // GET /notes/asset-picker/assets — bounded project-scoped asset search.
  router.get('/asset-picker/assets', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseCanonicalPositiveInteger(req.query.projectId, 'projectId');
      const query = parseOptionalPickerQuery(req.query.q);
      const limit = parsePickerLimit(req.query.limit, { defaultValue: 25, max: 25 });
      const cursor = parsePickerCursor(req.query.cursor);
      const project = await projectService.find(projectId);
      if (!project) {
        return res.status(404).json({ status: 'error', message: 'Project not found.' });
      }

      const result = await assetPicker.assets({ projectId, query, limit, cursor });
      const ids = result.rows.map(asset => asset.id);
      const thumbnails = await buildNoteAssetThumbnails(ids, await assetReads.named(ids), {
        tags, nsfwFilterSettingsService, projectImageSettingsService,
      });
      return res.json({
        project: toPickerProject(project),
        items: result.rows.map(asset => ({
          ...toPickerAsset(asset), thumbnail: thumbnails.get(asset.id),
        })),
        nextCursor: result.nextCursor,
      });
    } catch (err) {
      return handlePickerError(err, res, next);
    }
  }));

  // ─── Page deletion recovery ──────────────────────────────────────────────
  // Registered before the dynamic Note routes. JSON only, and never cached: the
  // status read is the one place an Undo action token leaves the server.

  // GET /notes/page-deletions?chapterId=:id or ?bookId=:id — this owner's active
  // deletions directly inside one parent, newest first, without tokens.
  router.get('/page-deletions', preventPageDeletionCaching, asyncRoute(async (req, res) => {
    const query = req.query || {};
    const hasChapterId = Object.hasOwn(query, 'chapterId');
    const hasBookId = Object.hasOwn(query, 'bookId');
    const parentId = parseId(hasChapterId ? query.chapterId : query.bookId);
    if (hasChapterId === hasBookId || parentId === null) {
      return res.status(422).json({
        status: 'error', code: 'PARENT_INVALID', message: 'Name one Book or one Chapter.',
      });
    }
    const parent = hasChapterId
      ? { kind: 'chapter', id: parentId, url: `/notes/chapters/${parentId}` }
      : { kind: 'book', id: parentId, url: `/notes/books/${parentId}` };

    try {
      const ownerKey = resolvePageDeletionOwnerKey(res);
      const { deletions, hasMore } = ownerKey
        ? await noteService.listNoteDeletionUndos({
          ownerKey, ...(hasChapterId ? { chapterId: parentId } : { bookId: parentId }),
        })
        : { deletions: [], hasMore: false };
      return res.json({
        status: 'success',
        parent,
        hasMore,
        deletions: deletions.map((deletion) => ({
          deletionId: deletion.deletionId,
          status: deletion.status,
          title: deletion.title,
          createdAt: deletion.createdAt,
          expiresAt: deletion.expiresAt,
          page: { id: deletion.noteId, url: `/notes/${deletion.noteId}` },
          statusUrl: pageDeletionStatusUrl(deletion.deletionId),
        })),
      });
    } catch (err) {
      return sendPageDeletionFailure(req, res, err);
    }
  }));

  // GET /notes/page-deletions/:deletionId — one owned deletion, with an action
  // token only while it can still be undone. An owned record of any state also
  // proves that its Delete committed, which settles a lost Delete response.
  router.get('/page-deletions/:deletionId', preventPageDeletionCaching, asyncRoute(async (req, res) => {
    try {
      const ownerKey = resolvePageDeletionOwnerKey(res);
      if (!ownerKey) throw new NoteDeletionUndoError('UNDO_UNAVAILABLE');
      const receipt = await noteService.getNoteDeletionUndo(req.params.deletionId, { ownerKey });
      if (receipt.status === 'restored') return res.json(pageDeletionResponse(receipt));
      if (receipt.status === 'available') {
        const action = await noteService.issueNoteDeletionUndoAction(req.params.deletionId, { ownerKey });
        const undoToken = await nativePageUndo.token(req, {
          deletionId: action.deletionId, ownerKey, noteId: action.noteId, expiresAt: action.expiresAt,
        });
        if (typeof undoToken !== 'string') throw new NoteDeletionUndoError('UNDO_UNAVAILABLE');
        return res.json({ ...pageDeletionResponse(action), undoToken });
      }
      return res.status(410).json({
        ...pageDeletionResponse(receipt), code: 'UNDO_EXPIRED', message: PAGE_DELETION_UNDO_MESSAGES.UNDO_EXPIRED,
      });
    } catch (err) {
      return sendPageDeletionFailure(req, res, err);
    }
  }));

  // POST /notes/page-deletions/:deletionId/restore — one attempt per request. The
  // token is read from the CSRF-protected body only.
  router.post('/page-deletions/:deletionId/restore', preventPageDeletionCaching, asyncRoute(async (req, res) => {
    let ownerKey = null;
    let restored;
    try {
      ownerKey = resolvePageDeletionOwnerKey(res);
      if (!ownerKey) throw new NoteDeletionUndoError('UNDO_UNAVAILABLE');
      // The native owner verifies the token against the receipt's immutable
      // identity first; the restore then requires that same receipt.
      const receipt = await noteService.getNoteDeletionUndo(req.params.deletionId, { ownerKey });
      const identity = { deletionId: receipt.deletionId, ownerKey, noteId: receipt.noteId, expiresAt: receipt.expiresAt };
      if (!await nativePageUndo.verify(req, identity, req.body?.undoToken)) throw new NoteDeletionUndoError('UNDO_UNAVAILABLE');
      restored = await noteService.restoreDeletedNote(req.params.deletionId, {
        ownerKey, verifiedReceipt: { noteId: receipt.noteId, expiresAt: receipt.expiresAt },
      });
    } catch (err) {
      // Reached only with a valid token: the service checks it first. The receipt
      // tells the caller where the Page is, while the code says this call did not
      // restore it.
      if (err?.code === 'UNDO_ALREADY_RESTORED') {
        let details = {};
        try {
          const { page, parent, restoredAt } = pageDeletionResponse(
            await noteService.getNoteDeletionUndo(req.params.deletionId, { ownerKey }),
          );
          details = { page, parent, restoredAt };
        } catch { /* The refusal stands without its details. */ }
        return sendPageDeletionFailure(req, res, err, details);
      }
      return sendPageDeletionFailure(req, res, err);
    }
    return res.json({
      status: 'restored',
      message: 'Page restored.',
      deletionId: restored.deletionId,
      page: { id: restored.noteId, url: `/notes/${restored.noteId}` },
      parent: pageDeletionParent(restored),
      restoredAt: restored.restoredAt,
    });
  }));

  // ─── Keyed creation ──────────────────────────────────────────────────────
  // Keyed delivery shared by both Page creation route families, whose types
  // require a key: an unkeyed request is answered 428 before any domain work.
  // A keyed one goes through the shared receipt contract, with the existing
  // created-Page JSON fields added to the shared body. The created Page's
  // activity is recorded here, after the first confirmed commit only.
  function deliverPageCreation(req, res, {
    operationType, scope, wantsJson, fallbackLocation, presentPage, nativeRender = null,
  }) {
    if (!creationOperationOrchestrator) {
      return sendCreationDisposition(req, res, { disposition: 'unavailable' }, { native: wantsJson ? null : {} });
    }
    return runNativeCreationDelivery({
      orchestrator: creationOperationOrchestrator,
      req, res, operationType, scope,
      input: separateCreationTransport(req.body || {}),
      deliverNatively,
      native: wantsJson ? null : { fallbackLocation, ...(nativeRender ? { render: nativeRender } : {}) },
      presentation: (disposition) => keyedPageCreationPresentation(disposition, presentPage),
      afterDelivery: (disposition) => {
        if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
        if (disposition.result?.state !== 'available') return;
        noteService.recordNoteCreatedActivity(disposition.result.result);
      },
    });
  }

  // A keyed request whose target cannot even be named: nothing is admitted.
  function refuseKeyedTarget(req, res, wantsJson, fields) {
    const extracted = extractCreationTicket(req);
    const disposition = extracted.error
      ? { disposition: 'ticket-invalid', code: extracted.error }
      : { disposition: 'input-invalid', fields };
    return sendCreationDisposition(req, res, disposition, { native: wantsJson ? null : {} });
  }

  // ─── Project-scoped Page creation (Project Detail, WP6.2) ────────────────
  // The route's Project is authoritative: it is always the Page's one direct
  // Project connection, a submitted project value may only repeat it, and every
  // selected Asset must belong to it. The location is the Move Page-style
  // `targetContainer` (`book:<id>` | `chapter:<id>`). Core checks the host and
  // writes the Page with everything of it in the creation operation's one
  // completion transaction, so a refusal at any point leaves no Page and no
  // connection behind.
  //
  // POST /notes/projects/:projectId — Create a Page connected to this Project.
  // Registered before the dynamic Note routes. The operation type requires a
  // creation key (note-creation-operations.js): an unkeyed request is
  // answered 428, or 404 where the Project id cannot be parsed.
  router.post('/projects/:projectId', asyncRoute(async (req, res, next) => {
    const wantsJson = req.accepts(['html', 'json']) === 'json';
    const projectId = parseId(req.params.projectId);
    const sendProjectNotFound = () => (wantsJson
      ? res.status(404).json({
        status: 'error', code: 'PROJECT_NOT_FOUND', message: 'This project is no longer available.',
      })
      : next(createNotFound()));

    try {
      if (projectId === null) {
        if (extractCreationTicket(req).present) {
          return refuseKeyedTarget(req, res, wantsJson, { projectId: 'This project is not available.' });
        }
        return sendProjectNotFound();
      }
      // A keyed delivery is decided by its receipt, not by the Project's
      // current state: a committed Note replays even after its Project was
      // archived or deleted, and an unexecuted one is refused (or created) by
      // Core inside the completion transaction.
      return await deliverPageCreation(req, res, {
        operationType: PROJECT_NOTE_CREATE_OPERATION,
        scope: projectNoteCreationScope(projectId),
        wantsJson,
        fallbackLocation: `/projects/${projectId}`,
        presentPage: (page, { replayed }) => ({
          message: replayed ? `Note “${page.title}” was already created.` : `Note “${page.title}” created.`,
          page: {
            id: page.id, title: page.title, bookId: page.bookId, chapterId: page.chapterId, url: page.url,
            projectIds: page.projectIds, assetIds: page.assetIds,
          },
          project: { id: projectId, url: `/projects/${projectId}` },
          values: { title: '', content: '' },
        }),
      });
    } catch (err) {
      return next(err);
    }
  }));

  // GET /notes/projects/:projectId/new — The closed Create Note dialog alone,
  // which Project Detail mounts on demand (WP6.4). It is the shared Notes form
  // with two Project Detail differences: a required, always-visible Note
  // location (the Move Page destinations, nothing preselected) replaces Book
  // contents, and the route's Project is the one fixed, locked connection, so
  // only that Project's Assets are offered. Its submit target is the WP6.2
  // POST above, which enforces the same Project on the server.
  router.get('/projects/:projectId/new', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseId(req.params.projectId);
      const project = projectId === null ? null : await projectService.find(projectId);
      if (!project) return next(createNotFound());

      const fixedProject = toProjectOption(project);
      const values = { ...emptyFormValues(), projectIds: [project.id], targetContainer: '' };
      const noteCreateForm = {
        ...await buildNoteFormModel({
          assetReads, assetPicker, tags, nsfwFilterSettingsService, projectImageSettingsService,
          appName,
          note: null,
          values,
          projects: [fixedProject],
          errors: {},
          action: 'Create',
          submitUrl: `/notes/projects/${project.id}`,
          moveTargets: await bookService.listBooksWithChapters(),
        }),
        location: true,
        lockedProject: fixedProject,
      };
      return res.render('notes/project-create-dialog.njk', { appName, noteCreateForm });
    } catch (err) {
      return next(err);
    }
  }));

  // ─── Project-specific Related Notes order (WP7.2) ────────────────────────
  // Both routes read the one authoritative Related Notes read model, so the
  // order they report is exactly the order Project Detail renders. The order
  // is a Project Detail presentation only: Notes hierarchy ordering and other
  // Projects' orders are never written. Archived Projects follow the existing
  // Related Notes policy and are not refused.
  const sendProjectUnavailable = (res) => res.status(404).json({
    status: 'error', code: 'PROJECT_NOT_FOUND', message: 'This project is no longer available.',
  });

  // GET /notes/projects/:projectId/order — the current effective order, as the
  // snapshot a reorder submits back as `expectedNoteIds`. Never writes.
  router.get('/projects/:projectId/order', asyncRoute(async (req, res, next) => {
    try {
      const projectId = parseId(req.params.projectId);
      const project = projectId === null ? null : await projectService.find(projectId);
      if (!project) return sendProjectUnavailable(res);
      const { notes } = await noteService.listRelatedNotesForProject(project.id, { texts: false });
      return res.json({ status: 'success', ...relatedOrderResponse(project, notes) });
    } catch (err) {
      if (err instanceof ProjectNotFoundError) return sendProjectUnavailable(res);
      return next(err);
    }
  }));

  // POST /notes/projects/:projectId/order — save a complete order. Body:
  // `{ expectedNoteIds, orderedNoteIds }` (JSON arrays of Note IDs; canonical
  // digit strings are accepted for form posts). 422 for malformed input or a
  // non-permutation, 409 with the current order for a stale snapshot.
  router.post('/projects/:projectId/order', asyncRoute(async (req, res) => {
    const projectId = parseId(req.params.projectId);
    if (projectId === null) return sendProjectUnavailable(res);

    let project;
    let outcome;
    try {
      const submission = parseRelatedOrderSubmission(req.body);
      project = await projectService.find(projectId);
      if (!project) return sendProjectUnavailable(res);
      outcome = await noteService.reorderRelatedNotesForProject(projectId, submission);
    } catch (err) {
      if (err instanceof ProjectNotFoundError) return sendProjectUnavailable(res);
      if (err instanceof NoteValidationError) return sendChapterValidation(res, err);
      if (err instanceof NoteRelatedOrderStaleError) {
        try {
          const { notes } = await noteService.listRelatedNotesForProject(projectId, { texts: false });
          return res.status(409).json({
            status: 'error',
            code: err.code,
            message: 'Related notes changed since this order was opened. Review the current order and try again.',
            ...relatedOrderResponse(project, notes),
          });
        } catch (readError) {
          if (readError instanceof ProjectNotFoundError) return sendProjectUnavailable(res);
          return sendChapterFailure(req, res, 'note.related_order_failed',
            'The note order could not be saved.', readError, 'RELATED_NOTES_ORDER_FAILED');
        }
      }
      return sendChapterFailure(req, res, 'note.related_order_failed',
        'The note order could not be saved.', err, 'RELATED_NOTES_ORDER_FAILED');
    }
    return res.json({
      status: 'success',
      message: 'Note order saved.',
      changed: outcome.changed,
      ...relatedOrderResponse(project, outcome.notes),
    });
  }));

  // GET /notes/new?chapterId=:chapterId or ?bookId=:bookId — Create form
  router.get('/new', asyncRoute(async (req, res, next) => {
    const query = req.query || {};
    const hasChapterId = Object.hasOwn(query, 'chapterId');
    const hasBookId = Object.hasOwn(query, 'bookId');
    if (hasChapterId === hasBookId) return next(createNotFound());

    const chapterId = hasChapterId ? parseId(query.chapterId) : null;
    const bookId = hasBookId ? parseId(query.bookId) : null;
    if ((hasChapterId && chapterId === null) || (hasBookId && bookId === null)) {
      return next(createNotFound());
    }

    // WP04A-4: `resumeOperation` (an operation id from the native recovery
    // page, never a ticket) resumes that earlier submission for verification.
    const resumeOperationId = typeof query.resumeOperation === 'string' ? query.resumeOperation : null;
    if (Object.hasOwn(query, 'resumeOperation') && resumeOperationId === null) return next(createNotFound());

    try {
      const { chapter, book } = await pageParent({ chapterId, bookId });
      const bookContents = await bookService.listBookContents(book.id);
      const nativeCreation = await prepareStandalonePageCreation(req, res, {
        scope: notePageCreationScope(hasChapterId ? { chapterId } : { bookId }),
        resumeOperationId,
      });
      return await renderNoteCreate(req, res, withNativeCreation(nativeCreation, await buildNoteFormModel({
        assetReads, assetPicker, tags, nsfwFilterSettingsService, projectImageSettingsService,
        appName,
        book,
        chapter,
        note: null,
        values: emptyFormValues({
          chapterId: hasChapterId ? chapterId : undefined,
          bookId: hasBookId ? bookId : undefined,
        }),
        projects: await listProjectOptions(projectService),
        errors: {},
        action: 'Create',
        submitUrl: '/notes',
        bookContents,
        navCurrentChapterId: chapter ? chapter.id : null,
      })));
    } catch (err) {
      if (err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) {
        return next(createNotFound());
      }
      return next(err);
    }
  }));

  // ─── Standalone New Page creation identity (WP04A-4, WP04A-F1) ───────────
  // The standalone New Page (/notes/new, the Book or Chapter Detail page with
  // its New Page dialog rendered open) is the one Notes creation form that can
  // be submitted without script.
  //
  // WP04A-F1: an ordinary visit issues nothing. With script the shared
  // creation controller owns every submission (its own ticket, after
  // discovery), so a visit leaves no unused operation behind and no rendered
  // ticket is ever retired by script. Without script the form's Create is a
  // deliberate preparation first (`formaction` POST /notes/new/prepare, which
  // never creates): it shows the entered values again with the form's own
  // fresh deliver-capable ticket in a hidden `_creationOperation`, and the
  // next Create sends it to POST /notes.
  //
  // Preparation issues only through the exclusive check-and-issue
  // (one writer transaction of the native ticket job): while this owner
  // has, for the same parent, an admitted unresolved submission or an issued
  // and still deliverable one (whose original request may still be
  // travelling), no ticket is issued. The form says so, keeps the draft, and
  // links the Submissions page (Check, Cancel, or resume an admitted one for
  // verification); Create prepares again afterwards. A failed check never
  // clears issuance.
  //
  // Modes: `unprepared` (no ticket; Create prepares), `fresh` (issued for
  // this render, never sent), `retained` (the original ticket kept after an
  // outcome that allows retrying it exactly) and `verify` (the
  // verification-only recovery ticket of a resumed one).
  const STANDALONE_PREPARE_PATH = '/notes/new/prepare';
  const STANDALONE_FENCE_NOTICE = 'An earlier New Page submission here is not resolved yet, and it may still create a Page. Review it on the Submissions page (check its result, cancel it, or resume it), then choose Create again.';
  const STANDALONE_READY_NOTICE = 'This form is ready to create the Page. Check your values, then choose Create.';

  function standaloneRecoveryLocation(scope) {
    const query = new URLSearchParams({ operationType: NOTE_PAGE_CREATE_OPERATION, scope });
    return `${CREATION_RECOVERY_PATH}?${query.toString()}`;
  }

  async function prepareStandalonePageCreation(req, res, {
    scope, resumeOperationId = null, retainedTicket = null, notice = null, fresh = true, prepare = false, readyNotice = null,
  }) {
    if (!creationOperationOrchestrator) return null;
    const recoveryUrl = standaloneRecoveryLocation(scope);
    // WP04A-F3: `operationId` is the non-secret association of the
    // operation a rendered ticket names (data-native-creation-operation).
    // With script, takeover keeps it after removing the ticket field and
    // recovers that operation's own disposition (app-dialogs.js).
    const model = (fields) => ({
      ticket: null, operationId: null, mode: null, verification: false, recoveryUrl, prepareUrl: null, notice, noticeTone: 'warning', ...fields,
    });
    res.set('Cache-Control', 'no-store');
    const context = { orchestrator: creationOperationOrchestrator, req, res, operationType: NOTE_PAGE_CREATE_OPERATION, scope };
    if (retainedTicket) {
      const verification = retainedTicket.startsWith('ccr1.');
      const operationId = await nativeCreationTicketOperationId({ ...context, ticket: retainedTicket });
      return model({ ticket: retainedTicket, operationId, mode: verification ? 'verify' : 'retained', verification });
    }
    if (resumeOperationId !== null) {
      const prepared = await prepareNativeCreationForm({ ...context, resumeOperationId });
      if (prepared.ok) {
        return model({
          ticket: prepared.ticket, operationId: prepared.operationId, mode: 'verify', verification: true, noticeTone: 'info',
          notice: notice || 'Re-enter the original submission. CreatorCrate checks the values against what it received, and creates nothing unless they match.',
        });
      }
      // WP04A-F3: a resume that issues no ticket still names its operation.
      const association = /^[0-9a-f]{32}$/.test(resumeOperationId) ? resumeOperationId : null;
      if (prepared.unverifiable) {
        return model({ operationId: association, notice: 'The original submission may still complete. Its values are not recorded, so it cannot be resumed here. Check it or cancel it on the Submissions page.' });
      }
      const outcome = prepared.disposition?.disposition;
      return model({
        operationId: association,
        notice: outcome === 'committed'
          ? 'That submission was already created. Open it from the Submissions page.'
          : 'That submission cannot be resumed here. Its outcome is shown on the Submissions page.',
      });
    }
    if (!fresh) return model({});
    const unprepared = (fields = {}) => model({ mode: 'unprepared', prepareUrl: STANDALONE_PREPARE_PATH, ...fields });
    // An ordinary visit: nothing is issued until a native Create prepares.
    if (!prepare) return unprepared();
    const prepared = await prepareNativeCreationForm({ ...context, exclusive: true });
    if (prepared.ok) {
      return model({
        ticket: prepared.ticket, operationId: prepared.operationId, mode: 'fresh',
        ...(readyNotice ? { notice: notice ? `${notice} ${readyNotice}` : readyNotice, noticeTone: notice ? 'warning' : 'info' } : {}),
      });
    }
    if (prepared.unresolved) return unprepared({ notice: STANDALONE_FENCE_NOTICE });
    const { message } = creationDispositionHttp(prepared.disposition, { purpose: 'issue' });
    return unprepared({ notice: `This form cannot create a Page right now: ${message}` });
  }

  function withNativeCreation(nativeCreation, formModel) {
    return nativeCreation ? { ...formModel, nativeCreation } : formModel;
  }

  // How a native (non-JSON) keyed POST /notes outcome other than a confirmed
  // creation is shown: the standalone form again, with the submitted draft,
  // field messages, what happened, and the ticket that outcome allows:
  //   retained — nothing was created and the same submission may still be
  //     sent exactly (unused ticket after a malformed request, an accepted
  //     one rolled back, busy, still processing, unknown, or values that do
  //     not match what the original bound);
  //   fresh — this submission ended without creating anything (a definitive
  //     refusal, a confirmed cancellation, an unused key that expired), so a
  //     corrected or repeated draft is a new intentional creation;
  //   none — no ticket the form could use (missing, invalid, for another
  //     target, from another database timeline): the Submissions page
  //     resolves it first.
  const NATIVE_PAGE_TICKET_POLICY = Object.freeze({
    'input-invalid': 'retained',
    'execution-failed': 'retained',
    contention: 'retained',
    processing: 'retained',
    'outcome-unknown': 'retained',
    'payload-mismatch': 'retained',
    unverified: 'retained',
    'recovery-required': 'retained',
    rejected: 'fresh',
    closed: 'fresh',
    expired: 'fresh',
  });
  const NATIVE_PAGE_MESSAGES = Object.freeze({
    'input-invalid': 'The Page was not created because the submission could not be accepted as sent. Correct it and create again.',
    'execution-failed': 'The Page was not created. Your values are kept here; Create again to retry the same submission.',
    contention: 'CreatorCrate was busy, so nothing was changed. Create again to retry the same submission.',
    processing: 'This submission is still being processed. Create again shortly to check it, or review it on the Submissions page.',
    'outcome-unknown': 'Could not confirm whether the Page was created. Create again to retry the same submission, or review it on the Submissions page.',
    'payload-mismatch': 'This form was already submitted with different values, so nothing new was created. Restore the values you submitted, or review that submission on the Submissions page before creating another Page.',
    unverified: 'CreatorCrate has not received the original submission yet, so these values were not checked. Review it on the Submissions page.',
    'recovery-required': 'This submission needs recovery. Review it on the Submissions page.',
    closed: 'That submission was cancelled, so it did not run and nothing was created. Create submits your values as a new Page.',
    expired: 'This form expired before it was sent, so nothing was created. Create submits your values as a new Page.',
    'key-required': 'This form was sent without its creation key, so nothing was created. Review earlier submissions on the Submissions page, then open New Page again.',
  });

  function nativePageCreationRender(req, res, { body, hasChapterId, chapterId, bookId, scope, submittedTicket }) {
    // Preparing the next form may ask the native owner, so the outcome
    // renders asynchronously. The returned promise is always defined, so
    // sendCreationDisposition cannot see whether anything rendered: the
    // explicit handled flag decides the error-page fallback here, and a
    // response already started is never rendered twice.
    return async (disposition, { status, message }) => {
      try {
        const handled = await renderNativePageOutcome(disposition, { status, message });
        if (handled === true || res.headersSent) return undefined;
        return res.render('error.njk', { status, message: message || 'Created.' });
      } catch (error) {
        return req.next(error);
      }
    };
    async function renderNativePageOutcome(disposition, { status, message }) {
      const kind = disposition.disposition;
      let chapter;
      let book;
      try {
        ({ chapter, book } = await pageParent({ chapterId, bookId }));
      } catch (err) {
        if (err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) return false;
        throw err;
      }
      // WP04A-F1: a `fresh` outcome prepares the next form through the same
      // exclusive check-and-issue as a native Create on an unprepared form.
      const policy = NATIVE_PAGE_TICKET_POLICY[kind] ?? 'none';
      const text = kind === 'rejected'
        ? (disposition.message || 'The Page was not created. Correct it and create again.')
        : (NATIVE_PAGE_MESSAGES[kind] || message || 'The Page was not created.');
      const fields = disposition.fields && typeof disposition.fields === 'object' ? disposition.fields : {};
      const nativeCreation = await prepareStandalonePageCreation(req, res, {
        scope,
        retainedTicket: policy === 'retained' ? submittedTicket : null,
        fresh: policy === 'fresh',
        prepare: policy === 'fresh',
        notice: text,
      }) ?? { ticket: null, mode: null, verification: false, recoveryUrl: null, prepareUrl: null, notice: text, noticeTone: 'warning' };
      // The outcome is what the user is told first, even where a fresh
      // form could not be issued (the fence's or issuance's own words follow).
      if (nativeCreation.notice !== text) nativeCreation.notice = `${text} ${nativeCreation.notice}`;
      await renderStandaloneDraft(req, res, {
        body, hasChapterId, chapterId, bookId, book, chapter, nativeCreation, errors: fields, status,
      });
      return true;
    }
  }

  // The standalone New Page shown again with a submitted draft (a native
  // outcome, or a native preparation): the values exactly as received.
  async function renderStandaloneDraft(req, res, {
    body, hasChapterId, chapterId, bookId, book, chapter, nativeCreation, errors, status = 200,
  }) {
    const bookContents = await bookService.listBookContents(book.id);
    const values = buildFormValues(body, {
      chapterId: hasChapterId ? chapterId : undefined,
      bookId: hasChapterId ? undefined : bookId,
    });
    return renderNoteCreate(req, res, withNativeCreation(nativeCreation, await buildNoteFormModel({
      assetReads, assetPicker, tags, nsfwFilterSettingsService, projectImageSettingsService,
      appName,
      book,
      chapter,
      note: null,
      values,
      baselineValues: emptyFormValues({
        chapterId: hasChapterId ? chapterId : undefined,
        bookId: hasChapterId ? undefined : bookId,
      }),
      projects: await listProjectOptions(projectService),
      errors,
      action: 'Create',
      submitUrl: '/notes',
      bookContents,
      navCurrentChapterId: chapter ? chapter.id : null,
    })), status);
  }

  // POST /notes/new/prepare — WP04A-F1: the deliberate native preparation of
  // the standalone New Page (its Create's `formaction` while the form holds
  // no ticket; script removes it). Never creates, never delivers: it shows
  // the submitted draft again with either the form's own fresh ticket
  // (exclusive check-and-issue) or, while an earlier submission for this
  // parent could still create, the Submissions page and no ticket.
  router.post('/new/prepare', asyncRoute(async (req, res, next) => {
    const body = req.body || {};
    const hasChapterId = Object.hasOwn(body, 'chapterId');
    const hasBookId = Object.hasOwn(body, 'bookId');
    const chapterId = hasChapterId ? parseId(body.chapterId) : null;
    const bookId = hasBookId ? parseId(body.bookId) : null;
    if (hasChapterId === hasBookId || (hasChapterId && chapterId === null) || (hasBookId && bookId === null)) {
      return next(createNotFound());
    }
    try {
      const { chapter, book } = await pageParent({ chapterId, bookId });
      const nativeCreation = await prepareStandalonePageCreation(req, res, {
        scope: notePageCreationScope(hasChapterId ? { chapterId } : { bookId }),
        prepare: true,
        readyNotice: STANDALONE_READY_NOTICE,
      });
      if (!nativeCreation) return next(createNotFound());
      return await renderStandaloneDraft(req, res, {
        body, hasChapterId, chapterId, bookId, book, chapter, nativeCreation, errors: {},
      });
    } catch (err) {
      if (err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) {
        return next(createNotFound());
      }
      return next(err);
    }
  }));

  // POST /notes — Create a note with independent project and asset associations.
  // The creation key (operation `notes.page.create`, scope = the submitted
  // Book or Chapter) is required: an unkeyed request is answered 428 and
  // creates nothing. A native (non-JSON) outcome other than a confirmed
  // creation renders the standalone form again (nativePageCreationRender).
  router.post('/', asyncRoute(async (req, res, next) => {
    const body = req.body || {};
    const hasChapterId = Object.hasOwn(body, 'chapterId');
    const hasBookId = Object.hasOwn(body, 'bookId');
    const wantsJson = req.accepts(['html', 'json']) === 'json';
    const chapterId = hasChapterId ? parseId(body.chapterId) : null;
    const bookId = hasBookId ? parseId(body.bookId) : null;
    if (hasChapterId === hasBookId
      || (hasChapterId && chapterId === null) || (hasBookId && bookId === null)) {
      if (extractCreationTicket(req).present) {
        return refuseKeyedTarget(req, res, wantsJson, {
          [hasChapterId ? 'chapterId' : 'bookId']: 'This Page needs one valid Book or Chapter.',
        });
      }
      if (wantsJson) {
        return res.status(422).json({
          status: 'error', code: 'PAGE_PARENT_INVALID', message: 'This Page needs one valid Book or Chapter.',
        });
      }
      return next(createNotFound());
    }

    try {
      const scope = notePageCreationScope(hasChapterId ? { chapterId } : { bookId });
      const extracted = extractCreationTicket(req);
      return await deliverPageCreation(req, res, {
        operationType: NOTE_PAGE_CREATE_OPERATION,
        scope,
        wantsJson,
        fallbackLocation: hasChapterId ? `/notes/chapters/${chapterId}` : `/notes/books/${bookId}`,
        nativeRender: nativePageCreationRender(req, res, {
          body, hasChapterId, chapterId, bookId, scope,
          submittedTicket: extracted.present && !extracted.error ? extracted.ticket : null,
        }),
        presentPage: (page, { replayed }) => ({
          message: replayed ? `Page “${page.title}” was already created.` : `Page “${page.title}” created.`,
          page: {
            id: page.id, title: page.title, bookId: page.bookId, chapterId: page.chapterId, url: page.url,
          },
          values: { title: '', content: '' },
        }),
      });
    } catch (err) {
      return next(err);
    }
  }));

  // POST /notes/:id/move - move a Page to another Book or Chapter.
  // Registered before the dynamic Note routes.
  router.post('/:id/move', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    const wantsJson = req.accepts(['html', 'json']) === 'json';
    if (id === null) {
      return wantsJson ? sendPageUnavailable(res) : next(createNotFound());
    }

    let source;
    let label;
    let moved;
    try {
      const target = parseMoveTarget(req.body || {});
      // Read before the write, so a failure here can never follow a committed move.
      if (wantsJson) {
        source = await noteService.getNote(id);
        label = await moveDestinationLabel(target);
      }
      moved = target.kind === 'chapter'
        ? await noteService.moveNoteToChapter(id, target.id)
        : await noteService.moveNote(id, { bookId: target.id });
    } catch (err) {
      if (err instanceof NoteValidationError) {
        if (wantsJson) {
          return res.status(422).json({
            status: 'error',
            code: err.code || 'MOVE_TARGET_INVALID',
            message: 'Choose a valid Book or Chapter destination.',
          });
        }
        err.status = 422;
        return next(err);
      }
      if (err instanceof NoteNotFoundError
        || err instanceof ChapterNotFoundError
        || err instanceof BookNotFoundError) {
        return wantsJson ? sendPageUnavailable(res, err) : next(createNotFound());
      }
      if (wantsJson) {
        return sendChapterFailure(req, res, 'note.move_failed', 'The Page could not be moved.', err, 'PAGE_OPERATION_FAILED');
      }
      return next(err);
    }
    const destinationUrl = moved.chapter_id === null
      ? `/notes/books/${moved.book_id}`
      : `/notes/chapters/${moved.chapter_id}`;
    if (!wantsJson) return res.redirect(destinationUrl);
    // The Edit Page dialog stays on Page Detail and keeps its draft, so this
    // carries the saved location only, never the Page's fields.
    const changed = source.book_id !== moved.book_id || source.chapter_id !== moved.chapter_id;
    return res.json({
      status: 'success',
      message: changed ? `Page moved to ${label}.` : `This Page is already in ${label}.`,
      changed,
      page: { id: moved.id, bookId: moved.book_id, chapterId: moved.chapter_id, url: `/notes/${moved.id}` },
      destination: {
        container: moved.chapter_id === null ? `book:${moved.book_id}` : `chapter:${moved.chapter_id}`,
        kind: moved.chapter_id === null ? 'book' : 'chapter',
        label,
        url: destinationUrl,
      },
    });
  }));

  async function renderNoteDetail(res, { note, chapter, book }, { values = noteToFormValues(note), errors = {}, open = false, status = 200 } = {}) {
    const [decoratedBook] = await withBookPrimaryImageNsfwBlur(
      await resolveBookPrimaryImageMedia(await bookPrimaryImageService.attachPrimaryImages([book]), managedMediaService),
      {
        assetReads,
        tags,
        filterEnabled: nsfwFilterSettingsService.isEnabled(),
      },
    );
    const bookContents = await bookService.listBookContents(book.id);
    const chapterOptions = await bookService.listBooksWithChapters();
    const noteEditForm = await buildNoteFormModel({
      assetReads, assetPicker, tags, nsfwFilterSettingsService, projectImageSettingsService,
      appName, book: decoratedBook, chapter, note, values, errors,
      baselineValues: noteToFormValues(note),
      projects: await listProjectOptions(projectService),
      action: 'Edit', submitUrl: `/notes/${note.id}`,
      moveTargets: chapterOptions, bookContents, navCurrentPageId: note.id,
    });
    return res.status(status).render('notes/detail.njk', {
      appName, book: decoratedBook, chapter, note, bookContents, chapterOptions,
      contentHtml: markdownRenderer.renderMarkdown(note.content, {
        suppressLeadingH1Matching: note.title,
      }),
      projects: await resolveAssociatedProjects(note, projectService),
      assets: await resolveAssociatedAssets(note, assetReads),
      revisions: (await noteService.listNoteRevisions(note.id)).map((revision) => ({
        id: revision.id,
        createdAt: revision.created_at,
      })),
      navCurrentPageId: note.id, noteEditForm, noteEditDialogOpen: open,
    });
  }

  async function renderNoteRevision(res, { note, chapter, book, revision }, { notice = null, status = 200 } = {}) {
    const [decoratedBook] = await withBookPrimaryImageNsfwBlur(
      await resolveBookPrimaryImageMedia(await bookPrimaryImageService.attachPrimaryImages([book]), managedMediaService),
      {
        assetReads,
        tags,
        filterEnabled: nsfwFilterSettingsService.isEnabled(),
      },
    );
    return res.status(status).render('notes/revision.njk', {
      appName,
      book: decoratedBook,
      chapter,
      note,
      revision,
      notice,
      bookContents: await bookService.listBookContents(book.id),
      navCurrentPageId: note.id,
      contentHtml: markdownRenderer.renderMarkdown(revision.content, {
        suppressLeadingH1Matching: revision.title,
      }),
      projects: await resolveHistoricalProjects(revision.projectIds, projectService),
      assets: await resolveHistoricalAssets(revision.assetIds, assetReads),
    });
  }

  // Historical Note routes precede the current Note detail route.
  router.get('/:id/revisions/:revisionId', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    const revisionId = parseId(req.params.revisionId);
    if (id === null || revisionId === null) return next(createNotFound());

    try {
      const hierarchy = await loadNoteHierarchy(id);
      const revision = await noteService.getNoteRevision(id, revisionId);
      return await renderNoteRevision(res, { ...hierarchy, revision });
    } catch (err) {
      if (err instanceof NoteNotFoundError
        || err instanceof NoteRevisionNotFoundError
        || err instanceof ChapterNotFoundError
        || err instanceof BookNotFoundError) {
        return next(createNotFound());
      }
      return next(err);
    }
  }));

  router.post('/:id/revisions/:revisionId/restore', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    const revisionId = parseId(req.params.revisionId);
    if (id === null || revisionId === null) return next(createNotFound());

    try {
      await noteService.restoreNoteRevision(id, revisionId);
    } catch (err) {
      if (err instanceof NoteNotFoundError || err instanceof NoteRevisionNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof NoteRevisionAssociationUnavailableError) {
        try {
          const hierarchy = await loadNoteHierarchy(id);
          const revision = await noteService.getNoteRevision(id, revisionId);
          return await renderNoteRevision(res, { ...hierarchy, revision }, {
            status: 409,
            notice: {
              variant: 'error',
              text: 'This revision cannot be restored because one or more linked Projects or Assets are unavailable. The current Page was not changed.',
            },
          });
        } catch (renderError) {
          if (renderError instanceof NoteNotFoundError
            || renderError instanceof NoteRevisionNotFoundError
            || renderError instanceof ChapterNotFoundError
            || renderError instanceof BookNotFoundError) {
            return next(createNotFound());
          }
          return next(renderError);
        }
      }
      return next(err);
    }
    return res.redirect(`/notes/${id}`);
  }));

  // GET /notes/:id — Note detail
  router.get('/:id', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return next(createNotFound());
    }

    try {
      const { note, chapter, book } = await loadNoteHierarchy(id);
      return await renderNoteDetail(res, { note, chapter, book });
    } catch (err) {
      if (err instanceof NoteNotFoundError || err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) {
        return next(createNotFound());
      }
      return next(err);
    }
  }));

  // GET /notes/:id/edit — Edit form
  router.get('/:id/edit', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return next(createNotFound());
    }

    try {
      const { note, chapter, book } = await loadNoteHierarchy(id);
      return await renderNoteDetail(res, { note, chapter, book }, { open: true });
    } catch (err) {
      if (err instanceof NoteNotFoundError || err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) {
        return next(createNotFound());
      }
      return next(err);
    }
  }));

  // POST /notes/:id — Update note fields and replace independent associations.
  router.post('/:id', asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    const wantsJson = req.accepts(['html', 'json']) === 'json';
    if (id === null) {
      return wantsJson ? sendPageUnavailable(res) : next(createNotFound());
    }

    const body = req.body || {};
    let hierarchy;
    let note;

    try {
      hierarchy = await loadNoteHierarchy(id);
      const input = parseNoteUpdateInput(body);
      // WP04A-4: a native (non-JSON) submission's body is what the browser's
      // own form encoding made of a textarea: CR LF line endings. (The one
      // leading newline the HTML parser drops is restored by the template, so
      // a missing leading line is the user's edit.) A body that differs from
      // the saved source only in its line endings is that saved source
      // unchanged, so it is left out exactly as an enhanced form leaves an
      // unchanged body out, and the stored bytes (legacy CR LF, lone CR or
      // mixed endings included) stay as they are. The saved source read here
      // is the authority, never a claim of the form's.
      if (!wantsJson && Object.hasOwn(input, 'content')
        && nativeBodyUnchanged(body.content, hierarchy.note.content)) {
        delete input.content;
      }
      note = await noteService.updateNote(id, input, { current: hierarchy.note });
    } catch (err) {
      if (err instanceof NoteNotFoundError || err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) {
        return wantsJson ? sendPageUnavailable(res, err) : next(createNotFound());
      }
      if (err instanceof NoteValidationError) {
        if (wantsJson) return sendChapterValidation(res, err);
        try {
          return await renderNoteDetail(res, hierarchy, {
            // A body left unsent is the saved one, shown again as it is.
            values: Object.hasOwn(body, 'content')
              ? buildFormValues(body)
              : { ...buildFormValues(body), content: hierarchy.note.content },
            errors: err.errors || { general: err.message },
            open: true, status: 422,
          });
        } catch (lookupError) {
          if (lookupError instanceof NoteNotFoundError || lookupError instanceof ChapterNotFoundError || lookupError instanceof BookNotFoundError) {
            return next(createNotFound());
          }
          return next(lookupError);
        }
      }
      if (wantsJson) {
        return sendChapterFailure(req, res, 'note.update_failed', 'The Page could not be saved.', err, 'PAGE_OPERATION_FAILED');
      }
      return next(err);
    }
    if (!wantsJson) return res.redirect(`/notes/${note.id}`);
    // The Edit Page dialog stays on Page Detail; these become its saved baseline.
    return res.json({
      status: 'success',
      message: `Page “${note.title}” saved.`,
      page: {
        id: note.id,
        title: note.title,
        bookId: note.book_id,
        chapterId: note.chapter_id,
        url: `/notes/${note.id}`,
      },
      values: buildNoteDialogBaseline(noteToFormValues(note), await assetReads.named(note.assetIds || [])),
    });
  }));

  // POST /notes/:id/delete — Delete a Page with a durable recovery snapshot, or
  // refuse. It never deletes without one. The form supplies the deletionId its
  // page was rendered with, so a lost response can be settled by reading it.
  router.post('/:id/delete', preventPageDeletionCaching, asyncRoute(async (req, res, next) => {
    const id = parseId(req.params.id);
    if (id === null) {
      return next(createNotFound());
    }
    const wantsJson = req.accepts(['html', 'json']) === 'json';
    // Never 404: the Page Delete client takes that to mean the Page has gone.
    const refuse = (status, code, message) => {
      if (wantsJson) return res.status(status).json({ status: 'error', code, message });
      const refusal = new Error(message);
      refusal.status = status;
      return next(refusal);
    };
    const refuseOwner = () => refuse(
      403, 'UNDO_OWNER_UNAVAILABLE', 'Your session could not be verified, so the Page was not deleted. Reload the Page and try again.',
    );

    let note;
    let chapter;
    let book;
    let deleted;
    try {
      ({ note, chapter, book } = await loadNoteHierarchy(id));
      const ownerKey = resolvePageDeletionOwnerKey(res);
      if (!ownerKey) {
        return refuseOwner();
      }
      deleted = await noteService.deleteNoteWithUndo(id, { deletionId: req.body?.deletionId, ownerKey });
    } catch (err) {
      if (err instanceof NoteNotFoundError || err instanceof ChapterNotFoundError || err instanceof BookNotFoundError) {
        if (wantsJson) {
          return res.status(404).json({
            status: 'error', code: 'PAGE_NOT_FOUND', message: 'This Page is no longer available.',
          });
        }
        return next(createNotFound());
      }
      if (err?.code === 'UNDO_SNAPSHOT_TOO_LARGE') return refuse(422, err.code, PAGE_DELETION_TOO_LARGE);
      // The owner Core derived for this request is not the one it named.
      if (err?.code === 'UNDO_UNAVAILABLE') return refuseOwner();
      if (err instanceof NoteValidationError) {
        return refuse(422, 'DELETION_ID_INVALID', PAGE_DELETION_OUT_OF_DATE);
      }
      if (err?.code === 'UNDO_DELETION_ID_CONFLICT') {
        return refuse(409, err.code, PAGE_DELETION_OUT_OF_DATE);
      }
      if (wantsJson) {
        return sendChapterFailure(req, res, 'note.delete_failed', 'The Page could not be deleted.', err, 'PAGE_OPERATION_FAILED');
      }
      return next(err);
    }
    const parentUrl = chapter ? `/notes/chapters/${chapter.id}` : `/notes/books/${book.id}`;
    const redirectUrl = `${parentUrl}?notice=page_deleted&undo=${deleted.deletionId}`;
    if (!wantsJson) return res.redirect(redirectUrl);
    return res.json({
      status: 'success',
      message: `Page “${note.title}” deleted.`,
      page: { id: note.id, title: note.title },
      redirectUrl,
      recovery: {
        available: true,
        deletionId: deleted.deletionId,
        createdAt: deleted.createdAt,
        expiresAt: deleted.expiresAt,
        statusUrl: pageDeletionStatusUrl(deleted.deletionId),
      },
    });
  }));

  return router;
}

async function buildNoteFormModel({
  assetReads, assetPicker, tags, nsfwFilterSettingsService, projectImageSettingsService,
  appName, book = null, chapter = null, note, values, baselineValues = values, projects, errors, action, submitUrl,
  moveTargets = [], bookContents = [], navCurrentChapterId = null, navCurrentPageId = null,
}) {
  const offered = await listContextAssetOptions(assetPicker, projects, values);
  // Every asset the form names, read once, so that all of it tells the same.
  const named = await assetReads.named([
    ...[...offered.values()].map((asset) => asset.id), ...values.assetIds, ...baselineValues.assetIds,
  ]);
  return {
    appName,
    book,
    chapter,
    note,
    values,
    projects,
    selectedAssets: selectedAssetOptions(named, values.assetIds),
    connections: await buildNoteConnections(offered, named, projects, values, note, {
      tags, nsfwFilterSettingsService, projectImageSettingsService,
    }),
    selectedProjectIds: values.projectIds.map(String),
    selectedAssetIds: values.assetIds.map(String),
    // Fresh for each rendered Delete form, before anything is deleted.
    deletionId: note ? createNoteDeletionId() : null,
    dialogBaselineJson: JSON.stringify(buildNoteDialogBaseline(baselineValues, named)).replace(/</g, '\\u003c'),
    errors,
    action,
    submitUrl,
    moveTargets,
    bookContents,
    navCurrentChapterId,
    navCurrentPageId,
  };
}

/** Presentation-only projection, identical for form options and picker JSON.
 * Keep presenter states: previewable with invalid source metadata has no URL.
 */
async function buildNoteAssetThumbnails(ids, named, { tags, nsfwFilterSettingsService, projectImageSettingsService }) {
  const uniqueIds = [...new Set(ids)];
  if (uniqueIds.length === 0) return new Map();
  const assetsById = new Map(named.map(asset => [asset.id, asset]));
  const assets = uniqueIds.map(id => assetsById.get(id)).filter(Boolean);
  const nsfwAssetIds = await resolveNsfwAssetIds(assets, tags, nsfwFilterSettingsService.isEnabled());
  const fingerprint = projectImageSettingsService
    ? (projectImageSettingsService.getPresentationPolicy?.()
      ?? projectImagePresentationPolicy(projectImageSettingsService.getPolicy())) : undefined;
  return new Map(uniqueIds.map(id => {
    const preview = buildAssetPreviewModel(assetsById.get(id), fingerprint);
    return [id, {
      state: preview.state,
      sourceMetadataValid: preview.sourceMetadataValid,
      urls: { thumbnail: preview.urls.thumbnail },
      nsfwBlur: nsfwAssetIds.has(id),
    }];
  }));
}

function noteAssetOptionLabel(asset) {
  return `${asset.filename}${asset.relativePath && asset.relativePath !== asset.filename ? ` (${asset.relativePath})` : ''} \u2014 Project: ${asset.projectTitle}${asset.isProjectArchived ? ' (Archived project)' : ''}${!asset.isPresent ? ' (Missing)' : ''}`;
}

/** `named` are assets as `assets.named` of the catalogue tells them, those of `values` among them. */
function buildNoteDialogBaseline(values, named) {
  const assets = selectedAssetOptions(named, values.assetIds);
  return {
    title: String(values.title ?? ''),
    content: String(values.content ?? ''),
    // Only a form with an editable Note location (Project Detail's Create Note)
    // carries one; every other Notes dialog's baseline is unchanged.
    ...(typeof values.targetContainer === 'string' ? { targetContainer: values.targetContainer } : {}),
    projectIds: [...new Set(values.projectIds.map(String))].sort(),
    assetIds: [...new Set(values.assetIds.map(String))].sort(),
    assets: assets.map(asset => ({
      id: String(asset.id),
      projectId: String(asset.projectId),
      label: noteAssetOptionLabel(asset),
      thumbnail: null,
    })),
  };
}

// Every asset of the active projects a form is connected to, by id.
async function listContextAssetOptions(assetPicker, projects, values) {
  const context = new Set(values.projectIds.map(String));
  const assets = new Map();
  for (const project of projects) {
    if (!context.has(String(project.id)) || project.archived) continue;
    for (const asset of await assetPicker.everyAsset(project.id)) {
      assets.set(String(asset.id), {
        ...toAssetOption(asset), projectId: project.id, projectTitle: project.title,
      });
    }
  }
  return assets;
}

async function buildNoteConnections(assets, named, projects, values, note, presentation) {
  const selected = new Set(values.assetIds.map(String));
  const persisted = new Set((note?.assetIds || []).map(String));
  const context = new Set(values.projectIds.map(String));
  const retained = selectedAssetOptions(named, values.assetIds)
    .filter(asset => !assets.has(String(asset.id)));
  const thumbnails = await buildNoteAssetThumbnails([...assets.values(), ...retained].map(asset => asset.id), named, presentation);

  const option = asset => ({
    id: `note-asset-option-${asset.id}`, value: String(asset.id),
    label: noteAssetOptionLabel(asset),
    selected: selected.has(String(asset.id)),
    thumbnail: thumbnails.get(asset.id),
    // Prefix the key: the shared attribute renderer treats numeric "1" as boolean true.
    attributes: [['data-project-key', `project:${asset.projectId}`], ['data-persisted', persisted.has(String(asset.id)) ? 'true' : 'false']],
  });
  return {
    assets: [...assets.values()].map(option), retained: retained.map(option),
    hasContext: projects.some(project => context.has(String(project.id)) && !project.archived),
  };
}

function buildBookFormModel({ appName, book, values, errors, action, submitUrl }) {
  return { appName, book, values, errors, action, submitUrl };
}

function buildChapterFormModel({ appName, book, chapter, values, errors, action, submitUrl }) {
  return { appName, book, chapter, values, errors, action, submitUrl };
}

function parseNoteInput(body) {
  const input = {
    title: body.title,
    content: body.content,
    projectIds: normalizeProjectIds(body.projectIds),
  };

  if (Object.hasOwn(body, 'assetIds')) {
    input.assetIds = normalizeAssetIds(body.assetIds);
  }

  return input;
}

// WP02: an Edit Page form whose body is unchanged sends no `content`
// (notes-markdown-source.js), so the saved Markdown stays exactly as persisted,
// line endings and whitespace included. Only a submitted `content` replaces it.
function parseNoteUpdateInput(body) {
  const input = parseNoteInput(body);
  if (!Object.hasOwn(body, 'content')) delete input.content;
  return input;
}

// WP04A-4: whether a body a native form submitted is the stored source as a
// browser's textarea round trip leaves it: only its line endings may differ.
// WP04A-F2: the textarea template already writes one extra newline before a
// body that starts with a line break (writing-fields.njk), so every leading
// blank line survives the round trip. A submitted body missing one is a
// deliberate edit (removing a leading blank line, or emptying a newline-only
// body) and is never taken for the unchanged source.
function nativeBodyUnchanged(submitted, stored) {
  if (typeof submitted !== 'string' || typeof stored !== 'string') return false;
  if (submitted === stored) return true;
  const lineEndings = /\r\n?/g;
  return submitted.replace(lineEndings, '\n') === stored.replace(lineEndings, '\n');
}

function emptyFormValues({ chapterId = undefined, bookId = undefined } = {}) {
  return { title: '', content: '', projectIds: [], assetIds: [], chapterId, bookId };
}

function buildFormValues(body, { chapterId = undefined, bookId = undefined } = {}) {
  return {
    title: body.title ?? '',
    content: body.content ?? '',
    projectIds: normalizeProjectIds(body.projectIds),
    assetIds: normalizeAssetIds(body.assetIds),
    chapterId,
    bookId,
  };
}

function noteToFormValues(note) {
  return {
    title: note.title,
    content: note.content,
    projectIds: note.projectIds || [],
    assetIds: note.assetIds || [],
  };
}

// A Related Notes reorder body: `expectedNoteIds` and `orderedNoteIds`, each an
// array whose items are positive safe-integer numbers or their canonical digit
// strings. Objects, nested arrays and any other value are refused rather than
// coerced; duplicate and membership checks belong to the Note service.
function parseRelatedOrderSubmission(body) {
  const source = body !== null && typeof body === 'object' && !Array.isArray(body) ? body : {};
  const errors = {};
  const submission = {};
  for (const field of ['expectedNoteIds', 'orderedNoteIds']) {
    const value = source[field];
    if (!Array.isArray(value)) {
      errors[field] = `${field} must be an array of Note IDs.`;
      continue;
    }
    const ids = value.map((item) => {
      if (typeof item === 'number') return Number.isSafeInteger(item) && item > 0 ? item : null;
      if (typeof item === 'string' && /^[1-9]\d*$/.test(item)) {
        const id = Number(item);
        return Number.isSafeInteger(id) ? id : null;
      }
      return null;
    });
    if (ids.includes(null)) {
      errors[field] = `${field} must contain canonical positive integer Note IDs.`;
      continue;
    }
    submission[field] = ids;
  }
  if (Object.keys(errors).length > 0) throw new NoteValidationError(errors);
  return submission;
}

// The authoritative Related Notes order of one Project, as both order routes
// report it. `expectedNoteIds` is the snapshot a reorder must submit back.
function relatedOrderResponse(project, notes) {
  const ordered = notes.map((note) => ({
    id: note.id,
    title: typeof note.title === 'string' && note.title.trim() !== '' ? note.title : 'Untitled page',
    url: `/notes/${note.id}`,
  }));
  return {
    project: {
      id: project.id,
      title: project.title,
      url: `/projects/${project.id}`,
      archived: toProjectOption(project).archived,
    },
    notes: ordered,
    expectedNoteIds: ordered.map((note) => note.id),
    saveUrl: `/notes/projects/${project.id}/order`,
  };
}

async function listProjectOptions(projectService) {
  const { rows } = await projectService.list({
    includeArchived: true,
    sortBy: 'title',
    order: 'asc',
    limit: Number.MAX_SAFE_INTEGER,
  });

  return rows.map(toProjectOption);
}

async function resolveAssociatedProjects(note, projectService) {
  const projectIds = note.projectIds || [];
  const found = await projectService.named(projectIds);
  return projectIds
    .map((projectId) => found.get(projectId))
    .filter(Boolean)
    .map(toProjectOption);
}

async function resolveAssociatedAssets(note, assetReads) {
  return (await assetReads.named(note.assetIds || []))
    .map((asset) => ({
      ...toAssetOption(asset),
      projectId: asset.project_id,
      projectTitle: asset.project_title,
    }));
}

async function resolveHistoricalProjects(ids, projectService) {
  const found = await projectService.named(ids || []);
  return (ids || []).map((id) => {
    const project = found.get(id);
    return project ? { ...toProjectOption(project), available: true } : { id, available: false };
  });
}

async function resolveHistoricalAssets(ids, assetReads) {
  const available = new Map(
    (await assetReads.named(ids || [])).map((asset) => [asset.id, asset]),
  );
  return (ids || []).map((id) => {
    const asset = available.get(id);
    if (!asset) return { id, available: false };
    return {
      ...toAssetOption(asset),
      projectId: asset.project_id,
      projectTitle: asset.project_title,
      available: true,
    };
  });
}

// Those of `named` that `ids` asks for, in the order they were told.
function selectedAssetOptions(named, ids) {
  const asked = new Set(ids);
  return named.filter((asset) => asked.has(asset.id)).map((asset) => ({
    ...toAssetOption(asset),
    projectId: asset.project_id,
    projectTitle: asset.project_title,
    isProjectArchived: Boolean(asset.project_is_archived),
  }));
}

function toAssetOption(asset) {
  return {
    id: asset.id,
    filename: asset.filename,
    relativePath: asset.relative_path,
    isPresent: Boolean(asset.is_present),
    viewerUrl: buildAssetViewerUrl(asset.project_id, asset.id),
  };
}

function toProjectOption(project) {
  return { id: project.id, title: project.title, archived: toPickerProject(project).archived };
}

class PickerRequestError extends Error {}

function parseRequiredPickerQuery(value) {
  const query = parseOptionalPickerQuery(value);
  if (query.length < 2) {
    throw new PickerRequestError('q must contain 2 to 100 characters.');
  }
  return query;
}

function parseOptionalPickerQuery(value) {
  if (value === undefined) return '';
  if (typeof value !== 'string') {
    throw new PickerRequestError('q must be a string.');
  }

  const query = value.trim();
  if (query.length > 100) {
    throw new PickerRequestError('q must contain at most 100 characters.');
  }
  return query;
}

function parsePickerLimit(value, { defaultValue, max }) {
  if (value === undefined) return defaultValue;
  if (typeof value !== 'string' || !/^[1-9]\d*$/.test(value)) {
    throw new PickerRequestError(`limit must be an integer from 1 to ${max}.`);
  }

  const limit = Number(value);
  if (!Number.isSafeInteger(limit) || limit > max) {
    throw new PickerRequestError(`limit must be an integer from 1 to ${max}.`);
  }
  return limit;
}

function parsePickerCursor(value) {
  if (value === undefined) return undefined;
  if (typeof value !== 'string') {
    throw new PickerRequestError('cursor must be a string.');
  }
  return value;
}

function parseCanonicalPositiveInteger(value, fieldName) {
  if (typeof value !== 'string' || !/^[1-9]\d*$/.test(value)) {
    throw new PickerRequestError(`${fieldName} must be a canonical positive integer.`);
  }

  const id = Number(value);
  if (!Number.isSafeInteger(id) || String(id) !== value) {
    throw new PickerRequestError(`${fieldName} must be a canonical positive integer.`);
  }
  return id;
}

function toPickerProject(project) {
  return {
    id: project.id,
    title: project.title,
    archived: Boolean(project.is_archived ?? (project.archived_at != null || project.status === 'archived')),
  };
}

function toPickerAsset(asset) {
  return {
    id: asset.id,
    filename: asset.filename,
    relativePath: asset.relative_path,
    isPresent: Boolean(asset.is_present),
  };
}

function handlePickerError(err, res, next) {
  if (err instanceof PickerRequestError) {
    return res.status(400).json({ status: 'error', message: err.message });
  }
  if (err instanceof AssetPickerCursorError) {
    return res.status(400).json({ status: 'error', message: 'Invalid cursor.' });
  }
  return next(err);
}

function createNotFound() {
  const err = new Error('Not found');
  err.status = 404;
  return err;
}

function buildNoteListItem(note) {
  return {
    id: note.id,
    title: note.title || 'Untitled note',
    updatedAt: note.updated_at || null,
    excerpt: buildExcerpt(note.content),
  };
}

function parseOrderedBookIds(raw) {
  if (raw === undefined || raw === null) {
    throw new BookValidationError({ orderedBookIds: 'Submit the complete ordered book ID list.' });
  }
  if (Array.isArray(raw) || typeof raw !== 'string') {
    throw new BookValidationError({ orderedBookIds: 'Book IDs must be submitted as one comma-separated value.' });
  }
  if (raw === '') return [];
  if (!/^[1-9]\d*(?:,[1-9]\d*)*$/.test(raw)) {
    throw new BookValidationError({ orderedBookIds: 'Book IDs must be canonical positive integers separated by commas.' });
  }

  const ids = raw.split(',').map((value) => Number(value));
  if (ids.some((id) => !Number.isSafeInteger(id) || id <= 0)) {
    throw new BookValidationError({ orderedBookIds: 'Book IDs must be safe positive integers.' });
  }
  return ids;
}

function parseExportBookIds(raw) {
  if (raw === undefined || raw === null || raw === '') return [];
  const values = Array.isArray(raw) ? raw : [raw];
  if (values.some((value) => typeof value !== 'string' || !/^[1-9]\d*$/.test(value))) {
    throw new BookExportError('Book IDs must be canonical positive integers.', {
      code: 'MALFORMED_SELECTION',
      status: 422,
    });
  }
  const ids = values.map(Number);
  if (ids.some((id, index) => !Number.isSafeInteger(id) || String(id) !== values[index])) {
    throw new BookExportError('Book IDs must be safe canonical positive integers.', {
      code: 'MALFORMED_SELECTION',
      status: 422,
    });
  }
  return [...new Set(ids)];
}

/**
 * Parse the batch reorder form contract: one `orderedNoteIds` field whose
 * value is a comma-separated list of canonical positive integer IDs. An empty
 * string represents the complete empty set; a missing or non-string field is
 * invalid. Completeness and membership remain service-owned validation.
 */
function parseOrderedNoteIds(raw) {
  if (raw === undefined || raw === null) {
    throw new NoteValidationError({
      orderedNoteIds: 'Submit the complete ordered note ID list.',
    });
  }
  if (Array.isArray(raw) || typeof raw !== 'string') {
    throw new NoteValidationError({
      orderedNoteIds: 'Note IDs must be submitted as one comma-separated value.',
    });
  }
  if (raw === '') return [];
  if (!/^[1-9]\d*(?:,[1-9]\d*)*$/.test(raw)) {
    throw new NoteValidationError({
      orderedNoteIds: 'Note IDs must be canonical positive integers separated by commas.',
    });
  }

  const ids = raw.split(',').map((value) => Number(value));
  if (ids.some((id) => !Number.isSafeInteger(id) || id <= 0)) {
    throw new NoteValidationError({
      orderedNoteIds: 'Note IDs must be safe positive integers.',
    });
  }
  return ids;
}

function parseOrderedChapterIds(raw) {
  if (raw === undefined || raw === null) {
    throw new ChapterValidationError({ orderedChapterIds: 'Submit the complete ordered chapter ID list.' });
  }
  if (Array.isArray(raw) || typeof raw !== 'string') {
    throw new ChapterValidationError({ orderedChapterIds: 'Chapter IDs must be submitted as one comma-separated value.' });
  }
  if (raw === '') return [];
  if (!/^[1-9]\d*(?:,[1-9]\d*)*$/.test(raw)) {
    throw new ChapterValidationError({ orderedChapterIds: 'Chapter IDs must be canonical positive integers separated by commas.' });
  }

  const ids = raw.split(',').map((value) => Number(value));
  if (ids.some((id) => !Number.isSafeInteger(id) || id <= 0)) {
    throw new ChapterValidationError({ orderedChapterIds: 'Chapter IDs must be safe positive integers.' });
  }
  return ids;
}

function parseOrderedBookItems(raw) {
  if (raw === undefined || raw === null) {
    throw new BookValidationError({
      orderedItems: 'Submit the complete ordered Book content list.',
    });
  }
  if (Array.isArray(raw) || typeof raw !== 'string') {
    throw new BookValidationError({
      orderedItems: 'Book contents must be submitted as one comma-separated value.',
    });
  }
  if (raw === '') return [];
  const match = raw.match(/^(?:chapter|page):[1-9]\d*(?:,(?:chapter|page):[1-9]\d*)*$/);
  if (!match || match[0] !== raw) {
    throw new BookValidationError({
      orderedItems: 'Book contents must use canonical chapter:id or page:id values separated by commas.',
    });
  }

  return raw.split(',').map((value) => {
    const separator = value.indexOf(':');
    const type = value.slice(0, separator);
    const idText = value.slice(separator + 1);
    const id = Number(idText);
    if (!Number.isSafeInteger(id) || String(id) !== idText) {
      throw new BookValidationError({
        orderedItems: 'Book content IDs must be safe canonical positive integers.',
      });
    }
    return { type, id };
  });
}

function buildExcerpt(content) {
  const plainText = typeof content === 'string'
    ? content.replace(/\s+/g, ' ').trim()
    : '';

  if (plainText.length <= NOTE_EXCERPT_MAX_LENGTH) {
    return plainText;
  }

  return `${plainText
    .slice(0, NOTE_EXCERPT_MAX_LENGTH - 1)
    .replace(/[\uD800-\uDBFF]$/, '')
    .trimEnd()}…`;
}
