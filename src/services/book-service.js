/**
 * The Books of the Notes shelf as their pages use them: read, retitled,
 * ordered, given another order of their contents and deleted. CreatorCrate
 * Core reads and changes them and alone decides
 * (native/creatorcrate-native/src/persistence/books.rs); this service words
 * its answers and refusals as the Notes routes always have. A Book without a
 * cover upload is created by a keyed operation (book-creation-operations.js).
 *
 * A Book saved together with an uploaded cover is the exception: the managed
 * image and the record are one transaction of this process
 * (book-primary-image-service.js), so everything of that save, its checks
 * included, uses this process's own `bookRepository`.
 */
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';

export const BOOK_TITLE_MAX = 200;

export class BookValidationError extends Error {
  constructor(errors) {
    super('Book validation failed');
    this.name = 'BookValidationError';
    this.errors = errors;
  }
}

export class BookNotFoundError extends Error {
  constructor(id) {
    super(`Book ${id} not found`);
    this.name = 'BookNotFoundError';
    this.status = 404;
  }
}

export class BookNotEmptyError extends Error {
  constructor(id) {
    super(`Book ${id} cannot be deleted while it contains Chapters or Pages.`);
    this.name = 'BookNotEmptyError';
    this.status = 409;
    this.code = 'BOOK_NOT_EMPTY';
  }
}

export class BookContentIntegrityError extends Error {
  constructor(message, { code } = {}) {
    super(message);
    this.name = 'BookContentIntegrityError';
    this.status = 500;
    this.code = code;
  }
}

function assertPlainObject(value, fieldLabel) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    throw new BookValidationError({ [fieldLabel]: 'Input must be an object.' });
  }
}

function assertPositiveIntegerId(value, fieldLabel = 'id') {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value <= 0) {
    throw new BookValidationError({
      [fieldLabel]: `${fieldLabel} must be a positive integer.`,
    });
  }
}

function normalizeTitle(value, errors, fallback = undefined) {
  if (value === undefined && fallback !== undefined) {
    return fallback;
  }
  if (typeof value !== 'string') {
    errors.title = 'Title must be a string.';
    return '';
  }

  const title = value.trim();
  if (title.length === 0) {
    errors.title = 'Title is required.';
  } else if (title.length > BOOK_TITLE_MAX) {
    errors.title = `Title must be ${BOOK_TITLE_MAX} characters or fewer.`;
  }
  return title;
}

function normalizeInput(input, existingTitle = undefined) {
  assertPlainObject(input, 'input');
  const errors = {};
  const title = normalizeTitle(input.title, errors, existingTitle);
  if (Object.keys(errors).length > 0) throw new BookValidationError(errors);
  return { title };
}

// A Book's contents as Core read them, one entry with its Chapter and Pages
// after another. What the contents name is there and the Book's own, or the
// stored hierarchy is damaged and nothing is shown of it.
function presentContents(bookId, entries) {
  const broken = (code, message) => new BookContentIntegrityError(message, { code });
  return entries.map(({ type, id, sort_order: sortOrder, chapter, pages }) => {
    if (type === 'chapter') {
      if (!chapter) throw broken('CONTENT_ITEM_NOT_FOUND', `Book ${bookId} references missing Chapter ${id}.`);
      if (chapter.book_id !== bookId) {
        throw broken('CONTENT_BOOK_MISMATCH', `Chapter ${id} belongs to Book ${chapter.book_id}, not Book ${bookId}.`);
      }
      return { type, id, sortOrder, chapter, pages };
    }
    if (type !== 'page') {
      throw broken('CONTENT_ITEM_TYPE_INVALID', `Book ${bookId} contains an invalid content item type: ${type}.`);
    }
    const [page] = pages;
    if (!page) throw broken('CONTENT_ITEM_NOT_FOUND', `Book ${bookId} references missing Page ${id}.`);
    if (page.book_id !== bookId) {
      throw broken('CONTENT_BOOK_MISMATCH', `Page ${id} belongs to Book ${page.book_id}, not Book ${bookId}.`);
    }
    if (page.chapter_id !== null) {
      throw broken('CONTENT_PAGE_NOT_DIRECT', `Page ${id} is not a direct Page in Book ${bookId}.`);
    }
    return { type, id, sortOrder, page };
  });
}

/**
 * @param {object} deps
 * @param {object} deps.reads - Core's Book reads (catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 * @param {object} deps.bookRepository - for saves with an uploaded cover
 * @param {object} [deps.bookPrimaryImageService] - likewise
 * @param {object} [deps.applicationLogger]
 */
export function createBookService({
  reads,
  changes,
  bookRepository,
  bookPrimaryImageService,
  applicationLogger = null,
} = {}) {
  if (typeof reads?.contents !== 'function' || typeof changes?.updateBook !== 'function') {
    throw new Error('createBookService requires the Core Book reads and changes.');
  }
  if (!bookRepository) {
    throw new Error('createBookService requires a bookRepository dependency.');
  }

  function requireStoredBook(id) {
    assertPositiveIntegerId(id);
    const book = bookRepository.findById(id);
    if (!book) {
      throw new BookNotFoundError(id);
    }
    return book;
  }

  function logActivity(event, context) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'notes',
        message: 'Book activity completed.',
        context,
      });
    } catch {
      // Activity logging must never alter the completed Book operation.
    }
  }

  // What Core decided about the Book `id`, a refusal as this service's own.
  async function decided(id, change) {
    try {
      return await change;
    } catch (cause) {
      if (!(cause instanceof CatalogueChangeRefusal)) throw cause;
      if (cause.code === 'BOOK_NOT_FOUND') throw new BookNotFoundError(id);
      if (cause.code === 'BOOK_NOT_EMPTY') throw new BookNotEmptyError(id);
      throw new BookValidationError(cause.fields ?? { general: 'The Book was not changed.' });
    }
  }

  async function getBookContents(id) {
    assertPositiveIntegerId(id);
    const { book, entries, unplaced } = await reads.contents(id);
    if (!book) throw new BookNotFoundError(id);
    return { book, contents: presentContents(id, entries), unplaced };
  }

  return {
    listBooks: () => reads.list(),

    /** Every Book with its Chapters, one snapshot: `[{ book, chapters }]`. */
    listBooksWithChapters: () => reads.withChapters(),

    async getBook(id) {
      assertPositiveIntegerId(id);
      const book = await reads.find(id);
      if (!book) throw new BookNotFoundError(id);
      return book;
    },

    /**
     * A Book and its contents, one snapshot: `{ book, contents, unplaced }`.
     * Its Pages carry no text (`getPageTexts`); `unplaced` counts the Chapters
     * and Pages that have no place in the contents, which a sound Book has none of.
     */
    getBookContents,

    async listBookContents(id) {
      return (await getBookContents(id)).contents;
    },

    /** The texts of those of `pageIds` the Book holds, by Page id. */
    async getPageTexts(id, pageIds) {
      assertPositiveIntegerId(id);
      return reads.pageTexts(id, pageIds);
    },

    /** `{ count, changed }`, here and below. */
    async reorderBookContents(bookId, orderedItems) {
      assertPositiveIntegerId(bookId);
      if (!Array.isArray(orderedItems) || !orderedItems.every((item) => (
        ['chapter', 'page'].includes(item?.type) && Number.isSafeInteger(item.id) && item.id > 0
      ))) {
        throw new BookValidationError({ orderedItems: 'Book content order must contain every current item exactly once.' });
      }
      const ordered = await decided(bookId, changes.reorderBookContents(bookId, orderedItems));
      if (ordered.changed) logActivity('book.content.reordered', { bookId, affectedCount: ordered.count });
      return ordered;
    },

    validateCreateBook(input) {
      return normalizeInput(input);
    },

    // The `book.created` activity of a keyed creation, recorded by the route
    // after the delivery that itself committed.
    recordBookCreatedActivity(book) {
      logActivity('book.created', { bookId: book.id });
    },

    createBookWithManagedPrimaryImage(input, managedAssetId) {
      const normalized = normalizeInput(input);
      const created = bookPrimaryImageService.saveBookWithManagedPrimaryImage(
        () => bookRepository.create(normalized), managedAssetId, { expectedSource: null },
      );
      logActivity('book.created', { bookId: created.id });
      return created;
    },

    updateBookWithManagedPrimaryImage(id, input, managedAssetId, options = {}) {
      let changed = false;
      const updated = bookPrimaryImageService.saveBookWithManagedPrimaryImage(() => {
        const existing = requireStoredBook(id);
        const saved = bookRepository.update(id, normalizeInput(input, existing.title));
        if (!saved) throw new BookNotFoundError(id);
        changed = saved.title !== existing.title;
        return saved;
      }, managedAssetId, options);
      if (changed) logActivity('book.updated', { bookId: updated.id });
      return updated;
    },

    validateUpdateBook(id, input) {
      return normalizeInput(input, requireStoredBook(id).title);
    },

    /** The Book as it is saved; without a submitted title it keeps its own. */
    async updateBook(id, input) {
      assertPositiveIntegerId(id);
      assertPlainObject(input, 'input');
      const { record, changed } = await decided(id, changes.updateBook(id, input.title));
      if (changed) logActivity('book.updated', { bookId: record.id });
      return record;
    },

    async reorderBooks(orderedIds) {
      if (!Array.isArray(orderedIds)) {
        throw new BookValidationError({ orderedIds: 'orderedIds must be an array.' });
      }
      if (orderedIds.some((id) => typeof id !== 'number' || !Number.isSafeInteger(id) || id <= 0)) {
        throw new BookValidationError({ orderedIds: 'Book IDs must be positive integers.' });
      }
      const ordered = await decided(null, changes.reorderBooks(orderedIds));
      if (ordered.changed) logActivity('book.reordered', { affectedCount: ordered.count });
      return ordered;
    },

    /** The deleted Book, as it was. */
    async deleteBook(id) {
      assertPositiveIntegerId(id);
      const { record } = await decided(id, changes.deleteBook(id));
      logActivity('book.deleted', { bookId: id });
      return record;
    },
  };
}
