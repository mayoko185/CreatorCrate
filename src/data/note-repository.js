/**
 * Note repository — data-layer CRUD, ordering, and project/asset associations
 * for standalone notes.
 *
 * This repository owns the notes table and its junction tables exclusively and
 * must not be reached through project or asset repositories.
 */

const COLUMNS = ['id', 'book_id', 'chapter_id', 'title', 'content', 'sort_order', 'created_at', 'updated_at'];
const SELECT_ALL = `SELECT ${COLUMNS.join(', ')} FROM notes`;
const HIERARCHY_ORDER_TERMS = `
    books.sort_order ASC,
    books.id ASC,
    CASE WHEN notes.chapter_id IS NULL THEN 1 ELSE 0 END ASC,
    chapters.sort_order ASC,
    chapters.id ASC,
    notes.sort_order ASC,
    notes.id ASC
`;
const HIERARCHY_ORDER = `
  ORDER BY${HIERARCHY_ORDER_TERMS}`;
// Project Related Notes: Notes ranked for the Project first, by their saved
// project-specific position, then every unranked Note in hierarchy order.
const RELATED_ORDER = `
  ORDER BY
    CASE WHEN related_rank.sort_order IS NULL THEN 1 ELSE 0 END ASC,
    related_rank.sort_order ASC,${HIERARCHY_ORDER_TERMS}`;
const NOTE_COLUMNS_QUALIFIED = COLUMNS.map((c) => `notes.${c}`).join(', ');
const DEFAULT_REVISION_RETENTION = 10;
// ID-04: a creation operation id (creation_operations.operation_id).
const OPERATION_ID = /^[0-9a-f]{32}$/;
const REVISION_COLUMNS = [
  'id', 'note_id', 'title', 'content', 'project_ids_json', 'asset_ids_json',
  'source_updated_at', 'created_at',
];

export class NoteError extends Error {
  constructor(message, { code } = {}) {
    super(message);
    this.name = 'NoteError';
    this.code = code;
  }
}

/**
 * @param {import('better-sqlite3').Database} db
 */
export function createNoteRepository(db) {
  const findByIdStmt = db.prepare(`${SELECT_ALL} WHERE id = ?`);
  const findBookStmt = db.prepare('SELECT id FROM books WHERE id = ?');
  const findChapterStmt = db.prepare('SELECT id, book_id FROM chapters WHERE id = ?');
  const listStmt = db.prepare(`
    SELECT ${NOTE_COLUMNS_QUALIFIED}
    FROM notes
    LEFT JOIN chapters ON chapters.id = notes.chapter_id
    JOIN books ON books.id = notes.book_id
    ${HIERARCHY_ORDER}
  `);
  const listForChapterStmt = db.prepare(
    `${SELECT_ALL} WHERE chapter_id = ? ORDER BY sort_order ASC, id ASC`
  );
  const listForBookStmt = db.prepare(
    `${SELECT_ALL} WHERE book_id = ? AND chapter_id IS NULL ORDER BY sort_order ASC, id ASC`
  );
  const listAllForBookStmt = db.prepare(
    `${SELECT_ALL} WHERE book_id = ? ORDER BY id ASC`
  );
  const insertStmt = db.prepare(`
    INSERT INTO notes (book_id, chapter_id, title, content, sort_order)
    VALUES (?, ?, ?, ?, ?)
    RETURNING ${COLUMNS.join(', ')}
  `);
  const updateStmt = db.prepare(`
    UPDATE notes
    SET title = ?, content = ?, updated_at = datetime('now')
    WHERE id = ?
    RETURNING ${COLUMNS.join(', ')}
  `);
  const deleteByIdStmt = db.prepare('DELETE FROM notes WHERE id = ?');
  const maxSortOrderStmt = db.prepare(
    'SELECT MAX(sort_order) AS max_order FROM notes WHERE chapter_id = ?'
  );
  const maxBookSortOrderStmt = db.prepare(
    'SELECT MAX(sort_order) AS max_order FROM notes WHERE book_id = ? AND chapter_id IS NULL'
  );
  const shiftOrdersStmt = db.prepare(`
    UPDATE notes
    SET sort_order = sort_order + ?
    WHERE chapter_id = ?
  `);
  const shiftBookOrdersStmt = db.prepare(`
    UPDATE notes
    SET sort_order = sort_order + ?
    WHERE book_id = ? AND chapter_id IS NULL
  `);
  const moveToContainerStmt = db.prepare(`
    UPDATE notes
    SET book_id = ?, chapter_id = ?, sort_order = ?
    WHERE id = ?
    RETURNING ${COLUMNS.join(', ')}
  `);
  const insertRevisionStmt = db.prepare(`
    INSERT INTO note_revisions (
      note_id, title, content, project_ids_json, asset_ids_json, source_updated_at
    ) VALUES (?, ?, ?, ?, ?, ?)
  `);
  const listRevisionsStmt = db.prepare(`
    SELECT id, note_id, title, content, project_ids_json, asset_ids_json,
      source_updated_at, created_at
    FROM note_revisions
    WHERE note_id = ?
    ORDER BY id DESC
  `);
  const findRevisionStmt = db.prepare(`
    SELECT id, note_id, title, content, project_ids_json, asset_ids_json,
      source_updated_at, created_at
    FROM note_revisions
    WHERE note_id = ? AND id = ?
  `);
  const pruneRevisionsStmt = db.prepare(`
    DELETE FROM note_revisions
    WHERE note_id = ?
      AND id NOT IN (
        SELECT id
        FROM note_revisions
        WHERE note_id = ?
        ORDER BY id DESC
        LIMIT ?
      )
  `);

  function validateExactOrder(containerName, containerId, orderedIds, currentIds) {
    if (!Array.isArray(orderedIds)) {
      throw new NoteError('Note reorder input must be an array.', { code: 'INVALID_INPUT' });
    }

    if (orderedIds.length !== currentIds.length) {
      throw new NoteError(
        `Reorder sequence length ${orderedIds.length} does not match current note count for ${containerName} ${containerId}.`,
        { code: 'INVALID_SEQUENCE_LENGTH' }
      );
    }

    const seen = new Set();
    for (const id of orderedIds) {
      if (!Number.isSafeInteger(id) || id <= 0) {
        throw new NoteError(`Invalid note ID: ${id}.`, { code: 'INVALID_ID' });
      }
      if (seen.has(id)) {
        throw new NoteError(`Duplicate note ID: ${id}.`, { code: 'DUPLICATE_ID' });
      }
      seen.add(id);
    }

    const currentSet = new Set(currentIds);
    for (const id of orderedIds) {
      if (!currentSet.has(id)) {
        throw new NoteError(`Note ID ${id} does not exist for ${containerName} ${containerId}.`, {
          code: 'UNKNOWN_ID',
        });
      }
    }
  }

  function rewriteOrder({ bookId, chapterId, orderedRows }) {
    if (orderedRows.length === 0) return;

    const maxSortOrder = Math.max(...orderedRows.map((row) => row.sort_order));
    const temporaryOffset = maxSortOrder + orderedRows.length + 1;
    const shifted = chapterId === null
      ? shiftBookOrdersStmt.run(temporaryOffset, bookId)
      : shiftOrdersStmt.run(temporaryOffset, chapterId);
    if (shifted.changes !== orderedRows.length) {
      throw new NoteError(
        `Reorder preparation affected ${shifted.changes} rows, expected ${orderedRows.length}.`,
        { code: 'UPDATE_CHANGES_MISMATCH' }
      );
    }

    const whenClauses = orderedRows.map(() => 'WHEN ? THEN ?').join(' ');
    const scope = chapterId === null
      ? 'book_id = ? AND chapter_id IS NULL'
      : 'chapter_id = ?';
    const setFinalOrderStmt = db.prepare(`
      UPDATE notes
      SET sort_order = CASE id ${whenClauses} ELSE sort_order END
      WHERE ${scope}
    `);
    const finalOrderParams = [];
    for (let index = 0; index < orderedRows.length; index++) {
      finalOrderParams.push(orderedRows[index].id, index);
    }
    finalOrderParams.push(chapterId === null ? bookId : chapterId);

    const finalized = setFinalOrderStmt.run(...finalOrderParams);
    if (finalized.changes !== orderedRows.length) {
      throw new NoteError(
        `Reorder finalization affected ${finalized.changes} rows, expected ${orderedRows.length}.`,
        { code: 'UPDATE_CHANGES_MISMATCH' }
      );
    }
  }

  function rewriteChapterOrder(chapterId, orderedRows) {
    rewriteOrder({ chapterId, orderedRows });
  }

  function rewriteBookOrder(bookId, orderedRows) {
    rewriteOrder({ bookId, chapterId: null, orderedRows });
  }

  function compactChapterOrder(chapterId) {
    rewriteChapterOrder(chapterId, listForChapterStmt.all(chapterId));
  }

  function compactBookOrder(bookId) {
    rewriteBookOrder(bookId, listForBookStmt.all(bookId));
  }

  const reorderTx = db.transaction((chapterId, orderedIds) => {
    const current = listForChapterStmt.all(chapterId);
    const currentIds = current.map((row) => row.id);

    validateExactOrder('Chapter', chapterId, orderedIds, currentIds);
    const changed = !currentIds.every((id, index) => id === orderedIds[index]);
    const currentById = new Map(current.map((row) => [row.id, row]));
    rewriteChapterOrder(chapterId, orderedIds.map((id) => currentById.get(id)));
    const rows = listForChapterStmt.all(chapterId);
    Object.defineProperty(rows, 'changed', { value: changed });
    return rows;
  });

  const reorderForBookTx = db.transaction((bookId, orderedIds) => {
    if (!findBookStmt.get(bookId)) {
      throw new NoteError(`Book ${bookId} does not exist.`, { code: 'BOOK_NOT_FOUND' });
    }

    const current = listForBookStmt.all(bookId);
    const currentIds = current.map((row) => row.id);

    validateExactOrder('Book', bookId, orderedIds, currentIds);
    const changed = !currentIds.every((id, index) => id === orderedIds[index]);
    const currentById = new Map(current.map((row) => [row.id, row]));
    rewriteBookOrder(bookId, orderedIds.map((id) => currentById.get(id)));
    const rows = listForBookStmt.all(bookId);
    Object.defineProperty(rows, 'changed', { value: changed });
    return rows;
  });

  const deleteAndCompactTx = db.transaction((id) => {
    const note = findByIdStmt.get(id);
    if (!note) return false;

    const deleted = deleteByIdStmt.run(id);
    if (deleted.changes !== 1) {
      throw new NoteError(`Note ${id} could not be deleted.`, { code: 'DELETE_CHANGES_MISMATCH' });
    }

    if (note.chapter_id === null) {
      compactBookOrder(note.book_id);
    } else {
      compactChapterOrder(note.chapter_id);
    }
    return true;
  });

  function assertId(value, entityName) {
    if (!Number.isSafeInteger(value) || value <= 0) {
      throw new NoteError(`Invalid ${entityName.toLowerCase()} ID: ${value}.`, {
        code: 'INVALID_ID',
      });
    }
  }

  function validateContainer(bookId, chapterId, { target = false } = {}) {
    if (bookId === undefined || bookId === null) {
      throw new NoteError('bookId is required.', { code: 'INVALID_INPUT' });
    }
    assertId(bookId, 'Book');

    if (!findBookStmt.get(bookId)) {
      throw new NoteError(`Book ${bookId} does not exist.`, {
        code: target ? 'TARGET_BOOK_NOT_FOUND' : 'BOOK_NOT_FOUND',
      });
    }

    const normalizedChapterId = chapterId == null ? null : chapterId;
    if (normalizedChapterId === null) return normalizedChapterId;

    assertId(normalizedChapterId, 'Chapter');
    const chapter = findChapterStmt.get(normalizedChapterId);
    if (!chapter) {
      throw new NoteError(`Chapter ${normalizedChapterId} does not exist.`, {
        code: target ? 'TARGET_CHAPTER_NOT_FOUND' : 'CHAPTER_NOT_FOUND',
      });
    }
    if (chapter.book_id !== bookId) {
      throw new NoteError(
        `Chapter ${normalizedChapterId} belongs to Book ${chapter.book_id}, not Book ${bookId}.`,
        { code: 'BOOK_CHAPTER_MISMATCH' }
      );
    }

    return normalizedChapterId;
  }

  function moveNoteInTransaction(noteId, targetBookId, targetChapterId, existingNote) {
    const note = existingNote ?? findByIdStmt.get(noteId);
    if (!note) return undefined;

    const chapterId = validateContainer(targetBookId, targetChapterId, { target: true });
    if (note.book_id === targetBookId && note.chapter_id === chapterId) return note;

    const result = chapterId === null
      ? maxBookSortOrderStmt.get(targetBookId)
      : maxSortOrderStmt.get(chapterId);
    const sortOrder = result.max_order === null ? 0 : result.max_order + 1;
    const moved = moveToContainerStmt.get(targetBookId, chapterId, sortOrder, noteId);
    if (!moved) {
      throw new NoteError(`Note ${noteId} could not be moved.`, {
        code: 'UPDATE_CHANGES_MISMATCH',
      });
    }

    if (note.chapter_id === null) {
      compactBookOrder(note.book_id);
    } else {
      compactChapterOrder(note.chapter_id);
    }
    return moved;
  }

  const moveToContainerTx = db.transaction((noteId, { bookId, chapterId = null } = {}) => (
    moveNoteInTransaction(noteId, bookId, chapterId)
  ));

  const moveToChapterTx = db.transaction((noteId, targetChapterId) => {
    const note = findByIdStmt.get(noteId);
    if (!note) return undefined;

    const targetChapter = findChapterStmt.get(targetChapterId);
    if (!targetChapter) {
      throw new NoteError(`Chapter ${targetChapterId} does not exist.`, {
        code: 'TARGET_CHAPTER_NOT_FOUND',
      });
    }

    return moveNoteInTransaction(
      noteId,
      targetChapter.book_id,
      targetChapterId,
      note,
    );
  });

  // ─── Deletion Undo statements ────────────────────────────────────────────

  const insertRestoredNoteStmt = db.prepare(`
    INSERT INTO notes (${COLUMNS.join(', ')})
    VALUES (${COLUMNS.map(() => '?').join(', ')})
  `);
  const insertRestoredRevisionStmt = db.prepare(`
    INSERT INTO note_revisions (${REVISION_COLUMNS.join(', ')})
    VALUES (${REVISION_COLUMNS.map(() => '?').join(', ')})
  `);
  const listRawRevisionsStmt = db.prepare(`
    SELECT ${REVISION_COLUMNS.join(', ')}
    FROM note_revisions
    WHERE note_id = ?
    ORDER BY id ASC
  `);
  const findRevisionByIdStmt = db.prepare('SELECT id FROM note_revisions WHERE id = ?');
  const setSortOrderStmt = db.prepare('UPDATE notes SET sort_order = ? WHERE id = ?');

  // ─── Association statements ──────────────────────────────────────────────

  const findNoteStmt = db.prepare('SELECT id FROM notes WHERE id = ?');
  const findProjectStmt = db.prepare('SELECT id FROM projects WHERE id = ?');
  const findAssetStmt = db.prepare('SELECT id FROM assets WHERE id = ?');

  const insertNoteProjectStmt = db.prepare(`
    INSERT INTO note_projects (note_id, project_id)
    VALUES (?, ?)
    ON CONFLICT(note_id, project_id) DO NOTHING
  `);
  const deleteNoteProjectStmt = db.prepare(
    'DELETE FROM note_projects WHERE note_id = ? AND project_id = ?'
  );
  const clearNoteProjectsStmt = db.prepare(
    'DELETE FROM note_projects WHERE note_id = ?'
  );
  const listNoteProjectIdsStmt = db.prepare(
    'SELECT project_id FROM note_projects WHERE note_id = ? ORDER BY project_id ASC'
  );
  const listForProjectStmt = db.prepare(`
    SELECT ${NOTE_COLUMNS_QUALIFIED}
    FROM notes
    JOIN note_projects np ON np.note_id = notes.id
    LEFT JOIN chapters ON chapters.id = notes.chapter_id
    JOIN books ON books.id = notes.book_id
    WHERE np.project_id = ?
    ${HIERARCHY_ORDER}
  `);

  const insertNoteAssetStmt = db.prepare(`
    INSERT INTO note_assets (note_id, asset_id)
    VALUES (?, ?)
    ON CONFLICT(note_id, asset_id) DO NOTHING
  `);
  const deleteNoteAssetStmt = db.prepare(
    'DELETE FROM note_assets WHERE note_id = ? AND asset_id = ?'
  );
  const clearNoteAssetsStmt = db.prepare(
    'DELETE FROM note_assets WHERE note_id = ?'
  );
  const listNoteAssetIdsStmt = db.prepare(
    'SELECT asset_id FROM note_assets WHERE note_id = ? ORDER BY asset_id ASC'
  );
  const listForAssetStmt = db.prepare(`
    SELECT ${NOTE_COLUMNS_QUALIFIED}
    FROM notes
    JOIN note_assets na ON na.note_id = notes.id
    LEFT JOIN chapters ON chapters.id = notes.chapter_id
    JOIN books ON books.id = notes.book_id
    WHERE na.asset_id = ?
    ${HIERARCHY_ORDER}
  `);

  // Project-scoped related Notes: the union of direct Project links and links
  // to Assets owned by the Project. The UNION deduplicates Notes reached by
  // both paths; the LEFT JOIN on the (note_id, project_id) primary key reports
  // the direct link without multiplying rows. The project-specific rank is a
  // LEFT JOIN on its (project_id, note_id) primary key: it orders qualifying
  // Notes and never adds one, so a rank whose Note lost its last link is inert.
  const listRelatedForProjectStmt = db.prepare(`
    SELECT ${NOTE_COLUMNS_QUALIFIED},
      CASE WHEN direct.note_id IS NULL THEN 0 ELSE 1 END AS project_linked
    FROM (
      SELECT note_id FROM note_projects WHERE project_id = ?
      UNION
      SELECT na.note_id
      FROM assets a
      JOIN note_assets na ON na.asset_id = a.id
      WHERE a.project_id = ?
    ) related
    JOIN notes ON notes.id = related.note_id
    LEFT JOIN note_projects direct
      ON direct.note_id = notes.id AND direct.project_id = ?
    LEFT JOIN project_related_note_order related_rank
      ON related_rank.project_id = ? AND related_rank.note_id = notes.id
    LEFT JOIN chapters ON chapters.id = notes.chapter_id
    JOIN books ON books.id = notes.book_id
    ${RELATED_ORDER}
  `);
  const listRelatedOrderStmt = db.prepare(`
    SELECT note_id, sort_order
    FROM project_related_note_order
    WHERE project_id = ?
    ORDER BY sort_order ASC
  `);
  const clearRelatedOrderStmt = db.prepare(
    'DELETE FROM project_related_note_order WHERE project_id = ?'
  );
  const insertRelatedOrderStmt = db.prepare(`
    INSERT INTO project_related_note_order (project_id, note_id, sort_order)
    VALUES (?, ?, ?)
  `);
  // Replaces every rank of one Project, obsolete ones included. Which Notes
  // may be ranked is the caller's decision (the Note service validates the
  // complete current Related Notes set first); other Projects are untouched.
  const replaceRelatedOrderTx = db.transaction((projectId, orderedIds) => {
    clearRelatedOrderStmt.run(projectId);
    for (let index = 0; index < orderedIds.length; index++) {
      insertRelatedOrderStmt.run(projectId, orderedIds[index], index);
    }
    return listRelatedOrderStmt.all(projectId).map((row) => row.note_id);
  });
  // Every (Note, Asset) link whose Asset belongs to the Project. Assets owned
  // by other Projects never appear, even for Notes also linked to this one.
  const listProjectAssetLinksStmt = db.prepare(`
    SELECT na.note_id, na.asset_id
    FROM assets a
    JOIN note_assets na ON na.asset_id = a.id
    WHERE a.project_id = ?
    ORDER BY na.note_id ASC, na.asset_id ASC
  `);
  const listRelatedForProjectTx = db.transaction((projectId) => {
    const rows = listRelatedForProjectStmt.all(projectId, projectId, projectId, projectId);
    const assetIdsByNoteId = new Map();
    for (const { note_id: noteId, asset_id: assetId } of listProjectAssetLinksStmt.all(projectId)) {
      const assetIds = assetIdsByNoteId.get(noteId);
      if (assetIds) {
        if (assetIds[assetIds.length - 1] !== assetId) assetIds.push(assetId);
      } else {
        assetIdsByNoteId.set(noteId, [assetId]);
      }
    }
    return rows.map(({ project_linked: projectLinked, ...note }) => ({
      ...note,
      projectLinked: projectLinked === 1,
      assetIds: assetIdsByNoteId.get(note.id) ?? [],
    }));
  });

  function replaceProjectsInTransaction(noteId, projectIds) {
    if (!Array.isArray(projectIds)) {
      throw new NoteError('Project IDs must be an array.', { code: 'INVALID_INPUT' });
    }
    if (!findNoteStmt.get(noteId)) {
      return undefined;
    }

    const desiredProjectIds = [...new Set(projectIds)];
    const currentProjectIds = listNoteProjectIdsStmt.all(noteId).map((row) => row.project_id);
    const currentSet = new Set(currentProjectIds);
    const desiredSet = new Set(desiredProjectIds);

    for (const projectId of currentProjectIds) {
      if (!desiredSet.has(projectId)) {
        deleteNoteProjectStmt.run(noteId, projectId);
      }
    }
    for (const projectId of desiredProjectIds) {
      if (!currentSet.has(projectId)) {
        insertNoteProjectStmt.run(noteId, projectId);
      }
    }

    return listNoteProjectIdsStmt.all(noteId).map((row) => row.project_id);
  }

  const replaceProjectsTx = db.transaction(replaceProjectsInTransaction);

  function replaceAssetsInTransaction(noteId, assetIds) {
    if (!Array.isArray(assetIds)) {
      throw new NoteError('Asset IDs must be an array.', { code: 'INVALID_INPUT' });
    }
    if (!findNoteStmt.get(noteId)) {
      return undefined;
    }

    const desiredAssetIds = [...new Set(assetIds)];
    const currentAssetIds = listNoteAssetIdsStmt.all(noteId).map((row) => row.asset_id);
    const currentSet = new Set(currentAssetIds);
    const desiredSet = new Set(desiredAssetIds);

    for (const assetId of currentAssetIds) {
      if (!desiredSet.has(assetId)) {
        deleteNoteAssetStmt.run(noteId, assetId);
      }
    }
    for (const assetId of desiredAssetIds) {
      if (!currentSet.has(assetId)) {
        insertNoteAssetStmt.run(noteId, assetId);
      }
    }

    return listNoteAssetIdsStmt.all(noteId).map((row) => row.asset_id);
  }

  const replaceAssetsTx = db.transaction(replaceAssetsInTransaction);

  function createNote(input = {}, { allowLegacyChapterBookFallback = false } = {}) {
    let { bookId, chapterId = null } = input;
    if (allowLegacyChapterBookFallback && bookId === undefined && chapterId !== null) {
      bookId = findChapterStmt.get(chapterId)?.book_id;
    }

    chapterId = validateContainer(bookId, chapterId);
    const result = chapterId === null
      ? maxBookSortOrderStmt.get(bookId)
      : maxSortOrderStmt.get(chapterId);
    const sortOrder = result.max_order === null ? 0 : result.max_order + 1;
    const title = typeof input.title === 'string' ? input.title : '';
    const content = typeof input.content === 'string' ? input.content : '';
    return insertStmt.get(bookId, chapterId, title, content, sortOrder);
  }

  function updateNote(id, input = {}, existing = findByIdStmt.get(id)) {
    if (!existing) return undefined;
    const title = typeof input.title === 'string' ? input.title : existing.title;
    const content = typeof input.content === 'string' ? input.content : existing.content;
    return updateStmt.get(title, content, id);
  }

  function sameIdSet(left, right) {
    if (left.length !== right.length) return false;
    const leftIds = [...left].sort((a, b) => a - b);
    const rightIds = [...right].sort((a, b) => a - b);
    return leftIds.every((id, index) => id === rightIds[index]);
  }

  function canonicalIdPayload(ids) {
    return JSON.stringify([...new Set(ids)].sort((a, b) => a - b));
  }

  function parseCanonicalIdPayload(payload, fieldName, revisionId) {
    let ids;
    try {
      ids = JSON.parse(payload);
    } catch {
      ids = undefined;
    }
    if (!Array.isArray(ids)
      || ids.some((id) => !Number.isSafeInteger(id) || id <= 0)
      || ids.some((id, index) => index > 0 && id <= ids[index - 1])) {
      throw new NoteError(
        `Revision ${revisionId} has a malformed ${fieldName} payload.`,
        { code: 'MALFORMED_REVISION' },
      );
    }
    return ids;
  }

  function hydrateRevision(row) {
    if (!row) return undefined;
    const { project_ids_json, asset_ids_json, ...revision } = row;
    return {
      ...revision,
      projectIds: parseCanonicalIdPayload(project_ids_json, 'project IDs', row.id),
      assetIds: parseCanonicalIdPayload(asset_ids_json, 'asset IDs', row.id),
    };
  }

  function validateRevisionRetention(revisionRetention) {
    if (!Number.isSafeInteger(revisionRetention) || revisionRetention <= 0) {
      throw new NoteError('Revision retention must be a positive integer.', {
        code: 'INVALID_REVISION_RETENTION',
      });
    }
  }

  const saveWithAssociationsTx = db.transaction(({
    id, bookId, chapterId, title, content, projectIds, assetIds,
  } = {}, { revisionRetention = DEFAULT_REVISION_RETENTION } = {}) => {
    validateRevisionRetention(revisionRetention);
    const existing = id === undefined ? undefined : findByIdStmt.get(id);
    if (id !== undefined && !existing) return undefined;

    if (!Array.isArray(projectIds) && (id === undefined || projectIds !== undefined)) {
      throw new NoteError('Project IDs must be an array.', { code: 'INVALID_INPUT' });
    }
    if (!Array.isArray(assetIds) && (id === undefined || assetIds !== undefined)) {
      throw new NoteError('Asset IDs must be an array.', { code: 'INVALID_INPUT' });
    }

    const currentProjectIds = existing
      ? listNoteProjectIdsStmt.all(id).map((row) => row.project_id)
      : [];
    const currentAssetIds = existing
      ? listNoteAssetIdsStmt.all(id).map((row) => row.asset_id)
      : [];
    const resolvedProjectIds = projectIds ?? currentProjectIds;
    const resolvedAssetIds = assetIds ?? currentAssetIds;
    const resolvedTitle = existing && typeof title !== 'string' ? existing.title : title;
    const resolvedContent = existing && typeof content !== 'string' ? existing.content : content;
    const changed = existing
      ? resolvedTitle !== existing.title
        || resolvedContent !== existing.content
        || !sameIdSet(currentProjectIds, [...new Set(resolvedProjectIds)])
        || !sameIdSet(currentAssetIds, [...new Set(resolvedAssetIds)])
      : true;

    if (existing && changed) {
      insertRevisionStmt.run(
        existing.id,
        existing.title,
        existing.content,
        canonicalIdPayload(currentProjectIds),
        canonicalIdPayload(currentAssetIds),
        existing.updated_at,
      );
    }
    const note = id === undefined
      ? createNote(
        { bookId, chapterId, title, content },
        { allowLegacyChapterBookFallback: true },
      )
      : updateNote(id, { title, content }, existing);

    if (!note) return undefined;

    const persistedProjectIds = replaceProjectsInTransaction(note.id, resolvedProjectIds);
    const persistedAssetIds = replaceAssetsInTransaction(note.id, resolvedAssetIds);
    if (existing && changed) {
      pruneRevisionsStmt.run(note.id, note.id, revisionRetention);
    }
    return {
      note,
      projectIds: persistedProjectIds,
      assetIds: persistedAssetIds,
      changed,
    };
  });

  // ─── Keyed creation identity (ID-04, migration 050) ──────────────────────
  // Prepared on first use, so a repository over a database migrated only up to
  // an earlier schema (as some migration tests build) still constructs.
  let creationOperationStatements = null;
  function creationOperationStmts() {
    creationOperationStatements ??= {
      insert: db.prepare('INSERT INTO note_creation_operations (note_id, operation_id) VALUES (?, ?)'),
      findForNote: db.prepare('SELECT operation_id FROM note_creation_operations WHERE note_id = ?'),
      findNote: db.prepare('SELECT note_id FROM note_creation_operations WHERE operation_id = ?'),
    };
    return creationOperationStatements;
  }

  function insertCreationOperation(noteId, operationId) {
    if (!Number.isSafeInteger(noteId) || noteId <= 0 || typeof operationId !== 'string' || !OPERATION_ID.test(operationId)) {
      throw new NoteError('A creation operation identity is invalid.', { code: 'INVALID_INPUT' });
    }
    creationOperationStmts().insert.run(noteId, operationId);
  }

  const restoreDeletedGraphTx = db.transaction(({
    note, revisions, projectIds, assetIds, creationOperationId,
  }) => {
    insertRestoredNoteStmt.run(...COLUMNS.map((column) => note[column]));
    for (const revision of revisions) {
      insertRestoredRevisionStmt.run(...REVISION_COLUMNS.map((column) => revision[column]));
    }
    for (const projectId of projectIds) {
      insertNoteProjectStmt.run(note.id, projectId);
    }
    for (const assetId of assetIds) {
      insertNoteAssetStmt.run(note.id, assetId);
    }
    // A snapshot taken before ID-04 has no identity field; one of a Page that
    // was not created through a keyed operation has none either.
    if (creationOperationId !== undefined) insertCreationOperation(note.id, creationOperationId);
  });

  const restoreSortOrdersTx = db.transaction((rows) => {
    for (const { id, sort_order: sortOrder } of rows) {
      if (setSortOrderStmt.run(sortOrder, id).changes !== 1) {
        throw new NoteError(`Note ${id} could not be repositioned.`, {
          code: 'UPDATE_CHANGES_MISMATCH',
        });
      }
    }
  });

  return {
    /**
     * Raw rows that deleting this Note removes, for a deletion snapshot. Revision
     * payloads are returned unparsed so malformed history survives unchanged.
     *
     * @param {number} noteId
     * @returns {{ note: object, revisions: object[], projectIds: number[], assetIds: number[] }|undefined}
     */
    readDeletionGraph(noteId) {
      const note = findByIdStmt.get(noteId);
      if (!note) return undefined;
      // ID-04: the keyed creation identity travels with the Page, so Undo
      // restores the same result identity. Absent (not null) when the Page has
      // none, so the graph of every other Page is unchanged.
      const creationOperationId = creationOperationStmts().findForNote.get(noteId)?.operation_id;
      return {
        note,
        revisions: listRawRevisionsStmt.all(noteId),
        projectIds: listNoteProjectIdsStmt.all(noteId).map((row) => row.project_id),
        assetIds: listNoteAssetIdsStmt.all(noteId).map((row) => row.asset_id),
        ...(creationOperationId === undefined ? {} : { creationOperationId }),
      };
    },

    /**
     * ID-04 — record that `noteId` was created by keyed creation operation
     * `operationId` (the stable result discriminator). Runs inside the
     * caller's creation transaction; each operation and each Page has at most
     * one row.
     */
    recordCreationOperation(noteId, operationId) {
      insertCreationOperation(noteId, operationId);
    },

    /** Whether some Page already carries this keyed creation identity. */
    isCreationOperationRecorded(operationId) {
      return creationOperationStmts().findNote.get(operationId) !== undefined;
    },

    /**
     * Reinsert a captured deletion graph with its original IDs and timestamps.
     * AUTOINCREMENT high-water marks are untouched, so later IDs stay new.
     */
    restoreDeletedGraph(graph) {
      restoreDeletedGraphTx(graph);
    },

    /** Set exact positions without touching content or `updated_at`. */
    restoreSortOrders(rows) {
      restoreSortOrdersTx(rows);
    },

    isRevisionIdOccupied(revisionId) {
      return findRevisionByIdStmt.get(revisionId) !== undefined;
    },

    /**
     * Create a note, appending it after the current highest container-local sort_order.
     *
     * @param {{ bookId: number, chapterId?: number|null, title?: string, content?: string }} input
     * @returns {{ id: number, book_id: number, chapter_id: number|null, title: string, content: string, sort_order: number, created_at: string, updated_at: string }}
     */
    create(input = {}) {
      return createNote(input);
    },

    /**
     * @param {number} id
     * @returns {{ id: number, book_id: number, chapter_id: number|null, title: string, content: string, sort_order: number, created_at: string, updated_at: string }|undefined}
     */
    findById(id) {
      return findByIdStmt.get(id);
    },

    /**
     * List all Notes in deterministic hierarchy order. This is a temporary
     * compatibility method for the flat Notes service and has no global
     * sort_order meaning.
     *
     * @returns {Array<{ id: number, book_id: number, chapter_id: number|null, title: string, content: string, sort_order: number, created_at: string, updated_at: string }>}
     */
    list() {
      return listStmt.all();
    },

    /**
     * List Notes in one Chapter by local manual order.
     *
     * @param {number} chapterId
     * @returns {Array<{ id: number, book_id: number, chapter_id: number, title: string, content: string, sort_order: number, created_at: string, updated_at: string }>}
     */
    listForChapter(chapterId) {
      return listForChapterStmt.all(chapterId);
    },

    /**
     * List only direct Book Pages by their Book-local manual order.
     *
     * @param {number} bookId
     * @returns {Array<{ id: number, book_id: number, chapter_id: null, title: string, content: string, sort_order: number, created_at: string, updated_at: string }>}
     */
    listForBook(bookId) {
      return listForBookStmt.all(bookId);
    },

    /** All Pages owned by this Book, including Chapter Pages; not display order. */
    listAllForBook(bookId) {
      assertId(bookId, 'Book');
      return listAllForBookStmt.all(bookId);
    },

    /**
     * Update a note's title and/or content. Only supplied fields are changed;
     * the other field keeps its current value. `updated_at` is always refreshed.
     *
     * @param {number} id
     * @param {{ title?: string, content?: string }} input
     * @returns {{ id: number, book_id: number, chapter_id: number|null, title: string, content: string, sort_order: number, created_at: string, updated_at: string }|undefined}
     */
    update(id, input = {}) {
      return updateNote(id, input);
    },

    /**
     * @param {number} id
     * @returns {boolean} true when a Note row was deleted and its source container compacted
     */
    deleteById(id) {
      return deleteAndCompactTx(id);
    },

    /**
     * Persist a complete Chapter-local reorder. `orderedIds` must be an exact
     * permutation of the Notes in `chapterId`; positions are rewritten to
     * contiguous 0..n-1 values in the given order. Throws NoteError with
     * INVALID_INPUT, INVALID_SEQUENCE_LENGTH, INVALID_ID, DUPLICATE_ID,
     * UNKNOWN_ID, or UPDATE_CHANGES_MISMATCH when it cannot complete.
     *
     * @param {number} chapterId
     * @param {number[]} orderedIds
     * @returns {Array<{ id: number, chapter_id: number, title: string, content: string, sort_order: number, created_at: string, updated_at: string }>}
     */
    reorder(chapterId, orderedIds) {
      return reorderTx(chapterId, orderedIds);
    },

    /**
     * Persist a complete direct-Book-local reorder. Chapter Pages are never
     * included. `orderedIds` must be an exact permutation of direct Pages in
     * `bookId`.
     *
     * @param {number} bookId
     * @param {number[]} orderedIds
     * @returns {Array<{ id: number, book_id: number, chapter_id: null, title: string, content: string, sort_order: number, created_at: string, updated_at: string }>}
     */
    reorderForBook(bookId, orderedIds) {
      return reorderForBookTx(bookId, orderedIds);
    },

    /**
     * Move a Note to the end of another Chapter without changing content
     * timestamps or associations. Returns undefined for a missing Note;
     * throws NoteError with TARGET_CHAPTER_NOT_FOUND for a missing destination.
     * Moving to the current Chapter is a no-op and returns the unchanged Note.
     *
     * @param {number} noteId
     * @param {number} targetChapterId
     * @returns {{ id: number, chapter_id: number, title: string, content: string, sort_order: number, created_at: string, updated_at: string }|undefined}
     */
    moveToChapter(noteId, targetChapterId) {
      return moveToChapterTx(noteId, targetChapterId);
    },

    /**
     * Move a Note to the end of a Chapter or directly into a Book without
     * changing content timestamps or associations.
     *
     * @param {number} noteId
     * @param {{ bookId: number, chapterId?: number|null }} target
     * @returns {{ id: number, book_id: number, chapter_id: number|null, title: string, content: string, sort_order: number, created_at: string, updated_at: string }|undefined}
     */
    moveToContainer(noteId, target) {
      return moveToContainerTx(noteId, target);
    },

    /**
     * Persist a note mutation and its complete project/asset associations in
     * one transaction. An omitted id creates a note; a supplied id updates it.
     *
     * @param {{ id?: number, bookId?: number, chapterId?: number|null, title?: string, content?: string, projectIds: number[], assetIds: number[] }} input
     * @param {{ revisionRetention?: number }} [options]
     * @returns {{ note: object, projectIds: number[], assetIds: number[], changed: boolean }|undefined}
     */
    saveWithAssociations(input, options) {
      return saveWithAssociationsTx(input, options);
    },

    /** List historical Note snapshots newest-first by revision ID. */
    listRevisions(noteId) {
      return listRevisionsStmt.all(noteId).map(hydrateRevision);
    },

    /** Find one historical snapshot only when it belongs to the supplied Note. */
    findRevision(noteId, revisionId) {
      return hydrateRevision(findRevisionStmt.get(noteId, revisionId));
    },

    // ─── Project associations ─────────────────────────────────────────────

    /**
     * Replace all project associations for a note atomically. Duplicate input
     * IDs are deduplicated. Foreign-key violations (nonexistent note or project)
     * roll back the entire transaction.
     *
     * @param {number} noteId
     * @param {number[]} projectIds
     * @returns {number[]|undefined} resulting project IDs, or undefined if the note does not exist
     */
    replaceProjects(noteId, projectIds) {
      return replaceProjectsTx(noteId, projectIds);
    },

    /**
     * List the project IDs associated with a note in ascending order.
     *
     * @param {number} noteId
     * @returns {number[]}
     */
    listProjectsForNote(noteId) {
      return listNoteProjectIdsStmt.all(noteId).map((row) => row.project_id);
    },

    /**
     * List all Notes associated with a Project in hierarchy order.
     *
     * @param {number} projectId
     * @returns {Array<{ id: number, book_id: number, chapter_id: number|null, title: string, content: string, sort_order: number, created_at: string, updated_at: string }>}
     */
    listForProject(projectId) {
      return listForProjectStmt.all(projectId);
    },

    /**
     * List each Note related to a Project exactly once, in that Project's
     * effective order: Notes with a saved project-specific rank first, by rank,
     * then unranked Notes in hierarchy order. A Note qualifies through a direct
     * Project link, a link to an Asset owned by the Project, or both; a rank
     * alone never makes a Note qualify. Two set-based reads in one transaction; no per-Asset
     * or per-Note queries. Asset presence (`is_present`) is not consulted, so a
     * missing file never hides a link.
     *
     * `projectLinked` reports the direct Project link. `assetIds` lists only
     * this Project's linked Assets, ascending and unique; links to Assets of
     * other Projects are never included.
     *
     * @param {number} projectId
     * @returns {Array<{ id: number, book_id: number, chapter_id: number|null, title: string, content: string, sort_order: number, created_at: string, updated_at: string, projectLinked: boolean, assetIds: number[] }>}
     */
    listRelatedForProject(projectId) {
      assertId(projectId, 'Project');
      return listRelatedForProjectTx(projectId);
    },

    /**
     * The saved project-specific Related Notes ranks, ascending by position.
     * Includes obsolete ranks whose Note no longer qualifies.
     *
     * @param {number} projectId
     * @returns {Array<{ note_id: number, sort_order: number }>}
     */
    listRelatedOrderForProject(projectId) {
      assertId(projectId, 'Project');
      return listRelatedOrderStmt.all(projectId);
    },

    /**
     * Atomically replace every Related Notes rank of one Project with
     * contiguous 0..n-1 positions in the given order, removing obsolete ranks.
     * Callers must pass the complete, validated qualifying set; Notes
     * hierarchy ordering and other Projects' ranks are never touched.
     *
     * @param {number} projectId
     * @param {number[]} orderedIds distinct positive Note IDs
     * @returns {number[]} the persisted ranked Note IDs, in order
     */
    replaceRelatedOrderForProject(projectId, orderedIds) {
      assertId(projectId, 'Project');
      if (!Array.isArray(orderedIds)) {
        throw new NoteError('Related Notes order must be an array.', { code: 'INVALID_INPUT' });
      }
      const seen = new Set();
      for (const id of orderedIds) {
        assertId(id, 'Note');
        if (seen.has(id)) {
          throw new NoteError(`Duplicate note ID: ${id}.`, { code: 'DUPLICATE_ID' });
        }
        seen.add(id);
      }
      return replaceRelatedOrderTx(projectId, [...orderedIds]);
    },

    // ─── Asset associations ────────────────────────────────────────────────

    /**
     * Replace all asset associations for a note atomically. Duplicate input
     * IDs are deduplicated. Foreign-key violations (nonexistent note or asset)
     * roll back the entire transaction.
     *
     * @param {number} noteId
     * @param {number[]} assetIds
     * @returns {number[]|undefined} resulting asset IDs, or undefined if the note does not exist
     */
    replaceAssets(noteId, assetIds) {
      return replaceAssetsTx(noteId, assetIds);
    },

    /**
     * List the asset IDs associated with a note in ascending order.
     *
     * @param {number} noteId
     * @returns {number[]}
     */
    listAssetsForNote(noteId) {
      return listNoteAssetIdsStmt.all(noteId).map((row) => row.asset_id);
    },

    /**
     * List all Notes associated with an Asset in hierarchy order.
     *
     * @param {number} assetId
     * @returns {Array<{ id: number, book_id: number, chapter_id: number|null, title: string, content: string, sort_order: number, created_at: string, updated_at: string }>}
     */
    listForAsset(assetId) {
      return listForAssetStmt.all(assetId);
    },
  };
}

/**
 * ID-04 — read-only lookup of a Page created by a keyed creation operation.
 * Prepares SELECT statements only, so it can be built over a creation
 * adapter's read-only scoped handle (result resolution, presentation).
 *
 * A Page is the operation's result only while its row pairs that Page id with
 * the operation id (note_creation_operations). A Page that merely occupies a
 * reused numeric id is not the result.
 *
 * @param {import('better-sqlite3').Database} db - a connection or scoped handle
 */
export function createNoteCreationResultReader(db) {
  const findCreatedStmt = db.prepare(`
    SELECT notes.id, notes.title, notes.book_id, notes.chapter_id
    FROM notes
    JOIN note_creation_operations ON note_creation_operations.note_id = notes.id
    WHERE notes.id = ? AND note_creation_operations.operation_id = ?
  `);
  const listProjectIdsStmt = db.prepare(
    'SELECT project_id FROM note_projects WHERE note_id = ? ORDER BY project_id ASC'
  );
  const listAssetIdsStmt = db.prepare(
    'SELECT asset_id FROM note_assets WHERE note_id = ? ORDER BY asset_id ASC'
  );
  return {
    /**
     * @returns {{ id: number, title: string, book_id: number, chapter_id: number|null, projectIds: number[], assetIds: number[] }|undefined}
     */
    findCreatedNote(noteId, operationId) {
      const note = findCreatedStmt.get(noteId, operationId);
      if (!note) return undefined;
      return {
        ...note,
        projectIds: listProjectIdsStmt.all(noteId).map((row) => row.project_id),
        assetIds: listAssetIdsStmt.all(noteId).map((row) => row.asset_id),
      };
    },
  };
}
