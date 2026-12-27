import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { writeArchiveFile } from './archive-processing.js';
import { BOOK_PAGE_PREVIEW_DEFAULTS } from './book-page-preview-settings-service.js';
import {
  BOOK_TRANSFER_LIMITS,
  isBookTransferUncompressedSizeAllowed,
} from './book-transfer-limits.js';
import { CatalogueReadError } from '../native/catalogue-client.js';
import { refusesAuthority } from '../native/request-authority.js';
import { ManagedMediaError } from './managed-media-service.js';
import { buildDerivativePipeline, IMAGE_DERIVATIVE_CONFIG } from './preview-service.js';
import {
  MediaNotFoundError,
  MediaUnavailableError,
  MediaUnsupportedError,
} from './media-service.js';

export const BOOK_EXPORT_FORMAT = 'creatorcrate-books';
export const BOOK_EXPORT_VERSION = 1;
export const BOOK_EXPORT_MANIFEST = 'creatorcrate-books.json';

export class BookExportError extends Error {
  constructor(message, { code, status = 500, cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'BookExportError';
    this.code = code;
    this.status = status;
  }
}

function exportError(message, code, status, cause) {
  return new BookExportError(message, { code, status, cause });
}

function coverUnavailableError(cause) {
  return exportError('A required Book cover is unavailable.', 'COVER_UNAVAILABLE', 409, cause);
}

function exportAssemblyError(cause) {
  return exportError('The Book export could not be assembled.', 'EXPORT_ASSEMBLY_FAILED', 500, cause);
}

function transferLimitError() {
  return exportError(
    'The selected Books exceed the supported transfer limits.',
    'EXPORT_LIMIT_EXCEEDED',
    422,
  );
}

function isKnownCoverAvailabilityError(error) {
  return error instanceof ManagedMediaError
    || error instanceof MediaNotFoundError
    || error instanceof MediaUnavailableError
    || error instanceof MediaUnsupportedError;
}

function isVerificationSourceStateError(error) {
  return error instanceof BookExportError
    && ['BOOK_NOT_FOUND', 'COVER_UNAVAILABLE', 'EXPORT_INTEGRITY_ERROR'].includes(error.code);
}

function assertRequestedIds(bookIds) {
  if (!Array.isArray(bookIds) || bookIds.length === 0) {
    throw exportError('Select at least one Book to export.', 'EMPTY_SELECTION', 422);
  }
  if (bookIds.some((id) => !Number.isSafeInteger(id) || id <= 0)) {
    throw exportError('Book IDs must be positive integers.', 'MALFORMED_SELECTION', 422);
  }
  const requestedIds = [...new Set(bookIds)];
  if (requestedIds.length > BOOK_TRANSFER_LIMITS.maximumBooks) throw transferLimitError();
  return requestedIds;
}

function sha256(bytes) {
  return crypto.createHash('sha256').update(bytes).digest('hex');
}

function mediaExtension(mimeType) {
  const extension = {
    'image/png': 'png',
    'image/jpeg': 'jpg',
    'image/webp': 'webp',
  }[mimeType];
  if (!extension) throw exportError('A required Book cover is unavailable.', 'COVER_UNAVAILABLE', 409);
  return extension;
}

// What Core tells of a Book it cannot tell whole.
const DAMAGE = Object.freeze({
  contents: 'A selected Book has an inconsistent root hierarchy.',
  pages: 'A selected Book has Pages outside its canonical hierarchy.',
  projects: 'A retained Page revision has invalid Project associations.',
  assets: 'A retained Page revision has invalid Asset associations.',
  preview: 'A selected preview Page is outside its Book.',
});

// Where the cover of a Book comes from, with what tells whether that is still
// the same when the archive is complete.
function coverSourceOf(cover) {
  if (!cover) return null;
  if (cover.managedAssetId !== null) {
    if (!cover.managedMimeType) throw coverUnavailableError();
    return { kind: 'managed_asset', internalId: cover.managedAssetId };
  }
  const { locator } = cover;
  if (!locator.project.slug || !locator.relativePath) throw coverUnavailableError();
  return {
    kind: 'project_asset',
    internalProjectId: cover.projectId,
    internalAssetId: cover.assetId,
    sourceAuthority: {
      relativePath: locator.relativePath,
      sizeBytes: cover.sizeBytes,
      modifiedAt: cover.modifiedAt,
      isPresent: cover.isPresent,
    },
    locator,
  };
}

// A Book as the manifest has it, everything in it named by keys of its own.
function exportedBook(book, index) {
  const chapterKeys = new Map(book.chapters.map(({ id }, at) => [id, `chapter-${at + 1}`]));
  const pageKeys = new Map();
  const pages = [];
  const pagesOfChapter = new Map();
  for (const entry of book.entries) {
    const chapterKey = entry.type === 'chapter' ? chapterKeys.get(entry.id) : null;
    const keys = entry.pages.map((page) => {
      const key = `page-${pages.length + 1}`;
      pageKeys.set(page.id, key);
      pages.push({
        key,
        chapterKey,
        title: page.title,
        rawMarkdown: page.content,
        createdAt: page.createdAt,
        updatedAt: page.updatedAt,
        associations: page.associations,
        revisions: page.revisions.map((revision, at) => ({
          key: `revision-${at + 1}`,
          title: revision.title,
          rawMarkdown: revision.content,
          sourceUpdatedAt: revision.sourceUpdatedAt,
          createdAt: revision.createdAt,
          associations: revision.associations,
        })),
      });
      return key;
    });
    if (entry.type === 'chapter') pagesOfChapter.set(entry.id, keys);
  }
  return {
    internalBookId: book.id,
    coverSource: coverSourceOf(book.cover),
    manifest: {
      key: `book-${index + 1}`,
      title: book.title,
      createdAt: book.createdAt,
      updatedAt: book.updatedAt,
      rootContents: book.entries.map(({ type, id }) => ({ type, key: type === 'chapter' ? chapterKeys.get(id) : pageKeys.get(id) })),
      chapters: book.chapters.map((chapter) => ({
        key: chapterKeys.get(chapter.id),
        title: chapter.title,
        createdAt: chapter.createdAt,
        updatedAt: chapter.updatedAt,
        pageKeys: pagesOfChapter.get(chapter.id),
      })),
      pages,
      previewSettings: {
        mode: book.preview?.mode ?? BOOK_PAGE_PREVIEW_DEFAULTS.mode,
        randomCount: book.preview?.randomCount ?? BOOK_PAGE_PREVIEW_DEFAULTS.randomCount,
        selectedPageKeys: book.selectedPageIds.map((id) => pageKeys.get(id)),
      },
      cover: { kind: 'none' },
    },
  };
}

// A read of the Books that could not be made. One of too many is told as
// such: they could not be exported either.
function readError(cause) {
  if (cause.code === 'read_snapshot_too_large') {
    return exportError('The selected Books hold too much to be exported at once. Select fewer Books.', cause.code, cause.status, cause);
  }
  return exportError(cause.message, cause.code, cause.status, cause);
}

function preparedContentLength(prepared) {
  const headerValue = typeof prepared.headers?.get === 'function'
    ? prepared.headers.get('Content-Length')
    : prepared.headers?.['Content-Length'] ?? prepared.headers?.['content-length'];
  if (typeof headerValue !== 'string' || !/^\d+$/.test(headerValue)) return null;
  const byteLength = Number(headerValue);
  return Number.isSafeInteger(byteLength) ? byteLength : null;
}

async function readPreparedResponse(prepared, maximumBytes) {
  const chunks = [];
  let byteLength = 0;
  try {
    const declaredByteLength = preparedContentLength(prepared);
    if (declaredByteLength !== null && declaredByteLength > maximumBytes) {
      prepared.stream.destroy?.();
      throw transferLimitError();
    }
    for await (const chunk of prepared.stream) {
      const bytes = Buffer.from(chunk);
      if (bytes.length > maximumBytes - byteLength) {
        prepared.stream.destroy?.();
        throw transferLimitError();
      }
      chunks.push(bytes);
      byteLength += bytes.length;
    }
    return Buffer.concat(chunks, byteLength);
  } finally {
    prepared.cleanup?.();
  }
}

function cleanupDirectory(directory) {
  if (directory) fs.rmSync(directory, { recursive: true, force: true });
}

export function createBookExportService({ reads, managedMediaService, mediaService,
  tempRoot = os.tmpdir(), archiveWriter = writeArchiveFile } = {}) {
  if (typeof reads?.exported !== 'function') throw new Error('createBookExportService requires the Core Book reads.');
  if (!managedMediaService || typeof managedMediaService.resolveSource !== 'function') {
    throw new Error('createBookExportService requires managed-media source resolution.');
  }

  // Everything the archive holds of the Books but their covers, one snapshot.
  async function captureSnapshot(requestedIds) {
    let told;
    try { told = await reads.exported(requestedIds); }
    catch (cause) {
      if (refusesAuthority(cause)) throw cause;
      throw cause instanceof CatalogueReadError ? readError(cause) : exportAssemblyError(cause);
    }
    if (told.existing !== requestedIds.length) {
      throw exportError('One or more requested Books no longer exist.', 'BOOK_NOT_FOUND', 404);
    }
    if (told.damage !== null) throw exportError(DAMAGE[told.damage], 'EXPORT_INTEGRITY_ERROR', 500);
    return told.books.map(exportedBook);
  }

  async function resolveCover(exportedBook, maximumProjectCoverBytes) {
    const source = exportedBook.coverSource;
    if (!source) return null;
    try {
      if (source.kind === 'managed_asset') {
        const resolved = await managedMediaService.resolveSource(source.internalId);
        const archivePath = `covers/${exportedBook.manifest.key}/cover.${mediaExtension(resolved.record.mime_type)}`;
        return {
          entry: { name: archivePath, buffer: resolved.bytes },
          manifest: { kind: 'managed', media: { path: archivePath, mimeType: resolved.record.mime_type,
            sizeBytes: resolved.bytes.length, width: resolved.record.width, height: resolved.record.height,
            sha256: sha256(resolved.bytes) } },
        };
      }
      if (!mediaService || typeof mediaService.prepareDerivativeResponse !== 'function') throw new Error('Project media unavailable.');
      const prepared = await mediaService.prepareDerivativeResponse('preview', source.internalProjectId,
        source.internalAssetId, undefined, { ensureCurrent: true });
      const mimeType = prepared.headers?.['Content-Type'] ?? 'image/webp';
      if (mimeType !== 'image/webp' && mimeType !== 'image/png') {
        prepared.cleanup?.();
        throw coverUnavailableError();
      }
      const previewBytes = await readPreparedResponse(prepared, mimeType === 'image/png'
        ? BOOK_TRANSFER_LIMITS.totalUncompressedBytes : maximumProjectCoverBytes);
      const bytes = mimeType === 'image/png'
        ? await (await buildDerivativePipeline(previewBytes,
          { ...IMAGE_DERIVATIVE_CONFIG.preview, animated: false })).toBuffer()
        : previewBytes;
      if (bytes.length > maximumProjectCoverBytes) throw transferLimitError();
      const archivePath = `covers/${exportedBook.manifest.key}/cover.webp`;
      return {
        entry: { name: archivePath, buffer: bytes },
        manifest: { kind: 'project_asset', source: source.locator,
          media: { path: archivePath, mimeType: 'image/webp', sizeBytes: bytes.length, sha256: sha256(bytes) } },
      };
    } catch (cause) {
      if (cause instanceof BookExportError) throw cause;
      if (isKnownCoverAvailabilityError(cause)) throw coverUnavailableError(cause);
      throw exportAssemblyError(cause);
    }
  }

  return Object.freeze({
    async createExport(bookIds) {
      const requestedIds = assertRequestedIds(bookIds);
      const snapshot = await captureSnapshot(requestedIds);

      const coverEntries = [];
      let coverBytes = 0;
      for (const exportedBook of snapshot) {
        const remainingTransferBytes = BOOK_TRANSFER_LIMITS.totalUncompressedBytes - coverBytes;
        const maximumProjectCoverBytes = Math.min(
          BOOK_TRANSFER_LIMITS.coverBytes,
          remainingTransferBytes,
        );
        const resolved = await resolveCover(exportedBook, maximumProjectCoverBytes);
        if (resolved) {
          if (resolved.entry.buffer.length > BOOK_TRANSFER_LIMITS.coverBytes) throw transferLimitError();
          coverBytes += resolved.entry.buffer.length;
          if (!isBookTransferUncompressedSizeAllowed(coverBytes)) throw transferLimitError();
          exportedBook.manifest.cover = resolved.manifest;
          coverEntries.push(resolved.entry);
        }
      }

      let verification;
      try { verification = await captureSnapshot(requestedIds); }
      catch (cause) {
        if (isVerificationSourceStateError(cause)) {
          throw exportError('The selected Books changed during export. Please try again.', 'EXPORT_CHANGED', 409, cause);
        }
        throw cause;
      }
      const stableSnapshot = snapshot.map(({ manifest, ...row }) => ({ ...row, manifest: { ...manifest, cover: { kind: 'none' } } }));
      if (JSON.stringify(stableSnapshot) !== JSON.stringify(verification)) {
        throw exportError('The selected Books changed during export. Please try again.', 'EXPORT_CHANGED', 409);
      }

      const manifest = { format: BOOK_EXPORT_FORMAT, version: BOOK_EXPORT_VERSION,
        books: snapshot.map(({ manifest: exported }) => exported) };
      const manifestBytes = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, 'utf8');
      if (manifestBytes.length > BOOK_TRANSFER_LIMITS.manifestBytes
        || !isBookTransferUncompressedSizeAllowed(manifestBytes.length + coverBytes)) {
        throw transferLimitError();
      }
      const entries = [{ name: BOOK_EXPORT_MANIFEST, buffer: manifestBytes }, ...coverEntries];
      if (entries.length > BOOK_TRANSFER_LIMITS.maximumFileEntries) throw transferLimitError();
      let directory;
      try {
        directory = fs.mkdtempSync(path.join(tempRoot, 'creatorcrate-books-export-'));
        const filePath = path.join(directory, 'creatorcrate-books.zip');
        await archiveWriter(filePath, 'zip', entries);
        if (fs.statSync(filePath).size > BOOK_TRANSFER_LIMITS.compressedArchiveBytes) {
          throw transferLimitError();
        }
        let cleaned = false;
        return { filePath, filename: 'creatorcrate-books.zip', cleanup() {
          if (cleaned) return;
          cleaned = true;
          cleanupDirectory(directory);
        } };
      } catch (cause) {
        cleanupDirectory(directory);
        if (cause instanceof BookExportError) throw cause;
        throw exportError('The Book archive could not be created.', 'ARCHIVE_WRITE_FAILED', 500, cause);
      }
    },
  });
}
