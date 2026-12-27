// Matching Page deliveries of one operation asked for at once: Core's one write
// owner creates the Page and everything of it exactly once, and a different
// payload asked for beside the original can never take the operation over.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { readCreationGeneration } from '../src/data/creation-operation-repository.js';
import { createCatalogueChanges } from '../src/native/catalogue-changes.js';
import { encodeFingerprintFields } from '../src/services/creation-operation-service.js';
import { createNoteCreationAdapters } from '../src/services/note-creation-operations.js';
import { channelOver } from './helpers/catalogue-core.js';
import { createCatalogueChangeCore } from './helpers/catalogue-changes-core.js';
import { openTestDatabase } from './helpers/database.js';

const OWNER = '7'.repeat(64);
const DAY = 24 * 60 * 60 * 1000;
const reads = { notes: { created: () => {} }, books: { chapter: () => {} }, projects: { find: () => {} } };
const ADAPTERS = new Map(createNoteCreationAdapters({ reads }).map((adapter) => [adapter.operationType, adapter]));

describe('Page creations asked for at once', () => {
  let tmpDir;
  let db;
  let changes;
  let ids;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-note-contention-'));
    db = openTestDatabase(path.join(tmpDir, 'creatorcrate.db'));
    const one = (sql, ...of) => Number(db.prepare(sql).run(...of).lastInsertRowid);
    const book = one("INSERT INTO books (title, sort_order) VALUES ('Book', 0)");
    const chapter = one("INSERT INTO chapters (book_id, title, sort_order) VALUES (?, 'Chapter', 0)", book);
    one("INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES (?, 'chapter', ?, 0)", book, chapter);
    const project = one(`INSERT INTO projects (title, slug, description, notes, status, project_type)
      VALUES ('Host', 'host', '', '', 'tbd', 'images')`);
    ids = { book, chapter, project };
    const channel = channelOver(createCatalogueChangeCore(() => db));
    changes = createCatalogueChanges({ channel: () => channel });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function issue(operationType, scope) {
    const operationId = crypto.randomBytes(16).toString('hex');
    const at = Date.now();
    db.prepare(`INSERT INTO creation_operations (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
      VALUES (?, ?, ?, ?, ?, 'issued', ?, ?, ?)`).run(operationId, readCreationGeneration(db), OWNER, operationType, scope, at, at + DAY, at);
    return { operationId, generation: readCreationGeneration(db), ownerKey: OWNER, operationType, targetScope: scope, admissionDeadline: at + DAY, capability: 'deliver' };
  }

  function deliver(claims, input) {
    const { intent, fingerprintFields } = ADAPTERS.get(claims.operationType).canonicalize(input, { scope: claims.targetScope });
    const canonical = encodeFingerprintFields(fingerprintFields);
    // Only that equal payloads have equal digests matters here.
    const digest = crypto.createHash('sha256').update(canonical).digest('hex');
    return changes.create({ claims, fingerprint: { version: 1, digest }, intent, canonical }, { ticket: 'unused' });
  }

  const count = (table) => db.prepare(`SELECT COUNT(*) FROM ${table}`).pluck().get();
  const row = ({ operationId }) => db.prepare('SELECT * FROM creation_operations WHERE operation_id = ?').get(operationId);

  it.each([
    ['notes.page.create', () => `book:${ids.book}`, () => ({ bookId: String(ids.book), projectIds: [String(ids.project)] })],
    ['notes.project-note.create', () => `project:${ids.project}`, () => ({ targetContainer: `chapter:${ids.chapter}` })],
  ])('%s: equal deliveries create one Page', async (type, scope, input) => {
    const claims = issue(type, scope());
    const body = { title: 'Raced', content: '# Once\r\n', ...input() };
    const outcomes = await Promise.all(Array.from({ length: 4 }, () => deliver(claims, body)));
    expect(outcomes.map(({ disposition }) => disposition)).toEqual(Array(4).fill('committed'));
    expect(outcomes.filter(({ replayed }) => !replayed)).toHaveLength(1);
    expect(new Set(outcomes.map(({ result }) => result.entity.id)).size).toBe(1);
    expect(['notes', 'note_projects', 'note_creation_operations'].map(count)).toEqual([1, 1, 1]);
    expect(row(claims).state).toBe('committed');
  });

  it('a different payload racing the original never takes its operation over', async () => {
    const claims = issue('notes.page.create', `chapter:${ids.chapter}`);
    const bodies = ['Original', 'Impostor'].map((title) => ({ chapterId: String(ids.chapter), title }));
    const outcomes = await Promise.all(bodies.map((body) => deliver(claims, body)));
    expect(outcomes.map(({ disposition }) => disposition).sort()).toEqual(['committed', 'payload-mismatch']);
    const winner = bodies[outcomes.findIndex(({ disposition }) => disposition === 'committed')];
    expect(db.prepare('SELECT title FROM notes').pluck().all()).toEqual([winner.title]);
    expect(count('note_creation_operations')).toBe(1);
  });
});
