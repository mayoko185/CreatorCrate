/**
 * Which Pages a Book's own page previews, and the Book Defaults form, which
 * saves them together with the navigation every Book shows. CreatorCrate Core
 * reads, checks and writes them
 * (native/creatorcrate-native/src/persistence/previews.rs); this service
 * words its refusals as the Notes routes always have.
 */
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { PageDefaultValidationError } from './page-defaults-service.js';

export const BOOK_PAGE_PREVIEW_DEFAULTS = Object.freeze({
  mode: 'random',
  randomCount: 5,
  selectedPageIds: Object.freeze([]),
});

export class BookPagePreviewSettingsError extends Error {
  constructor(message, { code, status = 422, errors, cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'BookPagePreviewSettingsError';
    this.code = code;
    this.status = status;
    if (errors) this.errors = errors;
  }
}

function assertBookId(bookId) {
  if (!Number.isSafeInteger(bookId) || bookId <= 0) {
    throw new BookPagePreviewSettingsError('Book ID must be a positive integer.', {
      code: 'INVALID_BOOK_ID',
      errors: { bookId: 'Book ID must be a positive integer.' },
    });
  }
}

function assertSettings(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new BookPagePreviewSettingsError('Page preview settings must be an object.', {
      code: 'INVALID_INPUT',
      errors: { settings: 'Page preview settings must be an object.' },
    });
  }
}

const bookNotFound = (bookId, cause) => new BookPagePreviewSettingsError(`Book ${bookId} not found.`, {
  code: 'BOOK_NOT_FOUND', status: 404, cause,
});

/**
 * @param {object} deps
 * @param {object} deps.reads - Core's Book reads (catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 * @param {{ refresh(): Promise<void> }} deps.settings - the settings the request was given (request-settings.js)
 */
export function createBookPagePreviewSettingsService({ reads, changes, settings } = {}) {
  if (typeof reads?.previews !== 'function' || typeof changes?.replaceBookPreviews !== 'function') {
    throw new Error('createBookPagePreviewSettingsService requires the Core Book reads and changes.');
  }
  if (typeof settings?.refresh !== 'function') {
    throw new Error('createBookPagePreviewSettingsService requires a settings dependency.');
  }

  // What Core decided about the Book, a refusal as this service's own.
  async function decided(bookId, navigation, change) {
    try {
      await change;
    } catch (cause) {
      if (!(cause instanceof CatalogueChangeRefusal)) throw cause;
      const errors = cause.fields ?? {};
      switch (cause.code) {
        case 'BOOK_NOT_FOUND': throw bookNotFound(bookId, cause);
        case 'PAGE_DEFAULTS_INVALID':
          throw new PageDefaultValidationError({ navigation: `Value "${navigation}" is not supported for bookDetail.navigation.` });
        case 'PAGE_NOT_IN_BOOK':
          throw new BookPagePreviewSettingsError('Every selected Page must belong to this Book.', { code: cause.code, errors, cause });
        default:
          throw new BookPagePreviewSettingsError('Page preview settings are invalid.', { code: 'INVALID_INPUT', errors, cause });
      }
    }
  }

  return {
    /** The Book's own settings or, while it has none, the defaults. */
    async getBookPagePreviewSettings(bookId) {
      assertBookId(bookId);
      const previews = await reads.previews(bookId);
      if (!previews) throw bookNotFound(bookId);
      return previews;
    },

    /**
     * The Book Defaults form: how every Book Detail shows its chapter
     * navigation, and which Pages this Book previews. Both are saved or
     * neither is.
     */
    async saveBookDefaults(bookId, { navigation, previewSettings }) {
      assertBookId(bookId);
      assertSettings(previewSettings);
      await decided(bookId, navigation, changes.saveBookDefaults(bookId, navigation, previewSettings));
      await settings.refresh();
    },

    /** The settings as they are stored: each chosen Page once, ascending. */
    async replaceBookPagePreviewSettings(bookId, input) {
      assertBookId(bookId);
      assertSettings(input);
      await decided(bookId, null, changes.replaceBookPreviews(bookId, input));
      const { mode, randomCount, selectedPageIds } = input;
      return { mode, randomCount, selectedPageIds: [...new Set(selectedPageIds)].sort((left, right) => left - right) };
    },
  };
}
