/**
 * Production Page creation adapters for the shared idempotent creation
 * foundation (creation-operation-orchestrator.js).
 *
 * Two server-controlled operation types, one per route family:
 *
 *   notes.page.create          POST /notes — Book New Page, Chapter New Page,
 *                              standalone New Page (/notes/new).
 *                              Scope: the submitted parent, `book:<id>`
 *                              (Book-root Page) or `chapter:<id>`.
 *   notes.project-note.create  POST /notes/projects/:projectId — Project Detail
 *                              Create Note. Scope: `project:<id>` from the
 *                              route (authoritative host); the Book/Chapter
 *                              location is part of the submitted intent.
 *
 * Both require a key: an unkeyed request is answered 428
 * CREATION_KEY_REQUIRED, creates nothing, and no key is synthesized for it. A
 * ticket is bound to one type and one scope, so a ticket issued for one parent
 * or Project can never create under another (CREATION_KEY_MISMATCH), and a
 * ticket of one route family can never run on the other.
 *
 * Canonical intent (fingerprint, typed encoding): every submitted value that
 * determines the created Page, exactly as the domain will create it — the
 * exact title string, the exact Markdown string (no line-ending, Unicode or
 * whitespace normalization), the placement, and the Project/Asset connections
 * as sets (the junction tables are unordered and the domain de-duplicates).
 * Transport (CSRF, ticket) and unknown presentation fields are excluded.
 * Malformed or ambiguous input (repeated scalar fields, non-text values,
 * ill-formed Unicode, non-canonical IDs, contradictory placement) is refused
 * before anything is admitted (`input-invalid`; the ticket stays unused).
 *
 * The Page is created by CreatorCrate Core (`completion` and `ledger`
 * 'native'): its admission and completion transactions write the Page, its
 * place, its connections, its stable result identity (migration 050) and the
 * receipt, and it alone reads that ledger afterwards. It receives the exact
 * values the fingerprint is of. Whether the parent, the host Project and
 * everything connected still exist, and whether they belong together, are its
 * decisions; a refusal is a definitive rejected receipt with nothing else
 * written. Archived Projects stay eligible, as everywhere in Notes.
 *
 * A receipt tells which Page it is of, not what it is connected to, which has
 * no small bound: `readNativeResults` reads that. Activity logging stays at
 * the route's delivery boundary (first confirmed commit only).
 */
import { CreationInputError, defineCreationAdapter } from './creation-operation-orchestrator.js';
import {
  normalizeAssetIds,
  normalizeProjectIds,
  parseProjectPageLocation,
  resolveHostProjectIds,
} from './note-creation-input.js';
import { NoteValidationError } from './note-service.js';

export const NOTE_PAGE_CREATE_OPERATION = 'notes.page.create';
export const PROJECT_NOTE_CREATE_OPERATION = 'notes.project-note.create';

const PAGE_SCOPE = /^(book|chapter):([1-9][0-9]{0,15})$/;
const PROJECT_SCOPE = /^project:([1-9][0-9]{0,15})$/;

/** Versioned by name: a released code never changes meaning. */
export const NOTE_CREATION_REFUSALS = Object.freeze({
  NOTE_INVALID: 'The Page was not created because some of its values were not accepted.',
  BOOK_CHAPTER_MISMATCH: 'The Page was not created because its Chapter belongs to another Book.',
  BOOK_NOT_FOUND: 'The Page was not created because its Book is no longer available.',
  CHAPTER_NOT_FOUND: 'The Page was not created because its Chapter is no longer available.',
  PROJECT_NOT_FOUND: 'The Note was not created because its project is no longer available.',
});

function safeId(text) {
  const id = Number(text);
  return Number.isSafeInteger(id) && id > 0 && String(id) === text ? id : null;
}

function parsePageScope(raw) {
  if (typeof raw !== 'string') return null;
  const match = PAGE_SCOPE.exec(raw);
  if (!match) return null;
  const id = safeId(match[2]);
  return id === null ? null : { kind: match[1], id };
}

function parseProjectScope(raw) {
  if (typeof raw !== 'string') return null;
  const match = PROJECT_SCOPE.exec(raw);
  return match ? safeId(match[1]) : null;
}

/** Canonical scope of a POST /notes creation: its submitted parent. */
export function notePageCreationScope({ bookId = null, chapterId = null }) {
  if (chapterId !== null) return `chapter:${chapterId}`;
  return `book:${bookId}`;
}

/** Canonical scope of a Project Detail Create Note: the route's Project. */
export function projectNoteCreationScope(projectId) {
  return `project:${projectId}`;
}

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(field, message) {
  return new CreationInputError('The submission is malformed.', { fields: { [field]: message } });
}

function domainFields(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new CreationInputError('The submission is malformed.');
  }
  return input;
}

// One exact text value. A repeated field (array), a parser-built object or a
// non-string is ambiguous and is refused rather than coerced; ill-formed
// UTF-16 (a lone surrogate) is refused because it cannot be stored or
// fingerprinted without silently becoming another string.
function exactText(fields, name, label) {
  const value = fields[name];
  if (typeof value !== 'string') return { error: malformed(name, `${label} must be a single text value.`) };
  if (!value.isWellFormed()) return { error: malformed(name, `${label} contains invalid characters.`) };
  return { value };
}

function canonicalTitle(fields) {
  // Required: the domain refuses a missing title ('Title must be a string.').
  if (!Object.hasOwn(fields, 'title')) throw malformed('title', 'Title must be a string.');
  const { value, error } = exactText(fields, 'title', 'Title');
  if (error) throw error;
  // Exact submitted string. The domain trims surrounding whitespace when it
  // creates the Page; the identity is kept on the submitted string, so two
  // differently padded titles are two different submissions.
  return value;
}

function canonicalContent(fields) {
  // Canonical equivalence (creation only): an omitted `content` creates an
  // empty Page, exactly as an explicit empty string does, so both are ''.
  // (Existing-note update treats omission as "unchanged"; that path is not a
  // creation and is not affected.)
  if (!Object.hasOwn(fields, 'content')) return '';
  const { value, error } = exactText(fields, 'content', 'Content');
  if (error) throw error;
  return value;
}

// Project/Asset connections: an unordered, de-duplicated set of positive
// integer IDs (the domain de-duplicates and the junction tables keep no
// order). Empty asset placeholders ('') are dropped exactly as the existing
// parser drops them; anything that is not a canonical ID is malformed.
function canonicalIdSet(fields, name, normalize) {
  if (!Object.hasOwn(fields, name)) return [];
  const values = normalize(fields[name]);
  if (values.some((id) => !Number.isSafeInteger(id) || id <= 0)) {
    throw malformed(name, `${name} must contain positive integer IDs.`);
  }
  return [...new Set(values)].sort((left, right) => left - right);
}

const asSet = (ids) => ({ set: ids.map(String) });

function canonicalPagePlacement(fields, scope) {
  const hasChapterId = Object.hasOwn(fields, 'chapterId');
  const hasBookId = Object.hasOwn(fields, 'bookId');
  if (hasChapterId === hasBookId) throw malformed(hasBookId ? 'chapterId' : 'bookId', 'This Page needs one valid Book or Chapter.');
  const name = hasChapterId ? 'chapterId' : 'bookId';
  const id = typeof fields[name] === 'string' ? safeId(fields[name]) : null;
  if (id === null) throw malformed(name, 'This Page needs one valid Book or Chapter.');
  const placement = { kind: hasChapterId ? 'chapter' : 'book', id };
  const target = parsePageScope(scope);
  if (!target || target.kind !== placement.kind || target.id !== placement.id) {
    throw malformed(name, 'This Page does not belong to the creation target.');
  }
  return placement;
}

function canonicalizePage(input, { scope }) {
  const fields = domainFields(input);
  const placement = canonicalPagePlacement(fields, scope);
  const title = canonicalTitle(fields);
  const content = canonicalContent(fields);
  const projectIds = canonicalIdSet(fields, 'projectIds', normalizeProjectIds);
  const assetIds = canonicalIdSet(fields, 'assetIds', normalizeAssetIds);
  return {
    // The parent is the scope's.
    intent: { title, content, projectIds, assetIds },
    fingerprintFields: [
      ['placement', placement.kind],
      ['parentId', placement.id],
      ['title', title],
      ['content', content],
      ['projectIds', asSet(projectIds)],
      ['assetIds', asSet(assetIds)],
    ],
  };
}

const PROJECT_LOCATION_FIELDS = ['targetContainer', 'bookId', 'targetBookId', 'chapterId', 'targetChapterId', 'projectId'];

function domainRefusalAsInput(fn) {
  try {
    return fn();
  } catch (error) {
    if (error instanceof NoteValidationError) {
      throw new CreationInputError('The submission is malformed.', { fields: error.errors });
    }
    throw error;
  }
}

function canonicalizeProjectNote(input, { scope }) {
  const fields = domainFields(input);
  const projectId = parseProjectScope(scope);
  if (projectId === null) throw new CreationInputError('The creation target is invalid.');
  // Location and host claims are single values here (a keyed submission may
  // not repeat them); their meaning is then decided by the existing parsers.
  for (const name of PROJECT_LOCATION_FIELDS) {
    if (Object.hasOwn(fields, name) && typeof fields[name] !== 'string') {
      throw malformed(name, `${name} must be a single value.`);
    }
  }
  const location = domainRefusalAsInput(() => parseProjectPageLocation(fields));
  // The route's Project is the one direct connection; a submitted project may
  // only repeat it (canonical equivalence: omitted = repeated host).
  domainRefusalAsInput(() => resolveHostProjectIds(projectId, fields));
  const title = canonicalTitle(fields);
  const content = canonicalContent(fields);
  const assetIds = canonicalIdSet(fields, 'assetIds', normalizeAssetIds);
  const bookId = location.bookId ?? null;
  const chapterId = location.chapterId ?? null;
  return {
    // The host Project is the scope's.
    intent: { bookId, chapterId, title, content, assetIds },
    fingerprintFields: [
      ['host', projectId],
      ['placement', chapterId === null ? 'book' : 'chapter'],
      ['bookId', bookId],
      ['chapterId', chapterId],
      ['title', title],
      ['content', content],
      ['assetIds', asSet(assetIds)],
    ],
  };
}

const presented = ({ id, title, book_id: bookId, chapter_id: chapterId }) => ({
  id, title, bookId, chapterId, url: `/notes/${id}`,
});

/**
 * The production Notes creation adapters.
 *
 * @param {object} deps
 * @param {{ books: object, notes: object, projects: object }} deps.reads - Core's reads (catalogue-client.js)
 */
export function createNoteCreationAdapters({ reads } = {}) {
  if (typeof reads?.notes?.created !== 'function' || typeof reads.books?.chapter !== 'function' || typeof reads.projects?.find !== 'function') {
    throw new TypeError('createNoteCreationAdapters requires the Core reads of Notes, Books and projects.');
  }
  const shared = {
    execution: 'database',
    completion: 'native',
    ledger: 'native',
    keyEnforcement: 'required',
    presentNativeResult: ({ entity }) => presented(entity),
    async readNativeResults(operationIds) {
      const created = await reads.notes.created(operationIds);
      return new Map([...created].map(([operationId, note]) => (
        [operationId, { ...presented(note), projectIds: note.projectIds, assetIds: note.assetIds }]
      )));
    },
    resultLocation: ({ url }) => url,
    describeRefusal(code) {
      return NOTE_CREATION_REFUSALS[code] ? { message: NOTE_CREATION_REFUSALS[code] } : null;
    },
  };
  return [
    defineCreationAdapter({
      ...shared,
      operationType: NOTE_PAGE_CREATE_OPERATION,
      label: 'New Page',
      // Every issuance for a Book or Chapter parent (enhanced New Page
      // dialogs, the standalone form with script, and native preparation) is
      // a scoped check-and-issue: refused while this owner has an
      // issued-and-deliverable or accepted-and-unresolved New Page operation
      // for the same parent. Project Note keeps open issuance.
      issuance: 'exclusive',
      refusalCodes: ['NOTE_INVALID', 'BOOK_CHAPTER_MISMATCH', 'BOOK_NOT_FOUND', 'CHAPTER_NOT_FOUND'],
      parseScope(raw) {
        const target = parsePageScope(raw);
        return target ? `${target.kind}:${target.id}` : null;
      },
      // Core issues a ticket only while the parent exists. Status, recovery
      // and listing stay available for the owner's history after it is gone.
      authorizeScope: ({ scope }) => parsePageScope(scope) !== null,
      canonicalize: canonicalizePage,
      // The standalone New Page form of the operation's own parent, resuming
      // it (verification only, routes/notes.js GET /notes/new). The operation
      // id only; never the ticket.
      nativeFormLocation({ scope, operationId }) {
        const target = parsePageScope(scope);
        if (!target || typeof operationId !== 'string' || !/^[0-9a-f]{32}$/.test(operationId)) return null;
        return `/notes/new?${target.kind}Id=${target.id}&resumeOperation=${operationId}`;
      },
      async describeScope({ scope }) {
        const target = parsePageScope(scope);
        if (!target) return null;
        if (target.kind === 'book') {
          const book = await reads.books.find(target.id);
          return book ? `Book “${book.title}”` : null;
        }
        const { chapter, book } = await reads.books.chapter(target.id);
        return chapter && book ? `Chapter “${book.title} / ${chapter.title}”` : null;
      },
    }),
    defineCreationAdapter({
      ...shared,
      operationType: PROJECT_NOTE_CREATE_OPERATION,
      label: 'Project Note',
      refusalCodes: Object.keys(NOTE_CREATION_REFUSALS),
      parseScope(raw) {
        const projectId = parseProjectScope(raw);
        return projectId === null ? null : projectNoteCreationScope(projectId);
      },
      authorizeScope: ({ scope }) => parseProjectScope(scope) !== null,
      canonicalize: canonicalizeProjectNote,
      async describeScope({ scope }) {
        const project = await reads.projects.find(parseProjectScope(scope));
        return project ? `Project “${project.title}”` : null;
      },
    }),
  ];
}
