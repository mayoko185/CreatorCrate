/**
 * Notes Page creation input — the pure request parsing shared by the existing
 * (unkeyed) Notes routes and the ID-04 keyed creation adapters
 * (note-creation-operations.js), so both read a submission by exactly the same
 * rules. Moved unchanged from routes/notes.js; nothing here touches the
 * database.
 */
import { NoteValidationError } from './note-service.js';

/** A canonical positive integer string (`"12"`), else null. */
export function parseId(value) {
  const id = Number.parseInt(value, 10);
  if (!Number.isInteger(id) || id < 1 || String(id) !== value) {
    return null;
  }
  return id;
}

export function normalizeProjectIds(raw) {
  const values = raw === undefined ? [] : (Array.isArray(raw) ? raw : [raw]);
  return values.map(normalizeProjectId);
}

export function normalizeAssetIds(raw) {
  const values = raw === undefined ? [] : (Array.isArray(raw) ? raw : [raw]);
  return values
    .filter((value) => value !== '')
    .map(normalizeAssetId);
}

function normalizeProjectId(value) {
  if (typeof value === 'number') return value;
  if (typeof value !== 'string' || !/^[1-9]\d*$/.test(value)) return value;

  const id = Number(value);
  return Number.isSafeInteger(id) && String(id) === value ? id : value;
}

function normalizeAssetId(value) {
  if (typeof value === 'number') return value;
  if (typeof value !== 'string' || !/^[1-9]\d*$/.test(value)) return value;

  const id = Number(value);
  return Number.isSafeInteger(id) && String(id) === value ? id : value;
}

/** A Move Page-style destination: `targetContainer` (`book:<id>` | `chapter:<id>`), `targetChapterId` or `targetBookId`. */
export function parseMoveTarget(body) {
  if (typeof body.targetContainer === 'string') {
    const match = /^(book|chapter):(.+)$/.exec(body.targetContainer);
    const id = match ? parseId(match[2]) : null;
    if (!match || id === null) {
      throw new NoteValidationError({
        targetContainer: 'targetContainer must identify a valid Book or Chapter.',
      });
    }
    return { kind: match[1], id };
  }

  if (Object.hasOwn(body, 'targetChapterId')) {
    const id = parseId(body.targetChapterId);
    if (id === null) {
      throw new NoteValidationError({
        targetChapterId: 'targetChapterId must be a canonical positive integer.',
      });
    }
    return { kind: 'chapter', id };
  }

  if (Object.hasOwn(body, 'targetBookId')) {
    const id = parseId(body.targetBookId);
    if (id === null) {
      throw new NoteValidationError({
        targetBookId: 'targetBookId must be a canonical positive integer.',
      });
    }
    return { kind: 'book', id };
  }

  throw new NoteValidationError({
    targetContainer: 'Choose a Book or Chapter destination.',
  });
}

// The Project Detail Create Page location: one required Move Page-style
// `targetContainer`. Any other parent identifier submitted alongside it must
// name the same place; a Chapter's Book is otherwise derived by createNote().
export function parseProjectPageLocation(body) {
  if (typeof body.targetContainer !== 'string' || body.targetContainer === '') {
    throw new NoteValidationError({ targetContainer: 'Choose a Book or Chapter for this Note.' });
  }
  const target = parseMoveTarget({ targetContainer: body.targetContainer });
  // Parser-built objects (`bookId[toString]=1`) and nested structures cannot
  // be coerced safely, so they are refused before parseId(); plain values and
  // flat repeats keep their existing contradiction handling below.
  const isPlain = (value) => value === null || typeof value !== 'object';
  const claims = (keys) => keys
    .filter((key) => Object.hasOwn(body, key))
    .map((key) => {
      const value = body[key];
      if (!isPlain(value) && !(Array.isArray(value) && value.every(isPlain))) {
        throw new NoteValidationError({ [key]: `${key} must be a canonical positive integer.` });
      }
      return { key, id: parseId(value) };
    });
  const contradiction = (key) => new NoteValidationError({
    [key]: 'This does not match the chosen Note location.',
  });
  const bookClaims = claims(['bookId', 'targetBookId']);
  const chapterClaims = claims(['chapterId', 'targetChapterId']);

  if (target.kind === 'book') {
    if (chapterClaims.length > 0) throw contradiction(chapterClaims[0].key);
    const mismatch = bookClaims.find((claim) => claim.id !== target.id);
    if (mismatch) throw contradiction(mismatch.key);
    return { bookId: target.id };
  }

  const chapterMismatch = chapterClaims.find((claim) => claim.id !== target.id);
  if (chapterMismatch) throw contradiction(chapterMismatch.key);
  let bookId;
  for (const claim of bookClaims) {
    if (claim.id === null || (bookId !== undefined && claim.id !== bookId)) throw contradiction(claim.key);
    bookId = claim.id;
  }
  // A submitted Book is passed through, so createNote() refuses a Chapter
  // that lives in another Book (BOOK_CHAPTER_MISMATCH).
  return bookId === undefined ? { chapterId: target.id } : { chapterId: target.id, bookId };
}

// The host Project is the Page's one direct Project connection. A submitted
// `projectId`/`projectIds` may repeat it but never replace or add to it.
export function resolveHostProjectIds(projectId, body) {
  const submitted = [
    ...(Object.hasOwn(body, 'projectId') ? normalizeProjectIds(body.projectId) : []),
    ...(Object.hasOwn(body, 'projectIds') ? normalizeProjectIds(body.projectIds) : []),
  ];
  if (submitted.some((id) => id !== projectId)) {
    throw new NoteValidationError({
      projectIds: 'This Note is created for this project; another project cannot be chosen here.',
    });
  }
  return [projectId];
}
