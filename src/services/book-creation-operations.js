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
 * Canonical intent (fingerprint, typed encoding): the exact submitted title
 * string. As for Notes Pages, the title identity is the submitted string (no
 * trim, no normalization form): the domain's trim applies to what it stores,
 * so `" A "` and `"A"` are two submissions. Refused before admission
 * (`input-invalid`, ticket unused): a missing, repeated or non-text title and
 * ill-formed UTF-16. Excluded: transport (CSRF, ticket) and the
 * cover-replacement fields the create form carries for the shared form
 * fields (`expectedCoverKind`, `expectedCoverId`, `coverReplacementConfirmed`),
 * which the create path has always ignored.
 *
 * The Book is created by CreatorCrate Core (`completion` and `ledger`
 * 'native'): its admission and completion transactions write the Book (last
 * on the shelf), its stable result identity (migration 052) and the receipt,
 * and it alone reads that ledger afterwards. The title is its decision; a
 * refusal is a definitive rejected receipt with nothing else written.
 * Activity logging stays at the route's delivery boundary (first confirmed
 * commit only).
 */
import { CreationInputError, defineCreationAdapter } from './creation-operation-orchestrator.js';

export const BOOK_CREATE_OPERATION = 'notes.book.create';
/** The one scope of Book creation (a Book has no parent). */
export const BOOK_CREATE_SCOPE = 'books';

/** Versioned by name: a released code never changes meaning. */
export const BOOK_CREATION_REFUSALS = Object.freeze({
  BOOK_INVALID: 'The Book was not created because some of its values were not accepted.',
});

function malformed(field, message) {
  return new CreationInputError('The submission is malformed.', { fields: { [field]: message } });
}

/** The canonical intent of a creation whose one value is its title: a Book's or a Chapter's. */
export function canonicalizeTitle(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new CreationInputError('The submission is malformed.');
  }
  if (!Object.hasOwn(input, 'title')) throw malformed('title', 'Title is required.');
  const { title } = input;
  // A repeated field (array), a parser-built object or a non-string is
  // ambiguous and refused rather than coerced; a lone surrogate cannot be
  // stored or fingerprinted without silently becoming another string.
  if (typeof title !== 'string') throw malformed('title', 'Title must be a single text value.');
  if (!title.isWellFormed()) throw malformed('title', 'Title contains invalid characters.');
  return { intent: { title }, fingerprintFields: [['title', title]] };
}

/** The production Book creation adapter (coverless). */
export function createBookCreationAdapters() {
  return [defineCreationAdapter({
    operationType: BOOK_CREATE_OPERATION,
    label: 'New Book',
    execution: 'database',
    completion: 'native',
    ledger: 'native',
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
    canonicalize: canonicalizeTitle,
    presentNativeResult: ({ entity }) => ({ id: entity.id, title: entity.title, url: `/notes/books/${entity.id}` }),
    // Where the existing native submission redirects.
    resultLocation: ({ url }) => url,
    describeRefusal(code) {
      return BOOK_CREATION_REFUSALS[code] ? { message: BOOK_CREATION_REFUSALS[code] } : null;
    },
    describeScope() {
      return 'Notes Books';
    },
  })];
}
