/**
 * The Chapters of a Book as the Notes pages use them: read, retitled, ordered
 * and deleted. CreatorCrate Core reads and changes them and alone decides
 * (native/creatorcrate-native/src/persistence/books.rs); this service words
 * its answers and refusals as the Notes routes always have. A Chapter is
 * created by a keyed operation (chapter-creation-operations.js).
 */
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { BookNotFoundError } from './book-service.js';

export const CHAPTER_TITLE_MAX = 200;

export class ChapterValidationError extends Error {
  constructor(errors) {
    super('Chapter validation failed');
    this.name = 'ChapterValidationError';
    this.errors = errors;
  }
}

export class ChapterNotFoundError extends Error {
  constructor(id) {
    super(`Chapter ${id} not found`);
    this.name = 'ChapterNotFoundError';
    this.status = 404;
  }
}

export class ChapterNotEmptyError extends Error {
  constructor(id) {
    super(`Chapter ${id} cannot be deleted while it contains Notes.`);
    this.name = 'ChapterNotEmptyError';
    this.status = 409;
    this.code = 'CHAPTER_NOT_EMPTY';
  }
}

function assertPositiveIntegerId(value, fieldLabel = 'id') {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value <= 0) {
    throw new ChapterValidationError({
      [fieldLabel]: `${fieldLabel} must be a positive integer.`,
    });
  }
}

/**
 * @param {object} deps
 * @param {object} deps.reads - Core's Book reads (catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 * @param {object} [deps.applicationLogger]
 */
export function createChapterService({ reads, changes, applicationLogger = null } = {}) {
  if (typeof reads?.chapter !== 'function' || typeof changes?.updateChapter !== 'function') {
    throw new Error('createChapterService requires the Core Book reads and changes.');
  }

  function logActivity(event, context) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'notes',
        message: 'Chapter activity completed.',
        context,
      });
    } catch {
      // Activity logging must never alter the completed Chapter operation.
    }
  }

  // What Core decided about the Chapter or the Book `id`, a refusal as this
  // service's own.
  async function decided(id, change) {
    try {
      return await change;
    } catch (cause) {
      if (!(cause instanceof CatalogueChangeRefusal)) throw cause;
      if (cause.code === 'BOOK_NOT_FOUND') throw new BookNotFoundError(id);
      if (cause.code === 'CHAPTER_NOT_FOUND') throw new ChapterNotFoundError(id);
      if (cause.code === 'CHAPTER_NOT_EMPTY') throw new ChapterNotEmptyError(id);
      throw new ChapterValidationError(cause.fields ?? { general: 'The Chapter was not changed.' });
    }
  }

  /** A Chapter with its Book, one snapshot: `{ chapter, book }`. */
  async function getChapterWithBook(id) {
    assertPositiveIntegerId(id);
    const { chapter, book } = await reads.chapter(id);
    if (!chapter) throw new ChapterNotFoundError(id);
    if (!book) throw new BookNotFoundError(chapter.book_id);
    return { chapter, book };
  }

  return {
    async listChapters(bookId) {
      assertPositiveIntegerId(bookId, 'bookId');
      const chapters = await reads.chaptersOf(bookId);
      if (!chapters) throw new BookNotFoundError(bookId);
      return chapters;
    },

    async getChapter(id) {
      return (await getChapterWithBook(id)).chapter;
    },

    getChapterWithBook,

    // The `chapter.created` activity of a keyed creation, recorded by the
    // route after the delivery that itself committed.
    recordChapterCreatedActivity(chapter) {
      logActivity('chapter.created', { bookId: chapter.bookId, chapterId: chapter.id });
    },

    /** The Chapter as it is saved; without a submitted title it keeps its own. */
    async updateChapter(id, input) {
      assertPositiveIntegerId(id);
      if (input === null || typeof input !== 'object' || Array.isArray(input)) {
        throw new ChapterValidationError({ input: 'Input must be an object.' });
      }
      const { record, changed } = await decided(id, changes.updateChapter(id, input.title));
      if (changed) logActivity('chapter.updated', { bookId: record.book_id, chapterId: record.id });
      return record;
    },

    /** `{ count, changed }`. */
    async reorderChapters(bookId, orderedIds) {
      assertPositiveIntegerId(bookId, 'bookId');
      if (!Array.isArray(orderedIds)) {
        throw new ChapterValidationError({ orderedIds: 'orderedIds must be an array.' });
      }
      if (orderedIds.some((id) => typeof id !== 'number' || !Number.isSafeInteger(id) || id <= 0)) {
        throw new ChapterValidationError({ orderedIds: 'Chapter IDs must be positive integers.' });
      }
      const ordered = await decided(bookId, changes.reorderChapters(bookId, orderedIds));
      if (ordered.changed) logActivity('chapter.reordered', { bookId, affectedCount: ordered.count });
      return ordered;
    },

    /** The deleted Chapter, as it was. */
    async deleteChapter(id) {
      assertPositiveIntegerId(id);
      const { record } = await decided(id, changes.deleteChapter(id));
      logActivity('chapter.deleted', { bookId: record.book_id, chapterId: id });
      return record;
    },
  };
}
