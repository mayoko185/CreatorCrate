/**
 * The Pages of the Notes as their pages use them: read, saved, restored from
 * a revision, moved, ordered, deleted and brought back. CreatorCrate Core
 * reads and changes them and alone decides
 * (native/creatorcrate-native/src/persistence/notes.rs and notes/undo.rs);
 * this service words its answers and refusals as the Notes routes always have.
 * A Page is created by a keyed operation (note-creation-operations.js).
 *
 * A change is told as Core committed it, also when nothing can be read after
 * it, and its activity is recorded once, for that commit.
 */
import crypto from 'node:crypto';
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { assertBookHierarchySubmission, BookHierarchyValidationError } from './book-hierarchy.js';
import { BookContentIntegrityError, BookNotFoundError } from './book-service.js';
import { ChapterNotFoundError } from './chapter-service.js';
import { ProjectNotFoundError } from './project-service.js';

export const NOTE_TITLE_MAX = 200;

export class NoteValidationError extends Error {
  constructor(errors, { code } = {}) {
    super('Note validation failed');
    this.name = 'NoteValidationError';
    this.errors = errors;
    if (code) this.code = code;
  }
}

export class NoteNotFoundError extends Error {
  constructor(id) {
    super(`Note ${id} not found`);
    this.name = 'NoteNotFoundError';
    this.status = 404;
  }
}

/**
 * A Related Notes reorder was based on a membership or order snapshot that no
 * longer matches the Project's current effective order. Nothing was saved.
 */
export class NoteRelatedOrderStaleError extends Error {
  constructor(projectId) {
    super(`Related Notes for Project ${projectId} changed. Reload before changing their order.`);
    this.name = 'NoteRelatedOrderStaleError';
    this.status = 409;
    this.code = 'RELATED_NOTES_ORDER_STALE';
    this.projectId = projectId;
  }
}

export class NoteRevisionNotFoundError extends Error {
  constructor(noteId, revisionId) {
    super(`Revision ${revisionId} for Note ${noteId} not found`);
    this.name = 'NoteRevisionNotFoundError';
    this.status = 404;
    this.code = 'NOTE_REVISION_NOT_FOUND';
  }
}

export class NoteRevisionMalformedError extends Error {
  constructor(noteId, revisionId) {
    super(`Revision ${revisionId} for Note ${noteId} is malformed.`);
    this.name = 'NoteRevisionMalformedError';
    this.code = 'MALFORMED_REVISION';
  }
}

export class NoteRevisionAssociationUnavailableError extends Error {
  constructor(noteId, revisionId) {
    super(`Revision ${revisionId} for Note ${noteId} references unavailable associations.`);
    this.name = 'NoteRevisionAssociationUnavailableError';
    this.code = 'REVISION_ASSOCIATION_UNAVAILABLE';
  }
}

const NOTE_DELETION_LIST_LIMIT = 10;
const HEX_256_BIT = /^[0-9a-f]{64}$/;

const UNDO_ERROR_STATUS = {
  UNDO_UNAVAILABLE: 404,
  UNDO_EXPIRED: 410,
  UNDO_SNAPSHOT_TOO_LARGE: 422,
};

export class NoteDeletionUndoError extends Error {
  constructor(code, message = 'This Page deletion cannot be undone.') {
    super(message);
    this.name = 'NoteDeletionUndoError';
    this.code = code;
    this.status = UNDO_ERROR_STATUS[code] ?? 409;
  }
}

/** A random 256-bit public locator for one Page deletion. */
export function createNoteDeletionId() {
  return crypto.randomBytes(32).toString('hex');
}

function assertPlainObject(value, fieldLabel) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    throw new NoteValidationError({ [fieldLabel]: 'Input must be an object.' });
  }
}

const isId = (value) => typeof value === 'number' && Number.isSafeInteger(value) && value > 0;

function assertPositiveIntegerId(value, fieldLabel = 'id') {
  if (!isId(value)) throw new NoteValidationError({ [fieldLabel]: `${fieldLabel} must be a positive integer.` });
}

function assertHex256(value, fieldLabel) {
  if (typeof value !== 'string' || !HEX_256_BIT.test(value)) {
    throw new NoteValidationError({ [fieldLabel]: `${fieldLabel} is invalid.` });
  }
}

const ascending = (ids) => [...new Set(ids)].sort((left, right) => left - right);

/**
 * Structural validation of a Related Notes reorder submission: both lists are
 * arrays of distinct positive safe-integer Note IDs. Nothing is coerced,
 * deduplicated, or dropped. Membership is Core's to check, against the current
 * Related Notes set, in the transaction that writes the order.
 */
function assertRelatedOrderSubmission(submission) {
  assertPlainObject(submission, 'order');
  const errors = {};
  for (const field of ['expectedNoteIds', 'orderedNoteIds']) {
    const value = submission[field];
    if (!Array.isArray(value)) errors[field] = `${field} must be an array of Note IDs.`;
    else if (!value.every(isId)) errors[field] = `${field} must contain positive integer Note IDs.`;
    else if (new Set(value).size !== value.length) errors[field] = `${field} must not contain duplicate Note IDs.`;
  }
  if (Object.keys(errors).length > 0) throw new NoteValidationError(errors);
}

function assertOrder(orderedIds) {
  if (!Array.isArray(orderedIds)) throw new NoteValidationError({ orderedIds: 'orderedIds must be an array.' });
  if (!orderedIds.every(isId)) throw new NoteValidationError({ orderedIds: 'Note IDs must be positive integers.' });
}

function noteContext({ id, book_id: bookId, chapter_id: chapterId }) {
  return { bookId, ...(chapterId === null ? {} : { chapterId }), noteId: id };
}

/**
 * @param {object} deps
 * @param {object} deps.reads - Core's Page reads (`notes` of catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 * @param {object} [deps.applicationLogger]
 */
export function createNoteService({ reads, changes, applicationLogger = null } = {}) {
  if (typeof reads?.related !== 'function' || typeof changes?.updatePage !== 'function') {
    throw new Error('createNoteService requires the Core Page reads and changes.');
  }

  function logActivity(event, context) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'notes',
        message: 'Note activity completed.',
        context,
      });
    } catch {
      // Activity logging must never alter the completed Note operation.
    }
  }

  // What Core decided, a refusal as this service's own; what it is about is
  // named by `about`.
  async function decided(change, { noteId, revisionId, bookId, chapterId, projectId } = {}) {
    try {
      return await change;
    } catch (cause) {
      if (!(cause instanceof CatalogueChangeRefusal)) throw cause;
      const { code, fields } = cause;
      switch (code) {
        case 'NOTE_NOT_FOUND': throw new NoteNotFoundError(noteId);
        case 'BOOK_NOT_FOUND': throw new BookNotFoundError(bookId);
        case 'CHAPTER_NOT_FOUND': throw new ChapterNotFoundError(chapterId);
        case 'PROJECT_NOT_FOUND': throw new ProjectNotFoundError(projectId);
        case 'NOTE_REVISION_NOT_FOUND': throw new NoteRevisionNotFoundError(noteId, revisionId);
        case 'MALFORMED_REVISION': throw new NoteRevisionMalformedError(noteId, revisionId);
        case 'REVISION_ASSOCIATION_UNAVAILABLE': throw new NoteRevisionAssociationUnavailableError(noteId, revisionId);
        case 'RELATED_NOTES_ORDER_STALE': throw new NoteRelatedOrderStaleError(projectId);
        case 'HIERARCHY_INTEGRITY': throw new BookContentIntegrityError(fields?.hierarchy ?? 'The Book hierarchy is damaged.', { code });
        case 'HIERARCHY_STALE': throw new BookHierarchyValidationError(fields?.hierarchy, { code, status: 409 });
        case 'HIERARCHY_INVALID': throw new BookHierarchyValidationError(fields?.hierarchy);
        case 'UNDO_DELETION_ID_CONFLICT': throw new NoteDeletionUndoError(code, 'This deletion ID has already been used.');
        case 'UNDO_SNAPSHOT_TOO_LARGE':
          throw new NoteDeletionUndoError(code, 'The Page and its revisions are too large to keep for Undo.');
        default:
          if (code.startsWith('UNDO_')) throw new NoteDeletionUndoError(code);
          throw new NoteValidationError(
            fields ?? { general: 'The Page was not changed.' },
            code === 'RELATED_NOTES_ORDER_INVALID' ? { code } : {},
          );
      }
    }
  }

  async function ownedDeletion(deletionId, ownerKey) {
    const known = [deletionId, ownerKey].every((value) => typeof value === 'string' && HEX_256_BIT.test(value));
    const receipt = known ? await reads.deletion(deletionId, ownerKey) : null;
    if (!receipt) throw new NoteDeletionUndoError('UNDO_UNAVAILABLE');
    return receipt;
  }

  async function move(noteId, target) {
    const { record, from } = await decided(changes.movePage(noteId, target), { noteId, ...target });
    if (from.book_id !== record.book_id || from.chapter_id !== record.chapter_id) {
      logActivity('note.moved', {
        ...noteContext({ id: noteId, ...from }),
        destinationBookId: record.book_id,
        ...(record.chapter_id === null ? {} : { destinationChapterId: record.chapter_id }),
      });
    }
    return record;
  }

  async function order(container, orderedIds) {
    assertOrder(orderedIds);
    const ordered = await decided(changes.reorderPages(container, orderedIds), container);
    if (ordered.changed) logActivity('note.reordered', { ...container, affectedCount: ordered.count });
    return ordered;
  }

  return {
    /**
     * The `note.created` activity of a keyed creation, recorded by the route
     * after the delivery that itself committed (never on replay, status or
     * recovery).
     */
    recordNoteCreatedActivity({ id, bookId, chapterId }) {
      logActivity('note.created', noteContext({ id, book_id: bookId, chapter_id: chapterId ?? null }));
    },

    /** A Page with its text, `projectIds` and `assetIds`. */
    async getNote(id) {
      assertPositiveIntegerId(id);
      const note = await reads.find(id);
      if (!note) throw new NoteNotFoundError(id);
      return note;
    },

    /** A Page's revisions, newest first: `{ id, created_at }`, without what they keep. */
    async listNoteRevisions(id) {
      assertPositiveIntegerId(id);
      const revisions = await reads.revisions(id);
      if (!revisions) throw new NoteNotFoundError(id);
      return revisions;
    },

    /** One revision whole, with the ids it was connected to and those of them that are gone. */
    async getNoteRevision(noteId, revisionId) {
      assertPositiveIntegerId(noteId);
      assertPositiveIntegerId(revisionId, 'revisionId');
      const found = await reads.revision(noteId, revisionId);
      if (!found) throw new NoteNotFoundError(noteId);
      if (!found.revision) throw new NoteRevisionNotFoundError(noteId, revisionId);
      const { readable, ...revision } = found.revision;
      if (!readable) throw new NoteRevisionMalformedError(noteId, revisionId);
      return revision;
    },

    /** Saves the Page as the revision has it, or changes nothing. The Page, without its text. */
    async restoreNoteRevision(noteId, revisionId) {
      assertPositiveIntegerId(noteId, 'noteId');
      assertPositiveIntegerId(revisionId, 'revisionId');
      const { record, changed } = await decided(changes.restorePageRevision(noteId, revisionId), { noteId, revisionId });
      if (changed) logActivity('note.restored', { ...noteContext(record), revisionId });
      return record;
    },

    /** Every Page in the order of the shelf, without their texts. */
    listNotes: () => reads.list(),

    /**
     * The notes related to one Project, each once, in the Project's effective
     * order (saved project-specific ranks first, then Notes hierarchy order),
     * whether linked to the Project directly (`projectLinked`), through Assets
     * it owns (`assetIds`), or both. With `texts`, also what they say.
     *
     * @returns {Promise<{ projectId: number, notes: Array<object & { projectLinked: boolean, assetIds: number[] }> }>}
     */
    async listRelatedNotesForProject(projectId, { texts = true } = {}) {
      assertPositiveIntegerId(projectId, 'projectId');
      const notes = await reads.related(projectId, { texts });
      if (!notes) throw new ProjectNotFoundError(projectId);
      return { projectId, notes };
    },

    /**
     * Save one Project's Related Notes order. `orderedNoteIds` must be an
     * exact permutation of the Project's current Related Notes, and
     * `expectedNoteIds` must equal their current effective order (the snapshot
     * the reorder was based on). Content edits never affect the snapshot;
     * membership changes and fallback hierarchy moves do.
     *
     * Throws NoteValidationError (malformed input or not an exact
     * permutation), ProjectNotFoundError, or NoteRelatedOrderStaleError (409).
     * Ranks of other Projects and all Notes hierarchy ordering are untouched.
     *
     * The notes are told as `{ id, title }` in their new order; the titles are
     * read before it is written, so a committed order is always told.
     */
    async reorderRelatedNotesForProject(projectId, submission) {
      assertPositiveIntegerId(projectId, 'projectId');
      assertRelatedOrderSubmission(submission);
      const { expectedNoteIds, orderedNoteIds } = submission;
      const before = await reads.related(projectId);
      if (!before) throw new ProjectNotFoundError(projectId);
      const titles = new Map(before.map(({ id, title }) => [id, title]));
      const ordered = await decided(changes.reorderRelatedNotes(projectId, expectedNoteIds, orderedNoteIds), { projectId });
      if (ordered.changed) logActivity('note.related_order.saved', { projectId, affectedCount: ordered.count });
      return { projectId, changed: ordered.changed, notes: orderedNoteIds.map((id) => ({ id, title: titles.get(id) ?? '' })) };
    },

    /** The Pages of a Chapter in their order, without their texts. */
    async listNotesForChapter(chapterId) {
      assertPositiveIntegerId(chapterId, 'chapterId');
      const notes = await reads.of({ chapterId });
      if (!notes) throw new ChapterNotFoundError(chapterId);
      return notes;
    },

    /** The Pages directly in a Book, likewise. */
    async listNotesForBook(bookId) {
      assertPositiveIntegerId(bookId, 'bookId');
      const notes = await reads.of({ bookId });
      if (!notes) throw new BookNotFoundError(bookId);
      return notes;
    },

    /** What a Book holds, as an order of it is submitted. */
    async getBookHierarchy(bookId) {
      assertPositiveIntegerId(bookId, 'bookId');
      const found = await reads.hierarchy(bookId);
      if (!found) throw new BookNotFoundError(bookId);
      if (found.damage !== null) throw new BookContentIntegrityError(found.damage, { code: 'HIERARCHY_INTEGRITY' });
      return found.hierarchy;
    },

    /**
     * Saves what `input` has of a Page's title, text and connections. The Page
     * as this save leaves it: what was not submitted is taken from `current`,
     * the Page as the caller has read it, or else read again.
     */
    async updateNote(id, input, { current = null } = {}) {
      assertPositiveIntegerId(id);
      assertPlainObject(input, 'input');
      const errors = {};
      for (const field of ['bookId', 'chapterId']) {
        if (Object.hasOwn(input, field)) errors[field] = `${field} cannot be changed by updating a Note.`;
      }
      if (Object.keys(errors).length > 0) throw new NoteValidationError(errors);
      const { title, content, projectIds, assetIds } = input;
      const { record, changed } = await decided(changes.updatePage(id, { title, content, projectIds, assetIds }), { noteId: id });
      if (changed) logActivity('note.updated', noteContext(record));
      const kept = current ?? ([content, projectIds, assetIds].includes(undefined) ? await reads.find(id) : null);
      return {
        ...record,
        content: content ?? kept?.content,
        projectIds: projectIds === undefined ? kept?.projectIds : ascending(projectIds),
        assetIds: assetIds === undefined ? kept?.assetIds : ascending(assetIds),
      };
    },

    /** Deletes a Page for good, with its revisions; the Page as it was. */
    async deleteNote(id) {
      assertPositiveIntegerId(id);
      const { record } = await decided(changes.deletePage(id), { noteId: id });
      logActivity('note.deleted', noteContext(record));
      return record;
    },

    /**
     * Delete a Page and keep what undoes it, in one transaction, or refuse and
     * change nothing.
     *
     * @param {number} noteId
     * @param {{ deletionId: string, ownerKey: string }} context - `ownerKey` is
     *   the requester's own, which Core checks against the request's evidence
     */
    async deleteNoteWithUndo(noteId, { deletionId, ownerKey } = {}) {
      assertPositiveIntegerId(noteId);
      assertHex256(deletionId, 'deletionId');
      assertHex256(ownerKey, 'ownerKey');
      const { record, created_at: createdAt, expires_at: expiresAt } = await decided(
        changes.deletePage(noteId, { deletionId, ownerKey }), { noteId },
      );
      logActivity('note.deleted', noteContext(record));
      return {
        deletionId,
        noteId: record.id,
        bookId: record.book_id,
        chapterId: record.chapter_id,
        title: record.title,
        status: 'available',
        createdAt,
        expiresAt,
      };
    },

    /**
     * Safe status of one owned deletion. Exposes neither the payload nor a token.
     *
     * @returns {Promise<{ deletionId: string, noteId: number, bookId: number, chapterId: number|null, status: 'available'|'restored'|'expired', createdAt: number, expiresAt: number, restoredAt: number|null }>}
     */
    async getNoteDeletionUndo(deletionId, { ownerKey } = {}) {
      const { refusal: _refusal, title: _title, ...receipt } = await ownedDeletion(deletionId, ownerKey);
      return receipt;
    },

    /**
     * The owner's active deletions directly inside one parent, newest first, so
     * a clean parent URL can rediscover them. Carries no payload and no token.
     * chapterId null means Pages directly in the Book.
     *
     * @returns {Promise<{ deletions: Array<{ deletionId: string, noteId: number, bookId: number, chapterId: number|null, title: string|null, status: 'available', createdAt: number, expiresAt: number }>, hasMore: boolean }>}
     */
    async listNoteDeletionUndos({ ownerKey, bookId = null, chapterId = null } = {}) {
      assertHex256(ownerKey, 'ownerKey');
      const rows = await reads.deletions(ownerKey, { bookId, chapterId });
      return {
        deletions: rows.slice(0, NOTE_DELETION_LIST_LIMIT).map(({ refusal: _refusal, restoredAt: _restoredAt, ...deletion }) => deletion),
        hasMore: rows.length > NOTE_DELETION_LIST_LIMIT,
      };
    },

    /**
     * The receipt identity of one active deletion of its verified owner, which
     * the native owner derives the action token from, so Undo survives
     * navigation, refresh and restart. Refused once it can no longer be undone.
     *
     * @throws {NoteDeletionUndoError} UNDO_UNAVAILABLE, UNDO_EXPIRED or UNDO_ALREADY_RESTORED
     */
    async issueNoteDeletionUndoAction(deletionId, { ownerKey } = {}) {
      const { refusal, title: _title, ...receipt } = await ownedDeletion(deletionId, ownerKey);
      if (refusal !== null) throw new NoteDeletionUndoError(refusal);
      return receipt;
    },

    /**
     * Restore a deleted Page completely or refuse with a NoteDeletionUndoError.
     * A refused or failed attempt changes nothing and keeps the opportunity.
     *
     * @param {string} deletionId
     * @param {{ ownerKey: string, verifiedReceipt: { noteId: number, expiresAt: number } }} context
     *   `verifiedReceipt` is the identity the native owner verified the token for
     * @returns {Promise<{ deletionId: string, noteId: number, bookId: number, chapterId: number|null, status: 'restored', restoredAt: number }>}
     */
    async restoreDeletedNote(deletionId, { ownerKey, verifiedReceipt = null } = {}) {
      const { noteId, expiresAt } = verifiedReceipt ?? {};
      if (![deletionId, ownerKey].every((value) => typeof value === 'string' && HEX_256_BIT.test(value))
        || !isId(noteId) || !isId(expiresAt)) {
        throw new NoteDeletionUndoError('UNDO_UNAVAILABLE');
      }
      const restored = await decided(changes.undoPageDeletion({ deletionId, ownerKey, noteId, expiresAt }));
      const { page_id: id, book_id: bookId, chapter_id: chapterId, restored_at: restoredAt } = restored;
      logActivity('note.deletion_undone', noteContext({ id, book_id: bookId, chapter_id: chapterId }));
      return { deletionId, noteId: id, bookId, chapterId, status: 'restored', restoredAt };
    },

    /** `{ count, changed }`, here and below. */
    async reorderNotes(chapterId, orderedIds) {
      assertPositiveIntegerId(chapterId, 'chapterId');
      return order({ chapterId }, orderedIds);
    },

    async reorderBookPages(bookId, orderedIds) {
      assertPositiveIntegerId(bookId, 'bookId');
      return order({ bookId }, orderedIds);
    },

    /**
     * Saves the whole hierarchy of a Book at once: `{ changed, hierarchy }`.
     * Refused with a BookHierarchyValidationError, `HIERARCHY_STALE` when it is
     * no longer the one the order was made from.
     */
    async reorderBookHierarchy(bookId, submission) {
      assertPositiveIntegerId(bookId, 'bookId');
      const { expected, target } = assertBookHierarchySubmission(submission);
      const changed = await decided(changes.reorderBookHierarchy(bookId, expected, target), { bookId });
      if (changed) logActivity('book.hierarchy.reordered', { bookId });
      return { changed, hierarchy: target };
    },

    /** Moves a Page to the end of the Book, outside its Chapters; the Page, without its text. */
    async moveNote(noteId, { bookId } = {}) {
      assertPositiveIntegerId(noteId);
      assertPositiveIntegerId(bookId, 'bookId');
      return move(noteId, { bookId });
    },

    async moveNoteToChapter(noteId, chapterId) {
      assertPositiveIntegerId(noteId);
      assertPositiveIntegerId(chapterId, 'targetChapterId');
      return move(noteId, { chapterId });
    },
  };
}
