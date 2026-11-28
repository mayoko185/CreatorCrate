// ID-04 — matching concurrent Notes deliveries of one operation from
// independent SQLite connections (worker threads, deterministic barriers):
// the production adapters create the Page graph exactly once, and a different
// payload racing the original can never take the operation over.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { Worker } from 'node:worker_threads';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createCreationOperationRepository } from '../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator } from '../src/services/creation-operation-orchestrator.js';
import {
  createNoteCreationAdapters, NOTE_PAGE_CREATE_OPERATION, PROJECT_NOTE_CREATE_OPERATION,
} from '../src/services/note-creation-operations.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const WORKER = new URL('./helpers/note-creation-worker.js', import.meta.url);
const PEPPER = '5'.repeat(64);
const T0 = 1_800_000_000_000;
const AUTH = { enabled: true, authenticated: true, username: 'admin' };
const EVIDENCE_DIR = process.env.CREATION_ID04_EVIDENCE_DIR || null;

describe('production Notes creation under real contention (ID-04)', () => {
  let tmpDir;
  let dbPath;
  let db;
  let orchestrator;
  let ownerKey;
  let bookId;
  let chapterId;
  let projectId;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-id04-conc-'));
    dbPath = path.join(tmpDir, 'creatorcrate.db');
    db = openDatabase(dbPath);
    runMigrations(db, MIGRATIONS_DIR);
    bookId = Number(db.prepare("INSERT INTO books (title, sort_order) VALUES ('Book', 0)").run().lastInsertRowid);
    chapterId = Number(db.prepare('INSERT INTO chapters (book_id, title, sort_order) VALUES (?, ?, 0)').run(bookId, 'Chapter').lastInsertRowid);
    db.prepare("INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES (?, 'chapter', ?, 0)").run(bookId, chapterId);
    projectId = Number(db.prepare(`INSERT INTO projects (title, slug, description, notes, status, patreon_url, project_type)
      VALUES ('Host', 'host', '', '', 'tbd', NULL, 'images')`).run().lastInsertRowid);
    const repository = createCreationOperationRepository(db);
    const service = createCreationOperationService({ installationSecret: PEPPER, repository, now: () => T0 });
    orchestrator = createCreationOperationOrchestrator({ db, repository, service, adapters: createNoteCreationAdapters() });
    ownerKey = orchestrator.resolveOwnerKey({ auth: AUTH });
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function runWorkers(specs) {
    const barrier = new SharedArrayBuffer(8);
    return Promise.all(specs.map((spec) => new Promise((resolve, reject) => {
      const worker = new Worker(WORKER, {
        workerData: { dbPath, pepper: PEPPER, now: T0, ownerKey, barrier, parties: specs.length, ...spec },
      });
      worker.on('message', (message) => message.done && resolve(message.done));
      worker.on('error', reject);
      worker.on('exit', (code) => { if (code !== 0) reject(new Error(`worker exited ${code}`)); });
    })));
  }

  const snapshot = () => ({
    notes: db.prepare('SELECT id, book_id, chapter_id, title, content, sort_order FROM notes ORDER BY id').all(),
    bookContents: db.prepare('SELECT item_type, item_id, sort_order FROM book_contents ORDER BY sort_order').all(),
    noteProjects: db.prepare('SELECT note_id, project_id FROM note_projects').all(),
    identities: db.prepare('SELECT note_id, operation_id FROM note_creation_operations').all(),
  });

  it.each([
    ['Book-root Page, all admitted before any executes', NOTE_PAGE_CREATE_OPERATION, 'book', 'admit-barrier-complete'],
    ['Chapter Page, simultaneous whole deliveries', NOTE_PAGE_CREATE_OPERATION, 'chapter', 'deliver-barrier'],
    ['Project Note, all admitted before any executes', PROJECT_NOTE_CREATE_OPERATION, 'project', 'admit-barrier-complete'],
  ])('%s: exactly one graph', async (label, operationType, target, mode) => {
    const scope = target === 'book' ? `book:${bookId}` : target === 'chapter' ? `chapter:${chapterId}` : `project:${projectId}`;
    const input = target === 'book'
      ? { bookId: String(bookId), title: 'Raced', content: 'one\r\ntwo', projectIds: [String(projectId)] }
      : target === 'chapter'
        ? { chapterId: String(chapterId), title: 'Raced', content: 'one\r\ntwo' }
        : { title: 'Raced', content: 'one\r\ntwo', targetContainer: `book:${bookId}` };
    const issued = orchestrator.issue({ ownerKey, operationType, scope, context: { auth: AUTH } });
    const parties = 6;
    const results = await runWorkers(Array.from({ length: parties }, () => ({ mode, operationType, scope, ticket: issued.ticket, input })));
    expect(results.every((r) => !r.error), JSON.stringify(results)).toBe(true);
    const completed = results.map((r) => r.completed);
    expect(completed.every((c) => c.disposition === 'committed')).toBe(true);
    expect(completed.filter((c) => c.replayed === false)).toHaveLength(1);
    const ids = new Set(completed.map((c) => c.resultId));
    expect(ids.size).toBe(1);
    if (mode === 'admit-barrier-complete') {
      expect(results.filter((r) => r.admitted.newlyBound === true)).toHaveLength(1);
    }
    const graph = snapshot();
    expect(graph.notes).toHaveLength(1);
    expect(graph.identities).toEqual([{ note_id: [...ids][0], operation_id: issued.operationId }]);
    if (target === 'book') {
      expect(graph.bookContents.filter((row) => row.item_type === 'page')).toEqual([{ item_type: 'page', item_id: [...ids][0], sort_order: 1 }]);
      expect(graph.noteProjects).toEqual([{ note_id: [...ids][0], project_id: projectId }]);
    }
    if (target === 'project') expect(graph.noteProjects).toEqual([{ note_id: [...ids][0], project_id: projectId }]);
    expect(graph.notes[0].content).toBe('one\r\ntwo');
    expect(db.prepare('SELECT state FROM creation_operations WHERE operation_id = ?').get(issued.operationId).state).toBe('committed');
    if (EVIDENCE_DIR) {
      fs.mkdirSync(EVIDENCE_DIR, { recursive: true });
      fs.writeFileSync(path.join(EVIDENCE_DIR, `contention-${target}-${mode}.json`), `${JSON.stringify({ label, results, graph }, null, 2)}\n`);
    }
  });

  it('different payloads racing on one operation: one binds, the others are refused, one graph', async () => {
    const scope = `book:${bookId}`;
    const issued = orchestrator.issue({ ownerKey, operationType: NOTE_PAGE_CREATE_OPERATION, scope, context: { auth: AUTH } });
    const results = await runWorkers(Array.from({ length: 5 }, (_, i) => ({
      mode: 'deliver-barrier', operationType: NOTE_PAGE_CREATE_OPERATION, scope, ticket: issued.ticket,
      input: { bookId: String(bookId), title: `Variant ${i}` },
    })));
    const completed = results.map((r) => r.completed);
    expect(completed.filter((c) => c.disposition === 'committed')).toHaveLength(1);
    expect(completed.filter((c) => c.disposition === 'payload-mismatch')).toHaveLength(4);
    expect(snapshot().notes).toHaveLength(1);
  });
});
