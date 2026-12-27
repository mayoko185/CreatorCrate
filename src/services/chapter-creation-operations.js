/**
 * Production Chapter creation adapter for the shared idempotent creation
 * foundation (creation-operation-orchestrator.js).
 *
 *   notes.chapter.create   POST /notes/books/:bookId/chapters — Book Detail's
 *                          New Chapter dialog and the standalone New Chapter
 *                          form (/notes/books/:bookId/chapters/new, Book
 *                          Detail with the same dialog rendered open, taken
 *                          over by script). Scope: `book:<id>`, the route's
 *                          parent Book.
 *
 * Key enforcement is `required`: both forms send a key through the shared
 * controller, and an unkeyed request is answered 428 CREATION_KEY_REQUIRED
 * before any domain work (a submission without script included).
 *
 * Canonical intent: the exact submitted title string, as for a Book
 * (book-creation-operations.js). The parent Book is the scope, not part of
 * the payload.
 *
 * The Chapter is created by CreatorCrate Core (`completion` and `ledger`
 * 'native'): its admission and completion transactions write the Chapter
 * (last among the Book's Chapters), its entry at the end of the Book's
 * contents, its stable result identity (migration 053) and the receipt, and
 * it alone reads that ledger afterwards. The title and whether the parent
 * Book still exists are its decisions; a refusal is a definitive rejected
 * receipt with nothing else written. Activity logging stays at the route's
 * delivery boundary (first confirmed commit only).
 */
import { canonicalizeTitle } from './book-creation-operations.js';
import { defineCreationAdapter } from './creation-operation-orchestrator.js';

export const CHAPTER_CREATE_OPERATION = 'notes.chapter.create';

const BOOK_SCOPE = /^book:([1-9][0-9]{0,15})$/;

/** Versioned by name: a released code never changes meaning. */
export const CHAPTER_CREATION_REFUSALS = Object.freeze({
  CHAPTER_INVALID: 'The Chapter was not created because some of its values were not accepted.',
  BOOK_NOT_FOUND: 'The Chapter was not created because its Book is no longer available.',
});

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

/**
 * The production Chapter creation adapter.
 * @param {object} deps
 * @param {object} deps.reads - Core's Book reads (catalogue-client.js)
 */
export function createChapterCreationAdapters({ reads } = {}) {
  if (typeof reads?.find !== 'function') {
    throw new TypeError('createChapterCreationAdapters requires the Core Book reads.');
  }
  return [defineCreationAdapter({
    operationType: CHAPTER_CREATE_OPERATION,
    label: 'New Chapter',
    execution: 'database',
    completion: 'native',
    ledger: 'native',
    keyEnforcement: 'required',
    refusalCodes: Object.keys(CHAPTER_CREATION_REFUSALS),
    parseScope(raw) {
      const bookId = parseBookScope(raw);
      return bookId === null ? null : chapterCreationScope(bookId);
    },
    // Core issues a ticket only while the parent Book exists. Status, recovery
    // and listing stay available for the owner's history after it is gone.
    authorizeScope({ scope }) {
      return parseBookScope(scope) !== null;
    },
    canonicalize: canonicalizeTitle,
    presentNativeResult: ({ entity }) => ({
      id: entity.id, title: entity.title, bookId: entity.book_id, url: `/notes/chapters/${entity.id}`,
    }),
    // Where the existing native submission redirects.
    resultLocation: ({ url }) => url,
    describeRefusal(code) {
      return CHAPTER_CREATION_REFUSALS[code] ? { message: CHAPTER_CREATION_REFUSALS[code] } : null;
    },
    async describeScope({ scope }) {
      const book = await reads.find(parseBookScope(scope));
      return book ? `Book “${book.title}”` : null;
    },
  })];
}
