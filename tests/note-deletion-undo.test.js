import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { closeDatabase } from '../src/db.js';
import { bookRecords } from './helpers/book-records.js';
import { readLive } from './helpers/catalogue-core.js';
import { createNativeRestoreDouble } from './helpers/native-restore-double.js';
import { noteRecords, noteServiceOf } from './helpers/note-records.js';
import {
  createNoteDeletionId,
  NoteDeletionUndoError,
  NoteNotFoundError,
  NoteValidationError,
} from '../src/services/note-service.js';
import { migrateDatabase, openMigratedDatabase, openTestDatabase } from './helpers/database.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
// Owner keys as Core derives them for a request (native/ derives and tests
// them, and that no other is served). The Undo token is likewise Core's: a
// restore carries the receipt identity Core verified it for.
const OWNER = 'a'.repeat(64);
const OTHER_OWNER = 'b'.repeat(64);
const WINDOW_MS = 10 * 60 * 1000;
const DAY_MS = 24 * 60 * 60 * 1000;

describe('Page deletion Undo', () => {
  let tmpDir;
  let db;
  let logInfo;
  let service;
  let pages;
  let shelf;
  let ids;

  function insertProject(title) {
    return Number(db.prepare(`
      INSERT INTO projects (title, slug, description, notes, status, project_type, patreon_url)
      VALUES (?, ?, '', '', 'tbd', 'images', NULL)
    `).run(title, title.toLowerCase()).lastInsertRowid);
  }

  function insertAsset(projectId, name) {
    return Number(db.prepare('INSERT INTO assets (project_id, relative_path, filename) VALUES (?, ?, ?)')
      .run(projectId, `${name}.png`, `${name}.png`).lastInsertRowid);
  }

  function seed() {
    const bookId = shelf.createBook({ title: 'Book' }).id;
    const chapterId = shelf.createChapter({ bookId, title: 'Chapter' }).id;
    const otherChapterId = shelf.createChapter({ bookId, title: 'Other' }).id;
    const projectId = insertProject('Linked');
    const assetId = insertAsset(projectId, 'linked');
    const add = (input) => pages.createNote(input).id;

    const first = add({ chapterId, title: 'First', content: 'first' });
    const target = add({ chapterId, title: 'Target', content: '# raw\n\n  markdown  ', projectIds: [projectId], assetIds: [assetId] });
    const last = add({ chapterId, title: 'Last', content: 'last' });
    add({ chapterId: otherChapterId, title: 'Elsewhere', content: 'x' });
    pages.updateNote(target, { title: 'Target v2', content: 'second' });
    pages.updateNote(target, { title: 'Target v3', content: 'third', projectIds: [], assetIds: [] });
    pages.updateNote(target, { title: 'Target', content: '# raw\n\n  markdown  ', projectIds: [projectId], assetIds: [assetId] });
    const direct = [1, 2, 3].map((at) => add({ bookId, title: `Direct ${at}`, content: `d${at}` }));
    const empty = add({ chapterId: otherChapterId, title: 'Empty', content: '' });
    // Distinct timestamps prove that restore keeps rather than regenerates them.
    db.prepare("UPDATE notes SET created_at = '2001-02-03 04:05:06', updated_at = '2002-03-04 05:06:07' WHERE id = ?").run(target);
    return { bookId, chapterId, otherChapterId, projectId, assetId, first, target, last, direct: direct[1], directLast: direct[2], empty };
  }

  function selectPreview(pageIds, mode = 'selected') {
    db.prepare('INSERT OR REPLACE INTO book_page_preview_settings (book_id, mode, random_count) VALUES (?, ?, 3)').run(ids.bookId, mode);
    db.prepare('DELETE FROM book_page_preview_pages WHERE book_id = ?').run(ids.bookId);
    for (const id of pageIds) db.prepare('INSERT INTO book_page_preview_pages VALUES (?, ?)').run(ids.bookId, id);
  }

  const all = (sql, ...of) => db.prepare(sql).all(...of);
  const liveState = (noteId) => ({
    revisions: all('SELECT * FROM note_revisions WHERE note_id = ? ORDER BY id', noteId),
    projects: all('SELECT * FROM note_projects ORDER BY note_id, project_id'),
    assets: all('SELECT * FROM note_assets ORDER BY note_id, asset_id'),
    preview: all('SELECT * FROM book_page_preview_pages ORDER BY book_id, page_id'),
    contents: all('SELECT * FROM book_contents ORDER BY book_id, sort_order'),
    notes: all('SELECT * FROM notes ORDER BY id'),
    created: all('SELECT * FROM note_creation_operations ORDER BY note_id'),
  });
  const receipts = () => all('SELECT * FROM note_deletion_snapshots ORDER BY created_at, rowid');
  const snapshotRow = (deletionId) => db.prepare('SELECT * FROM note_deletion_snapshots WHERE id = ?').get(deletionId);
  const events = () => logInfo.mock.calls.map(([entry]) => entry.event);
  const sequence = (name) => db.prepare('SELECT seq FROM sqlite_sequence WHERE name = ?').pluck().get(name);
  /** Lets `ms` milliseconds pass for every deletion: Core tells the time itself. */
  const age = (ms) => db.prepare('UPDATE note_deletion_snapshots SET created_at = created_at - ?, expires_at = expires_at - ?').run(ms, ms);
  /** The receipt as it stands, as its token would be verified for. */
  const current = ({ deletionId, noteId }) => ({ deletionId, noteId, expiresAt: snapshotRow(deletionId).expires_at });

  const del = (noteId, ownerKey = OWNER) => service.deleteNoteWithUndo(noteId, { deletionId: createNoteDeletionId(), ownerKey });
  const restore = (receipt, ownerKey = OWNER) => service.restoreDeletedNote(receipt.deletionId, { ownerKey, verifiedReceipt: receipt });

  async function expectRefusal(receipt, code) {
    const before = [liveState(receipt.noteId), receipts()];
    const refused = await restore(receipt).then(() => null, (error) => error);
    expect(refused).toBeInstanceOf(NoteDeletionUndoError);
    expect(refused.code).toBe(code);
    expect([liveState(receipt.noteId), receipts()]).toEqual(before);
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-note-undo-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    // Core works on this very file, so that what SQLite itself keeps of it
    // (sqlite_sequence) is Core's doing too.
    db.pragma('journal_mode = WAL');
    readLive(db);
    logInfo = vi.fn();
    service = noteServiceOf(db, { applicationLogger: { info: logInfo } });
    pages = noteRecords(db);
    shelf = bookRecords(db);
    ids = seed();
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('deleteNoteWithUndo', () => {
    it('deletes a Chapter Page and captures every raw row in one durable snapshot', async () => {
      selectPreview([ids.first, ids.target]);
      const before = liveState(ids.target);
      const at = Date.now();
      const receipt = await del(ids.target);

      expect(receipt).toMatchObject({ noteId: ids.target, bookId: ids.bookId, chapterId: ids.chapterId, title: 'Target', status: 'available' });
      expect(receipt.expiresAt - receipt.createdAt).toBe(WINDOW_MS);
      expect(receipt.createdAt).toBeGreaterThanOrEqual(at);
      expect(pages.findById(ids.target)).toBeUndefined();
      expect(all('SELECT * FROM note_revisions WHERE note_id = ?', ids.target)).toEqual([]);

      const { snapshot_json: json, ...row } = snapshotRow(receipt.deletionId);
      expect(row).toEqual({
        id: receipt.deletionId, owner_key: OWNER, note_id: ids.target, book_id: ids.bookId, chapter_id: ids.chapterId,
        created_at: receipt.createdAt, expires_at: receipt.expiresAt, restored_at: null, snapshot_version: 1,
      });
      expect(json).not.toContain(OWNER);
      const snapshot = JSON.parse(json);
      // Exactly the text JSON.stringify writes, as every earlier release did.
      expect(JSON.stringify(snapshot)).toBe(json);
      expect(snapshot.graph.note).toEqual(before.notes.find((note) => note.id === ids.target));
      expect(snapshot.graph.revisions).toEqual(before.revisions);
      expect([snapshot.graph.projectIds, snapshot.graph.assetIds]).toEqual([[ids.projectId], [ids.assetId]]);
      expect(snapshot.before.pageSelected).toBe(true);
      expect(snapshot.before.pageOrder.map((page) => page.id)).toEqual([ids.first, ids.target, ids.last]);
      expect(snapshot.before.bookContents).toBeNull();
      expect(snapshot.after.pageOrder).toEqual([{ id: ids.first, sort_order: 0 }, { id: ids.last, sort_order: 1 }]);
      expect(snapshot.after.preview).toEqual({ mode: 'selected', selectedPageIds: [ids.first] });
      expect(snapshot.parent).toEqual({ bookCreatedAt: expect.any(String), chapterCreatedAt: expect.any(String) });
    });

    it('captures the typed membership and root order of a direct Book Page', async () => {
      const contents = liveState(ids.direct).contents;
      const receipt = await del(ids.direct);
      const snapshot = JSON.parse(snapshotRow(receipt.deletionId).snapshot_json);
      expect(receipt.chapterId).toBeNull();
      expect(snapshot.before.bookContents).toEqual(contents);
      expect(liveState(ids.direct).contents.map((row) => row.sort_order)).toEqual([0, 1, 2, 3]);
      expect(snapshot.after.bookContents.some((row) => row.item_id === ids.direct && row.item_type === 'page')).toBe(false);
    });

    it('logs deletion once, only after commit, without secrets', async () => {
      const receipt = await del(ids.target);
      expect(events()).toEqual(['note.deleted']);
      const logged = JSON.stringify(logInfo.mock.calls);
      for (const secret of [receipt.deletionId, OWNER, 'markdown']) expect(logged).not.toContain(secret);
    });

    it.each([
      ['the snapshot cannot be stored', 'BEFORE INSERT ON note_deletion_snapshots'],
      ['the deletion itself fails', 'BEFORE DELETE ON book_contents'],
    ])('changes nothing when %s', async (_label, on) => {
      selectPreview([ids.direct]);
      const before = liveState(ids.direct);
      db.exec(`CREATE TRIGGER fail ${on} BEGIN SELECT RAISE(ABORT, 'injected failure'); END`);
      const failed = await del(ids.direct).then(() => null, (error) => error);
      expect(failed).toMatchObject({ disposition: 'not_performed' });
      expect(failed.message).not.toContain('injected');
      expect(liveState(ids.direct)).toEqual(before);
      expect([receipts(), events()]).toEqual([[], []]);
    });

    it('rejects a reused deletion ID, and what it is not given rightly, without deleting', async () => {
      const receipt = await del(ids.target);
      const as = (context) => service.deleteNoteWithUndo(ids.first, context);
      await expect(as({ deletionId: receipt.deletionId, ownerKey: OWNER })).rejects.toMatchObject({ code: 'UNDO_DELETION_ID_CONFLICT' });
      await expect(as({ deletionId: 'short', ownerKey: OWNER })).rejects.toThrow(NoteValidationError);
      await expect(as({ deletionId: createNoteDeletionId(), ownerKey: 'user' })).rejects.toThrow(NoteValidationError);
      await expect(del(999999)).rejects.toThrow(NoteNotFoundError);
      expect(pages.findById(ids.first)).toBeDefined();
      expect(receipts()).toHaveLength(1);
    });

    it('keeps ordinary deleteNote snapshot-free', async () => {
      expect(await service.deleteNote(ids.target)).toMatchObject({ id: ids.target, title: 'Target' });
      expect(receipts()).toEqual([]);
      expect(events()).toEqual(['note.deleted']);
    });
  });

  describe('restoreDeletedNote', () => {
    it.each(['target', 'direct', 'empty'])('restores the Page %s exactly, with its IDs, history, links and order', async (name) => {
      selectPreview([ids.first, ids.target, ids.direct]);
      db.prepare('INSERT INTO note_creation_operations VALUES (?, ?)').run(ids[name], 'c'.repeat(32));
      const before = liveState(ids[name]);
      const receipt = await del(ids[name]);
      logInfo.mockClear();
      const restored = await restore(receipt);
      expect(restored).toEqual({
        deletionId: receipt.deletionId, noteId: ids[name], bookId: ids.bookId, chapterId: receipt.chapterId, status: 'restored', restoredAt: expect.any(Number),
      });
      expect(liveState(ids[name])).toEqual(before);
      expect(events()).toEqual(['note.deletion_undone']);
      expect(snapshotRow(receipt.deletionId)).toMatchObject({ restored_at: restored.restoredAt, snapshot_json: null });
      await expectRefusal(receipt, 'UNDO_ALREADY_RESTORED');
    });

    it('restores a snapshot an earlier release wrote before Pages had a creation identity', async () => {
      const before = liveState(ids.target);
      const receipt = await del(ids.target);
      expect(snapshotRow(receipt.deletionId).snapshot_json).not.toContain('creationOperationId');
      await restore(receipt);
      expect(liveState(ids.target)).toEqual(before);
    });

    it('keeps malformed and dangling history as it is', async () => {
      const [revision] = liveState(ids.target).revisions;
      db.prepare("UPDATE note_revisions SET project_ids_json = 'not json', asset_ids_json = '[987654]' WHERE id = ?").run(revision.id);
      const before = liveState(ids.target);
      await restore(await del(ids.target));
      expect(liveState(ids.target)).toEqual(before);
    });

    it('ignores unrelated sibling edits and changes in other Chapters', async () => {
      const receipt = await del(ids.target);
      pages.updateNote(ids.first, { title: 'Renamed sibling', content: 'edited' });
      pages.createNote({ chapterId: ids.otherChapterId, title: 'New', content: '' });
      await restore(receipt);
      expect(pages.findById(ids.first).title).toBe('Renamed sibling');
      expect(pages.listNotesForChapter(ids.chapterId).map((page) => page.id)).toEqual([ids.first, ids.target, ids.last]);
    });

    it('allows undoing two deletions in reverse order, and refuses the out-of-order one', async () => {
      const before = liveState(ids.target);
      const first = await del(ids.target);
      const second = await del(ids.first);
      await expectRefusal(first, 'UNDO_ORDER_CHANGED');
      await restore(second);
      await restore(first);
      expect(liveState(ids.target)).toEqual(before);
    });

    it('creates no revision and keeps future IDs new', async () => {
      const highestNote = sequence('notes');
      const highestRevision = sequence('note_revisions');
      const revisions = liveState(ids.target).revisions.length;

      await restore(await del(ids.target));

      expect(liveState(ids.target).revisions).toHaveLength(revisions);
      expect(sequence('notes')).toBe(highestNote);
      expect(sequence('note_revisions')).toBe(highestRevision);
      const created = pages.createNote({ chapterId: ids.chapterId, title: 'After', content: 'a' });
      expect(created.id).toBe(highestNote + 1);
      await service.updateNote(created.id, { content: 'b' });
      expect(liveState(created.id).revisions[0].id).toBe(highestRevision + 1);
    });

    it('keeps the IDs of the last Page and revision from being given again', async () => {
      const highestNote = sequence('notes');
      const receipt = await del(ids.empty);
      expect(ids.empty).toBe(highestNote);
      expect(sequence('notes')).toBe(highestNote);
      const next = pages.createNote({ bookId: ids.bookId, title: 'Next' });
      expect(next.id).toBe(highestNote + 1);
      await restore(receipt);
      expect(pages.findById(ids.empty).title).toBe('Empty');
    });

    it('does not bring back a place among a project’s related notes', async () => {
      pages.orderRelated(ids.projectId, [ids.target]);
      await restore(await del(ids.target));
      expect(pages.relatedOrder(ids.projectId)).toEqual([]);
    });

    it('refuses once expired, and accepts just before it', async () => {
      const receipt = await del(ids.target);
      age(WINDOW_MS - 60_000);
      await restore(current(receipt));
      const again = await del(ids.target);
      age(WINDOW_MS);
      await expect(restore(current(again))).rejects.toMatchObject({ code: 'UNDO_EXPIRED', status: 410 });
      expect(pages.findById(ids.target)).toBeUndefined();
    });

    it('refuses a wrong owner, and an unverified or differently verified receipt, identically', async () => {
      const receipt = await del(ids.target);
      const attempts = [
        restore(receipt, OTHER_OWNER),
        restore(receipt, undefined),
        service.restoreDeletedNote(receipt.deletionId, { ownerKey: OWNER }),
        restore({ ...receipt, noteId: ids.first }),
        restore({ ...receipt, expiresAt: receipt.expiresAt + 1 }),
        restore({ ...receipt, deletionId: createNoteDeletionId() }),
        service.restoreDeletedNote("' OR 1=1", { ownerKey: OWNER, verifiedReceipt: receipt }),
      ];
      const messages = await Promise.all(attempts.map((attempt) => attempt.then(() => 'restored', (error) => `${error.code} ${error.status} ${error.message}`)));
      // The second attempt's undefined is this helper's own default owner.
      expect(new Set(messages.filter((_, at) => at !== 1))).toEqual(new Set(['UNDO_UNAVAILABLE 404 This Page deletion cannot be undone.']));
    });

    it('lets only one of two attempts restore', async () => {
      const receipt = await del(ids.target);
      const outcomes = await Promise.all([1, 2].map(() => restore(receipt).then(() => 'restored', (error) => error.code)));
      expect(outcomes.sort()).toEqual(['UNDO_ALREADY_RESTORED', 'restored']);
    });

    it.each([
      ['the Book has been replaced under its ID', "UPDATE books SET created_at = 'other' WHERE id = @bookId", 'UNDO_PARENT_MISSING'],
      ['the Chapter has been replaced under its ID', "UPDATE chapters SET created_at = 'other' WHERE id = @chapterId", 'UNDO_PARENT_CHANGED'],
      ['a linked Asset is gone', 'DELETE FROM assets WHERE id = @assetId', 'UNDO_ASSOCIATION_MISSING'],
      ['a linked Project is gone', 'DELETE FROM projects WHERE id = @projectId', 'UNDO_ASSOCIATION_MISSING'],
      ['the Pages around it moved', 'UPDATE notes SET sort_order = 1 - sort_order WHERE chapter_id = @chapterId', 'UNDO_ORDER_CHANGED'],
      ['the preview it was in changed', 'DELETE FROM book_page_preview_pages WHERE page_id = @first', 'UNDO_PREVIEW_CHANGED'],
      ['its ID is occupied', "INSERT INTO notes (id, book_id, title) VALUES (@target, @bookId, 'Impostor')", 'UNDO_ID_CONFLICT'],
    ])('refuses when %s', async (_label, sql, code) => {
      selectPreview([ids.first, ids.target]);
      const receipt = await del(ids.target);
      const named = Object.fromEntries([...sql.matchAll(/@(\w+)/g)].map(([, name]) => [name, ids[name]]));
      db.prepare(sql).run(named);
      await expectRefusal(receipt, code);
    });

    it('ignores preview edits when the Page was not selected, and root order for a Chapter Page', async () => {
      selectPreview([ids.first]);
      const receipt = await del(ids.target);
      selectPreview([ids.last], 'random');
      pages.createNote({ bookId: ids.bookId, title: 'New root Page' });
      await restore(receipt);
      expect(pages.findById(ids.target)).toBeDefined();
    });

    it.each(['note_revisions', 'note_projects', 'note_assets', 'book_page_preview_pages'])('rolls back fully on a failure writing %s, then succeeds', async (table) => {
      selectPreview([ids.target, ids.first]);
      const before = liveState(ids.target);
      const receipt = await del(ids.target);
      const deleted = [liveState(ids.target), receipts()];
      logInfo.mockClear();
      db.exec(`CREATE TRIGGER fail BEFORE INSERT ON ${table} BEGIN SELECT RAISE(ABORT, 'injected failure'); END`);
      await expect(restore(receipt)).rejects.toMatchObject({ disposition: 'not_performed' });
      expect([liveState(ids.target), receipts(), events()]).toEqual([...deleted, []]);
      db.exec('DROP TRIGGER fail');
      await restore(receipt);
      expect(liveState(ids.target)).toEqual(before);
    });
  });

  describe('status, action and listing', () => {
    it('reports safe status through every state and never exposes the payload or the owner', async () => {
      const receipt = await del(ids.target);
      const read = () => service.getNoteDeletionUndo(receipt.deletionId, { ownerKey: OWNER });
      const { title: _title, ...told } = receipt;
      expect(await read()).toEqual({ ...told, restoredAt: null });
      expect(await service.issueNoteDeletionUndoAction(receipt.deletionId, { ownerKey: OWNER })).toEqual({ ...told, restoredAt: null });
      age(WINDOW_MS);
      expect((await read()).status).toBe('expired');
      await expect(service.issueNoteDeletionUndoAction(receipt.deletionId, { ownerKey: OWNER })).rejects.toMatchObject({ code: 'UNDO_EXPIRED' });
      const other = await del(ids.first);
      await restore(other);
      const restored = await service.getNoteDeletionUndo(other.deletionId, { ownerKey: OWNER });
      expect(restored).toMatchObject({ status: 'restored', restoredAt: expect.any(Number) });
      await expect(service.issueNoteDeletionUndoAction(other.deletionId, { ownerKey: OWNER })).rejects.toMatchObject({ code: 'UNDO_ALREADY_RESTORED' });
      expect(JSON.stringify(restored)).not.toContain(OWNER);
    });

    it('tells nothing to a wrong, missing or malformed owner, or of an unknown deletion', async () => {
      const receipt = await del(ids.target);
      for (const [deletionId, ownerKey] of [
        [receipt.deletionId, OTHER_OWNER], [receipt.deletionId, undefined], [receipt.deletionId, 'user'], [createNoteDeletionId(), OWNER], ['', OWNER],
      ]) {
        for (const read of ['getNoteDeletionUndo', 'issueNoteDeletionUndoAction']) {
          await expect(service[read](deletionId, { ownerKey })).rejects.toMatchObject({ code: 'UNDO_UNAVAILABLE', status: 404 });
        }
      }
    });

    it('issues nothing for an unsupported snapshot version', async () => {
      const receipt = await del(ids.target);
      db.prepare('UPDATE note_deletion_snapshots SET snapshot_version = 2').run();
      await expect(service.issueNoteDeletionUndoAction(receipt.deletionId, { ownerKey: OWNER })).rejects.toMatchObject({ code: 'UNDO_UNAVAILABLE' });
      await expectRefusal(receipt, 'UNDO_UNAVAILABLE');
    });

    it('lists the active deletions of one owner out of one parent, newest first', async () => {
      const first = await del(ids.first);
      const second = await del(ids.last);
      await del(ids.direct);
      await del(ids.target, OTHER_OWNER);
      const listed = await service.listNoteDeletionUndos({ ownerKey: OWNER, chapterId: ids.chapterId });
      expect(listed).toEqual({
        deletions: [second, first],
        hasMore: false,
      });
      expect((await service.listNoteDeletionUndos({ ownerKey: OWNER, bookId: ids.bookId })).deletions.map(({ title }) => title)).toEqual(['Direct 2']);
    });
  });

  describe('expiry cleanup', () => {
    it('is a change’s, never a read’s: payloads go after expiry, receipts a day later', async () => {
      const receipt = await del(ids.target);
      age(WINDOW_MS);
      const stored = receipts();
      expect((await service.getNoteDeletionUndo(receipt.deletionId, { ownerKey: OWNER })).status).toBe('expired');
      expect((await service.listNoteDeletionUndos({ ownerKey: OWNER, chapterId: ids.chapterId })).deletions).toEqual([]);
      await service.issueNoteDeletionUndoAction(receipt.deletionId, { ownerKey: OWNER }).catch(() => {});
      expect(receipts()).toEqual(stored);

      await service.updateNote(ids.first, { content: 'any change of a Page' });
      expect(snapshotRow(receipt.deletionId)).toMatchObject({ snapshot_json: null, restored_at: null });
      expect((await service.getNoteDeletionUndo(receipt.deletionId, { ownerKey: OWNER })).status).toBe('expired');
      age(DAY_MS);
      await service.updateNote(ids.first, { content: 'and another' });
      expect(receipts()).toEqual([]);
    });

    it('never fails the change it goes with', async () => {
      await del(ids.target);
      age(WINDOW_MS);
      db.exec("CREATE TRIGGER fail BEFORE UPDATE ON note_deletion_snapshots BEGIN SELECT RAISE(ABORT, 'injected failure'); END");
      expect((await service.updateNote(ids.first, { title: 'Saved' })).title).toBe('Saved');
      expect(pages.findById(ids.first).title).toBe('Saved');
    });
  });

  describe('schema', () => {
    it('matches the columns captured by snapshot version 1', () => {
      // A failure here means a new persisted column needs capture, restoration
      // and a snapshot version bump, not just an update to this list.
      const columns = (table) => db.pragma(`table_info(${table})`).map((column) => column.name);
      expect(columns('notes')).toEqual([
        'id', 'book_id', 'chapter_id', 'title', 'content', 'sort_order', 'created_at', 'updated_at',
      ]);
      expect(columns('note_revisions')).toEqual([
        'id', 'note_id', 'title', 'content', 'project_ids_json', 'asset_ids_json', 'source_updated_at', 'created_at',
      ]);
      expect(columns('note_projects')).toEqual(['note_id', 'project_id']);
      expect(columns('note_assets')).toEqual(['note_id', 'asset_id']);
      expect(columns('book_page_preview_pages')).toEqual(['book_id', 'page_id']);
      expect(columns('book_contents')).toEqual(['book_id', 'item_type', 'item_id', 'sort_order']);
    });

    it('enforces receipt-state constraints and declares no foreign keys', () => {
      expect(db.pragma('foreign_key_list(note_deletion_snapshots)')).toEqual([]);
      const indexes = db.pragma('index_list(note_deletion_snapshots)').map((index) => index.name);
      expect(indexes).toEqual(expect.arrayContaining([
        'note_deletion_snapshots_expires_at_idx',
        'note_deletion_snapshots_owner_note_created_idx',
      ]));

      const insert = (overrides = {}) => {
        const row = {
          id: 'c'.repeat(64),
          owner_key: 'd'.repeat(64),
          note_id: 1,
          book_id: 1,
          chapter_id: null,
          created_at: 10,
          expires_at: 20,
          restored_at: null,
          snapshot_version: 1,
          snapshot_json: '{}',
          ...overrides,
        };
        db.prepare(`
          INSERT INTO note_deletion_snapshots (
            id, owner_key, note_id, book_id, chapter_id, created_at, expires_at,
            restored_at, snapshot_version, snapshot_json
          ) VALUES (
            @id, @owner_key, @note_id, @book_id, @chapter_id, @created_at, @expires_at,
            @restored_at, @snapshot_version, @snapshot_json
          )
        `).run(row);
      };

      for (const invalid of [
        { id: 'short' },
        { id: 'Z'.repeat(64) },
        { owner_key: 'user-1' },
        { note_id: 0 },
        { expires_at: 10 },
        { restored_at: 15 },
        { snapshot_version: 0 },
        { snapshot_json: 'not json' },
      ]) {
        expect(() => insert(invalid)).toThrow(/CHECK constraint/);
      }
      expect(() => insert()).not.toThrow();
      expect(() => insert({ id: 'e'.repeat(64), restored_at: 15, snapshot_json: null })).not.toThrow();
    });
  });
});

describe('note_deletion_snapshots migration and backups', () => {
  const MIGRATION = '046_add_note_deletion_snapshots.sql';
  let root;
  let legacyMigrationsDir;

  function hasTable(db) {
    return Boolean(db.prepare(
      "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'note_deletion_snapshots'"
    ).get());
  }

  function seedLegacyPage(db) {
    const bookId = Number(db.prepare("INSERT INTO books (title, sort_order) VALUES ('Old', 0)").run().lastInsertRowid);
    const noteId = Number(db.prepare(`
      INSERT INTO notes (book_id, title, content, sort_order) VALUES (?, 'Old page', 'kept', 0)
    `).run(bookId).lastInsertRowid);
    db.prepare("INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES (?, 'page', ?, 0)")
      .run(bookId, noteId);
    return { bookId, noteId };
  }

  beforeEach(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-note-undo-migrate-'));
    legacyMigrationsDir = path.join(root, 'legacy-migrations');
    fs.mkdirSync(legacyMigrationsDir);
    for (const name of fs.readdirSync(MIGRATIONS_DIR)) {
      if (name.endsWith('.sql') && name < MIGRATION) {
        fs.copyFileSync(path.join(MIGRATIONS_DIR, name), path.join(legacyMigrationsDir, name));
      }
    }
  });

  afterEach(() => {
    fs.rmSync(root, { recursive: true, force: true });
  });

  it('applies once to a populated database and preserves existing data', () => {
    let db = openMigratedDatabase(path.join(root, 'legacy.db'), legacyMigrationsDir);
    try {
      expect(hasTable(db)).toBe(false);
      const { noteId } = seedLegacyPage(db);
      const note = db.prepare('SELECT * FROM notes WHERE id = ?').get(noteId);

      db = migrateDatabase(db);
      expect(hasTable(db)).toBe(true);
      expect(db.prepare('SELECT filename FROM schema_migrations WHERE filename = ?').all(MIGRATION)).toHaveLength(1);
      expect(db.prepare('SELECT * FROM notes WHERE id = ?').get(noteId)).toEqual(note);
      expect(db.pragma('foreign_key_check')).toEqual([]);
      expect(db.pragma('foreign_keys', { simple: true })).toBe(1);

      expect(() => { db = migrateDatabase(db); }).not.toThrow();
      expect(db.prepare('SELECT COUNT(*) AS c FROM note_deletion_snapshots').get().c).toBe(0);
    } finally {
      closeDatabase(db);
    }
  });

  describe('managed backup restore', () => {
    let db;
    let databasePath;
    let backupService;

    function start(migrationsDir) {
      databasePath = path.join(root, 'creatorcrate.db');
      db = openMigratedDatabase(databasePath, migrationsDir);
      backupService = createNativeRestoreDouble({ appDataRoot: root, databasePath, migrationsDir: MIGRATIONS_DIR });
    }

    afterEach(() => {
      try {
        closeDatabase(db);
      } catch {
        // already closed by a failed restore
      }
    });

    it('invalidates opportunities captured in the backup', async () => {
      start(MIGRATIONS_DIR);
      const { noteId } = seedLegacyPage(db);
      const service = noteServiceOf(db);
      const ownerKey = OWNER;
      const receipt = await service.deleteNoteWithUndo(noteId, { deletionId: createNoteDeletionId(), ownerKey });
      const backup = await backupService.createBackup(db);

      db = await backupService.restoreInto(backup.filename, db);

      expect(db.prepare('SELECT COUNT(*) AS c FROM note_deletion_snapshots').get().c).toBe(0);
      const restored = noteServiceOf(db);
      await expect(restored.restoreDeletedNote(receipt.deletionId, { ownerKey, verifiedReceipt: receipt }))
        .rejects.toThrow(expect.objectContaining({ code: 'UNDO_UNAVAILABLE' }));
      expect(db.prepare('SELECT 1 FROM notes WHERE id = ?').get(noteId)).toBeUndefined();
    });

    it('restores a backup from before the migration', async () => {
      start(legacyMigrationsDir);
      const { noteId } = seedLegacyPage(db);
      expect(hasTable(db)).toBe(false);
      const backup = await backupService.createBackup(db);
      // The installation is upgraded and used before the earlier Backup returns.
      db = migrateDatabase(db);
      db.prepare("UPDATE notes SET title = 'Later title' WHERE id = ?").run(noteId);

      db = await backupService.restoreInto(backup.filename, db);

      expect(hasTable(db)).toBe(true);
      expect(db.prepare('SELECT COUNT(*) AS c FROM note_deletion_snapshots').get().c).toBe(0);
      expect(db.prepare('SELECT title FROM notes WHERE id = ?').get(noteId).title).toBe('Old page');
    });
  });
});
