/**
 * ID-07.1b — production Chapter creation adapter for the shared idempotent
 * creation foundation (creation-operation-orchestrator.js, ID-01..ID-03).
 *
 *   notes.chapter.create   POST /notes/books/:bookId/chapters — Book Detail's
 *                          New Chapter dialog and the standalone New Chapter
 *                          form (/notes/books/:bookId/chapters/new, Book
 *                          Detail with the same dialog rendered open, taken
 *                          over by script). Scope: `book:<id>`, the route's
 *                          parent Book.
 *
 * Key enforcement stays `optional`: the standalone form without script still
 * submits natively and unkeyed, and runs the existing route code unchanged.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding): the exact submitted
 * title string. As for Books and Pages, the title identity is the submitted
 * string (no trim, no normalization form): the domain's trim applies to what
 * it stores, so `" A "` and `"A"` are two submissions. Refused before
 * admission (`input-invalid`, ticket unused): a missing, repeated or non-text
 * title and ill-formed UTF-16. Excluded: transport (CSRF, ticket). The parent
 * Book is the scope, not part of the payload.
 *
 * Execution: `create` builds the existing Chapter service and repositories
 * over the transaction-scoped write handle of that one call (never the
 * app-graph `chapterService`), so the Chapter row (appended to the Book's
 * Chapters), its Book contents entry and its stable result identity
 * (chapter_creation_operations) commit in the orchestrator's completion
 * transaction together with the committed receipt. Title validation and the
 * parent Book's existence are re-checked there; a refusal becomes a definitive
 * rejected receipt with nothing written. Activity logging stays at the route's
 * delivery boundary (first confirmed commit only).
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import { createBookContentRepository } from '../data/book-content-repository.js';
import { createBookRepository } from '../data/book-repository.js';
import {
  createChapterCreationIdentityRecorder,
  createChapterCreationResultReader,
} from '../data/chapter-creation-identity.js';
import { createChapterRepository } from '../data/chapter-repository.js';
import { BookNotFoundError } from './book-service.js';
import { createChapterService, ChapterValidationError } from './chapter-service.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const CHAPTER_CREATE_OPERATION = 'notes.chapter.create';
/** Result reference kind: `{ kind: 'chapter', id: chapters.id, key: operation id }`. */
export const CHAPTER_RESULT_KIND = 'chapter';

const BOOK_SCOPE = /^book:([1-9][0-9]{0,15})$/;

/** Versioned by name: a released code never changes meaning. */
export const CHAPTER_CREATION_REFUSALS = Object.freeze({
  CHAPTER_INVALID: 'The Chapter was not created because some of its values were not accepted.',
  BOOK_NOT_FOUND: 'The Chapter was not created because its Book is no longer available.',
});

const TITLE_REQUIRED_MESSAGE = 'Title is required.';
const FIX_FIELDS_MESSAGE = 'Fix the highlighted fields and try again.';

function parseBookScope(raw) {
  if (typeof raw !== 'string') return null;
  const match = BOOK_SCOPE.exec(raw);
  if (!match) return null;
  const id = Number(match[1]);
  return Number.isSafeInteger(id) && String(id) === match[1] ? id : null;
}

/** Canonical scope of a Chapter creation: the route's parent Book. */
export function chapterCreationScope(bookId) {
  return `book:${bookId}`;
}

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(field, message) {
  return new CreationInputError('The submission is malformed.', { fields: { [field]: message } });
}

function canonicalizeChapter(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new CreationInputError('The submission is malformed.');
  }
  if (!Object.hasOwn(input, 'title')) throw malformed('title', TITLE_REQUIRED_MESSAGE);
  const title = input.title;
  // A repeated field (array), a parser-built object or a non-string is
  // ambiguous and refused rather than coerced; a lone surrogate cannot be
  // stored or fingerprinted without silently becoming another string.
  if (typeof title !== 'string') throw malformed('title', 'Title must be a single text value.');
  if (!title.isWellFormed()) throw malformed('title', 'Title contains invalid characters.');
  return {
    intent: { title },
    fingerprintFields: [['title', title]],
  };
}

// ─── Execution over the transaction-scoped handle ──────────────────────────

/**
 * The existing Chapter service over one scoped handle for one execution. No
 * logger: activity is recorded at the delivery boundary after the first
 * confirmed commit.
 */
function scopedChapterService(db) {
  return createChapterService({
    db,
    chapterRepository: createChapterRepository(db),
    bookRepository: createBookRepository(db),
    bookContentRepository: createBookContentRepository(db),
  });
}

function createChapter({ db, scope, intent, operationId }) {
  const bookId = parseBookScope(scope);
  if (bookId === null) throw new CreationRefusal('BOOK_NOT_FOUND');
  let chapter;
  try {
    chapter = scopedChapterService(db).createChapter({ bookId, title: intent.title });
  } catch (error) {
    if (error instanceof ChapterValidationError) {
      const fields = error.errors && typeof error.errors === 'object' ? { ...error.errors } : {};
      throw new CreationRefusal('CHAPTER_INVALID', { fields, message: fields.general || FIX_FIELDS_MESSAGE });
    }
    // The parent Book was removed after the ticket was issued.
    if (error instanceof BookNotFoundError) throw new CreationRefusal('BOOK_NOT_FOUND');
    // Anything else is not a definitive refusal: the whole transaction rolls
    // back and the accepted operation stays retryable.
    throw error;
  }
  createChapterCreationIdentityRecorder(db).record(chapter.id, operationId);
  return { resultRefs: [{ kind: CHAPTER_RESULT_KIND, id: chapter.id, key: operationId }] };
}

// A committed receipt resolves to its Chapter only while
// chapter_creation_operations pairs the referenced id with the receipt's own
// operation id. Chapters have no per-resource visibility beyond the
// authenticated (or visitor) owner the ledger already enforces.
function resolveChapterResult({ db, resultRefs: refs }) {
  const ref = Array.isArray(refs) ? refs.find((candidate) => candidate?.kind === CHAPTER_RESULT_KIND) : null;
  if (!ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') return { state: 'unauthorized' };
  const chapter = createChapterCreationResultReader(db).findCreatedChapter(ref.id, ref.key);
  if (!chapter) return { state: 'deleted' };
  return {
    state: 'available',
    result: { id: chapter.id, title: chapter.title, bookId: chapter.book_id, url: `/notes/chapters/${chapter.id}` },
  };
}

/** The production Chapter creation adapter. */
export function createChapterCreationAdapters() {
  return [defineCreationAdapter({
    operationType: CHAPTER_CREATE_OPERATION,
    label: 'New Chapter',
    execution: 'database',
    // The standalone New Chapter form without script still sends no key, so
    // an unkeyed POST /notes/books/:bookId/chapters keeps the existing code.
    keyEnforcement: 'optional',
    refusalCodes: Object.keys(CHAPTER_CREATION_REFUSALS),
    parseScope(raw) {
      const bookId = parseBookScope(raw);
      return bookId === null ? null : chapterCreationScope(bookId);
    },
    // Issuance requires the parent Book to exist now. Status, recovery and
    // listing stay available for the owner's history after it is gone.
    authorizeScope({ db, scope, purpose }) {
      const bookId = parseBookScope(scope);
      if (bookId === null) return false;
      if (purpose !== 'issue') return true;
      return db.prepare('SELECT 1 FROM books WHERE id = ?').get(bookId) !== undefined;
    },
    canonicalize: canonicalizeChapter,
    create: createChapter,
    resolveResult: resolveChapterResult,
    // Where the existing native submission redirects.
    resultLocation(result) {
      return typeof result?.url === 'string' ? result.url : null;
    },
    describeRefusal(code) {
      return CHAPTER_CREATION_REFUSALS[code] ? { message: CHAPTER_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ db, scope }) {
      const bookId = parseBookScope(scope);
      if (bookId === null) return null;
      const book = db.prepare('SELECT title FROM books WHERE id = ?').get(bookId);
      return book ? `Book “${book.title}”` : null;
    },
  })];
}
