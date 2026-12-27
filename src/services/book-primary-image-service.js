/**
 * The cover of a Book: an asset of any project, a managed image, or none.
 *
 * CreatorCrate Core tells what covers Books have, and selects and clears them
 * as far as the database alone decides it
 * (native/creatorcrate-native/src/persistence/covers.rs). Two selections need
 * a file and stay one operation of this process, over its own repositories: a
 * Krita document, whose merged image only its file tells, and a managed
 * image, which is stored together with its Book.
 */
import { createAssetRepository } from '../data/asset-repository.js';
import { createBookPrimaryImageRepository } from '../data/book-primary-image-repository.js';
import { createBookRepository } from '../data/book-repository.js';
import { createManagedAssetRepository } from '../data/managed-asset-repository.js';
import { buildBookPrimaryImageModel } from './primary-image-presenter.js';
import { classifyPreviewable } from './preview-service.js';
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

function sameSource(left, right) {
  return left === null ? right === null : right !== null && left.kind === right.kind && left.id === right.id;
}

function eligibleManagedAsset(asset) {
  return asset?.namespace === 'book-covers'
    && ['image/png', 'image/jpeg', 'image/webp'].includes(asset.mime_type);
}

export function classifyBookPrimaryImageAssetEligibility(asset, { kritaQuality = null } = {}) {
  if (asset?.is_present !== 1 && asset?.is_present !== true) {
    return { eligible: false, reason: 'asset_missing' };
  }
  const classification = classifyPreviewable(asset);
  if (!classification.supported) return { eligible: false, reason: 'asset_unsupported' };
  if (classification.kind === 'image') return { eligible: true, classification };
  if (classification.kind === 'krita' && classification.extension === 'kra'
    && kritaQuality === 'merged') return { eligible: true, classification };
  return { eligible: false, reason: 'asset_unsupported', classification };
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
 * @param {import('better-sqlite3').Database} deps.db - for the selections that need a file, with the repositories
 * @param {ReturnType<typeof createBookRepository>} [deps.bookRepository]
 * @param {ReturnType<typeof createAssetRepository>} [deps.assetRepository]
 * @param {ReturnType<typeof createManagedAssetRepository>} [deps.managedAssetRepository]
 * @param {ReturnType<typeof createBookPrimaryImageRepository>} [deps.bookPrimaryImageRepository]
 * @param {(project: object|number, asset: object) => {quality?: string}|Promise<{quality?: string}>} [deps.previewProbe]
 * @param {object} [deps.applicationLogger]
 */
export function createBookPrimaryImageService({
  reads,
  changes,
  db,
  bookRepository,
  assetRepository,
  managedAssetRepository,
  bookPrimaryImageRepository,
  previewProbe,
  applicationLogger = null,
  projectImageSettingsService,
} = {}) {
  if (typeof reads?.covers !== 'function' || typeof changes?.selectBookCover !== 'function') {
    throw new Error('createBookPrimaryImageService requires the Core Book reads and changes.');
  }
  if (!db || typeof db.transaction !== 'function') {
    throw new Error('createBookPrimaryImageService requires a db dependency.');
  }

  const books = bookRepository ?? createBookRepository(db);
  const assets = assetRepository ?? createAssetRepository(db);
  const managedAssets = managedAssetRepository ?? createManagedAssetRepository(db);
  const primaryImages = bookPrimaryImageRepository ?? createBookPrimaryImageRepository(db);

  function requireBook(bookId) {
    const book = books.findById(bookId);
    if (!book) {
      throw new BookPrimaryImageError(
        `Book ${bookId} not found.`,
        { code: BOOK_PRIMARY_IMAGE_ERROR_CODES.BOOK_NOT_FOUND },
      );
    }
    return book;
  }

  function requireAsset(assetId) {
    const asset = assets.findById(assetId);
    if (!asset) {
      throw new BookPrimaryImageError(
        `Asset ${assetId} not found.`,
        { code: BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_NOT_FOUND },
      );
    }
    return asset;
  }

  function unsupportedAsset(assetId, cause) {
    return new BookPrimaryImageError(
      `Asset ${assetId} is not supported as a primary image.`,
      { code: BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_UNSUPPORTED, cause },
    );
  }

  function requireEligiblePresentAsset(assetId, { kritaQuality = null } = {}) {
    const asset = requireAsset(assetId);
    const eligibility = classifyBookPrimaryImageAssetEligibility(asset, { kritaQuality });
    if (eligibility.reason === 'asset_missing') {
      throw new BookPrimaryImageError(
        `Asset ${assetId} is marked missing and cannot be selected.`,
        { code: BOOK_PRIMARY_IMAGE_ERROR_CODES.ASSET_MISSING },
      );
    }
    if (!eligibility.eligible) throw unsupportedAsset(assetId);
    return asset;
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

  function currentSource(bookId) {
    requireBook(bookId);
    return primaryImages.findByBookId(bookId)?.source ?? null;
  }

  function assertExpectedSource(bookId, expectedSource) {
    assertSource(expectedSource, { allowNone: true });
    if (!sameSource(currentSource(bookId), expectedSource)) {
      throw new BookPrimaryImageError('Book cover changed since it was read.', { code: 'STALE_SOURCE' });
    }
  }

  const REFUSALS = {
    BOOK_NOT_FOUND: (bookId) => `Book ${bookId} not found.`,
    ASSET_NOT_FOUND: (_, assetId) => `Asset ${assetId} not found.`,
    ASSET_MISSING: (_, assetId) => `Asset ${assetId} is marked missing and cannot be selected.`,
    ASSET_UNSUPPORTED: (_, assetId) => `Asset ${assetId} is not supported as a primary image.`,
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

  function selectManaged(bookId, managedAssetId, options) {
    assertCanonicalPositiveId(bookId, 'bookId');
    requireBook(bookId);
    if (Object.hasOwn(options, 'expectedSource')) assertExpectedSource(bookId, options.expectedSource);
    const asset = managedAssets.findById(managedAssetId);
    if (!asset) throw new BookPrimaryImageError('Managed asset not found.', { code: 'ASSET_NOT_FOUND' });
    if (!eligibleManagedAsset(asset)) throw unsupportedAsset(managedAssetId);
    const outcome = primaryImages.setManagedPrimaryImageWithOutcome(bookId, managedAssetId);
    if (outcome.selection?.book_id !== bookId || outcome.selection?.source?.kind !== 'managed_asset'
      || outcome.selection.source.id !== managedAssetId || outcome.selection.asset_id !== null) {
      throw new Error('Primary image repository returned an invalid managed selection.');
    }
    return outcome;
  }

  function logManagedSelection(outcome) {
    if (outcome.changed) logActivity('book.primary_image.set', {
      bookId: outcome.selection.book_id, managedAssetId: outcome.selection.source.id,
    });
  }

  // Own the outer commit: completion logs must not escape a rolled-back savepoint.
  function requireOuterOperation() {
    if (db.inTransaction) throw new Error('Managed Book saves must own the outer database transaction.');
  }

  const setManagedTx = db.transaction(selectManaged);
  const saveManagedBookTx = db.transaction((mutateBook, managedAssetId, options) => {
    const book = mutateBook();
    if (book && typeof book.then === 'function') throw new TypeError('Book mutation must be synchronous.');
    const outcome = selectManaged(book?.id, managedAssetId, options);
    return { book, outcome };
  });

  const selectKritaTx = db.transaction((bookId, assetId, options) => {
    requireBook(bookId);
    if (Object.hasOwn(options, 'expectedSource')) assertExpectedSource(bookId, options.expectedSource);
    const asset = requireEligiblePresentAsset(assetId, { kritaQuality: 'merged' });
    const outcome = primaryImages.setPrimaryImageWithOutcome(bookId, asset.id);
    const stored = outcome.selection;
    if (!stored || stored.book_id !== bookId || stored.asset_id !== assetId) {
      throw new Error('Primary image repository returned an invalid selection.');
    }
    return {
      stored,
      changed: outcome.changed,
      projectId: asset.project_id,
    };
  });

  // The probe reads the document of the asset's own project: a Book may
  // select an asset of any project, so it cannot supply that context.
  async function selectKrita(bookId, assetId, options) {
    if (typeof previewProbe !== 'function') throw unsupportedAsset(assetId);
    const asset = requireAsset(assetId);
    let probed;
    try {
      probed = await previewProbe(asset.project_id, asset);
    } catch (err) {
      throw err instanceof BookPrimaryImageError ? err : unsupportedAsset(assetId, err);
    }
    if (probed?.quality !== 'merged') throw unsupportedAsset(assetId);
    return selectKritaTx(bookId, assetId, options);
  }

  // Core refuses a Krita document, which it cannot read, and nothing else of
  // what this process could select.
  async function select(bookId, assetId, options) {
    const guarded = Object.hasOwn(options, 'expectedSource');
    if (guarded) assertSource(options.expectedSource, { allowNone: true });
    let selected;
    try {
      selected = await changes.selectBookCover(bookId, assetId, guarded ? { expected: options.expectedSource } : {});
    } catch (err) {
      if (err instanceof CatalogueChangeRefusal && err.code === 'ASSET_NEEDS_PROBE') return selectKrita(bookId, assetId, options);
      throw refused(err, bookId, assetId);
    }
    return {
      stored: selectionOf(bookId, { assetId, managedAssetId: null }), changed: selected.changed, projectId: selected.project_id,
    };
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

    assertExpectedPrimaryImageSource(bookId, expectedSource) {
      assertCanonicalPositiveId(bookId, 'bookId');
      try { assertExpectedSource(bookId, expectedSource); } catch (err) { throw databaseFailure(err); }
    },

    setManagedPrimaryImage(bookId, managedAssetId, options = {}) {
      assertSource({ kind: 'managed_asset', id: managedAssetId });
      try {
        requireOuterOperation();
        const outcome = setManagedTx(bookId, managedAssetId, options);
        logManagedSelection(outcome);
        return outcome.selection;
      } catch (err) { throw databaseFailure(err); }
    },

    /** Internal domain composition for Book service; never ingest inside mutateBook. */
    saveBookWithManagedPrimaryImage(mutateBook, managedAssetId, options = {}) {
      assertSource({ kind: 'managed_asset', id: managedAssetId });
      requireOuterOperation();
      const { book, outcome } = saveManagedBookTx(mutateBook, managedAssetId, options);
      logManagedSelection(outcome);
      return book;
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
      let outcome;
      try {
        outcome = await select(bookId, assetId, options);
      } catch (err) {
        throw databaseFailure(err);
      }
      if (outcome.changed) logActivity('book.primary_image.set', { bookId, assetId }, outcome.projectId);
      return outcome.stored;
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
