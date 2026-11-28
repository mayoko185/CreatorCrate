/**
 * ID-04 — production Notes creation adapters for the shared idempotent
 * creation foundation (creation-operation-orchestrator.js, ID-01..ID-03).
 *
 * Two server-controlled operation types, one per existing route family:
 *
 *   notes.page.create          POST /notes — Book New Page, Chapter New Page,
 *                              standalone New Page (/notes/new).
 *                              Scope: the submitted parent, `book:<id>`
 *                              (Book-root Page) or `chapter:<id>`.
 *   notes.project-note.create  POST /notes/projects/:projectId — Project Detail
 *                              Create Note. Scope: `project:<id>` from the
 *                              route (authoritative host); the Book/Chapter
 *                              location is part of the submitted intent.
 *                              Key required (WP04A-3); POST /notes required
 *                              too (WP04A-4).
 *
 * A ticket is bound to one type and one scope, so a ticket issued for one
 * parent or Project can never create under another (CREATION_KEY_MISMATCH),
 * and a ticket of one route family can never run on the other.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding): every submitted value
 * that determines the created Page, exactly as the domain will create it —
 * the exact title string, the exact Markdown string (no line-ending, Unicode
 * or whitespace normalization), the placement, and the Project/Asset
 * connections as sets (the junction tables are unordered and the domain
 * de-duplicates). Transport (CSRF, ticket) and unknown presentation fields are
 * excluded. Malformed or ambiguous input (repeated scalar fields, non-text
 * values, ill-formed Unicode, non-canonical IDs, contradictory placement) is
 * refused before anything is admitted (`input-invalid`; the ticket stays
 * unused).
 *
 * Execution: `create` builds the existing repositories and Note service over
 * the transaction-scoped write handle of that one call (never an app-graph
 * service), so the whole Page graph — Note row, Book contents or Chapter
 * order, Project and Asset connections, and the stable result identity
 * (note_creation_operations) — commits in the orchestrator's completion
 * transaction together with the committed receipt. Current domain eligibility
 * (parent exists, Chapter belongs to its Book, host Project exists, selected
 * Assets exist and belong to the host, associations exist) is re-checked
 * there; a domain refusal becomes a definitive rejected receipt with nothing
 * written. Activity logging stays at the route's delivery boundary (first
 * confirmed commit only).
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import { createAssetRepository } from '../data/asset-repository.js';
import { createBookContentRepository } from '../data/book-content-repository.js';
import { createBookRepository } from '../data/book-repository.js';
import { createChapterRepository } from '../data/chapter-repository.js';
import { createNoteCreationResultReader, createNoteRepository } from '../data/note-repository.js';
import { createProjectRepository } from '../data/project-repository.js';
import { BookNotFoundError } from './book-service.js';
import { ChapterNotFoundError } from './chapter-service.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';
import {
  normalizeAssetIds,
  normalizeProjectIds,
  parseProjectPageLocation,
  resolveHostProjectIds,
} from './note-creation-input.js';
import { createNoteService, NoteValidationError } from './note-service.js';
import { ProjectNotFoundError } from './project-service.js';

export const NOTE_PAGE_CREATE_OPERATION = 'notes.page.create';
export const PROJECT_NOTE_CREATE_OPERATION = 'notes.project-note.create';
/** Result reference kind: `{ kind: 'note', id: notes.id, key: operation id }`. */
export const NOTE_RESULT_KIND = 'note';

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
    intent: {
      bookId: placement.kind === 'book' ? placement.id : null,
      chapterId: placement.kind === 'chapter' ? placement.id : null,
      title, content, projectIds, assetIds,
    },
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
  const placement = location.chapterId === undefined ? 'book' : 'chapter';
  const bookId = location.bookId ?? null;
  const chapterId = location.chapterId ?? null;
  return {
    intent: { projectId, bookId, chapterId, title, content, assetIds },
    fingerprintFields: [
      ['host', projectId],
      ['placement', placement],
      ['bookId', bookId],
      ['chapterId', chapterId],
      ['title', title],
      ['content', content],
      ['assetIds', asSet(assetIds)],
    ],
  };
}

// ─── Execution over the transaction-scoped handle ──────────────────────────

/**
 * The existing Note service and repositories, constructed over one scoped
 * handle for one execution. No logger (activity is recorded at the delivery
 * boundary after the first confirmed commit), no revision settings (creation
 * writes no revision) and no deletion-snapshot repository (no cleanup runs).
 */
function scopedNoteService(db) {
  return createNoteService({
    db,
    noteRepository: createNoteRepository(db),
    projectRepository: createProjectRepository(db),
    assetRepository: createAssetRepository(db),
    chapterRepository: createChapterRepository(db),
    bookRepository: createBookRepository(db),
    bookContentRepository: createBookContentRepository(db),
  });
}

function refusalFor(error) {
  if (error instanceof NoteValidationError) {
    const code = Object.hasOwn(NOTE_CREATION_REFUSALS, error.code ?? '') ? error.code : 'NOTE_INVALID';
    return new CreationRefusal(code, { fields: error.errors, message: error.message });
  }
  if (error instanceof ChapterNotFoundError) return new CreationRefusal('CHAPTER_NOT_FOUND');
  if (error instanceof BookNotFoundError) return new CreationRefusal('BOOK_NOT_FOUND');
  if (error instanceof ProjectNotFoundError) return new CreationRefusal('PROJECT_NOT_FOUND');
  // Anything else is not a definitive refusal: the whole transaction rolls
  // back and the accepted operation stays retryable.
  return error;
}

function resultRefs(note, operationId) {
  return { resultRefs: [{ kind: NOTE_RESULT_KIND, id: note.id, key: operationId }] };
}

// ─── Read hooks (read-only scoped handles) ─────────────────────────────────

function exists(db, table, id) {
  return db.prepare(`SELECT 1 FROM ${table} WHERE id = ?`).get(id) !== undefined;
}

// A committed receipt resolves to its Page only while note_creation_operations
// pairs the referenced id with the receipt's own operation id. Notes have no
// per-resource visibility beyond the authenticated (or visitor) owner the
// ledger already enforces, so an existing result is always viewable — also
// after its Book, Chapter or Project was archived, edited or emptied.
function resolveNoteResult({ db, resultRefs: refs }) {
  const ref = Array.isArray(refs) ? refs.find((candidate) => candidate?.kind === NOTE_RESULT_KIND) : null;
  if (!ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') return { state: 'unauthorized' };
  const note = createNoteCreationResultReader(db).findCreatedNote(ref.id, ref.key);
  if (!note) return { state: 'deleted' };
  return {
    state: 'available',
    result: {
      id: note.id,
      title: note.title,
      bookId: note.book_id,
      chapterId: note.chapter_id,
      url: `/notes/${note.id}`,
      projectIds: note.projectIds,
      assetIds: note.assetIds,
    },
  };
}

function resultLocation(result) {
  return typeof result?.url === 'string' ? result.url : null;
}

/**
 * The production Notes creation adapters. Self-contained: every database
 * access goes through the scoped handle the orchestrator passes to a hook.
 */
export function createNoteCreationAdapters() {
  const page = defineCreationAdapter({
    operationType: NOTE_PAGE_CREATE_OPERATION,
    label: 'New Page',
    execution: 'database',
    // WP04A-4: every maintained caller of POST /notes now sends a key. Book
    // and Chapter New Page dialogs (Book/Chapter Detail) and the standalone
    // New Page (/notes/new, the same dialog rendered open, and its native
    // re-renders) go through the shared creation controller when script runs;
    // without script the standalone form carries the ticket its deliberate
    // native preparation issued (POST /notes/new/prepare, exclusive
    // prepareNativeCreationForm, hidden `_creationOperation`; WP04A-F1). An
    // unkeyed request is answered 428 CREATION_KEY_REQUIRED and creates
    // nothing; no key is synthesized for it.
    keyEnforcement: 'required',
    // WP04A-F3: every issuance for a Book or Chapter parent (enhanced New
    // Page dialogs, the standalone form with script, and native preparation)
    // is the orchestrator's scoped check-and-issue: refused while this owner
    // has an issued-and-deliverable or accepted-and-unresolved New Page
    // operation for the same parent. Project Note keeps open issuance.
    issuance: 'exclusive',
    refusalCodes: ['NOTE_INVALID', 'BOOK_CHAPTER_MISMATCH', 'BOOK_NOT_FOUND', 'CHAPTER_NOT_FOUND'],
    parseScope(raw) {
      const target = parsePageScope(raw);
      return target ? `${target.kind}:${target.id}` : null;
    },
    // Issuance requires the parent to exist now. Status, recovery and listing
    // stay available for the owner's history after the parent is gone.
    authorizeScope({ db, scope, purpose }) {
      const target = parsePageScope(scope);
      if (!target) return false;
      if (purpose !== 'issue') return true;
      return exists(db, target.kind === 'book' ? 'books' : 'chapters', target.id);
    },
    canonicalize: canonicalizePage,
    create({ db, intent, operationId }) {
      const service = scopedNoteService(db);
      try {
        const note = service.createNote({
          ...(intent.chapterId === null ? { bookId: intent.bookId } : { chapterId: intent.chapterId }),
          title: intent.title,
          content: intent.content,
          projectIds: [...intent.projectIds],
          assetIds: [...intent.assetIds],
        }, { creationOperationId: operationId });
        return resultRefs(note, operationId);
      } catch (error) {
        throw refusalFor(error);
      }
    },
    resolveResult: resolveNoteResult,
    resultLocation,
    // WP04A-4: the standalone New Page form of the operation's own parent,
    // resuming it (verification only, routes/notes.js GET /notes/new). The
    // operation id only; never the ticket.
    nativeFormLocation({ scope, operationId }) {
      const target = parsePageScope(scope);
      if (!target || typeof operationId !== 'string' || !/^[0-9a-f]{32}$/.test(operationId)) return null;
      return `/notes/new?${target.kind}Id=${target.id}&resumeOperation=${operationId}`;
    },
    describeRefusal(code) {
      return NOTE_CREATION_REFUSALS[code] ? { message: NOTE_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ db, scope }) {
      const target = parsePageScope(scope);
      if (!target) return null;
      if (target.kind === 'book') {
        const book = db.prepare('SELECT title FROM books WHERE id = ?').get(target.id);
        return book ? `Book “${book.title}”` : null;
      }
      const chapter = db.prepare(`
        SELECT chapters.title AS chapter, books.title AS book
        FROM chapters JOIN books ON books.id = chapters.book_id WHERE chapters.id = ?
      `).get(target.id);
      return chapter ? `Chapter “${chapter.book} / ${chapter.chapter}”` : null;
    },
  });

  const projectNote = defineCreationAdapter({
    operationType: PROJECT_NOTE_CREATE_OPERATION,
    label: 'Project Note',
    execution: 'database',
    // WP04A-3: every maintained caller of POST /notes/projects/:projectId now
    // sends a key. Its one form is Project Detail's Create Note, mounted only
    // by script (GET /notes/projects/:projectId/new is a closed dialog
    // fragment, opened by a type="button" control); its submissions go through
    // the shared creation controller, and its CodeMirror editor refuses the
    // unkeyed native fallback (notes-editor.js refusesNativeSubmission). An
    // unkeyed request is answered 428 CREATION_KEY_REQUIRED and creates
    // nothing; no key is synthesized for it. POST /notes is required too
    // (WP04A-4).
    keyEnforcement: 'required',
    refusalCodes: ['NOTE_INVALID', 'BOOK_CHAPTER_MISMATCH', 'BOOK_NOT_FOUND', 'CHAPTER_NOT_FOUND', 'PROJECT_NOT_FOUND'],
    parseScope(raw) {
      const projectId = parseProjectScope(raw);
      return projectId === null ? null : projectNoteCreationScope(projectId);
    },
    // Archived Projects stay eligible, as everywhere in Notes.
    authorizeScope({ db, scope, purpose }) {
      const projectId = parseProjectScope(scope);
      if (projectId === null) return false;
      if (purpose !== 'issue') return true;
      return exists(db, 'projects', projectId);
    },
    canonicalize: canonicalizeProjectNote,
    create({ db, intent, operationId }) {
      const service = scopedNoteService(db);
      try {
        const note = service.createProjectNote(intent.projectId, {
          ...(intent.chapterId === null ? {} : { chapterId: intent.chapterId }),
          ...(intent.bookId === null ? {} : { bookId: intent.bookId }),
          title: intent.title,
          content: intent.content,
          projectIds: [intent.projectId],
          assetIds: [...intent.assetIds],
        }, { creationOperationId: operationId });
        return resultRefs(note, operationId);
      } catch (error) {
        throw refusalFor(error);
      }
    },
    resolveResult: resolveNoteResult,
    resultLocation,
    describeRefusal(code) {
      return NOTE_CREATION_REFUSALS[code] ? { message: NOTE_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ db, scope }) {
      const projectId = parseProjectScope(scope);
      if (projectId === null) return null;
      const project = db.prepare('SELECT title FROM projects WHERE id = ?').get(projectId);
      return project ? `Project “${project.title}”` : null;
    },
  });

  return [page, projectNote];
}
