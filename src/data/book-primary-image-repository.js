/**
 * The covers of Books as this process's own transactions still write them:
 * those selected together with a file (a managed image, or a Krita document
 * its file was read of), and those of an import that prepares files.
 * CreatorCrate Core makes every other read and change of a cover
 * (native/creatorcrate-native/src/persistence/covers.rs). Validation and
 * image policy belong to the callers.
 *
 * @typedef {object} BookPrimaryImageSelection
 * @property {number} book_id
 * @property {number|null} asset_id Project-only compatibility field.
 * @property {string|null} managed_asset_id
 * @property {{kind: 'project_asset', id: number}|{kind: 'managed_asset', id: string}} source
 */

const REFERENCE_COLUMNS = ['book_id', 'asset_id', 'managed_asset_id'];
const SELECT_REFERENCES = `SELECT ${REFERENCE_COLUMNS.join(', ')} FROM book_primary_images`;

function withSource(row) {
  if (!row) return undefined;
  return { ...row, source: row.asset_id !== null
    ? { kind: 'project_asset', id: row.asset_id }
    : { kind: 'managed_asset', id: row.managed_asset_id } };
}

/**
 * Create a book primary-image repository bound to an existing database handle.
 * Methods intentionally do not create transactions so callers can compose them
 * inside a larger transaction.
 *
 * @param {import('better-sqlite3').Database} db
 */
export function createBookPrimaryImageRepository(db) {
  const findByBookStmt = db.prepare(`${SELECT_REFERENCES} WHERE book_id = ?`);
  const upsertStmt = db.prepare(`
    INSERT INTO book_primary_images (book_id, asset_id, managed_asset_id)
    VALUES (?, ?, ?)
    ON CONFLICT(book_id) DO UPDATE SET
      asset_id = excluded.asset_id,
      managed_asset_id = excluded.managed_asset_id
    RETURNING ${REFERENCE_COLUMNS.join(', ')}
  `);

  return {
    /**
     * Find a book's retained primary-image reference.
     * @param {number} bookId
     * @returns {BookPrimaryImageSelection|undefined}
     */
    findByBookId(bookId) {
      return withSource(findByBookStmt.get(bookId));
    },

    /**
     * Set or replace the one selected reference for a book.
     * @param {number} bookId
     * @param {number} assetId
     * @returns {BookPrimaryImageSelection}
     */
    setPrimaryImage(bookId, assetId) {
      return withSource(upsertStmt.get(bookId, assetId, null));
    },

    /**
     * Set or replace a selection and report whether its effective value changed.
     * The caller must compose this operation in its authoritative transaction.
     * @param {number} bookId
     * @param {number} assetId
     * @returns {{selection: BookPrimaryImageSelection, changed: boolean}}
     */
    setPrimaryImageWithOutcome(bookId, assetId) {
      const previous = findByBookStmt.get(bookId);
      const selection = withSource(upsertStmt.get(bookId, assetId, null));
      return {
        selection,
        changed: previous?.asset_id !== selection?.asset_id,
      };
    },

    setManagedPrimaryImageWithOutcome(bookId, managedAssetId) {
      const previous = findByBookStmt.get(bookId);
      const selection = withSource(upsertStmt.get(bookId, null, managedAssetId));
      return { selection, changed: previous?.managed_asset_id !== managedAssetId };
    },
  };
}
