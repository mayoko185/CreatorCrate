import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createProjectRepository } from './helpers/project-records.js';
import { closeDatabase } from '../src/db.js';
import { applicationLogsOf, loggerOver } from './helpers/application-logs.js';
import {
  createBookImportOrchestrationService,
} from '../src/services/book-import-orchestration-service.js';
import { makeAnimatedWebp } from './helpers/animated-webp.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { managedCoversOf } from './helpers/managed-cover-double.js';
import { openTestDatabase } from './helpers/database.js';

const WHEN = '2026-09-18 12:00:00';

function projectLocator(slug = 'portable-project') {
  return { slug, title: 'Portable Project', projectType: 'images' };
}

function assetLocator(slug = 'portable-project', relativePath = 'art/page.png') {
  return {
    project: projectLocator(slug),
    relativePath,
    filename: path.posix.basename(relativePath),
    extension: path.posix.extname(relativePath).slice(1),
    mimeType: 'image/png',
  };
}

function associations({ projects = [], assets = [], unresolvedProjectCount = 0,
  unresolvedAssetCount = 0 } = {}) {
  return { projects, assets, unresolvedProjectCount, unresolvedAssetCount };
}

function media(bytes) {
  return {
    path: 'validated/cover.webp',
    mimeType: 'image/webp',
    sizeBytes: bytes.length,
    width: 2,
    height: 2,
    sha256: crypto.createHash('sha256').update(bytes).digest('hex'),
    bytes,
  };
}

function book(key, { title = `Imported ${key}`, cover = { kind: 'none' }, pageAssociations,
  revisionAssociations, duplicateCurrentLocators = false } = {}) {
  const current = pageAssociations ?? associations();
  if (duplicateCurrentLocators) {
    current.projects = [...current.projects, ...current.projects];
    current.assets = [...current.assets, ...current.assets];
  }
  const revision = revisionAssociations === undefined ? [] : [{
    key: `${key}-revision`,
    title: `${key} revision`,
    rawMarkdown: 'old body',
    sourceUpdatedAt: WHEN,
    createdAt: WHEN,
    associations: revisionAssociations,
  }];
  return {
    key,
    title,
    createdAt: WHEN,
    updatedAt: WHEN,
    rootContents: [{ type: 'page', key: `${key}-page` }],
    chapters: [],
    pages: [{
      key: `${key}-page`,
      chapterKey: null,
      title: `${key} Page`,
      rawMarkdown: 'body',
      createdAt: WHEN,
      updatedAt: WHEN,
      associations: current,
      revisions: revision,
    }],
    previewSettings: { mode: 'selected', randomCount: 5, selectedPageKeys: [`${key}-page`] },
    cover,
  };
}

const plan = (books) => ({ format: 'creatorcrate-books', version: 1, books });

describe('Book import orchestration', () => {
  let db;
  let tmpDir;
  let managedRoot;
  let managedCovers;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-book-import-orchestration-'));
    managedRoot = path.join(tmpDir, 'managed');
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    managedCovers = managedCoversOf(() => db, managedRoot);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    if (db?.open) closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function insertProjectAsset(slug = 'portable-project', relativePath = 'art/page.png') {
    const project = createProjectRepository(db).create({
      title: 'Portable Project', slug, description: '', notes: '', status: 'tbd',
      projectType: 'images', patreonUrl: null,
    });
    const asset = createAssetRepository(db).upsert(project.id, relativePath, {
      filename: path.posix.basename(relativePath), extension: 'png', mimeType: 'image/png',
      sizeBytes: 10, modifiedAt: '2026-09-18T12:00:00.000Z',
    });
    return { project, asset };
  }

  function realLogger() {
    return loggerOver(db);
  }

  function service(overrides = {}) {
    return createBookImportOrchestrationService({
      reads: catalogueReadsOf(db).books,
      changes: catalogueChangesOf(db),
      managedCovers,
      applicationLogger: realLogger(),
      ...overrides,
    });
  }

  it('resolves Page and revision locators with fresh IDs and reports mixed misses deterministically', async () => {
    const animated = await makeAnimatedWebp(2);
    const { project, asset } = insertProjectAsset();
    db.prepare("INSERT INTO books (title, sort_order) VALUES ('Imported one', 0)").run();
    const persistedLogger = realLogger();
    const logSpy = vi.fn((input) => {
      expect(db.inTransaction).toBe(false);
      expect(db.prepare('SELECT COUNT(*) FROM managed_assets').pluck().get()).toBe(2);
      return persistedLogger.record(input);
    });
    const logger = { record: logSpy };

    const resolvedProjects = [projectLocator()];
    const resolvedAssets = [assetLocator()];
    const missingProjects = [projectLocator('missing-project')];
    const missingAssets = [assetLocator('portable-project', 'art/missing.png')];
    const assetsWithMissingProjects = [assetLocator('missing-asset-project', 'art/orphan.png')];
    const result = await service({ applicationLogger: logger })
      .importValidatedPlan(plan([
        book('one', {
          title: 'Imported one',
          cover: { kind: 'none' },
          pageAssociations: associations({
            projects: [...resolvedProjects, ...missingProjects],
            assets: [...resolvedAssets, ...missingAssets, ...assetsWithMissingProjects],
            unresolvedProjectCount: 2,
            unresolvedAssetCount: 3,
          }),
          revisionAssociations: associations({
            projects: [...resolvedProjects, ...missingProjects],
            assets: [...resolvedAssets, ...missingAssets],
            unresolvedProjectCount: 5,
            unresolvedAssetCount: 7,
          }),
        }),
        book('managed', {
          cover: { kind: 'managed', media: media(animated) },
          pageAssociations: associations({ projects: resolvedProjects, assets: resolvedAssets }),
          duplicateCurrentLocators: true,
        }),
        book('relinked', {
          cover: { kind: 'project_asset', source: assetLocator(), media: media(animated) },
        }),
        book('fallback', {
          cover: {
            kind: 'project_asset', source: assetLocator('missing-cover'), media: media(animated),
          },
        }),
      ]));

    expect(result).toMatchObject({
      success: true,
      importedBookCount: 4,
      activity: { recorded: true },
      associations: {
        resolvedProjectAssociationCount: 3,
        resolvedAssetAssociationCount: 3,
        historicalUnresolvedProjectCount: 7,
        historicalUnresolvedAssetCount: 10,
      },
    });
    expect(result.books.map((entry) => [entry.sourceTitle, entry.destinationTitle, entry.renamed]))
      .toEqual([
        ['Imported one', 'Imported one-1', true],
        ['Imported managed', 'Imported managed', false],
        ['Imported relinked', 'Imported relinked', false],
        ['Imported fallback', 'Imported fallback', false],
      ]);
    expect(result.books.map((entry) => entry.coverOutcome)).toEqual([
      { kind: 'none' },
      { kind: 'managed', sourceKind: 'managed' },
      { kind: 'project_asset', relinked: true, locator: assetLocator() },
      expect.objectContaining({
        kind: 'managed', sourceKind: 'project_asset', relinked: false,
        locator: assetLocator('missing-cover'), unresolvedReason: 'project_not_found',
      }),
    ]);
    expect(result.associations.unresolvedProjectLocators).toEqual([
      expect.objectContaining({
        sourceBookKey: 'one', pageKey: 'one-page', revisionKey: null,
        locator: projectLocator('missing-project'),
      }),
      expect.objectContaining({
        sourceBookKey: 'one', pageKey: 'one-page', revisionKey: 'one-revision',
        locator: projectLocator('missing-project'),
      }),
    ]);
    expect(result.associations.unresolvedAssetLocators).toEqual([
      expect.objectContaining({
        sourceBookKey: 'one', pageKey: 'one-page', revisionKey: null,
        locator: assetLocator('portable-project', 'art/missing.png'),
      }),
      expect.objectContaining({
        sourceBookKey: 'one', pageKey: 'one-page', revisionKey: null,
        locator: assetLocator('missing-asset-project', 'art/orphan.png'),
      }),
      expect.objectContaining({
        sourceBookKey: 'one', pageKey: 'one-page', revisionKey: 'one-revision',
        locator: assetLocator('portable-project', 'art/missing.png'),
      }),
    ]);

    const pages = db.prepare('SELECT id, title FROM notes ORDER BY id').all();
    const pageByTitle = new Map(pages.map((row) => [row.title, row.id]));
    expect(db.prepare('SELECT note_id, project_id FROM note_projects ORDER BY note_id').all())
      .toEqual([
        { note_id: pageByTitle.get('one Page'), project_id: project.id },
        { note_id: pageByTitle.get('managed Page'), project_id: project.id },
      ]);
    expect(db.prepare('SELECT note_id, asset_id FROM note_assets ORDER BY note_id').all())
      .toEqual([
        { note_id: pageByTitle.get('one Page'), asset_id: asset.id },
        { note_id: pageByTitle.get('managed Page'), asset_id: asset.id },
      ]);
    const revision = db.prepare(`
      SELECT note_id, project_ids_json, asset_ids_json FROM note_revisions
    `).get();
    expect(revision).toEqual({
      note_id: pageByTitle.get('one Page'),
      project_ids_json: JSON.stringify([project.id]),
      asset_ids_json: JSON.stringify([asset.id]),
    });
    expect(new Set(result.destinationBookIds).size).toBe(4);
    // Cover by cover, and then every Book at once.
    expect(managedCovers.core.asked).toEqual(['stage', 'stage', 'import_books']);
    expect(logSpy).toHaveBeenCalledOnce();
    const activity = applicationLogsOf(db).findPage({ kind: 'activity' });
    expect(activity).toHaveLength(1);
    expect(activity[0]).toMatchObject({ event: 'book.imported', subsystem: 'notes' });
    expect(JSON.parse(activity[0].context_json)).toEqual({
      importedBookCount: 4,
      renamedBookCount: 1,
      unresolvedAssociationCount: 22,
      destinationBookIds: result.destinationBookIds,
    });
    const storedManaged = db.prepare('SELECT * FROM managed_assets ORDER BY id').all();
    expect(storedManaged).toHaveLength(2);
    for (const row of storedManaged) {
      expect(fs.readFileSync(path.join(managedRoot, row.storage_key))).toEqual(animated);
    }
  });

  it('keeps the connections of revisions ascending when the archive names them in another order', async () => {
    const animated = await makeAnimatedWebp(2);
    const [first, second] = ['alpha', 'beta'].map((slug) => insertProjectAsset(slug));
    expect(first.project.id).toBeLessThan(second.project.id);
    expect(first.asset.id).toBeLessThan(second.asset.id);
    const named = () => associations({
      projects: ['beta', 'gone-2', 'alpha', 'gone-1'].map((slug) => projectLocator(slug)),
      assets: [assetLocator('beta'), assetLocator('beta', 'art/none.png'), assetLocator('alpha'), assetLocator('gone-1')],
      unresolvedProjectCount: 1,
      unresolvedAssetCount: 2,
    });
    const result = await service().importValidatedPlan(plan([
      book('covered', {
        cover: { kind: 'managed', media: media(animated) }, pageAssociations: named(), revisionAssociations: named(),
      }),
      book('coverless', { pageAssociations: named(), revisionAssociations: named() }),
    ]));

    expect(db.prepare('SELECT project_ids_json, asset_ids_json FROM note_revisions ORDER BY id').all()).toEqual(Array(2).fill({
      project_ids_json: JSON.stringify([first.project.id, second.project.id]),
      asset_ids_json: JSON.stringify([first.asset.id, second.asset.id]),
    }));

    // Everything is reported in the archive's order.
    const reportOf = (key) => {
      const scopes = [null, `${key}-revision`];
      const told = (revisionKey, locator) => ({ sourceBookKey: key, pageKey: `${key}-page`, revisionKey, locator });
      return {
        resolvedProjectAssociationCount: 4,
        resolvedAssetAssociationCount: 4,
        unresolvedProjectLocators: scopes.flatMap((scope) => ['gone-2', 'gone-1'].map((slug) => told(scope, projectLocator(slug)))),
        unresolvedAssetLocators: scopes.flatMap((scope) => [
          told(scope, assetLocator('beta', 'art/none.png')), told(scope, assetLocator('gone-1')),
        ]),
        historicalUnresolvedProjectCount: 2,
        historicalUnresolvedAssetCount: 4,
      };
    };
    const [covered, coverless] = [reportOf('covered'), reportOf('coverless')];
    expect(result.books.map((entry) => entry.associations)).toEqual([covered, coverless]);
    expect(result.associations).toEqual(Object.fromEntries(Object.keys(covered).map((name) => [
      name, Array.isArray(covered[name]) ? [...covered[name], ...coverless[name]] : covered[name] + coverless[name],
    ])));
  });

  it('gives up every cover and records nothing when the import fails', async () => {
    const animated = await makeAnimatedWebp(2);
    db.exec("CREATE TRIGGER refuse BEFORE INSERT ON books WHEN NEW.title = 'Imported second' BEGIN SELECT RAISE(ABORT, 'no'); END");
    const applicationLogger = { record: vi.fn(async () => true) };
    const cover = () => ({ kind: 'managed', media: media(animated) });
    await expect(service({ applicationLogger }).importValidatedPlan(plan([book('first', { cover: cover() }), book('second', { cover: cover() })])))
      .rejects.toMatchObject({ name: 'ManagedImageError', code: 'DATABASE_ERROR' });
    expect(db.prepare('SELECT (SELECT COUNT(*) FROM books) + (SELECT COUNT(*) FROM notes) + (SELECT COUNT(*) FROM managed_assets)').pluck().get()).toBe(0);
    expect(applicationLogger.record).not.toHaveBeenCalled();
  });

  it('gives up what it staged when a later cover cannot be', async () => {
    const animated = await makeAnimatedWebp(2);
    let staged = 0;
    managedCovers.core.before = (operation) => { if (operation === 'stage' && (staged += 1) === 2) throw new Error('no space'); };
    const cover = () => ({ kind: 'managed', media: media(animated) });
    await expect(service().importValidatedPlan(plan([book('first', { cover: cover() }), book('second', { cover: cover() })])))
      .rejects.toMatchObject({ code: 'STORAGE_ERROR' });
    expect(managedCovers.core.asked).toEqual(['stage', 'stage', 'discard']);
    expect(managedCovers.core.staged.size).toBe(0);
    expect(db.prepare('SELECT COUNT(*) FROM books').pluck().get()).toBe(0);
  });

  it('does not take a failed look at a linked asset for an asset that is not there', async () => {
    const animated = await makeAnimatedWebp(2);
    const failure = new Error('Injected resolver failure');
    await expect(service({ reads: { coverLink: async () => { throw failure; } } }).importValidatedPlan(plan([book('fault', {
      cover: { kind: 'project_asset', source: assetLocator(), media: media(animated) },
    })]))).rejects.toBe(failure);
    expect(managedCovers.core.asked).toEqual([]);
  });

  it.each([
    ['asset_not_found', () => {}],
    ['asset_missing', (asset) => db.prepare('UPDATE assets SET is_present = 0 WHERE id = ?').run(asset.id)],
    ['asset_unsupported', (asset) => db.prepare("UPDATE assets SET extension = 'txt', mime_type = 'text/plain' WHERE id = ?").run(asset.id)],
    // Whether a Krita document could be linked is not asked.
    ['asset_unsupported', (asset) => db.prepare("UPDATE assets SET extension = 'kra', mime_type = 'application/x-krita' WHERE id = ?").run(asset.id)],
  ])('uses the archive\'s own copy for an asset it cannot link: %s', async (unresolvedReason, change) => {
    const animated = await makeAnimatedWebp(2);
    change(insertProjectAsset().asset);
    const source = unresolvedReason === 'asset_not_found' ? assetLocator('portable-project', 'art/other.png') : assetLocator();
    const result = await service().importValidatedPlan(plan([book('copied', { cover: { kind: 'project_asset', source, media: media(animated) } })]));
    expect(result.books[0].coverOutcome).toEqual({ kind: 'managed', sourceKind: 'project_asset', relinked: false, locator: source, unresolvedReason });
    const [stored] = db.prepare('SELECT m.* FROM managed_assets m JOIN book_primary_images p ON p.managed_asset_id = m.id').all();
    expect(fs.readFileSync(path.join(managedRoot, stored.storage_key))).toEqual(animated);
  });

  it('keeps the committed import and media when post-commit activity throws', async () => {
    const animated = await makeAnimatedWebp(2);
    const result = await service({
      applicationLogger: { record() { throw new Error('Injected activity failure'); } },
    }).importValidatedPlan(plan([book('activity-failure', {
      cover: { kind: 'managed', media: media(animated) },
    })]));

    expect(result.activity).toEqual({ recorded: false, warning: 'activity_not_recorded' });
    expect(db.prepare('SELECT title FROM books').pluck().all()).toEqual(['Imported activity-failure']);
    expect(db.prepare('SELECT COUNT(*) FROM notes').pluck().get()).toBe(1);
    const rows = db.prepare('SELECT * FROM managed_assets ORDER BY id').all();
    expect(rows).toHaveLength(1);
    expect(fs.readFileSync(path.join(managedRoot, rows[0].storage_key))).toEqual(animated);
  });
});
