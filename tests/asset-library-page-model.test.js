import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import Database from 'better-sqlite3';
import { closeDatabase } from '../src/db.js';
import { createWorkflowQueryService } from './helpers/workflow-queries.js';
import { createAssetWorkflowMetadataService } from '../src/services/asset-workflow-metadata-service.js';
import { formatFileSize } from '../src/services/asset-presentation.js';
import { formatLocalDate, formatLocalTime } from '../src/util/date.js';
import { createTestProjectOptionCatalogueService } from './helpers/project-option-catalogue.js';
import { createDatabaseFile } from './helpers/database.js';
import { catalogueReadsOf, observeCatalogueReads } from './helpers/catalogue-core.js';
import { catalogueRecords } from './helpers/catalogue-records.js';
import { releaseRecords } from './helpers/release-records.js';

function insertProject(db, { title, status = 'tbd', projectType = 'images', archivedAt = null }) {
  const slug = title.toLowerCase().replace(/[^a-z0-9]+/g, '-');
  return db.prepare(`
    INSERT INTO projects (title, slug, description, notes, status, project_type,
                          patreon_url, archived_at)
    VALUES (?, ?, '', '', ?, ?, NULL, ?)
    RETURNING *
  `).get(title, slug, status, projectType, archivedAt);
}

function insertProjectCategory(db, {
  projectId,
  displayName,
  directorySlug,
  displayOrder = 0,
  enabled = 1,
}) {
  return db.prepare(`
    INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
    VALUES (?, ?, ?, ?, ?)
    RETURNING *
  `).get(projectId, displayName, directorySlug, displayOrder, enabled);
}

function insertGlobalCategory(db, {
  displayName,
  directorySlug,
  displayOrder = 0,
  enabled = 1,
}) {
  return db.prepare(`
    INSERT INTO asset_category_defaults (display_name, directory_slug, display_order, enabled)
    VALUES (?, ?, ?, ?)
    RETURNING *
  `).get(displayName, directorySlug, displayOrder, enabled);
}

function insertAsset(db, {
  projectId,
  relativePath,
  filename = relativePath.split('/').pop(),
  extension = filename.includes('.') ? filename.split('.').pop() : '',
  categoryId = null,
  nestedPath = '',
  sizeBytes = 100,
  modifiedAt = null,
  isPresent = 1,
}) {
  return db.prepare(`
    INSERT INTO assets (project_id, category_id, relative_path, nested_path,
                        filename, extension, mime_type, size_bytes, modified_at,
                        is_present, last_seen_at, missing_since)
    VALUES (?, ?, ?, ?, ?, ?, 'application/octet-stream', ?, ?, ?, datetime('now'),
            ${isPresent === 0 ? "datetime('now')" : 'NULL'})
    RETURNING *
  `).get(
    projectId,
    categoryId,
    relativePath,
    nestedPath,
    filename,
    extension,
    sizeBytes,
    modifiedAt,
    isPresent,
  );
}

function insertRelease(db, { projectId, title }) {
  return db.prepare(`
    INSERT INTO releases (project_id, title, description, notes,
                          planned_date, published_date, patreon_url, archived_at)
    VALUES (?, ?, '', '', NULL, NULL, NULL, NULL)
    RETURNING *
  `).get(projectId, title);
}

function linkAssetToRelease(db, releaseId, assetId) {
  db.prepare(`
    INSERT INTO release_assets (release_id, asset_id, role, sort_order)
    VALUES (?, ?, 'attachment', 0)
  `).run(releaseId, assetId);
}

describe('workflow query service — asset library page model', () => {
  let db;
  let tmpDir;
  let service;
  let projectOptionCatalogueService;
  let executedSql;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-asset-library-'));
    executedSql = [];
    createDatabaseFile(path.join(tmpDir, 'test.db'));
    db = new Database(path.join(tmpDir, 'test.db'), {
      verbose: (sql) => executedSql.push(sql),
    });
    db.pragma('journal_mode = WAL');
    db.pragma('foreign_keys = ON');
    projectOptionCatalogueService = createTestProjectOptionCatalogueService(db);
    service = createWorkflowQueryService({ db, catalogueReads: catalogueReadsOf(db), projectOptionCatalogueService });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('returns assets from multiple projects with complete, read-only filter options', async () => {
    insertGlobalCategory(db, { displayName: 'Library Source Files', directorySlug: 'library-source', displayOrder: 1 });
    insertGlobalCategory(db, { displayName: 'Library Disabled', directorySlug: 'library-disabled', displayOrder: 2, enabled: 0 });

    const alpha = insertProject(db, { title: 'Alpha Project' });
    const beta = insertProject(db, { title: 'Beta Project' });
    const archived = insertProject(db, { title: 'Archived Project', status: 'archived', archivedAt: '2026-01-01 00:00:00' });
    const alphaCategory = insertProjectCategory(db, {
      projectId: alpha.id,
      displayName: 'Alpha Source',
      directorySlug: 'library-source',
    });
    const betaCategory = insertProjectCategory(db, {
      projectId: beta.id,
      displayName: 'Beta Source',
      directorySlug: 'library-source',
    });

    const alphaAsset = insertAsset(db, {
      projectId: alpha.id,
      categoryId: alphaCategory.id,
      relativePath: 'source/alpha.png',
      filename: 'alpha.png',
      extension: 'PNG',
    });
    const betaAsset = insertAsset(db, {
      projectId: beta.id,
      categoryId: betaCategory.id,
      relativePath: 'source/beta.jpg',
      filename: 'beta.jpg',
      extension: 'JPG',
    });
    insertAsset(db, {
      projectId: alpha.id,
      relativePath: 'notes.txt',
      filename: 'notes.txt',
      extension: 'txt',
    });
    insertAsset(db, {
      projectId: archived.id,
      relativePath: 'hidden.kra',
      filename: 'hidden.kra',
      extension: 'kra',
    });
    const release = insertRelease(db, { projectId: beta.id, title: 'Beta Release' });
    linkAssetToRelease(db, release.id, betaAsset.id);

    const page = await service.getAssetLibraryPage({
      category: 'library-source',
      page: 1,
      pageSize: 10,
      view: 'list',
    });

    expect(page.assets.map((asset) => asset.id)).toEqual([alphaAsset.id, betaAsset.id]);
    expect(page.assets.map((asset) => asset.project_id)).toEqual([alpha.id, beta.id]);
    expect(page.assets.find((asset) => asset.id === betaAsset.id)).toMatchObject({
      project_title: 'Beta Project',
      category_directory_slug: 'library-source',
      release_usage_count: 1,
      preview_state: 'unsupported',
      thumbnail_url: null,
      preview_url: null,
    });
    expect(page.total).toBe(2);
    expect(page.hasAnyAssets).toBe(true);

    expect(page.projectOptions).toEqual([
      { id: alpha.id, title: 'Alpha Project', selected: false },
      { id: beta.id, title: 'Beta Project', selected: false },
    ]);
    expect(page.categoryOptions.find((option) => option.value === 'all')).toMatchObject({
      label: 'All categories',
      selected: false,
    });
    expect(page.categoryOptions.find((option) => option.value === 'library-source')).toMatchObject({
      label: 'Library Source Files',
      selected: true,
    });
    expect(page.categoryOptions.some((option) => option.value === 'library-disabled')).toBe(false);
    expect(page.categoryOptions.every((option) => typeof option.value === 'string')).toBe(true);
    expect(page.extensionOptions).toEqual([
      { value: 'jpg', label: 'jpg', selected: false },
      { value: 'png', label: 'png', selected: false },
      { value: 'txt', label: 'txt', selected: false },
    ]);
    expect(page.tagOptions).toEqual([]);
    expect(page.presenceOptions.map((option) => option.value)).toEqual(['all', 'present', 'missing']);
    expect(page.usageOptions.map((option) => option.value)).toEqual(['all', 'used', 'unused']);
    expect(page.sortOptions.map((option) => option.value)).toEqual([
      'filename', 'modified', 'size', 'category', 'project',
    ]);
    expect(page.viewOptions.map((option) => option.value)).toEqual(['grid', 'list']);
    expect(page.viewOptions.find((option) => option.value === 'list').selected).toBe(true);

    expect(page).not.toHaveProperty('releaseTargets');
    expect(page).not.toHaveProperty('enabledCategories');
    expect(page).not.toHaveProperty('canMutate');
    expect(page).not.toHaveProperty('scan');
    expect(page).not.toHaveProperty('rename');
    expect(page).not.toHaveProperty('move');
    expect(page).not.toHaveProperty('primaryImage');
    expect(page).not.toHaveProperty('autoRename');
  });

  it('adds rich Project option presentation and file scalar data without replacing raw values', async () => {
    const status = catalogueRecords(db).addOption('status', {
      name: 'Needs Bespoke Review',
      color: '#123456',
    });
    const projectType = catalogueRecords(db).addOption('projectType', {
      name: 'Sequential Illustration',
      color: '#654321',
    });
    const project = insertProject(db, {
      title: 'Scalar Presentation Project',
      status: status.value,
      projectType: projectType.value,
    });
    const modifiedAt = '2026-02-03T04:05:00.000Z';
    const modifiedDate = new Date(modifiedAt);
    const asset = insertAsset(db, {
      projectId: project.id,
      relativePath: 'large-source.png',
      sizeBytes: 1536,
      modifiedAt,
    });

    const pageAsset = (await service.getAssetLibraryPage({ pageSize: 10 })).assets[0];

    expect(pageAsset).toMatchObject({
      id: asset.id,
      project_status: status.value,
      project_type: projectType.value,
      projectStatusOption: {
        value: status.value,
        label: 'Needs Bespoke Review',
        color: '#123456',
        tintPercent: 18,
      },
      projectTypeOption: {
        value: projectType.value,
        label: 'Sequential Illustration',
        color: '#654321',
        tintPercent: 18,
      },
      size_bytes: 1536,
      formattedSize: formatFileSize(1536),
      modified_at: modifiedAt,
      formattedModified: `${formatLocalDate(modifiedDate)} ${formatLocalTime(modifiedDate)}`,
    });
    expect(pageAsset.projectStatusOption.foregroundColor).toMatch(/^#[0-9A-F]{6}$/);
    expect(pageAsset.projectTypeOption.foregroundColor).toMatch(/^#[0-9A-F]{6}$/);
  });

  it('presents the same library modification instant in either clock format', async () => {
    const project = insertProject(db, { title: 'Clock Format Assets' });
    const modifiedDate = new Date(2026, 7, 1, 13, 5);
    const modifiedAt = modifiedDate.toISOString();
    insertAsset(db, { projectId: project.id, relativePath: 'clock.png', modifiedAt });

    const twelveHour = (await service.getAssetLibraryPage({ pageSize: 10 }, { clockFormat: '12h' })).assets[0];
    const twentyFourHour = (await service.getAssetLibraryPage({ pageSize: 10 }, { clockFormat: '24h' })).assets[0];
    expect(twelveHour.formattedModified).toBe(`${formatLocalDate(modifiedDate)} ${formatLocalTime(modifiedDate, '12h')}`);
    expect(twentyFourHour.formattedModified).toBe(`${formatLocalDate(modifiedDate)} ${formatLocalTime(modifiedDate, '24h')}`);
    expect(twelveHour.modified_at).toBe(modifiedAt);
    expect(twentyFourHour.modified_at).toBe(modifiedAt);
  });

  it('accepts prepared Project presentation while keeping direct callers compatible', async () => {
    const catalogues = vi.spyOn(projectOptionCatalogueService, 'getCatalogues');
    const prepared = await service.buildAssetLibraryProjectOptionPresentation();

    await service.getAssetLibraryPage({ pageSize: 10 }, { projectOptionPresentation: prepared });
    await service.getAssetLibraryPage({ pageSize: 10 }, { projectOptionPresentation: prepared });

    expect(catalogues).toHaveBeenCalledTimes(1);

    await service.getAssetLibraryPage({ pageSize: 10 });

    expect(catalogues).toHaveBeenCalledTimes(2);
  });

  it('returns one true-total page for explicit all, including empty matches', async () => {
    const project = insertProject(db, { title: 'View All Project' });
    for (let index = 0; index < 30; index++) {
      insertAsset(db, {
        projectId: project.id,
        relativePath: `asset-${String(index).padStart(2, '0')}.png`,
      });
    }

    const all = await service.getAssetLibraryPage({ page: 99, pageSize: 'all' });
    expect(all).toMatchObject({ total: 30, page: 1, pageSize: 'all', pageCount: 1 });
    expect(all.assets).toHaveLength(30);

    const empty = await service.getAssetLibraryPage({ search: 'no-match', page: 99, pageSize: 'all' });
    expect(empty).toMatchObject({ total: 0, page: 1, pageSize: 'all', pageCount: 1 });
    expect(empty.assets).toEqual([]);
  });

  it.each([null, '', 'not-a-timestamp'])(
    'uses the presentation fallback for an invalid or missing Modified value: %s',
    async (modifiedAt) => {
      const project = insertProject(db, { title: `Invalid Modified ${String(modifiedAt)}` });
      insertAsset(db, {
        projectId: project.id,
        relativePath: 'invalid-modified.png',
        modifiedAt,
      });

      expect((await service.getAssetLibraryPage({ pageSize: 10 })).assets[0]).toMatchObject({
        modified_at: modifiedAt,
        formattedModified: '\u2014',
      });
    },
  );

  it('adds display-ready source dimensions and isolates unavailable source files', async () => {
    const projectsRoot = path.join(tmpDir, 'projects');
    const projectDir = 'dimension-source-project';
    const project = insertProject(db, { title: 'Dimension Source Project' });
    db.prepare('UPDATE projects SET project_dir = ? WHERE id = ?').run(projectDir, project.id);
    fs.mkdirSync(path.join(projectsRoot, projectDir), { recursive: true });

    const image = insertAsset(db, {
      projectId: project.id,
      relativePath: 'source.png',
      extension: 'png',
    });
    const missing = insertAsset(db, {
      projectId: project.id,
      relativePath: 'missing.png',
      extension: 'png',
    });
    const corrupt = insertAsset(db, {
      projectId: project.id,
      relativePath: 'corrupt.png',
      extension: 'png',
    });
    const unsupported = insertAsset(db, {
      projectId: project.id,
      relativePath: 'painting.kra',
      extension: 'kra',
    });
    fs.writeFileSync(
      path.join(projectsRoot, projectDir, image.relative_path),
      Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Y9Zl1sAAAAASUVORK5CYII=', 'base64'),
    );
    fs.writeFileSync(path.join(projectsRoot, projectDir, corrupt.relative_path), 'not an image');
    fs.writeFileSync(path.join(projectsRoot, projectDir, unsupported.relative_path), 'krita source');

    const assetWorkflowMetadataService = createAssetWorkflowMetadataService({ catalogueReads: catalogueReadsOf(db), projectsRoot });
    const dimensionService = createWorkflowQueryService({
      catalogueReads: catalogueReadsOf(db),
      db,
      projectOptionCatalogueService,
      assetWorkflowMetadataService,
    });
    const page = await dimensionService.getAssetLibraryPage({ pageSize: 10 });
    expect(page.assets.every((asset) => asset.project_dir === projectDir)).toBe(true);
    executedSql.length = 0;
    const enriched = await dimensionService.enrichAssetLibraryImageDimensions(page.assets);
    const byId = new Map(enriched.map((asset) => [asset.id, asset]));

    expect(byId.get(image.id)).toMatchObject({
      id: image.id,
      formattedDimensions: '1 \u00d7 1',
    });
    expect(byId.get(missing.id).formattedDimensions).toBe('\u2014');
    expect(byId.get(corrupt.id).formattedDimensions).toBe('\u2014');
    expect(byId.get(unsupported.id)).toMatchObject({
      extension: 'kra',
      formattedDimensions: '\u2014',
    });
    expect(executedSql.filter((sql) => /^SELECT\b/i.test(sql))).toEqual([]);
  });

  it('rejects 25 unsupported rendered rows before dimension service or database work', async () => {
    const projectsRoot = path.join(tmpDir, 'unsupported-projects');
    fs.mkdirSync(projectsRoot);
    const project = insertProject(db, { title: 'Unsupported Dimensions Project' });
    db.prepare('UPDATE projects SET project_dir = ? WHERE id = ?')
      .run('unsupported-dimensions-project', project.id);
    const assets = Array.from({ length: 25 }, (_, index) => insertAsset(db, {
      projectId: project.id,
      relativePath: `source-${String(index + 1).padStart(2, '0')}.kra`,
      extension: 'kra',
    }));
    const assetWorkflowMetadataService = createAssetWorkflowMetadataService({ catalogueReads: catalogueReadsOf(db), projectsRoot });
    const getImageDimensions = vi.spyOn(assetWorkflowMetadataService, 'getImageDimensions');
    const dimensionService = createWorkflowQueryService({
      catalogueReads: catalogueReadsOf(db),
      db,
      projectOptionCatalogueService,
      assetWorkflowMetadataService,
    });

    // Asked for by id alone, each takes its asset's and its project's record.
    const { reads } = await observeCatalogueReads(
      () => Promise.all(assets.map((asset) => assetWorkflowMetadataService.getImageDimensions(asset.id))),
    );
    expect(Object.groupBy(reads, ({ read }) => read)).toEqual({ named: expect.any(Array), project: expect.any(Array) });
    expect(reads).toHaveLength(50);

    const page = await dimensionService.getAssetLibraryPage({ pageSize: 25 });
    getImageDimensions.mockClear();
    executedSql.length = 0;

    const enriched = await dimensionService.enrichAssetLibraryImageDimensions(page.assets);

    expect(enriched).toHaveLength(assets.length);
    expect(enriched.every((asset) => asset.formattedDimensions === '\u2014')).toBe(true);
    expect(getImageDimensions).not.toHaveBeenCalled();
    expect(executedSql.filter((sql) => /^SELECT\b/i.test(sql.trim()))).toEqual([]);
  });

  it('inspects only present assets in the supplied rendered page and isolates unavailable dimensions', async () => {
    const project = insertProject(db, { title: 'Bounded Dimensions Project' });
    const first = insertAsset(db, { projectId: project.id, relativePath: 'a.png' });
    const corrupt = insertAsset(db, { projectId: project.id, relativePath: 'b.png' });
    const laterPage = insertAsset(db, { projectId: project.id, relativePath: 'c.png' });
    const missing = insertAsset(db, {
      projectId: project.id,
      relativePath: 'd.png',
      isPresent: 0,
    });
    const unsupported = insertAsset(db, {
      projectId: project.id,
      relativePath: 'e.kra',
      extension: 'kra',
    });
    const calls = [];
    const dimensionService = createWorkflowQueryService({
      catalogueReads: catalogueReadsOf(db),
      db,
      projectOptionCatalogueService,
      assetWorkflowMetadataService: {
        async getImageDimensions(asset) {
          calls.push(asset.id);
          if (asset.id === first.id) return { width: 832, height: 1248 };
          if (asset.id === corrupt.id) throw new Error('Unreadable source');
          return null;
        },
      },
    });
    const firstPage = await dimensionService.getAssetLibraryPage({ page: 1, pageSize: 2 });

    const enrichedFirstPage = await dimensionService.enrichAssetLibraryImageDimensions(firstPage.assets);
    expect(calls).toEqual([first.id, corrupt.id]);
    expect(enrichedFirstPage.map((asset) => asset.formattedDimensions)).toEqual([
      '832 \u00d7 1248',
      '\u2014',
    ]);

    const unavailable = await dimensionService.enrichAssetLibraryImageDimensions([
      firstPage.assets[0],
      { ...firstPage.assets[0], id: missing.id, is_present: 0 },
      { ...firstPage.assets[0], id: unsupported.id, extension: 'kra', preview_url: '/generated-preview' },
    ]);
    expect(calls).toEqual([first.id, corrupt.id, first.id]);
    expect(unavailable[1].formattedDimensions).toBe('\u2014');
    expect(unavailable[2]).toMatchObject({
      preview_url: '/generated-preview',
      formattedDimensions: '\u2014',
    });
    expect(calls).not.toContain(laterPage.id);
    expect(calls).not.toContain(missing.id);
  });

  it('bounds concurrent image-dimension reads while preserving row order', async () => {
    let active = 0;
    let maximumActive = 0;
    const assets = Array.from({ length: 40 }, (_, index) => ({
      id: index + 1,
      extension: 'png',
      is_present: 1,
    }));
    const dimensionService = createWorkflowQueryService({
      catalogueReads: catalogueReadsOf(db),
      db,
      projectOptionCatalogueService,
      assetWorkflowMetadataService: {
        async getImageDimensions(asset) {
          active += 1;
          maximumActive = Math.max(maximumActive, active);
          await new Promise((resolve) => setImmediate(resolve));
          active -= 1;
          return { width: asset.id, height: asset.id + 100 };
        },
      },
    });

    const enriched = await dimensionService.enrichAssetLibraryImageDimensions(assets);

    expect(maximumActive).toBe(16);
    expect(enriched.map((asset) => asset.id)).toEqual(assets.map((asset) => asset.id));
    expect(enriched[39].formattedDimensions).toBe('40 × 140');
  });

  it('prepares Project Assets for Asset Information without repurposing assigned tags', async () => {
    const status = catalogueRecords(db).addOption('status', {
      name: 'Information Review',
      color: '#123456',
    });
    const projectType = catalogueRecords(db).addOption('projectType', {
      name: 'Illustration Series',
      color: '#654321',
    });
    const project = insertProject(db, {
      title: 'Project Asset Information',
      status: status.value,
      projectType: projectType.value,
    });
    const category = insertProjectCategory(db, {
      projectId: project.id,
      displayName: 'Finished Art',
      directorySlug: 'finished-art',
    });
    const modifiedAt = '2026-02-03T04:05:00.000Z';
    const modifiedDate = new Date(modifiedAt);
    const asset = insertAsset(db, {
      projectId: project.id,
      categoryId: category.id,
      relativePath: 'finished-art/hero.png',
      filename: 'hero.png',
      extension: 'png',
      sizeBytes: 1536,
      modifiedAt,
    });
    const release = insertRelease(db, { projectId: project.id, title: 'Launch Set' });
    linkAssetToRelease(db, release.id, asset.id);

    const tagRepository = catalogueRecords(db);
    const inherited = tagRepository.create({
      displayName: 'Alpha Inherited',
      normalizedName: 'alpha-inherited',
    });
    const direct = tagRepository.create({
      displayName: 'Beta Direct',
      normalizedName: 'beta-direct',
    });
    tagRepository.assignToProject(project.id, inherited.id);
    tagRepository.assignToAsset(asset.id, direct.id);

    const dimensionCalls = [];
    const informationService = createWorkflowQueryService({
      catalogueReads: catalogueReadsOf(db),
      db,
      projectOptionCatalogueService,
      assetWorkflowMetadataService: {
        async getImageDimensions(asset) {
          dimensionCalls.push(asset.id);
          return { width: 2048, height: 3072 };
        },
      },
    });
    const projectAsset = (await informationService.getProjectAssetBrowser(project.id)).assets[0];

    expect(projectAsset.tags).toEqual([{ displayName: 'Beta Direct' }]);

    const [enriched] = await informationService.enrichProjectAssetInformationAssets(
      project,
      [projectAsset],
    );
    const [listEnriched] = await informationService.enrichProjectAssetInformationAssets(
      project,
      [projectAsset],
      { includeImageDimensions: false },
    );
    const [libraryAsset] = await informationService.enrichAssetLibraryImageDimensions(
      (await informationService.getAssetLibraryPage({ projectId: project.id, pageSize: 10 })).assets,
    );

    expect(dimensionCalls).toEqual([asset.id, asset.id]);
    expect(enriched.tags).toEqual([{ displayName: 'Beta Direct' }]);
    expect(enriched.effectiveTags).toEqual([
      { displayName: 'Alpha Inherited', origin: 'inherited' },
      { displayName: 'Beta Direct', origin: 'direct' },
    ]);
    expect(enriched).toMatchObject({
      id: asset.id,
      project_title: project.title,
      project_status: status.value,
      project_type: projectType.value,
      category_display_name: 'Finished Art',
      category_enabled: true,
      formattedSize: formatFileSize(1536),
      formattedModified: `${formatLocalDate(modifiedDate)} ${formatLocalTime(modifiedDate)}`,
      formattedDimensions: '2048 × 3072',
      release_titles: [{ id: release.id, title: 'Launch Set' }],
      projectStatusOption: libraryAsset.projectStatusOption,
      projectTypeOption: libraryAsset.projectTypeOption,
    });
    expect(enriched).toMatchObject({
      formattedSize: libraryAsset.formattedSize,
      formattedModified: libraryAsset.formattedModified,
      formattedDimensions: libraryAsset.formattedDimensions,
      release_titles: libraryAsset.release_titles,
      effectiveTags: libraryAsset.tags,
    });
    expect(listEnriched).not.toHaveProperty('formattedDimensions');
    expect(listEnriched).toMatchObject({
      formattedSize: libraryAsset.formattedSize,
      formattedModified: libraryAsset.formattedModified,
      release_titles: libraryAsset.release_titles,
      tags: [{ displayName: 'Beta Direct' }],
      effectiveTags: libraryAsset.tags,
    });
  });

  it('keeps project options complete and excludes archived projects independently of the asset page', async () => {
    const projects = [];
    for (let index = 1; index <= 27; index++) {
      projects.push(insertProject(db, { title: `Project ${String(index).padStart(2, '0')}` }));
    }
    const archived = insertProject(db, {
      title: 'Project Archived',
      status: 'archived',
      archivedAt: '2026-01-01 00:00:00',
    });
    insertAsset(db, {
      projectId: projects[0].id,
      relativePath: 'only-page.png',
      filename: 'only-page.png',
      extension: 'png',
    });
    insertAsset(db, {
      projectId: archived.id,
      relativePath: 'not-visible.png',
      filename: 'not-visible.png',
      extension: 'png',
    });

    const page = await service.getAssetLibraryPage({ page: 1, pageSize: 1 });

    expect(page.assets).toHaveLength(1);
    expect(page.projectOptions).toHaveLength(27);
    expect(page.projectOptions.map((project) => project.id)).toContain(projects[26].id);
    expect(page.projectOptions.map((project) => project.id)).not.toContain(archived.id);
    expect(page.assets.map((asset) => asset.project_id)).not.toContain(archived.id);
  });

  it('attaches release IDs and titles for the current page', async () => {
    const alpha = insertProject(db, { title: 'Release Alpha Project' });
    const beta = insertProject(db, { title: 'Release Beta Project' });
    const noRelease = insertAsset(db, {
      projectId: alpha.id,
      relativePath: 'a-no-release.txt',
      filename: 'a-no-release.txt',
    });
    const single = insertAsset(db, {
      projectId: alpha.id,
      relativePath: 'b-single.txt',
      filename: 'b-single.txt',
    });
    const multiple = insertAsset(db, {
      projectId: alpha.id,
      relativePath: 'c-multiple.txt',
      filename: 'c-multiple.txt',
    });
    const other = insertAsset(db, {
      projectId: beta.id,
      relativePath: 'd-other.txt',
      filename: 'd-other.txt',
    });

    const singleRelease = insertRelease(db, { projectId: alpha.id, title: 'Single Release' });
    const zetaRelease = insertRelease(db, { projectId: alpha.id, title: 'zeta Release' });
    const alphaRelease = insertRelease(db, { projectId: alpha.id, title: 'Alpha Release' });
    const lowercaseAlphaRelease = insertRelease(db, { projectId: alpha.id, title: 'alpha Release' });
    const otherRelease = insertRelease(db, { projectId: beta.id, title: 'Other Release' });

    linkAssetToRelease(db, singleRelease.id, single.id);
    for (const release of [zetaRelease, alphaRelease, lowercaseAlphaRelease]) {
      linkAssetToRelease(db, release.id, multiple.id);
    }
    linkAssetToRelease(db, otherRelease.id, other.id);

    // Corrupt associations must not appear on either asset.
    linkAssetToRelease(db, otherRelease.id, multiple.id);
    linkAssetToRelease(db, singleRelease.id, other.id);

    const repository = releaseRecords(db);
    const batchCalls = [];
    const trackedReleaseRepository = {
      async findReleaseTitlesForAssetIds(assetIds) {
        batchCalls.push([...assetIds]);
        return await repository.findReleaseTitlesForAssetIds(assetIds);
      },
    };
    const libraryService = createWorkflowQueryService({
      catalogueReads: catalogueReadsOf(db),
      db,
      projectOptionCatalogueService,
      releaseRepository: trackedReleaseRepository,
    });

    const page = await libraryService.getAssetLibraryPage({ page: 1, pageSize: 10 });

    expect(page.assets.find((asset) => asset.id === noRelease.id).release_titles).toEqual([]);
    expect(page.assets.find((asset) => asset.id === single.id).release_titles).toEqual([
      { id: singleRelease.id, title: 'Single Release' },
    ]);
    expect(page.assets.find((asset) => asset.id === multiple.id).release_titles).toEqual([
      { id: alphaRelease.id, title: 'Alpha Release' },
      { id: lowercaseAlphaRelease.id, title: 'alpha Release' },
      { id: zetaRelease.id, title: 'zeta Release' },
    ]);
    expect(page.assets.find((asset) => asset.id === other.id).release_titles).toEqual([
      { id: otherRelease.id, title: 'Other Release' },
    ]);
  });

  it('attaches deterministic effective tags with direct origins winning', async () => {
    const project = insertProject(db, { title: 'Asset Tags Project' });
    const first = insertAsset(db, {
      projectId: project.id,
      relativePath: 'a.png',
      filename: 'a.png',
    });
    const missing = insertAsset(db, {
      projectId: project.id,
      relativePath: 'b.png',
      filename: 'b.png',
      isPresent: 0,
    });
    const untagged = insertAsset(db, {
      projectId: project.id,
      relativePath: 'c.png',
      filename: 'c.png',
    });
    const outsidePage = insertAsset(db, {
      projectId: project.id,
      relativePath: 'z.png',
      filename: 'z.png',
    });

    const tagRepository = catalogueRecords(db);
    const alpha = tagRepository.create({ displayName: 'Alpha Label', normalizedName: 'alpha-secret' });
    const shared = tagRepository.create({ displayName: 'Shared Label', normalizedName: 'shared-secret' });
    const zeta = tagRepository.create({ displayName: 'Zeta Label', normalizedName: 'zeta-secret' });
    const projectOnly = tagRepository.create({ displayName: 'Project Only Label', normalizedName: 'project-only-secret' });
    const outside = tagRepository.create({ displayName: 'Outside Page Label', normalizedName: 'outside-page-secret' });

    tagRepository.assignToProject(project.id, projectOnly.id);
    tagRepository.assignToProject(project.id, shared.id);
    for (const tag of [zeta, shared, alpha]) {
      tagRepository.assignToAsset(first.id, tag.id);
    }
    tagRepository.assignToAsset(missing.id, shared.id);
    tagRepository.assignToAsset(outsidePage.id, outside.id);

    const directBatchCalls = [];
    const inheritedBatchCalls = [];
    const taggedService = createWorkflowQueryService({
      catalogueReads: catalogueReadsOf(db),
      db,
      projectOptionCatalogueService,
      tagRepository: {
        list() {
          return tagRepository.list();
        },
        listForAssetIds(assetIds) {
          directBatchCalls.push(assetIds);
          return tagRepository.listForAssetIds(assetIds);
        },
        listForProjectIds(projectIds) {
          inheritedBatchCalls.push(projectIds);
          return tagRepository.listForProjectIds(projectIds);
        },
      },
    });

    const page = await taggedService.getAssetLibraryPage({ page: 1, pageSize: 3 });

    expect(page.assets.map((asset) => asset.id)).toEqual([first.id, missing.id, untagged.id]);
    expect(page.assets[0].tags).toEqual([
      { displayName: 'Alpha Label', origin: 'direct' },
      { displayName: 'Project Only Label', origin: 'inherited' },
      { displayName: 'Shared Label', origin: 'direct' },
      { displayName: 'Zeta Label', origin: 'direct' },
    ]);
    expect(page.assets[1]).toMatchObject({
      id: missing.id,
      is_present: 0,
      tags: [
        { displayName: 'Project Only Label', origin: 'inherited' },
        { displayName: 'Shared Label', origin: 'direct' },
      ],
    });
    expect(page.assets[2].tags).toEqual([
      { displayName: 'Project Only Label', origin: 'inherited' },
      { displayName: 'Shared Label', origin: 'inherited' },
    ]);
    expect(page.assets.flatMap((asset) => asset.tags.map((tag) => tag.displayName)))
      .toContain('Project Only Label');
    expect(page.assets.flatMap((asset) => asset.tags.map((tag) => tag.displayName)))
      .not.toContain('Outside Page Label');
    expect(page.assets[0].tags[0]).not.toHaveProperty('id');
    expect(page.assets[0].tags[0]).not.toHaveProperty('normalized_name');
    expect(page.assets[0].tags[0]).not.toHaveProperty('normalizedName');
  });

  it('validates selected tags against the deterministic full catalog and drops stale values', async () => {
    const project = insertProject(db, { title: 'Catalog Validation Project' });
    const tagged = insertAsset(db, {
      projectId: project.id,
      relativePath: 'tagged.png',
      filename: 'tagged.png',
    });
    const untagged = insertAsset(db, {
      projectId: project.id,
      relativePath: 'untagged.png',
      filename: 'untagged.png',
    });
    const tagRepository = catalogueRecords(db);
    const zeta = tagRepository.create({ displayName: 'Zeta Label', normalizedName: 'zeta-catalog-secret' });
    const alpha = tagRepository.create({ displayName: 'Alpha Label', normalizedName: 'alpha-catalog-secret' });
    tagRepository.assignToAsset(tagged.id, zeta.id);

    let catalogCalls = 0;
    const taggedService = createWorkflowQueryService({
      catalogueReads: catalogueReadsOf(db),
      db,
      projectOptionCatalogueService,
      tagRepository: {
        list() {
          catalogCalls += 1;
          return tagRepository.list();
        },
        listForAssetIds(assetIds) {
          return tagRepository.listForAssetIds(assetIds);
        },
        listForProjectIds(projectIds) {
          return tagRepository.listForProjectIds(projectIds);
        },
      },
    });

    const selected = await taggedService.getAssetLibraryPage({ tags: [zeta.id], pageSize: 10 });

    expect(selected.filters.tags).toEqual([zeta.id]);
    expect(selected.context.tags).toEqual([zeta.id]);
    expect(selected.tagOptions).toEqual([
      { value: String(alpha.id), displayName: 'Alpha Label', selected: false },
      { value: String(zeta.id), displayName: 'Zeta Label', selected: true },
    ]);
    expect(selected.assets.map((asset) => asset.id)).toEqual([tagged.id]);
    expect(selected.tagOptions[0]).not.toHaveProperty('normalizedName');
    expect(selected.tagOptions[0]).not.toHaveProperty('normalized_name');
    expect(selected.tagOptions[0]).not.toHaveProperty('usageCount');

    tagRepository.deleteTag(zeta.id);
    const stale = await taggedService.getAssetLibraryPage({ tags: [zeta.id], pageSize: 10 });

    expect(stale.filters.tags).toEqual([]);
    expect(stale.context.tags).toEqual([]);
    expect(stale.assets.map((asset) => asset.id)).toEqual([tagged.id, untagged.id]);
    expect(stale.filters).not.toHaveProperty('tag');
    expect(stale.filters).not.toHaveProperty('category');
    expect(stale.filters).not.toHaveProperty('extension');
  });

  it('exposes canonical multi-value selections and selected option metadata', async () => {
    const project = insertProject(db, { title: 'Multi-Value Project' });
    const finalCategory = insertProjectCategory(db, {
      projectId: project.id,
      displayName: 'Final',
      directorySlug: 'final',
      displayOrder: 1,
    });
    const krzCategory = insertProjectCategory(db, {
      projectId: project.id,
      displayName: 'KRZ',
      directorySlug: 'krz',
      displayOrder: 2,
    });
    const finalAsset = insertAsset(db, {
      projectId: project.id,
      categoryId: finalCategory.id,
      relativePath: 'final/a-scene.png',
      filename: 'a-scene.png',
      extension: 'png',
    });
    const krzAsset = insertAsset(db, {
      projectId: project.id,
      categoryId: krzCategory.id,
      relativePath: 'krz/b-scene.krz',
      filename: 'b-scene.krz',
      extension: 'krz',
    });
    const direct = catalogueRecords(db).create({ displayName: 'Direct', normalizedName: 'direct-multi-secret' });
    const inherited = catalogueRecords(db).create({ displayName: 'Inherited', normalizedName: 'inherited-multi-secret' });
    catalogueRecords(db).assignToAsset(finalAsset.id, direct.id);
    catalogueRecords(db).assignToProject(project.id, inherited.id);

    const page = await service.getAssetLibraryPage({
      tags: [inherited.id, direct.id, inherited.id, 999999],
      categories: ['krz', 'final', 'all', 'unavailable'],
      extensions: ['.PNG', 'krz', 'png', 'unavailable'],
      pageSize: 10,
    });

    expect(page.filters).toMatchObject({
      tags: [direct.id, inherited.id].sort((left, right) => left - right),
      categories: ['final', 'krz'],
      extensions: ['krz', 'png'],
    });
    expect(page.filters).not.toHaveProperty('tag');
    expect(page.filters).not.toHaveProperty('category');
    expect(page.filters).not.toHaveProperty('extension');
    expect(page.assets.map((asset) => asset.id)).toEqual([finalAsset.id, krzAsset.id]);
    expect(page.total).toBe(2);
    expect(page.categoryOptions.filter((option) => option.selected).map((option) => option.value))
      .toEqual(['final', 'krz']);
    expect(page.extensionOptions.filter((option) => option.selected).map((option) => option.value))
      .toEqual(['krz', 'png']);
    expect(page.tagOptions.filter((option) => option.selected).map((option) => Number(option.value)))
      .toEqual([direct.id, inherited.id].sort((left, right) => left - right));
  });

  it('passes normalized filters through and preserves them with the requested presentation state', async () => {
    insertGlobalCategory(db, { displayName: 'Source', directorySlug: 'source' });
    const project = insertProject(db, { title: 'Filtered Project' });
    const category = insertProjectCategory(db, {
      projectId: project.id,
      displayName: 'Source',
      directorySlug: 'source',
    });
    const first = insertAsset(db, {
      projectId: project.id,
      categoryId: category.id,
      relativePath: 'source/keep-a.png',
      filename: 'keep-a.png',
      extension: 'png',
      isPresent: 1,
    });
    const used = insertAsset(db, {
      projectId: project.id,
      categoryId: category.id,
      relativePath: 'source/keep-b.png',
      filename: 'keep-b.png',
      extension: 'png',
      isPresent: 1,
    });
    const second = insertAsset(db, {
      projectId: project.id,
      categoryId: category.id,
      relativePath: 'source/keep-c.png',
      filename: 'keep-c.png',
      extension: 'png',
      isPresent: 1,
    });
    const release = insertRelease(db, { projectId: project.id, title: 'Used Release' });
    linkAssetToRelease(db, release.id, used.id);

    const page = await service.getAssetLibraryPage({
      projectId: project.id,
      categories: ['source'],
      search: 'keep',
      extensions: ['png'],
      presence: 'present',
      usage: 'unused',
      sort: 'filename',
      order: 'asc',
      page: 2,
      pageSize: 1,
      view: 'list',
    });

    expect(page.assets.map((asset) => asset.id)).toEqual([second.id]);
    expect(page.total).toBe(2);
    expect(page.page).toBe(2);
    expect(page.pageSize).toBe(1);
    expect(page.pageCount).toBe(2);
    expect(page.hasPreviousPage).toBe(true);
    expect(page.hasNextPage).toBe(false);
    expect(page.filters).toEqual({
      projectId: project.id,
      projectIds: [project.id],
      projectTypes: [],
      categories: ['source'],
      tags: [],
      search: 'keep',
      extensions: ['png'],
      presence: 'present',
      usage: 'unused',
      sort: 'filename',
      order: 'asc',
      view: 'list',
    });
    expect(page.presentation).toEqual({ view: 'list' });
    expect(page.context).toMatchObject({
      ...page.filters,
      page: 2,
      pageSize: 1,
    });
    expect(page.projectOptions).toContainEqual({ id: project.id, title: 'Filtered Project', selected: true });
    expect(page.categoryOptions.find((option) => option.value === 'source').selected).toBe(true);
    expect(page.extensionOptions.find((option) => option.value === 'png').selected).toBe(true);
    expect(page.presenceOptions.find((option) => option.value === 'present').selected).toBe(true);
    expect(page.usageOptions.find((option) => option.value === 'unused').selected).toBe(true);
    expect(page.sortOptions.find((option) => option.value === 'filename').selected).toBe(true);
    expect(page.viewOptions.find((option) => option.value === 'list').selected).toBe(true);
    expect(first.id).not.toBe(second.id);
  });

  it('calculates zero, one-page, multiple-page, and later-page metadata safely', async () => {
    const empty = await service.getAssetLibraryPage({ page: 9, pageSize: 2 });
    expect(empty).toMatchObject({
      assets: [],
      total: 0,
      page: 1,
      pageSize: 2,
      pageCount: 1,
      hasPreviousPage: false,
      hasNextPage: false,
      hasAnyAssets: false,
    });

    const project = insertProject(db, { title: 'Pagination Project' });
    for (const filename of ['a.txt', 'b.txt', 'c.txt', 'd.txt', 'e.txt']) {
      insertAsset(db, {
        projectId: project.id,
        relativePath: filename,
        filename,
        extension: 'txt',
      });
    }

    const onePage = await service.getAssetLibraryPage({ page: 1, pageSize: 10 });
    expect(onePage).toMatchObject({
      total: 5,
      page: 1,
      pageSize: 10,
      pageCount: 1,
      hasPreviousPage: false,
      hasNextPage: false,
    });

    const firstPage = await service.getAssetLibraryPage({ page: 1, pageSize: 2 });
    expect(firstPage.assets.map((asset) => asset.filename)).toEqual(['a.txt', 'b.txt']);
    expect(firstPage).toMatchObject({ page: 1, pageCount: 3, hasPreviousPage: false, hasNextPage: true });

    const middlePage = await service.getAssetLibraryPage({ page: 2, pageSize: 2 });
    expect(middlePage.assets.map((asset) => asset.filename)).toEqual(['c.txt', 'd.txt']);
    expect(middlePage).toMatchObject({ page: 2, pageCount: 3, hasPreviousPage: true, hasNextPage: true });

    const laterPage = await service.getAssetLibraryPage({ page: 99, pageSize: 2 });
    expect(laterPage.assets.map((asset) => asset.filename)).toEqual(['e.txt']);
    expect(laterPage).toMatchObject({ page: 3, pageCount: 3, hasPreviousPage: true, hasNextPage: false });
  });

  it('keeps the existing project-scoped browser read model available and separate', async () => {
    const project = insertProject(db, { title: 'Project Browser Regression' });
    insertAsset(db, {
      projectId: project.id,
      relativePath: 'asset.txt',
      filename: 'asset.txt',
      extension: 'txt',
    });

    const projectPage = await service.getProjectAssetBrowser(project.id, { pageSize: '1' });
    const libraryPage = await service.getAssetLibraryPage({ pageSize: 1 });

    expect(projectPage.assets).toHaveLength(1);
    expect(projectPage.pageSize).toBe(1);
    expect(projectPage).toHaveProperty('releaseTargets');
    expect(libraryPage.assets).toHaveLength(1);
    expect(libraryPage).not.toHaveProperty('releaseTargets');
  });

  describe('WP8 multi-project and Project Type filtering', () => {
    let fixture;

    beforeEach(() => {
      insertGlobalCategory(db, { displayName: 'Library Source', directorySlug: 'library-source', displayOrder: 1 });
      const alpha = insertProject(db, { title: 'WP8 Alpha', projectType: 'images' });
      const beta = insertProject(db, { title: 'WP8 Beta', projectType: 'comic' });
      const gamma = insertProject(db, { title: 'WP8 Gamma', projectType: 'animation' });
      const delta = insertProject(db, { title: 'WP8 Delta', projectType: 'images' });
      const archived = insertProject(db, {
        title: 'WP8 Archived',
        projectType: 'comic',
        status: 'archived',
        archivedAt: '2026-01-01 00:00:00',
      });
      const categoryFor = (project) => insertProjectCategory(db, {
        projectId: project.id,
        displayName: 'Source',
        directorySlug: 'library-source',
      });
      const alphaSource = categoryFor(alpha);
      const betaSource = categoryFor(beta);
      const assets = {
        a1: insertAsset(db, { projectId: alpha.id, relativePath: 'a1.png', categoryId: alphaSource.id }),
        a2: insertAsset(db, { projectId: alpha.id, relativePath: 'a2.jpg' }),
        a3: insertAsset(db, { projectId: alpha.id, relativePath: 'a3.png', isPresent: 0 }),
        b1: insertAsset(db, { projectId: beta.id, relativePath: 'b1.cbz' }),
        b2: insertAsset(db, { projectId: beta.id, relativePath: 'b2.png', categoryId: betaSource.id }),
        g1: insertAsset(db, { projectId: gamma.id, relativePath: 'g1.mp4' }),
        g2: insertAsset(db, { projectId: gamma.id, relativePath: 'g2.png' }),
        d1: insertAsset(db, { projectId: delta.id, relativePath: 'd1.webp' }),
        x1: insertAsset(db, { projectId: archived.id, relativePath: 'x1.png' }),
        x2: insertAsset(db, { projectId: archived.id, relativePath: 'x2.tiff' }),
      };
      db.prepare(`UPDATE assets SET size_bytes = 4096, modified_at = '2026-08-02T12:00:00.000Z'`).run();
      db.prepare(`UPDATE assets SET mime_type = 'image/png' WHERE extension = 'png'`).run();
      db.prepare(`UPDATE assets SET mime_type = 'image/jpeg' WHERE extension = 'jpg'`).run();
      fixture = { alpha, beta, gamma, delta, archived, assets };
    });

    const ids = (page) => page.assets.map((asset) => asset.id);
    const sequenceIds = (page) => page.slideshowSequence.map((entry) => entry.id);
    // The slideshow keeps only previewable rows, in the same filtered order.
    const previewableIds = (page) => page.assets.filter((asset) => asset.preview_url).map((asset) => asset.id);
    const extensionValues = (page) => page.extensionOptions.map((option) => option.value);
    const pick = (...names) => names.map((name) => fixture.assets[name].id);
    const ascending = (values) => [...values].sort((left, right) => left - right);

    it('ORs several selected Projects across page, count, slideshow and extension choices', async () => {
      const { alpha, beta } = fixture;
      const page = await service.getAssetLibraryPage({ projectIds: [beta.id, alpha.id, beta.id] });

      expect(page.filters.projectIds).toEqual(ascending([alpha.id, beta.id]));
      expect(page.filters.projectId).toBeNull();
      expect(page.total).toBe(5);
      expect(await ids(page)).toEqual(pick('a1', 'a2', 'a3', 'b1', 'b2'));
      expect(sequenceIds(page)).toEqual(pick('a1', 'a2', 'b2'));
      expect(sequenceIds(page)).toEqual(previewableIds(page));
      expect(extensionValues(page)).toEqual(['cbz', 'jpg', 'png']);
      expect(page.projectOptions.filter((option) => option.selected).map((option) => option.id))
        .toEqual([alpha.id, beta.id]);
    });

    it('keeps the legacy scalar projectId alias for exactly one selected Project', async () => {
      const legacy = await service.getAssetLibraryPage({ projectId: fixture.gamma.id });
      const single = await service.getAssetLibraryPage({ projectIds: [fixture.gamma.id] });

      expect(legacy.filters.projectIds).toEqual([fixture.gamma.id]);
      expect(legacy.filters.projectId).toBe(fixture.gamma.id);
      expect(await ids(legacy)).toEqual(pick('g1', 'g2'));
      expect(await ids(single)).toEqual(await ids(legacy));
      expect(extensionValues(legacy)).toEqual(['mp4', 'png']);
    });

    it('filters by one or several live Project Types using the owning Project type', async () => {
      const comic = await service.getAssetLibraryPage({ projectTypes: ['comic'] });
      expect(comic.filters.projectTypes).toEqual(['comic']);
      // The archived comic Project stays excluded.
      expect(await ids(comic)).toEqual(pick('b1', 'b2'));
      expect(extensionValues(comic)).toEqual(['cbz', 'png']);

      const several = await service.getAssetLibraryPage({ projectTypes: ['images', 'comic', 'images'] });
      expect(several.filters.projectTypes).toEqual(['comic', 'images']);
      expect(several.total).toBe(6);
      expect(await ids(several)).toEqual(pick('a1', 'a2', 'a3', 'b1', 'b2', 'd1'));
      expect(sequenceIds(several)).toEqual(pick('a1', 'a2', 'b2'));
      expect(extensionValues(several)).toEqual(['cbz', 'jpg', 'png', 'webp']);
    });

    it('drops unknown, malformed and stale Project Types against the live catalogue', async () => {
      const mixed = await service.getAssetLibraryPage({ projectTypes: ['animation', 'bogus', 'Images', '', 7] });
      expect(mixed.filters.projectTypes).toEqual(['animation']);
      expect(await ids(mixed)).toEqual(pick('g1', 'g2'));

      catalogueRecords(db).deleteOption('projectType', 'wallpaper');
      const stale = await service.getAssetLibraryPage({ projectTypes: ['wallpaper'] });
      expect(stale.filters.projectTypes).toEqual([]);
      expect(stale.projectTypeOptions.map((option) => option.value)).not.toContain('wallpaper');
    });

    it('exposes the complete live Project Type catalogue with selected state and display metadata', async () => {
      const page = await service.getAssetLibraryPage({ projectTypes: ['animation', 'comic'] });
      expect(page.projectTypeOptions.map(({ value, label, selected }) => ({ value, label, selected }))).toEqual([
        { value: 'images', label: 'Images', selected: false },
        { value: 'comic', label: 'Comic', selected: true },
        { value: 'animation', label: 'Animation', selected: true },
        { value: 'wallpaper', label: 'Wallpaper', selected: false },
      ]);
      expect(page.projectTypeOptions[0]).toMatchObject({ color: '#22D3EE' });
      expect(typeof page.projectTypeOptions[0].foregroundColor).toBe('string');
    });

    it('ANDs Projects with Project Types and returns consistent empty results', async () => {
      const { alpha, beta, gamma } = fixture;
      const page = await service.getAssetLibraryPage({
        projectIds: [alpha.id, beta.id, gamma.id],
        projectTypes: ['images', 'animation'],
      });

      expect(await ids(page)).toEqual(pick('a1', 'a2', 'a3', 'g1', 'g2'));
      expect(page.total).toBe(5);
      expect(extensionValues(page)).toEqual(['jpg', 'mp4', 'png']);

      const disjoint = await service.getAssetLibraryPage({ projectIds: [beta.id], projectTypes: ['images'] });
      expect(disjoint.total).toBe(0);
      expect(disjoint.assets).toEqual([]);
      expect(disjoint.slideshowSequence).toEqual([]);
      expect(disjoint.extensionOptions).toEqual([]);
      expect(disjoint.page).toBe(1);
      expect(disjoint.pageCount).toBe(1);
      expect(disjoint.hasAnyAssets).toBe(true);
    });

    it('composes Project/Type with Category, Tag, Extension, Presence, Usage and Search', async () => {
      const { alpha, beta, gamma, delta } = fixture;
      const tagRepository = catalogueRecords(db);
      const tag = tagRepository.create({ displayName: 'WP8 Tag', normalizedName: 'wp8-tag' });
      tagRepository.assignToAsset(fixture.assets.a2.id, tag.id);
      tagRepository.assignToProject(gamma.id, tag.id);
      const release = insertRelease(db, { projectId: alpha.id, title: 'WP8 Release' });
      linkAssetToRelease(db, release.id, fixture.assets.a1.id);

      expect(await ids(await service.getAssetLibraryPage({
        projectIds: [alpha.id, beta.id],
        categories: ['library-source'],
      }))).toEqual(pick('a1', 'b2'));
      expect(await ids(await service.getAssetLibraryPage({
        projectTypes: ['images', 'animation'],
        tags: [tag.id],
      }))).toEqual(pick('a2', 'g1', 'g2'));
      expect(await ids(await service.getAssetLibraryPage({
        projectIds: [alpha.id, gamma.id, delta.id],
        extensions: ['png'],
        presence: 'present',
      }))).toEqual(pick('a1', 'g2'));
      expect(await ids(await service.getAssetLibraryPage({
        projectTypes: ['images'],
        usage: 'used',
      }))).toEqual(pick('a1'));
      expect(await ids(await service.getAssetLibraryPage({
        projectTypes: ['images'],
        usage: 'unused',
        search: 'a',
      }))).toEqual(pick('a2', 'a3'));
    });

    it('drops a selected Extension only when absent from the Project/Type-scoped universe', async () => {
      const scoped = await service.getAssetLibraryPage({ projectTypes: ['comic'], extensions: ['cbz', 'mp4'] });
      expect(scoped.filters.extensions).toEqual(['cbz']);
      expect(await ids(scoped)).toEqual(pick('b1'));

      // A page that renders none of the webp rows still offers and keeps webp.
      const firstPage = await service.getAssetLibraryPage({ projectTypes: ['images'], pageSize: 10, extensions: ['jpg'] });
      expect(await ids(firstPage)).toEqual(pick('a2'));
      expect(extensionValues(firstPage)).toEqual(['jpg', 'png', 'webp']);
      const webp = await service.getAssetLibraryPage({ projectTypes: ['images'], pageSize: 10, extensions: ['webp'] });
      expect(webp.filters.extensions).toEqual(['webp']);
      expect(await ids(webp)).toEqual(pick('d1'));
    });

    it('paginates the filtered set before LIMIT/OFFSET and keeps View All and slideshow complete', async () => {
      const { alpha, beta, gamma } = fixture;
      for (let index = 0; index < 12; index += 1) {
        insertAsset(db, { projectId: gamma.id, relativePath: `z-${String(index).padStart(2, '0')}.png`, sizeBytes: 4096, modifiedAt: '2026-08-02T12:00:00.000Z' });
        db.prepare(`UPDATE assets SET mime_type = 'image/png' WHERE extension = 'png'`).run();
      }
      const input = { projectIds: [alpha.id, beta.id, gamma.id], projectTypes: ['comic', 'animation'], pageSize: 10 };
      const first = await service.getAssetLibraryPage({ ...input, page: 1 });
      const second = await service.getAssetLibraryPage({ ...input, page: 2 });
      const all = await service.getAssetLibraryPage({ ...input, pageSize: 'all' });

      expect(first.total).toBe(16);
      expect(first.pageCount).toBe(2);
      expect(first.assets).toHaveLength(10);
      expect(second.assets).toHaveLength(6);
      expect(second.page).toBe(2);
      expect(second.hasNextPage).toBe(false);
      expect([...await ids(first), ...await ids(second)]).toEqual(await ids(all));
      expect(new Set([...await ids(first), ...await ids(second)]).size).toBe(16);
      expect(all.assets.every((asset) => [beta.id, gamma.id].includes(asset.project_id))).toBe(true);
      expect(all.total).toBe(16);
      expect(all.pageCount).toBe(1);
      expect(sequenceIds(all).length).toBeGreaterThan(10);
      expect(sequenceIds(all)).toEqual(previewableIds(all));
      expect(sequenceIds(first)).toEqual(sequenceIds(all));
      expect(sequenceIds(second)).toEqual(sequenceIds(all));

      const clamped = await service.getAssetLibraryPage({ ...input, page: 9 });
      expect(clamped.page).toBe(2);
      expect(await ids(clamped)).toEqual(await ids(second));
    });

    it('never broadens access for archived or unknown Project IDs', async () => {
      const { alpha, archived } = fixture;
      const onlyIneligible = await service.getAssetLibraryPage({ projectIds: [archived.id, 999999] });
      expect(onlyIneligible.filters.projectIds).toEqual(ascending([archived.id, 999999]));
      expect(onlyIneligible.total).toBe(0);
      expect(onlyIneligible.slideshowSequence).toEqual([]);
      expect(onlyIneligible.extensionOptions).toEqual([]);
      expect(onlyIneligible.projectOptions.map((option) => option.id)).not.toContain(archived.id);

      const mixed = await service.getAssetLibraryPage({ projectIds: [alpha.id, archived.id] });
      expect(await ids(mixed)).toEqual(pick('a1', 'a2', 'a3'));
      expect(mixed.filters.projectIds).toEqual(ascending([alpha.id, archived.id]));

      const malformed = await service.getAssetLibraryPage({ projectIds: ['0', '-1', 'x', '1,2', 1.5] });
      expect(malformed.filters.projectIds).toEqual([]);
    });

    it('keeps unrestricted behavior for omitted or empty Project/Type selections', async () => {
      const baseline = await service.getAssetLibraryPage({ pageSize: 'all' });
      const empty = await service.getAssetLibraryPage({ projectIds: [], projectTypes: [], pageSize: 'all' });

      expect(await ids(baseline)).toEqual(pick('a1', 'a2', 'a3', 'b1', 'b2', 'd1', 'g1', 'g2'));
      expect(await ids(empty)).toEqual(await ids(baseline));
      expect(empty.total).toBe(8);
      expect(extensionValues(empty)).toEqual(['cbz', 'jpg', 'mp4', 'png', 'webp']);
      expect(empty.filters).toMatchObject({ projectId: null, projectIds: [], projectTypes: [] });
    });
  });
});
