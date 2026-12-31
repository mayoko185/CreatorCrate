/**
 * The covers of Books the application keeps itself, as CreatorCrate Core stores
 * them (native/creatorcrate-native/src/covers.rs). Core alone writes their files
 * and records; nothing here does, and there is no other implementation to fall
 * back to.
 *
 * An image is brought first (`stage`) and used by a later request of the same
 * operation, together with the Book it belongs to. So an archive is brought
 * cover by cover, and no request holds more than one image. What an operation
 * brought and did not use is given up as it ends; Core takes it away by itself
 * where that is not told.
 *
 * Each request is one retained operation (retained-operation.js) under the
 * calling web request's own authority and CSRF evidence, asked once.
 */
import crypto from 'node:crypto';
import { ManagedImageError } from '../services/managed-image-service.js';
import { CatalogueChangeError, CatalogueChangeRefusal, coverSourceOf, titled, wellFormed } from './catalogue-changes.js';
import { createRetainedOperation } from './retained-operation.js';

/** The job kind (crate::covers::KIND), and the label it is submitted under. */
export const COVER_JOB_KIND = 'cover_change';
export const COVER_JOB_GRANT = 'cover-change';

// What Core refuses for the image itself, or for how it was brought.
const IMAGE_REFUSALS = Object.freeze({
  INVALID_IMAGE: 'INVALID_IMAGE',
  STAGED_COVER_UNAVAILABLE: 'STORAGE_ERROR',
  STAGED_COVERS_LIMIT: 'STORAGE_ERROR',
});
const FAILURES = new Set(['STORAGE_ERROR', 'DATABASE_ERROR']);

function failed(operation, { outcome, code, fields }) {
  switch (outcome) {
    case 'refused':
      if (Object.hasOwn(IMAGE_REFUSALS, code)) return new ManagedImageError(IMAGE_REFUSALS[code]);
      if (code === 'STAGED_COVERS_FULL') return new CatalogueChangeError('not_performed', { busy: true });
      return new CatalogueChangeRefusal(operation, code, fields);
    case 'failed':
      return new ManagedImageError(FAILURES.has(code) ? code : 'STORAGE_ERROR');
    case 'recovery_required':
      return new ManagedImageError('RECOVERY_REQUIRED');
    default:
      return new CatalogueChangeError('uncertain');
  }
}

/**
 * @param {object} deps
 * @param {object} [deps.connection] - the hosted worker connection
 * @param {() => object} [deps.channel] - its job channel (for tests)
 */
export function createManagedCoverClient({ connection = null, channel = null, pollMs } = {}) {
  // Without a connection no cover is stored, and nothing in its place.
  const ask = connection || channel
    ? createRetainedOperation({ connection, channel, kind: COVER_JOB_KIND, grant: COVER_JOB_GRANT, pollMs })
    : async () => { throw new CatalogueChangeError('not_performed'); };

  return Object.freeze({
    /**
     * Runs `body` with a new operation and resolves with what it returns:
     *
     * - `stage(bytes, image)` brings a validated image (managed-image-service.js)
     *   and resolves with its name, which only this operation can use;
     * - `createBook(title, cover)` and `updateBook(book, title, expected, cover)`
     *   save a Book with it, the second only while its cover is `expected`
     *   (`{ kind, id }` or null) and with its own title where none is given:
     *   `{ record, retitled, managedAssetId }`;
     * - `importBooks(books)` creates every Book of a plan
     *   (book-import-database-service.js) or none: `{ books, unresolved }`.
     */
    async operate(body) {
      const stagedFor = crypto.randomBytes(32).toString('hex');
      const unused = new Set();
      async function request(operation, members) {
        const told = await ask({ operation, staged_for: stagedFor, ...members }, (answer) => answer.operation === operation);
        if (told.outcome !== 'done') throw failed(operation, told);
        return told;
      }
      // Whatever comes of it, Core has taken over what it names.
      async function save(operation, members, covers) {
        for (const cover of covers) unused.delete(cover);
        const { record, retitled, managed, ...told } = await request(operation, members);
        return record ? { record, retitled, managedAssetId: managed } : told;
      }
      const operations = Object.freeze({
        async stage(bytes, { mimeType, extension, width, height, sizeBytes, sha256 }) {
          const { staged } = await request('stage', {
            mime_type: mimeType, extension, width, height, size_bytes: sizeBytes, sha256, data: bytes.toString('base64'),
          });
          unused.add(staged);
          return staged;
        },
        createBook: (title, cover) => save('create_book', { title: wellFormed(title), cover }, [cover]),
        updateBook: (book, title, expected, cover) => save('update_book', {
          book, ...titled(title), expected: coverSourceOf(expected), cover,
        }, [cover]),
        async importBooks(books, covers) {
          const { books: created, unresolved } = await save('import_books', { books }, covers);
          return { books: created, unresolved };
        },
      });
      try {
        return await body(operations);
      } finally {
        if (unused.size > 0) {
          try {
            await request('discard', {});
          } catch {
            // Core takes away what no operation went on with.
          }
        }
      }
    },
  });
}
