/**
 * What an import stores and reports, and that covers of its own make no
 * difference to that: CreatorCrate Core writes every archive as a whole, asked
 * once.
 */
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { closeDatabase } from '../src/db.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { createBookImportOrchestrationService } from '../src/services/book-import-orchestration-service.js';
import { makeAnimatedWebp } from './helpers/animated-webp.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { managedCoversOf } from './helpers/managed-cover-double.js';
import { openTestDatabase } from './helpers/database.js';

const THEN = '2020-01-02 03:04:05';
const LATER = '2021-01-02 03:04:05';
const LONG = `${'🦄'.repeat(99)}ab`;

const project = (slug) => ({ slug, title: `Title of ${slug}`, projectType: 'images' });
const asset = (slug, relativePath) => ({
  project: project(slug), relativePath, filename: path.posix.basename(relativePath), extension: 'png', mimeType: 'image/png',
});
const associations = (projects = [], assets = [], unresolvedProjectCount = 0, unresolvedAssetCount = 0) => ({
  projects, assets, unresolvedProjectCount, unresolvedAssetCount,
});
const revision = (key, connected = associations()) => ({
  key, title: ` ${key} `, rawMarkdown: `body of ${key}`, sourceUpdatedAt: THEN, createdAt: LATER, associations: connected,
});
const page = (key, chapterKey, { connected = associations(), revisions = [], content = `# ${key}\n"quoted" \u0000 🦄` } = {}) => ({
  key, chapterKey, title: ` ${key} `, rawMarkdown: content, createdAt: THEN, updatedAt: LATER, associations: connected, revisions,
});
const empty = (key, title, cover = { kind: 'none' }) => ({
  key, title, createdAt: THEN, updatedAt: LATER, rootContents: [], chapters: [], pages: [],
  previewSettings: { mode: 'random', randomCount: 5, selectedPageKeys: [] }, cover,
});

function books(cover) {
  return [
    {
      ...empty('whole', 'Atlas', cover),
      chapters: [
        { key: 'north', title: 'North', createdAt: THEN, updatedAt: LATER, pageKeys: [] },
        { key: 'south', title: 'South', createdAt: THEN, updatedAt: THEN, pageKeys: ['two', 'one'] },
      ],
      pages: [
        page('one', 'south', {
          connected: associations([project('known'), project('gone')], [asset('known', 'a.png'), asset('gone', 'a.png'), asset('known', 'none.png')], 2, 1),
          revisions: [
            revision('newest', associations([project('gone'), project('known')], [asset('known', 'a.png')], 1)),
            revision('oldest', associations([], [asset('known', 'none.png')], 0, 4)),
          ],
        }),
        page('direct', null),
        page('two', 'south', { content: '' }),
      ],
      rootContents: [{ type: 'page', key: 'direct' }, { type: 'chapter', key: 'south' }, { type: 'chapter', key: 'north' }],
      previewSettings: { mode: 'selected', randomCount: 3, selectedPageKeys: ['two', 'direct'] },
    },
    empty('taken', ' Taken '),
    empty('again', 'Taken'),
    empty('long', LONG),
    empty('longer', LONG),
  ];
}
const plan = (cover) => ({ format: 'creatorcrate-books', version: 1, books: books(cover) });

const TABLES = {
  books: 'id, title, sort_order, created_at, updated_at',
  chapters: 'id, book_id, title, sort_order, created_at, updated_at',
  notes: 'id, book_id, chapter_id, title, content, sort_order, created_at, updated_at',
  book_contents: 'book_id, item_type, item_id, sort_order',
  note_revisions: 'id, note_id, title, content, project_ids_json, asset_ids_json, source_updated_at, created_at',
  note_projects: 'note_id, project_id',
  note_assets: 'note_id, asset_id',
  book_page_preview_settings: 'book_id, mode, random_count',
  book_page_preview_pages: 'book_id, page_id',
  book_primary_images: 'book_id, asset_id, managed_asset_id',
};

describe('import of an archive', () => {
  let root;
  let databases;
  let logs;

  beforeEach(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-book-import-database-'));
    databases = [];
    logs = [];
  });

  afterEach(() => {
    vi.restoreAllMocks();
    for (const db of databases) if (db.open) closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  });

  function destination() {
    const db = openTestDatabase(path.join(root, `${databases.length}.db`));
    databases.push(db);
    db.exec(`INSERT INTO books (title, sort_order, created_at, updated_at) VALUES ('Taken', 3, '${THEN}', '${THEN}'), ('Taken-1', 4, '${THEN}', '${THEN}');
      INSERT INTO projects (id, title, slug, status, project_type) VALUES (7, 'Known here', 'known', 'tbd', 'images');
      INSERT INTO assets (id, project_id, relative_path, filename, extension, mime_type, size_bytes, modified_at, is_present)
        VALUES (70, 7, 'a.png', 'a.png', 'png', 'image/png', 1, '2026-01-01', 1),
               (71, 7, 'd.kra', 'd.kra', 'kra', 'application/x-krita', 1, '2026-01-01', 1);`);
    const managedCovers = managedCoversOf(() => db, path.join(root, `managed-${databases.length}`));
    const changes = catalogueChangesOf(db);
    const importBooks = vi.fn(changes.importBooks);
    const service = createBookImportOrchestrationService({
      reads: catalogueReadsOf(db).books,
      managedCovers,
      applicationLogger: { record: async (entry) => { logs.push(entry); return true; } },
      changes: { ...changes, importBooks },
    });
    const stored = () => Object.fromEntries(Object.entries(TABLES).map(([table, columns]) => [
      table, db.prepare(`SELECT ${columns} FROM ${table} ORDER BY 1, 2`).all(),
    ]));
    return { db, service, stored, importBooks, asked: managedCovers.core.asked };
  }

  it.each([
    ['no cover', { kind: 'none' }],
    ['a cover that is a recorded image', { kind: 'project_asset', source: asset('known', 'a.png'), media: {} }],
  ])('stores and reports the same with %s, whether or not another Book brings one', async (_, cover) => {
    const byCore = destination();
    const beside = destination();
    const told = await byCore.service.importValidatedPlan(plan(cover));
    expect(byCore.importBooks).toHaveBeenCalledOnce();
    expect(byCore.asked).toEqual([]);

    // A Book more, whose cover is the archive's own.
    const bytes = await makeAnimatedWebp(2);
    const own = empty('last', 'Last', { kind: 'managed', media: { path: 'covers/x/cover.webp', mimeType: 'image/webp', sizeBytes: bytes.length, bytes } });
    const reference = await beside.service.importValidatedPlan({ ...plan(cover), books: [...books(cover), own] });
    expect(beside.importBooks).not.toHaveBeenCalled();
    expect(beside.asked).toEqual(['stage', 'import_books']);

    const last = reference.destinationBookIds.at(-1);
    for (const table of ['book_page_preview_settings', 'book_primary_images', 'books']) {
      beside.db.prepare(`DELETE FROM ${table} WHERE ${table === 'books' ? 'id' : 'book_id'} = ?`).run(last);
    }
    const [written, expected] = [byCore.stored(), beside.stored()];
    for (const table of Object.keys(TABLES)) {
      expect(JSON.stringify(written[table]), table).toBe(JSON.stringify(expected[table]));
    }
    expect({ ...told, importedBookCount: 6 }).toEqual({
      ...reference,
      destinationBookIds: reference.destinationBookIds.slice(0, -1),
      books: reference.books.slice(0, -1),
    });
    expect(told.books.map((book) => [book.destinationTitle, book.renamed])).toEqual([
      ['Atlas', false], ['Taken-2', true], ['Taken-3', true], [LONG, false], [`${'🦄'.repeat(99)}-1`, true],
    ]);
    expect(told.associations).toMatchObject({
      resolvedProjectAssociationCount: 2, resolvedAssetAssociationCount: 2,
      historicalUnresolvedProjectCount: 3, historicalUnresolvedAssetCount: 5,
    });
    expect(told.associations.unresolvedAssetLocators.map(({ pageKey, revisionKey, locator }) => [pageKey, revisionKey, locator.relativePath]))
      .toEqual([['one', null, 'a.png'], ['one', null, 'none.png'], ['one', 'oldest', 'none.png']]);
    expect(told.associations.unresolvedProjectLocators[1]).toEqual({
      sourceBookKey: 'whole', pageKey: 'one', revisionKey: 'newest', locator: project('gone'),
    });
    expect(logs[0]).toMatchObject({ event: 'book.imported', context: { importedBookCount: 5, renamedBookCount: 3, unresolvedAssociationCount: 13 } });
  });

  it.each([
    ['a managed cover', (media) => ({ kind: 'managed', media })],
    ['a linked asset that is not here', (media) => ({ kind: 'project_asset', source: asset('known', 'none.png'), media })],
    ['a linked Krita document', (media) => ({ kind: 'project_asset', source: asset('known', 'd.kra'), media })],
  ])('is one request with every Book as soon as one has %s', async (_, coverOf) => {
    const bytes = await makeAnimatedWebp(2);
    const cover = coverOf({ path: 'covers/x/cover.webp', mimeType: 'image/webp', sizeBytes: bytes.length, bytes });
    const { db, service, importBooks, asked } = destination();
    const archive = { ...plan({ kind: 'none' }), books: [empty('first', 'First'), empty('second', 'Second', cover)] };
    const told = await service.importValidatedPlan(archive);
    expect(importBooks).not.toHaveBeenCalled();
    expect(asked).toEqual(['stage', 'import_books']);
    expect(told.books.map((book) => book.coverOutcome.kind)).toEqual(['none', 'managed']);
    expect(db.prepare('SELECT COUNT(*) FROM managed_assets').pluck().get()).toBe(1);
  });

  it('is refused as a whole when a linked asset changed before it was written', async () => {
    const { db, service, importBooks, asked } = destination();
    const write = importBooks.getMockImplementation();
    importBooks.mockImplementation((given) => {
      db.exec('UPDATE assets SET is_present = 0 WHERE id = 70');
      return write(given);
    });
    await expect(service.importValidatedPlan(plan({ kind: 'project_asset', source: asset('known', 'a.png'), media: {} })))
      .rejects.toMatchObject({ code: 'PROJECT_COVER_CHANGED', status: 500 });
    expect(asked).toEqual([]);
    expect(db.prepare('SELECT COUNT(*) FROM books').pluck().get()).toBe(2);
    expect(logs).toEqual([]);
  });

  it('leaves nothing after a failure, and is not asked for again', async () => {
    const { db, service, importBooks, asked } = destination();
    db.exec("CREATE TRIGGER refuse BEFORE INSERT ON book_page_preview_pages BEGIN SELECT RAISE(ABORT, 'no'); END");
    const failed = await service.importValidatedPlan(plan({ kind: 'none' })).catch((error) => error);
    expect(failed).toBeInstanceOf(CatalogueChangeError);
    expect(failed.disposition).toBe('not_performed');
    expect(importBooks).toHaveBeenCalledOnce();
    expect(asked).toEqual([]);
    expect(db.prepare('SELECT (SELECT COUNT(*) FROM books) + (SELECT COUNT(*) FROM notes)').pluck().get()).toBe(2);
    expect(logs).toEqual([]);
  });

  it('keeps text no UTF-8 has a form of readable, and says the title changed', async () => {
    const { db, service } = destination();
    const odd = { ...empty('odd', 'Odd \ud83e'), pages: [page('one', null, { content: 'a\ud83eb' })], rootContents: [{ type: 'page', key: 'one' }] };
    const told = await service.importValidatedPlan({ ...plan({ kind: 'none' }), books: [odd] });
    expect(told.books[0]).toMatchObject({ destinationTitle: 'Odd \ufffd', renamed: true });
    expect(db.prepare('SELECT title, content FROM notes').get())
      .toEqual({ title: ' one ', content: 'a\ufffdb' });
  });
});
