import { BookCoverMultipartError, parseBookCoverMultipart } from '../services/book-cover-multipart.js';
import { validateManagedImageBuffer } from '../services/managed-image-service.js';

// Mounted only on Book create/edit POSTs, before the existing global CSRF gate.
export async function parseBookCreateMultipart(req, res, next) {
  if (!/^multipart\//i.test(req.headers['content-type'] || '')) return next();
  try {
    const { fields, cover } = await parseBookCoverMultipart(req);
    req.body = fields;
    res.locals.bookCoverUpload = cover;
    const release = () => { delete res.locals.bookCoverUpload; };
    res.once('finish', release);
    res.once('close', release);
    return next();
  } catch (error) {
    // The parser pauses unread input. Close after the safe response, never drain
    // an unbounded rejected body or destroy the socket before sending the error.
    res.set('Connection', 'close');
    const socket = req.socket;
    res.once('finish', () => socket?.destroy());
    const safe = error instanceof BookCoverMultipartError
      ? error : new BookCoverMultipartError('MALFORMED_MULTIPART');
    return res.status(safe.status).json({
      status: 'error', code: safe.code, message: safe.message,
      ...(safe.code === 'FILE_TOO_LARGE' ? { errors: { cover: safe.message } } : {}),
    });
  }
}

export async function createBookWithUploadedCover(req, res, { bookService, managedCovers }, bytes) {
  const input = { title: req.body.title };
  bookService.validateCreateBook(input);
  return saveBookWithUploadedCover(req, res, managedCovers, bytes,
    (covers, cover) => bookService.createBookWithCover(input, covers, cover));
}

/**
 * Shared New/Edit lifecycle: decodes the image, stages it with Core and has
 * `saveBook` save it with its Book in one transaction, which is the durable
 * boundary. A disconnected client cancels until that is asked for, and Core
 * takes away what was staged; only terminal handling releases the upload.
 */
export async function saveBookWithUploadedCover(req, res, managedCovers, bytes, saveBook) {
  const operation = req.bookUploadLifetime?.operation;
  const cancelled = () => req.aborted || res.destroyed || operation?.signal.aborted;
  if (req.aborted || res.destroyed) return null;
  if (!operation) throw new Error('Book upload requires early request admission.');
  if (cancelled()) return null;
  const image = await validateManagedImageBuffer(bytes);
  if (cancelled()) return null;
  return managedCovers.operate(async (covers) => {
    const cover = await covers.stage(bytes, image);
    return cancelled() ? null : saveBook(covers, cover);
  });
}
