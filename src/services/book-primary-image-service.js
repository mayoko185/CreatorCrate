/**
 * The cover of a Book: an asset of any project, a managed image, or none.
 *
 * CreatorCrate Core alone tells, selects and clears the covers of Books: by the
 * database (native/creatorcrate-native/src/persistence/covers.rs), and for a
 * Krita document, whose file alone tells whether it holds a merged image, by
 * having that read (native/creatorcrate-native/src/krita.rs). A managed image
 * is stored together with its Book (managed-cover-client.js).
 */
import { buildBookPrimaryImageModel } from './primary-image-presenter.js';
import { projectImagePresentationPolicy } from './project-image-policy.js';
import { CatalogueChangeError, CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { CatalogueReadError } from '../native/catalogue-client.js';
import { refusesAuthority } from '../native/request-authority.js';

export const BOOK_PRIMARY_IMAGE_ERROR_CODES = Object.freeze({
  INVALID_ID: 'INVALID_ID',
  BOOK_NOT_FOUND: 'BOOK_NOT_FOUND',
  ASSET_NOT_FOUND: 'ASSET_NOT_FOUND',
  ASSET_MISSING: 'ASSET_MISSING',
  ASSET_UNSUPPORTED: 'ASSET_UNSUPPORTED',
  SOURCE_CHANGED: 'SOURCE_CHANGED',
  STALE_CLEAR: 'STALE_CLEAR',
  STALE_SOURCE: 'STALE_SOURCE',
  DATABASE_ERROR: 'DATABASE_ERROR',
});

const ERROR_STATUS = Object.freeze({
  INVALID_ID: 422,
  BOOK_NOT_FOUND: 404,
  ASSET_NOT_FOUND: 404,
  ASSET_MISSING: 422,
  ASSET_UNSUPPORTED: 422,
  SOURCE_CHANGED: 409,
  STALE_CLEAR: 409,
  STALE_SOURCE: 409,
  DATABASE_ERROR: 500,
});

export class BookPrimaryImageError extends Error {
  constructor(message, { code, status, cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'BookPrimaryImageError';
    this.code = code;
    this.status = status ?? ERROR_STATUS[code];
  }
}

function assertCanonicalPositiveId(value, label) {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value <= 0) {
    throw new BookPrimaryImageError(
      `${label} must be a positive integer.`,
      { code: BOOK_PRIMARY_IMAGE_ERROR_CODES.INVALID_ID },
    );
  }
}

function assertSource(source, { allowNone = false } = {}) {
  if (source === null && allowNone) return;
  if (source?.kind === 'project_asset') {
    assertCanonicalPositiveId(source.id, 'source.id');
    return;
  }
  if (source?.kind === 'managed_asset' && typeof source.id === 'string' && source.id.length > 0) return;
  throw new BookPrimaryImageError('Expected an explicit cover source.', { code: 'INVALID_ID' });
}

// A cover as the pages know its selection.
function selectionOf(bookId, { assetId, managedAssetId }) {
  if (assetId === null && managedAssetId === null) return undefined;
  return {
    book_id: bookId,
    asset_id: assetId,
    managed_asset_id: managedAssetId,
    source: assetId !== null ? { kind: 'project_asset', id: assetId } : { kind: 'managed_asset', id: managedAssetId },
  };
}

/**
 * Book primary-image domain service.
 *
 * A book selection deliberately has no asset ownership constraint: a book can
 * select any retained asset, including one from an archived project.
 *
 * @param {object} deps
 * @param {object} deps.reads - Core's Book reads (catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 * @param {object} deps.documents - Core's selection of Krita documents (krita-selection-client.js)
 * @param {object} [deps.applicationLogger]
 */
export function createBookPrimaryImageService({
  reads,
  changes,
  documents,
  applicationLogger = null,
  projectImageSettingsService,
} = {}) {
  if (typeof reads?.covers !== 'function' || typeof changes?.selectBookCover !== 'function') {
    throw new Error('createBookPrimaryImageService requires the Core Book reads and changes.');
  }
  if (typeof documents?.selectBookCover !== 'function') {
    throw new Error('createBookPrimaryImageService requires the Core selection of Krita documents.');
  }

  // What Core could not answer, or answered about the request itself, keeps
  // its own meaning.
  function databaseFailure(err) {
    if (err instanceof BookPrimaryImageError || err instanceof CatalogueReadError
      || err instanceof CatalogueChangeError || refusesAuthority(err)) return err;
    return new BookPrimaryImageError(
      'Primary image operation failed due to a database error.',
      { code: BOOK_PRIMARY_IMAGE_ERROR_CODES.DATABASE_ERROR, cause: err },
    );
  }

  function logActivity(event, context, projectId = null) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'notes',
        message: 'Book primary image activity completed.',
        projectId,
        context,
      });
    } catch {
      // Activity logging must never alter the completed primary-image operation.
    }
  }

  const REFUSALS = {
    BOOK_NOT_FOUND: (bookId) => `Book ${bookId} not found.`,
    ASSET_NOT_FOUND: (_, assetId) => `Asset ${assetId} not found.`,
    ASSET_MISSING: (_, assetId) => `Asset ${assetId} is marked missing and cannot be selected.`,
    ASSET_UNSUPPORTED: (_, assetId) => `Asset ${assetId} is not supported as a primary image.`,
    SOURCE_CHANGED: (_, assetId) => `The file of asset ${assetId} changed while it was read.`,
    STALE_SOURCE: () => 'Book cover changed since it was read.',
    STALE_CLEAR: () => 'Book cover no longer matches the expected source.',
  };

  // Core's refusal of a cover, in this service's terms.
  function refused(err, bookId, assetId) {
    if (!(err instanceof CatalogueChangeRefusal) || !Object.hasOwn(REFUSALS, err.code)) return err;
    return new BookPrimaryImageError(REFUSALS[err.code](bookId, assetId), { code: err.code, cause: err });
  }

  // The cover of a Book, which must exist.
  async function coverOf(bookId) {
    const cover = (await reads.covers([bookId])).get(bookId);
    if (!cover) throw new BookPrimaryImageError(REFUSALS.BOOK_NOT_FOUND(bookId), { code: 'BOOK_NOT_FOUND' });
    return cover;
  }

  // Core refuses a Krita document as an image like any other: its file has to
  // be read first.
  async function select(bookId, assetId, expecting) {
    try {
      return await changes.selectBookCover(bookId, assetId, expecting);
    } catch (err) {
      if (!(err instanceof CatalogueChangeRefusal) || err.code !== 'ASSET_NEEDS_PROBE') throw err;
      return documents.selectBookCover(bookId, assetId, expecting);
    }
  }

  async function attachPrimaryImages(bookRows) {
    if (!Array.isArray(bookRows) || bookRows.length === 0) return [];
    try {
      const covers = await reads.covers(bookRows.map((book) => book.id));
      const fingerprint = projectImageSettingsService.getPresentationPolicy?.()
        ?? projectImagePresentationPolicy(projectImageSettingsService.getPolicy());
      return bookRows.map((book) => {
        // A Book deleted since it was read has no cover any more.
        const cover = covers.get(book.id) ?? { assetId: null, managedAssetId: null, asset: null };
        return { ...book, primaryImage: buildBookPrimaryImageModel(selectionOf(book.id, cover), cover.asset, fingerprint) };
      });
    } catch (err) {
      throw databaseFailure(err);
    }
  }

  return {
    /** `{ kind, id }` of the cover, or null. */
    async getPrimaryImageSource(bookId) {
      assertCanonicalPositiveId(bookId, 'bookId');
      try { return selectionOf(bookId, await coverOf(bookId))?.source ?? null; } catch (err) { throw databaseFailure(err); }
    },

    /** The activity of a managed image that Core stored as the cover of a Book. */
    recordManagedCover(bookId, managedAssetId) {
      logActivity('book.primary_image.set', { bookId, managedAssetId });
    },

    /** Clears exactly the expected cover; a managed image itself stays. */
    async clearPrimaryImageSource(bookId, expectedSource) {
      assertCanonicalPositiveId(bookId, 'bookId');
      assertSource(expectedSource);
      try {
        await changes.clearBookCover(bookId, expectedSource);
      } catch (err) { throw databaseFailure(refused(err, bookId)); }
      logActivity('book.primary_image.cleared', { bookId, source: expectedSource });
      return true;
    },

    /** The asset a Book has as its cover; undefined for a managed image or none (see `getPrimaryImageSource`). */
    async getPrimaryImage(bookId) {
      assertCanonicalPositiveId(bookId, 'bookId');
      try { return (await coverOf(bookId)).asset ?? undefined; } catch (err) { throw databaseFailure(err); }
    },

    /** Selects an asset, with `expectedSource` only while the Book has that cover or none. */
    async setPrimaryImage(bookId, assetId, options = {}) {
      assertCanonicalPositiveId(bookId, 'bookId');
      assertCanonicalPositiveId(assetId, 'assetId');
      const guarded = Object.hasOwn(options, 'expectedSource');
      if (guarded) assertSource(options.expectedSource, { allowNone: true });
      let selected;
      try {
        selected = await select(bookId, assetId, guarded ? { expected: options.expectedSource } : {});
      } catch (err) {
        throw databaseFailure(refused(err, bookId, assetId));
      }
      if (selected.changed) logActivity('book.primary_image.set', { bookId, assetId }, selected.project_id);
      return selectionOf(bookId, { assetId, managedAssetId: null });
    },

    async clearPrimaryImage(bookId, expectedAssetId) {
      assertCanonicalPositiveId(bookId, 'bookId');
      assertCanonicalPositiveId(expectedAssetId, 'expectedAssetId');
      try {
        await changes.clearBookCover(bookId, { kind: 'project_asset', id: expectedAssetId });
      } catch (err) {
        if (err instanceof CatalogueChangeRefusal && err.code === 'STALE_CLEAR') {
          throw new BookPrimaryImageError(
            `Primary image selection for book ${bookId} no longer matches asset ${expectedAssetId}.`,
            { code: BOOK_PRIMARY_IMAGE_ERROR_CODES.STALE_CLEAR, cause: err },
          );
        }
        throw databaseFailure(refused(err, bookId));
      }
      logActivity('book.primary_image.cleared', { bookId, assetId: expectedAssetId });
      return true;
    },

    /** The Books whose cover is the asset, in the shelf's order. */
    async listBooksForAsset(assetId) {
      assertCanonicalPositiveId(assetId, 'assetId');
      try { return await reads.coveredBy(assetId); } catch (err) { throw databaseFailure(err); }
    },

    attachPrimaryImages,
  };
}
