/**
 * A stand-in of CreatorCrate Core's managed covers
 * (native/creatorcrate-native/src/covers.rs) for tests of the application. Only
 * a connected Core keeps covers, which the workers that serve a test's database
 * are not.
 *
 * It answers the requests of the production client over the test's database and
 * managed root as Core does: it keeps what is staged to the operation that
 * staged it, and saves an image with its Book or neither. The Books of an import
 * are a real Core's (catalogue-changes-core.js). How Core itself verifies,
 * places, records and takes away images is tested in covers/tests.rs, and over
 * a connected session by the work packages' probes.
 */
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { COVER_JOB_KIND, createManagedCoverClient } from '../../src/native/managed-cover-client.js';
import { validateManagedImageBuffer } from '../../src/services/managed-image-service.js';
import { createManagedMediaService } from '../../src/services/managed-media-service.js';
import { catalogueChangesOf } from './catalogue-changes-core.js';

const BOOK = 'id, title, sort_order, created_at, updated_at';

/**
 * The production client over the stand-in. Its `core` tells what was `asked`,
 * the operations in their order, and lets a test act `before` or `after` one:
 * `(operation, specification) => void|Promise<void>`. Where `before` throws, the
 * request fails and nothing was done.
 */
export function managedCoversOf(database, managedRoot) {
  const staged = new Map();
  const core = { asked: [], before: null, after: null, staged };

  // Told as a function where it is known only once a cover is stored.
  const rootOf = () => (typeof managedRoot === 'function' ? managedRoot() : managedRoot);
  const stagedPath = (id) => path.join(rootOf(), '.staging', `cover-${id}`);
  const publishedPath = (id) => path.join(rootOf(), 'book-covers', id);
  const remove = (directory) => fs.rmSync(directory, { recursive: true, force: true });

  function stage(specification) {
    const bytes = Buffer.from(specification.data, 'base64');
    if (bytes.length !== specification.size_bytes || crypto.createHash('sha256').update(bytes).digest('hex') !== specification.sha256) {
      return { outcome: 'refused', code: 'INVALID_IMAGE' };
    }
    const id = crypto.randomUUID();
    fs.mkdirSync(stagedPath(id), { recursive: true });
    fs.writeFileSync(path.join(stagedPath(id), 'source'), bytes);
    staged.set(id, specification);
    return { outcome: 'done', staged: id };
  }

  function record(db, book, id, image) {
    db.prepare(`INSERT INTO managed_assets (id, storage_key, namespace, mime_type, size_bytes, width, height, sha256)
      VALUES (?, ?, 'book-covers', ?, ?, ?, ?, ?)`).run(
      id, `book-covers/${id}/source.${image.extension}`, image.mime_type, image.size_bytes, image.width, image.height, image.sha256,
    );
    db.prepare(`INSERT INTO book_primary_images (book_id, asset_id, managed_asset_id) VALUES (?, NULL, ?)
      ON CONFLICT(book_id) DO UPDATE SET asset_id = NULL, managed_asset_id = excluded.managed_asset_id`).run(book, id);
  }

  // Publishes the images of `ids`, has `write` record them and takes them away
  // again unless it is done.
  async function publishing(specification, ids, write) {
    const images = ids.map((id) => staged.get(id));
    if (images.some((image) => image?.staged_for !== specification.staged_for)) return { outcome: 'refused', code: 'STAGED_COVER_UNAVAILABLE' };
    ids.forEach((id, index) => {
      staged.delete(id);
      fs.mkdirSync(publishedPath(id), { recursive: true });
      fs.renameSync(path.join(stagedPath(id), 'source'), path.join(publishedPath(id), `source.${images[index].extension}`));
    });
    let told;
    try {
      told = await write(images);
    } catch {
      told = { outcome: 'failed', code: 'DATABASE_ERROR' };
    }
    ids.forEach((id) => {
      remove(stagedPath(id));
      if (told.outcome !== 'done') remove(publishedPath(id));
    });
    return told;
  }

  const refused = (code, fields = null) => ({ outcome: 'refused', code, fields });

  function titleOf(specification, stored) {
    if (!Object.hasOwn(specification, 'title')) return { title: stored };
    const title = typeof specification.title === 'string' ? specification.title.trim() : null;
    if (title === null) return { fields: { title: 'Title must be a string.' } };
    if (title === '') return { fields: { title: 'Title is required.' } };
    return title.length > 200 ? { fields: { title: 'Title must be 200 characters or fewer.' } } : { title };
  }

  const save = {
    create_book(db, specification, image) {
      const { title, fields } = titleOf(specification, '');
      if (fields) return refused('BOOK_INVALID', fields);
      const book = db.prepare(`INSERT INTO books (title, sort_order)
        VALUES (?, (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM books)) RETURNING ${BOOK}`).get(title);
      record(db, book.id, specification.cover, image);
      return { outcome: 'done', record: book, retitled: true, managed: specification.cover };
    },
    update_book(db, specification, image) {
      const stored = db.prepare(`SELECT ${BOOK} FROM books WHERE id = ?`).get(specification.book);
      if (!stored) return refused('BOOK_NOT_FOUND');
      const { title, fields } = titleOf(specification, stored.title);
      if (fields) return refused('BOOK_INVALID', fields);
      const cover = db.prepare('SELECT asset_id AS asset, managed_asset_id AS managed FROM book_primary_images WHERE book_id = ?').get(stored.id);
      const expected = { asset: null, managed: null, ...specification.expected };
      if ((cover?.asset ?? null) !== expected.asset || (cover?.managed ?? null) !== expected.managed) return refused('STALE_SOURCE');
      const book = db.prepare(`UPDATE books SET title = ?, updated_at = datetime('now') WHERE id = ? RETURNING ${BOOK}`).get(title, stored.id);
      record(db, book.id, specification.cover, image);
      return { outcome: 'done', record: book, retitled: book.title !== stored.title, managed: specification.cover };
    },
  };

  async function importBooks(specification) {
    const db = database();
    const brought = specification.books.map(({ cover }) => cover?.staged);
    const books = specification.books.map(({ cover, ...book }) => (cover?.staged || !cover ? book : { ...book, cover }));
    return publishing(specification, brought.filter(Boolean), async (images) => {
      let told;
      try {
        told = await catalogueChangesOf(db).importBooks(books);
      } catch (err) {
        if (err.name === 'CatalogueChangeRefusal') return refused(err.code);
        throw err;
      }
      const next = images[Symbol.iterator]();
      db.transaction(() => brought.forEach((id, index) => { if (id) record(db, told.books[index][0], id, next.next().value); }))();
      return { outcome: 'done', ...told };
    });
  }

  function discard({ staged_for: operation }) {
    let discarded = 0;
    for (const [id, image] of staged) {
      if (image.staged_for !== operation) continue;
      staged.delete(id);
      remove(stagedPath(id));
      discarded += 1;
    }
    return { outcome: 'done', discarded };
  }

  async function serve(specification) {
    const { operation } = specification;
    if (operation === 'stage') return stage(specification);
    if (operation === 'discard') return discard(specification);
    if (operation === 'import_books') return importBooks(specification);
    const db = database();
    return publishing(specification, [specification.cover], ([image]) => db.transaction(() => save[operation](db, specification, image))());
  }

  const channel = {
    reserve: () => ({ release() {} }),
    admit: async () => 1,
    async follow(delivery, { prepare, consume }) {
      const { text } = await prepare();
      delivery.authorized = true;
      const specification = JSON.parse(text);
      core.asked.push(specification.operation);
      let told;
      try {
        await core.before?.(specification.operation, specification);
        told = await serve(specification);
      } catch {
        told = { outcome: 'failed', code: 'STORAGE_ERROR' };
      }
      await core.after?.(specification.operation, specification);
      return consume({ result: { [COVER_JOB_KIND]: { code: null, fields: null, ...told, operation: specification.operation } } });
    },
  };
  return { ...createManagedCoverClient({ channel: () => channel }), core };
}

/** Stores `bytes` as a managed image that is no Book's cover: its record. */
export async function storeManagedImage(db, root, bytes, id = crypto.randomUUID()) {
  const image = await validateManagedImageBuffer(bytes);
  const key = `book-covers/${id}/source.${image.extension}`;
  fs.mkdirSync(path.join(root, 'book-covers', id), { recursive: true });
  fs.writeFileSync(path.join(root, key), bytes);
  return db.prepare(`INSERT INTO managed_assets (id, storage_key, namespace, mime_type, size_bytes, width, height, sha256)
    VALUES (?, ?, 'book-covers', ?, ?, ?, ?, ?) RETURNING *`).get(id, key, image.mimeType, image.sizeBytes, image.width, image.height, image.sha256);
}

/** The record of a managed image, or undefined. */
export const managedImageRecord = (db, id) => db.prepare('SELECT * FROM managed_assets WHERE id = ?').get(id);

/** Makes a stored managed image the cover of a Book. */
export function selectManagedImage(db, bookId, id) {
  db.prepare(`INSERT INTO book_primary_images (book_id, managed_asset_id) VALUES (?, ?)
    ON CONFLICT(book_id) DO UPDATE SET asset_id = NULL, managed_asset_id = excluded.managed_asset_id`).run(bookId, id);
}

/** The production media service over the test's own database, for use outside a request, which alone may ask Core. */
export function managedMediaOf(db, appDataRoot, previewRoot = path.join(appDataRoot, 'previews')) {
  return createManagedMediaService({
    managedAssetRoot: path.join(appDataRoot, 'assets'), previewRoot, findManagedImage: async (id) => managedImageRecord(db, id) ?? null,
  });
}
