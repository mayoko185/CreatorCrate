/**
 * Production coverless Book creation adapter for the shared idempotent
 * creation foundation (creation-operation-orchestrator.js).
 *
 *   notes.book.create   POST /notes/books without an uploaded cover — the
 *                       Notes shelf New Book dialog and the standalone New
 *                       Book form (/notes/books/new, the same dialog rendered
 *                       open with its native form, taken over by script).
 *                       Scope: `books` (fixed). A Book has no parent: the
 *                       shelf is the one target.
 *
 * The type requires a key: an unkeyed coverless request is answered 428
 * CREATION_KEY_REQUIRED and creates nothing. The cover-upload branch of the
 * same route is NOT this type (its managed image files are outside the
 * completion transaction): a keyed request carrying a cover file is refused
 * before admission by the route, and only an unkeyed request with a cover
 * runs the existing route code, unchanged and not idempotent.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding): the exact submitted
 * title string. As for Notes Pages, the title identity is the submitted
 * string (no trim, no normalization form): the domain's trim applies to what
 * it stores, so `" A "` and `"A"` are two submissions. Refused before
 * admission (`input-invalid`, ticket unused): a missing, repeated or non-text
 * title and ill-formed UTF-16. Excluded: transport (CSRF, ticket) and the
 * cover-replacement fields the create form carries for the shared form
 * fields (`expectedCoverKind`, `expectedCoverId`, `coverReplacementConfirmed`),
 * which the create path has always ignored.
 *
 * Execution: `create` builds the existing Book service and repositories over
 * the transaction-scoped write handle of that one call (never the app-graph
 * `bookService`), so the Book row (appended to the shelf order) and its
 * stable result identity (book_creation_operations) commit in the
 * orchestrator's completion transaction together with the committed receipt.
 * Title validation is re-checked there; a refusal becomes a definitive
 * rejected receipt with nothing written. Activity logging stays at the
 * route's delivery boundary (first confirmed commit only).
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import { createBookContentRepository } from '../data/book-content-repository.js';
import {
  createBookCreationIdentityRecorder,
  createBookCreationResultReader,
} from '../data/book-creation-identity.js';
import { createBookRepository } from '../data/book-repository.js';
import { createChapterRepository } from '../data/chapter-repository.js';
import { createNoteRepository } from '../data/note-repository.js';
import { createBookService, BookValidationError } from './book-service.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const BOOK_CREATE_OPERATION = 'notes.book.create';
/** The one scope of Book creation (a Book has no parent). */
export const BOOK_CREATE_SCOPE = 'books';
/** Result reference kind: `{ kind: 'book', id: books.id, key: operation id }`. */
export const BOOK_RESULT_KIND = 'book';

/** Versioned by name: a released code never changes meaning. */
export const BOOK_CREATION_REFUSALS = Object.freeze({
  BOOK_INVALID: 'The Book was not created because some of its values were not accepted.',
});

const TITLE_REQUIRED_MESSAGE = 'Title is required.';
const FIX_FIELDS_MESSAGE = 'Fix the highlighted fields and try again.';

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(field, message) {
  return new CreationInputError('The submission is malformed.', { fields: { [field]: message } });
}

function canonicalizeBook(input) {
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
 * The existing Book service over one scoped handle for one execution. No
 * logger (activity is recorded at the delivery boundary after the first
 * confirmed commit) and no primary-image service (coverless only).
 */
function scopedBookService(db) {
  return createBookService({
    bookRepository: createBookRepository(db),
    bookContentRepository: createBookContentRepository(db),
    chapterRepository: createChapterRepository(db),
    noteRepository: createNoteRepository(db),
  });
}

function createBook({ db, intent, operationId }) {
  let book;
  try {
    book = scopedBookService(db).createBook({ title: intent.title });
  } catch (error) {
    if (error instanceof BookValidationError) {
      const fields = error.errors && typeof error.errors === 'object' ? { ...error.errors } : {};
      throw new CreationRefusal('BOOK_INVALID', { fields, message: fields.general || FIX_FIELDS_MESSAGE });
    }
    // Anything else is not a definitive refusal: the whole transaction rolls
    // back and the accepted operation stays retryable.
    throw error;
  }
  createBookCreationIdentityRecorder(db).record(book.id, operationId);
  return { resultRefs: [{ kind: BOOK_RESULT_KIND, id: book.id, key: operationId }] };
}

// A committed receipt resolves to its Book only while book_creation_operations
// pairs the referenced id with the receipt's own operation id. Books have no
// per-resource visibility beyond the authenticated (or visitor) owner the
// ledger already enforces.
function resolveBookResult({ db, resultRefs: refs }) {
  const ref = Array.isArray(refs) ? refs.find((candidate) => candidate?.kind === BOOK_RESULT_KIND) : null;
  if (!ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') return { state: 'unauthorized' };
  const book = createBookCreationResultReader(db).findCreatedBook(ref.id, ref.key);
  if (!book) return { state: 'deleted' };
  return {
    state: 'available',
    result: { id: book.id, title: book.title, url: `/notes/books/${book.id}` },
  };
}

/** The production Book creation adapter (coverless). */
export function createBookCreationAdapters() {
  return [defineCreationAdapter({
    operationType: BOOK_CREATE_OPERATION,
    label: 'New Book',
    execution: 'database',
    // An unkeyed coverless POST /notes/books is answered 428. The cover-upload
    // branch and Book import share no type with this one and send no key.
    keyEnforcement: 'required',
    refusalCodes: Object.keys(BOOK_CREATION_REFUSALS),
    parseScope(raw) {
      return raw === BOOK_CREATE_SCOPE ? BOOK_CREATE_SCOPE : null;
    },
    // Issuance is open: a Book has no parent whose existence could be checked.
    authorizeScope({ scope }) {
      return scope === BOOK_CREATE_SCOPE;
    },
    canonicalize: canonicalizeBook,
    create: createBook,
    resolveResult: resolveBookResult,
    // Where the existing native submission redirects.
    resultLocation(result) {
      return typeof result?.url === 'string' ? result.url : null;
    },
    describeRefusal(code) {
      return BOOK_CREATION_REFUSALS[code] ? { message: BOOK_CREATION_REFUSALS[code] } : null;
    },
    describeScope() {
      return 'Notes Books';
    },
  })];
}
