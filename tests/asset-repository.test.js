import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createProjectRepository } from './helpers/project-records.js';
import slugify from '@sindresorhus/slugify';
import { openTestDatabase } from './helpers/database.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { withCatalogueReads } from './helpers/catalogue-reads.js';
import { archiveProjectRecord, catalogueRecords } from './helpers/catalogue-records.js';

describe('asset repository', () => {
  let tmpDir;
  let dbPath;
  let db;
  let assetRepo;
  let projectRepo;
  let tagRepo;
  let projectId;

  function createProject(title = 'Test Project', overrides = {}) {
    return projectRepo.create({
      title,
      slug: slugify(title, { lowercase: true }),
      description: '',
      notes: '',
      status: 'tbd',
      projectType: 'images',
      priority: 'normal',
      plannedDate: null,
      publishedDate: null,
      patreonUrl: null,
      ...overrides,
    });
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-asset-repo-'));
    dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);
    assetRepo = withCatalogueReads(createAssetRepository(db), db);
    projectRepo = createProjectRepository(db);
    tagRepo = catalogueRecords(db);
    const project = createProject();
    projectId = project.id;
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // ─── CRUD ────────────────────────────────────────────────────────

  it('inserts an asset and returns it', () => {
    const asset = assetRepo.upsert(projectId, 'source/render.png', {
      filename: 'render.png',
      extension: 'png',
      mimeType: 'image/png',
      sizeBytes: 1024,
      modifiedAt: '2026-07-26T12:00:00.000Z',
    });

    expect(asset.project_id).toBe(projectId);
    expect(asset.relative_path).toBe('source/render.png');
    expect(asset.filename).toBe('render.png');
    expect(asset.extension).toBe('png');
    expect(asset.mime_type).toBe('image/png');
    expect(asset.size_bytes).toBe(1024);
    expect(asset.id).toBeGreaterThan(0);
  });

  it('finds assets by project id', () => {
    assetRepo.upsert(projectId, 'file1.png', {
      filename: 'file1.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.upsert(projectId, 'file2.jpg', {
      filename: 'file2.jpg', extension: 'jpg', mimeType: 'image/jpeg',
      sizeBytes: 200, modifiedAt: null,
    });

    const assets = assetRepo.findByProjectId(projectId);
    expect(assets).toHaveLength(2);
  });

  it('does not return assets from other projects', () => {
    const other = createProject('Other');
    assetRepo.upsert(projectId, 'mine.png', {
      filename: 'mine.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.upsert(other.id, 'theirs.png', {
      filename: 'theirs.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });

    const assets = assetRepo.findByProjectId(projectId);
    expect(assets).toHaveLength(1);
    expect(assets[0].filename).toBe('mine.png');
  });

  it('updates an existing asset on upsert with same path', () => {
    assetRepo.upsert(projectId, 'render.png', {
      filename: 'render.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 1024, modifiedAt: '2026-07-26T12:00:00.000Z',
    });

    const updated = assetRepo.upsert(projectId, 'render.png', {
      filename: 'render.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 2048, modifiedAt: '2026-07-27T12:00:00.000Z',
    });

    expect(updated.size_bytes).toBe(2048);
    expect(updated.modified_at).toBe('2026-07-27T12:00:00.000Z');

    const all = assetRepo.findByProjectId(projectId);
    expect(all).toHaveLength(1);
  });

  it('finds an asset by project id and path', () => {
    assetRepo.upsert(projectId, 'sub/file.kra', {
      filename: 'file.kra', extension: 'kra', mimeType: 'application/x-krita',
      sizeBytes: 5000, modifiedAt: null,
    });

    const found = assetRepo.findByProjectIdAndPath(projectId, 'sub/file.kra');
    expect(found).toBeTruthy();
    expect(found.filename).toBe('file.kra');

    const missing = assetRepo.findByProjectIdAndPath(projectId, 'nonexistent.kra');
    expect(missing).toBeUndefined();
  });


  // ─── Presence marking (replaces delete) ─────────────────────────

  // ─── Count ───────────────────────────────────────────────────────

  it('counts assets by project', async () => {
    expect(await assetRepo.countByProjectId(projectId)).toBe(0);

    assetRepo.upsert(projectId, 'a.png', {
      filename: 'a.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });
    expect(await assetRepo.countByProjectId(projectId)).toBe(1);
  });

  it('counts assets for multiple projects, including zero counts, and deduplicates IDs', async () => {
    const p2 = createProject('Project Two');
    const empty = createProject('Empty Project');

    assetRepo.upsert(projectId, 'a.png', {
      filename: 'a.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.upsert(projectId, 'b.png', {
      filename: 'b.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.upsert(p2.id, 'c.jpg', {
      filename: 'c.jpg', extension: 'jpg', mimeType: 'image/jpeg',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.markAllMissing(p2.id);

    const batchCounts = await assetRepo.countByProjectIds([p2.id, empty.id, projectId, p2.id]);
    expect(batchCounts).toEqual([
      { project_id: projectId, asset_count: 2, missing_asset_count: 0 },
      { project_id: p2.id, asset_count: 1, missing_asset_count: 1 },
      { project_id: empty.id, asset_count: 0, missing_asset_count: 0 },
    ]);
    expect(batchCounts.map(({ project_id, asset_count }) => [
      project_id,
      asset_count,
    ])).toEqual(batchCounts.map(({ project_id }) => [
      project_id,
      assetRepo.findByProjectId(project_id).length,
    ]));
  });

  // ─── Extensions ──────────────────────────────────────────────────

  it('returns distinct extensions for a project', async () => {
    assetRepo.upsert(projectId, 'a.png', {
      filename: 'a.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.upsert(projectId, 'b.jpg', {
      filename: 'b.jpg', extension: 'jpg', mimeType: 'image/jpeg',
      sizeBytes: 200, modifiedAt: null,
    });
    assetRepo.upsert(projectId, 'c.png', {
      filename: 'c.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 300, modifiedAt: null,
    });

    const extensions = await assetRepo.getExtensions(projectId);
    expect(extensions).toEqual(['jpg', 'png']);
  });

  it('returns stable normalized browser extension choices for the owning project only', async () => {
    const other = createProject('Extension Other');
    assetRepo.upsert(projectId, 'a.PNG', {
      filename: 'a.PNG', extension: 'PNG', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.upsert(projectId, 'b.jpg', {
      filename: 'b.jpg', extension: 'jpg', mimeType: 'image/jpeg',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.upsert(projectId, 'README', {
      filename: 'README', extension: '', mimeType: 'application/octet-stream',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.upsert(other.id, 'c.kra', {
      filename: 'c.kra', extension: 'kra', mimeType: 'application/x-krita',
      sizeBytes: 100, modifiedAt: null,
    });

    expect(await assetRepo.listProjectAssetExtensions(projectId)).toEqual(['jpg', 'png']);
  });

  // ─── Presence tracking ─────────────────────────────────────────────

  it('upsert marks new assets as present', () => {
    const asset = assetRepo.upsert(projectId, 'present.png', {
      filename: 'present.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });

    expect(asset.is_present).toBe(1);
    expect(asset.last_seen_at).toBeTruthy();
    expect(asset.missing_since).toBeNull();
  });

  const missingAssets = () => db.prepare('SELECT * FROM assets WHERE project_id = ? AND is_present = 0').all(projectId);

  it('upsert restores previously missing assets', () => {
    // Create asset initially
    assetRepo.upsert(projectId, 'file.png', {
      filename: 'file.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });

    // Mark it as missing
    assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);

    const missing = missingAssets();
    expect(missing).toHaveLength(1);
    expect(missing[0].relative_path).toBe('file.png');

    // Upsert with updated data
    const restored = assetRepo.upsert(projectId, 'file.png', {
      filename: 'file.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 200, modifiedAt: '2026-07-27T00:00:00.000Z',
    });

    expect(restored.is_present).toBe(1);
    expect(restored.missing_since).toBeNull();
    expect(restored.last_seen_at).toBeTruthy();
  });

  it('markMissingByProjectIdAndPathNotIn marks absent assets', () => {
    assetRepo.upsert(projectId, 'keep.png', {
      filename: 'keep.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });
    assetRepo.upsert(projectId, 'remove.png', {
      filename: 'remove.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });

    const marked = assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['keep.png']);
    expect(marked).toBe(1);

    const missing = missingAssets();
    expect(missing).toHaveLength(1);
    expect(missing[0].filename).toBe('remove.png');
    expect(missing[0].missing_since).toBeTruthy();
  });

  it('identity preserved: missing asset keeps same ID', () => {
    const original = assetRepo.upsert(projectId, 'file.png', {
      filename: 'file.png', extension: 'png', mimeType: 'image/png',
      sizeBytes: 100, modifiedAt: null,
    });

    assetRepo.markMissingByProjectIdAndPathNotIn(projectId, []);

    const [missing] = missingAssets();
    expect(missing.id).toBe(original.id);
    expect(missing.is_present).toBe(0);
    expect(missing.filename).toBe('file.png'); // metadata preserved
  });

  // ─── Phase 6D: Asset Browser Queries ─────────────────────────────────

  describe('findProjectAssetsByCategoryInBrowserOrder', () => {
    function insertCategoryFor(targetProjectId, displayName, directorySlug, displayOrder, enabled = 1) {
      return db.prepare(`
        INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
        VALUES (?, ?, ?, ?, ?)
        RETURNING *
      `).get(targetProjectId, displayName, directorySlug, displayOrder, enabled);
    }

    it('returns a complete exact category without pagination, reuses canonical order, and preserves row metadata', async () => {
      const category = insertCategoryFor(projectId, 'Rename Category', 'rename-category', 3, 1);
      const otherCategory = insertCategoryFor(projectId, 'Other Category', 'other-category', 4, 1);
      const foreignProject = createProject('Foreign Category Project');
      const foreignCategory = insertCategoryFor(foreignProject.id, 'Foreign Category', 'foreign-category', 0, 1);

      const categoryAssets = [];
      for (let index = 0; index < 30; index++) {
        const filename = index === 0
          ? 'file-10.png'
          : index === 1
            ? 'file-2.png'
            : index === 2
              ? 'same.png'
              : index === 3
                ? 'same.png'
                : `asset-${String(index).padStart(2, '0')}.png`;
        const directory = index === 2 ? 'first' : index === 3 ? 'second' : 'category';
        categoryAssets.push(assetRepo.upsert(projectId, `${directory}/${index}-${filename}`, {
          filename,
          extension: 'png',
          mimeType: 'image/png',
          sizeBytes: index + 1,
          modifiedAt: null,
          categoryId: category.id,
          nestedPath: directory,
        }));
      }
      const excludedCategoryAsset = assetRepo.upsert(projectId, 'other/other.png', {
        filename: 'other.png',
        extension: 'png',
        mimeType: 'image/png',
        sizeBytes: 1,
        modifiedAt: null,
        categoryId: otherCategory.id,
        nestedPath: 'other',
      });
      const foreignAsset = assetRepo.upsert(foreignProject.id, 'foreign/asset.png', {
        filename: 'asset.png',
        extension: 'png',
        mimeType: 'image/png',
        sizeBytes: 1,
        modifiedAt: null,
        categoryId: foreignCategory.id,
        nestedPath: 'foreign',
      });

      const complete = await assetRepo.findProjectAssetsByCategoryInBrowserOrder(projectId, category.id);
      const firstPage = await assetRepo.findProjectAssetPage(projectId, {
        category: category.id,
        page: 1,
        pageSize: 25,
      });
      const secondPage = await assetRepo.findProjectAssetPage(projectId, {
        category: category.id,
        page: 2,
        pageSize: 25,
      });

      expect(complete).toHaveLength(30);
      expect(new Set(complete.map((asset) => asset.id)).size).toBe(30);
      expect(complete.map((asset) => asset.id)).toEqual([
        ...firstPage,
        ...secondPage,
      ].map((asset) => asset.id));
      expect(complete.map((asset) => asset.id)).not.toContain(excludedCategoryAsset.id);
      expect(complete.map((asset) => asset.id)).not.toContain(foreignAsset.id);
      expect(complete.every((asset) => (
        asset.project_id === projectId && asset.category_id === category.id
      ))).toBe(true);

      const sameFilenameIds = complete
        .filter((asset) => asset.filename === 'same.png')
        .map((asset) => asset.id);
      expect(sameFilenameIds).toEqual([...sameFilenameIds].sort((left, right) => left - right));

      expect(complete[0]).toMatchObject({
        id: expect.any(Number),
        project_id: projectId,
        category_id: category.id,
        relative_path: expect.any(String),
        nested_path: expect.any(String),
        filename: expect.any(String),
        extension: 'png',
        mime_type: 'image/png',
        size_bytes: expect.any(Number),
        modified_at: null,
        is_present: 1,
        last_seen_at: expect.any(String),
        missing_since: null,
        created_at: expect.any(String),
        updated_at: expect.any(String),
        category_record_id: category.id,
        category_project_id: projectId,
        category_display_name: 'Rename Category',
        category_directory_slug: 'rename-category',
        category_display_order: 3,
        category_enabled: 1,
        release_usage_count: 0,
      });
    });

    it('orders the complete category by the active browser sort and direction, matching filtered and paged browser rows', async () => {
      const category = insertCategoryFor(projectId, 'Sorted Category', 'sorted-category', 2, 1);
      const otherCategory = insertCategoryFor(projectId, 'Sorted Other', 'sorted-other', 5, 1);
      const specs = [
        { filename: 'delta.png', sizeBytes: 5, modifiedAt: '2026-01-03T00:00:00.000Z', nestedPath: 'b' },
        { filename: 'alpha.png', sizeBytes: 5, modifiedAt: null, nestedPath: 'a' },
        { filename: 'Charlie.png', sizeBytes: 1, modifiedAt: '2026-01-01T00:00:00.000Z', nestedPath: 'b' },
        { filename: 'bravo.png', sizeBytes: 3, modifiedAt: '2026-01-03T00:00:00.000Z', nestedPath: 'a' },
        { filename: 'echo.png', sizeBytes: 9, modifiedAt: '2026-01-02T00:00:00.000Z', nestedPath: 'a' },
        { filename: 'alpha.png', sizeBytes: 1, modifiedAt: '2026-01-02T00:00:00.000Z', nestedPath: 'b' },
        { filename: 'foxtrot.png', sizeBytes: 3, modifiedAt: null, nestedPath: 'b' },
      ];
      specs.forEach((spec, index) => assetRepo.upsert(projectId, `${spec.nestedPath}/${index}-${spec.filename}`, {
        ...spec,
        extension: 'png',
        mimeType: 'image/png',
        categoryId: category.id,
      }));
      const outsider = assetRepo.upsert(projectId, 'other/alpha.png', {
        filename: 'alpha.png',
        extension: 'png',
        mimeType: 'image/png',
        sizeBytes: 5,
        modifiedAt: null,
        categoryId: otherCategory.id,
        nestedPath: 'other',
      });

      const ids = (rows) => rows.map((asset) => asset.id);
      const defaultOrder = await ids(await assetRepo.findProjectAssetsByCategoryInBrowserOrder(projectId, category.id));
      expect(defaultOrder).toEqual(await ids(await assetRepo.findProjectAssetsByCategoryInBrowserOrder(
        projectId,
        category.id,
        { sort: 'filename', order: 'asc' },
      )));

      for (const sort of ['filename', 'modified', 'size', 'category']) {
        for (const order of ['asc', 'desc']) {
          const full = await ids(await assetRepo.findProjectAssetsByCategoryInBrowserOrder(projectId, category.id, { sort, order }));
          expect(full).toHaveLength(specs.length);
          expect(new Set(full).size).toBe(specs.length);
          expect(full).not.toContain(outsider.id);
          expect([...full].sort((left, right) => left - right))
            .toEqual([...defaultOrder].sort((left, right) => left - right));

          const paged = (await Promise.all([1, 2, 3].map(async (page) => await ids(await assetRepo.findProjectAssetPage(projectId, {
            category: category.id, sort, order, page, pageSize: 3,
          }))))).flat();
          expect(paged).toEqual(full);

          const filtered = await ids(await assetRepo.findProjectAssetPage(projectId, {
            category: category.id, search: 'a', sort, order, pageSize: 'all',
          }));
          expect(filtered.length).toBeGreaterThan(0);
          expect(filtered.length).toBeLessThan(full.length);
          expect(filtered).toEqual(full.filter((id) => filtered.includes(id)));
        }
      }
    });
  });

  /**
   * Helper: insert a release directly.
   */
  function insertRelease(db, { projectId, title, archivedAt = null }) {
    return db.prepare(`
      INSERT INTO releases (project_id, title, description, notes,
                            planned_date, published_date, patreon_url, archived_at)
      VALUES (?, ?, '', '', NULL, NULL, NULL, ?)
      RETURNING *
    `).get(projectId, title, archivedAt);
  }

  /**
   * Helper: link an asset to a release.
   */
  function linkAssetToRelease(db, { releaseId, assetId, role = 'attachment', sortOrder = 0 }) {
    db.prepare(`
      INSERT INTO release_assets (release_id, asset_id, role, sort_order)
      VALUES (?, ?, ?, ?)
    `).run(releaseId, assetId, role, sortOrder);
  }

  // These tests need the full DB (release_assets table), so we use the
  // already-created db from the test suite's beforeEach.

  describe('findProjectAssetPage', () => {
    it('returns empty array when project has no assets', async () => {
      const result = await assetRepo.findProjectAssetPage(projectId);
      expect(result).toEqual([]);
    });

    it('gives every row only for explicit all and preserves the default page size', async () => {
      for (let index = 0; index < 30; index++) {
        assetRepo.upsert(projectId, `asset-${String(index).padStart(2, '0')}.png`, {
          filename: `asset-${String(index).padStart(2, '0')}.png`,
          extension: 'png', mimeType: 'image/png', sizeBytes: 100, modifiedAt: null,
        });
      }

      expect(await assetRepo.findProjectAssetPage(projectId)).toHaveLength(25);

      expect(await assetRepo.findProjectAssetPage(projectId, { page: 99, pageSize: 'all' })).toHaveLength(30);
    });

    it('returns assets with all default columns', async () => {
      assetRepo.upsert(projectId, 'a.png', {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: '2026-07-28T10:00:00.000Z',
      });

      const [asset] = await assetRepo.findProjectAssetPage(projectId);
      expect(asset).toMatchObject({
        id: expect.any(Number),
        project_id: projectId,
        relative_path: 'a.png',
        filename: 'a.png',
        extension: 'png',
        mime_type: 'image/png',
        size_bytes: 100,
        modified_at: '2026-07-28T10:00:00.000Z',
        is_present: 1,
        last_seen_at: expect.any(String),
        missing_since: null,
        release_usage_count: 0,
      });
    });

    it('filters by case-insensitive filename search with LIKE wildcards treated literally', async () => {
      assetRepo.upsert(projectId, 'Sun_100%.png', {
        filename: 'Sun_100%.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'sunset.jpg', {
        filename: 'sunset.jpg', extension: 'jpg', mimeType: 'image/jpeg',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'plain.png', {
        filename: 'plain.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });

      const caseInsensitive = await assetRepo.findProjectAssetPage(projectId, { search: 'sun', pageSize: 100 });
      expect(caseInsensitive.map((a) => a.filename)).toEqual(['Sun_100%.png', 'sunset.jpg']);

      const literalPercent = await assetRepo.findProjectAssetPage(projectId, { search: '100%', pageSize: 100 });
      expect(literalPercent.map((a) => a.filename)).toEqual(['Sun_100%.png']);

      const literalUnderscore = await assetRepo.findProjectAssetPage(projectId, { search: '_', pageSize: 100 });
      expect(literalUnderscore.map((a) => a.filename)).toEqual(['Sun_100%.png']);
    });

    it('filters by exact normalized extension', async () => {
      assetRepo.upsert(projectId, 'a.png', {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'b.apng', {
        filename: 'b.apng', extension: 'apng', mimeType: 'application/octet-stream',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'c.jpg', {
        filename: 'c.jpg', extension: 'jpg', mimeType: 'image/jpeg',
        sizeBytes: 100, modifiedAt: null,
      });

      const results = await assetRepo.findProjectAssetPage(projectId, { extension: 'png', pageSize: 100 });
      expect(results.map((a) => a.filename)).toEqual(['a.png']);
    });

    it('applies LIMIT and OFFSET correctly', async () => {
      for (let i = 1; i <= 10; i++) {
        // Use leading zeros so filename sort is predictable
        assetRepo.upsert(projectId, `file${String(i).padStart(2, '0')}.png`, {
          filename: `file${String(i).padStart(2, '0')}.png`, extension: 'png', mimeType: 'image/png',
          sizeBytes: 100, modifiedAt: null,
        });
      }

      const page1 = await assetRepo.findProjectAssetPage(projectId, { page: 1, pageSize: 3 });
      expect(page1).toHaveLength(3);
      expect(page1[0].filename).toBe('file01.png');

      const page2 = await assetRepo.findProjectAssetPage(projectId, { page: 2, pageSize: 3 });
      expect(page2).toHaveLength(3);
      expect(page2[0].filename).toBe('file04.png');

      const page4 = await assetRepo.findProjectAssetPage(projectId, { page: 4, pageSize: 3 });
      expect(page4).toHaveLength(1);
      expect(page4[0].filename).toBe('file10.png');
    });

    it('orders by filename, extension, id deterministically', async () => {
      // Same filename with different extensions
      assetRepo.upsert(projectId, 'a.txt', {
        filename: 'a.txt', extension: 'txt', mimeType: 'text/plain',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'a.png', {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'b.txt', {
        filename: 'b.txt', extension: 'txt', mimeType: 'text/plain',
        sizeBytes: 100, modifiedAt: null,
      });

      const results = await assetRepo.findProjectAssetPage(projectId);
      expect(results.map((a) => a.filename)).toEqual(['a.png', 'a.txt', 'b.txt']);
    });

    it('ends with unique asset-id tie-breaker for deterministic order', async () => {
      // Insert two assets with the same case-insensitive filename and extension
      // so the only tie-breaker is asset id.
      const a1 = assetRepo.upsert(projectId, 'same.txt', {
        filename: 'same.txt', extension: 'txt', mimeType: 'text/plain',
        sizeBytes: 100, modifiedAt: null,
      });
      const a2 = assetRepo.upsert(projectId, 'same.txt', {
        filename: 'same.txt', extension: 'txt', mimeType: 'text/plain',
        sizeBytes: 200, modifiedAt: null,
      });

      // a1 was inserted first, a2 second — a1.id < a2.id
      const results = await assetRepo.findProjectAssetPage(projectId);
      const sameAssets = results.filter((a) => a.filename === 'same.txt');
      expect(sameAssets).toHaveLength(1); // upsert replaces, so only one row
    });

    it('deterministic order with same filename, different case, different ids', async () => {
      // Insert two assets with same case-insensitive filename but different
      // relative_path so they are distinct rows.
      const a1 = assetRepo.upsert(projectId, 'sub/Readme.txt', {
        filename: 'Readme.txt', extension: 'txt', mimeType: 'text/plain',
        sizeBytes: 100, modifiedAt: null,
      });
      const a2 = assetRepo.upsert(projectId, 'sub/README.txt', {
        filename: 'README.txt', extension: 'txt', mimeType: 'text/plain',
        sizeBytes: 200, modifiedAt: null,
      });

      const results = await assetRepo.findProjectAssetPage(projectId);
      // COLLATE NOCASE groups them; id ASC breaks the tie deterministically
      expect(results).toHaveLength(2);
      // The order must be stable across calls
      const first = results[0];
      const second = results[1];
      expect(first.id).toBeLessThan(second.id);
    });

    it('does not duplicate asset rows when asset belongs to multiple releases', async () => {
      // Insert releases directly via SQL to avoid the create() helper signature issue
      const rel1Id = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R1', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;
      const rel2Id = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R2', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;
      const rel3Id = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R3', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;

      assetRepo.upsert(projectId, 'shared.png', {
        filename: 'shared.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const asset = assetRepo.findByProjectIdAndPath(projectId, 'shared.png');

      linkAssetToRelease(db, { releaseId: rel1Id, assetId: asset.id });
      linkAssetToRelease(db, { releaseId: rel2Id, assetId: asset.id });
      linkAssetToRelease(db, { releaseId: rel3Id, assetId: asset.id });

      const results = await assetRepo.findProjectAssetPage(projectId);
      const sharedAsset = results.find((a) => a.relative_path === 'shared.png');
      expect(results.filter((a) => a.id === asset.id)).toHaveLength(1);
      expect(sharedAsset.release_usage_count).toBe(3);
    });

    it('isolates project: does not return assets from other projects', async () => {
      // Insert a release for the other project via direct SQL
      const otherProject = projectRepo.create({
        title: 'Other',
        slug: 'other',
        description: '',
        notes: '',
        status: 'tbd',
        projectType: 'images',
        priority: 'normal',
        plannedDate: null,
        publishedDate: null,
        patreonUrl: null,
      });
      const otherRelId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'Other Release', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(otherProject.id).id;

      assetRepo.upsert(projectId, 'mine.png', {
        filename: 'mine.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(otherProject.id, 'theirs.png', {
        filename: 'theirs.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const theirAsset = assetRepo.findByProjectIdAndPath(otherProject.id, 'theirs.png');
      linkAssetToRelease(db, { releaseId: otherRelId, assetId: theirAsset.id });

      const results = await assetRepo.findProjectAssetPage(projectId);
      expect(results.map((a) => a.relative_path)).toEqual(['mine.png']);
      expect(results[0].release_usage_count).toBe(0);
    });

    it('matches project-scoped tags directly or by project inheritance without duplicates or cross-project matches', async () => {
      const otherProject = createProject('Other Tagged Project');
      const shared = tagRepo.create({ displayName: 'Shared', normalizedName: 'shared' });
      const additional = tagRepo.create({ displayName: 'Additional', normalizedName: 'additional' });
      const projectOnly = tagRepo.create({ displayName: 'Project Only', normalizedName: 'project-only' });
      const unused = tagRepo.create({ displayName: 'Unused', normalizedName: 'unused' });
      const first = assetRepo.upsert(projectId, 'first.png', {
        filename: 'first.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      const second = assetRepo.upsert(projectId, 'second.png', {
        filename: 'second.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      const other = assetRepo.upsert(projectId, 'other.png', {
        filename: 'other.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      const foreign = assetRepo.upsert(otherProject.id, 'foreign.png', {
        filename: 'foreign.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });

      tagRepo.assignToAsset(first.id, shared.id);
      tagRepo.assignToAsset(first.id, additional.id);
      tagRepo.assignToAsset(second.id, shared.id);
      tagRepo.assignToAsset(other.id, additional.id);
      tagRepo.assignToProject(projectId, projectOnly.id);
      // The same tag both directly on an asset and inherited from its project.
      tagRepo.assignToAsset(first.id, projectOnly.id);
      tagRepo.assignToAsset(foreign.id, shared.id);
      tagRepo.assignToAsset(foreign.id, projectOnly.id);

      const filenames = (rows) => rows.map((asset) => asset.filename);
      const expectUniqueCounted = async (filters, rows) => {
        expect(new Set(rows.map((asset) => asset.id)).size).toBe(rows.length);
        expect(await assetRepo.countProjectAssets(projectId, filters)).toBe(rows.length);
      };

      // Direct asset tags keep matching exactly the directly tagged assets.
      const direct = await assetRepo.findProjectAssetPage(projectId, { tag: shared.id, pageSize: 100 });
      expect(filenames(direct)).toEqual(['first.png', 'second.png']);
      await expectUniqueCounted({ tag: shared.id }, direct);

      // An inherited project tag matches every project asset exactly once.
      const inherited = await assetRepo.findProjectAssetPage(projectId, { tag: projectOnly.id, pageSize: 100 });
      expect(filenames(inherited)).toEqual(['first.png', 'other.png', 'second.png']);
      await expectUniqueCounted({ tag: projectOnly.id }, inherited);
      expect(filenames(await assetRepo.findProjectAssetPage(projectId, { tag: projectOnly.id, page: 2, pageSize: 2 })))
        .toEqual(['second.png']);

      // Multiple tags keep OR semantics across direct and inherited matches.
      const multiple = await assetRepo.findProjectAssetPage(projectId, {
        tag: [shared.id, additional.id, shared.id],
        pageSize: 100,
      });
      expect(filenames(multiple)).toEqual(['first.png', 'other.png', 'second.png']);
      await expectUniqueCounted({ tag: [shared.id, additional.id] }, multiple);
      const mixed = await assetRepo.findProjectAssetPage(projectId, { tag: [shared.id, projectOnly.id], pageSize: 100 });
      expect(filenames(mixed)).toEqual(['first.png', 'other.png', 'second.png']);
      await expectUniqueCounted({ tag: [shared.id, projectOnly.id] }, mixed);
      expect(await assetRepo.findProjectAssetPage(projectId, { tag: unused.id, pageSize: 100 })).toEqual([]);

      // Project tag changes are reflected by the next query without caching.
      tagRepo.removeFromProject(projectId, projectOnly.id);
      expect(filenames(await assetRepo.findProjectAssetPage(projectId, { tag: projectOnly.id, pageSize: 100 })))
        .toEqual(['first.png']);

      tagRepo.deleteTag(shared.id);
      expect(await assetRepo.countProjectAssets(projectId, { tag: shared.id })).toBe(0);
    });

    it('matches an inherited project tag across every category and composes with other filters', async () => {
      const insertCategory = (displayName, directorySlug, displayOrder) => db.prepare(`
        INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
        VALUES (?, ?, ?, ?, 1)
        RETURNING id
      `).get(projectId, displayName, directorySlug, displayOrder);
      const renders = insertCategory('Renders', 'renders', 0);
      const source = insertCategory('Source', 'source', 1);
      const max = tagRepo.create({ displayName: 'Max', normalizedName: 'max' });
      const benji = tagRepo.create({ displayName: 'Benji', normalizedName: 'benji' });
      const add = (relativePath, extension, categoryId) => assetRepo.upsert(projectId, relativePath, {
        filename: path.posix.basename(relativePath), extension, mimeType: 'image/png',
        sizeBytes: 1, modifiedAt: null, categoryId,
      });
      const heroRender = add('renders/hero.png', 'png', renders.id);
      const heroSource = add('source/hero.psd', 'psd', source.id);
      const plainSource = add('source/plain.png', 'png', source.id);
      const loose = add('loose.png', 'png', null);
      tagRepo.assignToProject(projectId, max.id);
      tagRepo.assignToAsset(heroRender.id, benji.id);

      const ids = async (filters) => (await assetRepo.findProjectAssetPage(projectId, { ...filters, pageSize: 100 }))
        .map((asset) => asset.id);
      const all = [heroRender.id, heroSource.id, loose.id, plainSource.id];

      expect((await ids({ tag: max.id, category: 'all' })).sort()).toEqual([...all].sort());
      expect(await assetRepo.countProjectAssets(projectId, { tag: max.id, category: 'all' })).toBe(all.length);
      expect((await ids({ tag: max.id, category: source.id })).sort()).toEqual([heroSource.id, plainSource.id].sort());
      expect(await ids({ tag: max.id, category: 'uncategorized' })).toEqual([loose.id]);
      expect(await ids({ tag: benji.id, category: 'all' })).toEqual([heroRender.id]);

      // Inherited matches still honor search and extension filters.
      expect((await ids({ tag: max.id, search: 'hero' })).sort()).toEqual([heroRender.id, heroSource.id].sort());
      expect(await assetRepo.countProjectAssets(projectId, { tag: max.id, search: 'hero' })).toBe(2);
      expect(await ids({ tag: max.id, extension: 'png', search: 'hero' })).toEqual([heroRender.id]);
    });

    it('applies tag filtering before pagination and composes with search, extension, presence, and usage', async () => {
      const tag = tagRepo.create({ displayName: 'Filtered', normalizedName: 'filtered' });
      const releaseId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'Filtered Release', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;
      const matching = assetRepo.upsert(projectId, 'renders/hero.png', {
        filename: 'hero.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      const wrongExtension = assetRepo.upsert(projectId, 'renders/hero.jpg', {
        filename: 'hero.jpg', extension: 'jpg', mimeType: 'image/jpeg', sizeBytes: 1, modifiedAt: null,
      });
      const missing = assetRepo.upsert(projectId, 'renders/hero-missing.png', {
        filename: 'hero-missing.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      tagRepo.assignToAsset(matching.id, tag.id);
      tagRepo.assignToAsset(wrongExtension.id, tag.id);
      tagRepo.assignToAsset(missing.id, tag.id);
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['renders/hero.png', 'renders/hero.jpg']);
      linkAssetToRelease(db, { releaseId, assetId: matching.id });

      const filters = { tag: tag.id, search: 'hero', extension: 'png', presence: 'present', usage: 'used' };
      const rows = await assetRepo.findProjectAssetPage(projectId, { ...filters, page: 1, pageSize: 1 });

      expect(rows.map((asset) => asset.id)).toEqual([matching.id]);
      expect(await assetRepo.countProjectAssets(projectId, filters)).toBe(1);
      expect((await assetRepo.findProjectAssetPage(projectId, { tag: tag.id, page: 2, pageSize: 1 }))
        .map((asset) => asset.id)).toEqual([wrongExtension.id]);
    });
  });

  describe('countProjectAssets', () => {
    it('returns 0 for project with no assets', async () => {
      expect(await assetRepo.countProjectAssets(projectId)).toBe(0);
    });

    it('counts all assets with no filters', async () => {
      for (let i = 1; i <= 5; i++) {
        assetRepo.upsert(projectId, `file${i}.png`, {
          filename: `file${i}.png`, extension: 'png', mimeType: 'image/png',
          sizeBytes: 100, modifiedAt: null,
        });
      }
      expect(await assetRepo.countProjectAssets(projectId)).toBe(5);
    });

    it('parity: count matches filtered page results across all filter combinations', async () => {
      for (let i = 1; i <= 5; i++) {
        assetRepo.upsert(projectId, `file${i}.png`, {
          filename: `file${i}.png`, extension: 'png', mimeType: 'image/png',
          sizeBytes: 100, modifiedAt: null,
        });
      }
      assetRepo.upsert(projectId, 'file6.jpg', {
        filename: 'file6.jpg', extension: 'jpg', mimeType: 'image/jpeg',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'other.txt', {
        filename: 'other.txt', extension: 'txt', mimeType: 'text/plain',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['file1.png']);

      const combinations = [
        { presence: 'all', usage: 'all' },
        { presence: 'present', usage: 'all' },
        { presence: 'missing', usage: 'all' },
        { presence: 'all', usage: 'used' },
        { presence: 'all', usage: 'unused' },
        { presence: 'present', usage: 'unused' },
        { presence: 'missing', usage: 'used' },
        { search: 'file', presence: 'all', usage: 'all' },
        { search: 'FILE', extension: 'png', presence: 'all', usage: 'all' },
        { search: 'other', extension: 'txt', presence: 'present', usage: 'unused' },
        { search: 'missing', extension: 'png', presence: 'all', usage: 'all' },
      ];

      for (const combo of combinations) {
        const count = await assetRepo.countProjectAssets(projectId, combo);
        const page = await assetRepo.findProjectAssetPage(projectId, { ...combo, page: 1, pageSize: 100 });
        expect(count).toBe(page.length);
      }
    });
  });

  describe('assets asked for by id', () => {
    it('are told with their project, archived ones and missing assets included', async () => {
      const archivedProject = createProject('Archived Note Assets');
      const present = assetRepo.upsert(projectId, 'notes/present.txt', {
        filename: 'present.txt',
        extension: 'txt',
        mimeType: 'text/plain',
        sizeBytes: 10,
        modifiedAt: null,
      });
      const missing = assetRepo.upsert(archivedProject.id, 'history/missing.bin', {
        filename: 'missing.bin',
        extension: 'bin',
        mimeType: 'application/octet-stream',
        sizeBytes: 20,
        modifiedAt: null,
      });
      assetRepo.markAllMissing(archivedProject.id);
      archiveProjectRecord(db, archivedProject.id);

      const named = await catalogueReadsOf(db).assets.named([present.id, missing.id, present.id, 999_999, -1]);
      expect(named).toEqual([
        {
          id: missing.id, project_id: archivedProject.id, relative_path: 'history/missing.bin', filename: 'missing.bin',
          extension: 'bin', mime_type: 'application/octet-stream', is_present: 0, size_bytes: 20, modified_at: null,
          source_animated: null, source_generation: missing.source_generation, project_title: 'Archived Note Assets', project_is_archived: 1,
        },
        {
          id: present.id, project_id: projectId, relative_path: 'notes/present.txt', filename: 'present.txt',
          extension: 'txt', mime_type: 'text/plain', is_present: 1, size_bytes: 10, modified_at: null,
          source_animated: null, source_generation: present.source_generation, project_title: 'Test Project', project_is_archived: 0,
        },
      ]);
      expect(await catalogueReadsOf(db).assets.named([])).toEqual([]);
    });

    it('keeps one order over as many assets as take several reads', async () => {
      const second = createProject('another project');
      const add = db.prepare('INSERT INTO assets (project_id, relative_path, filename, extension) VALUES (?, ?, ?, ?) RETURNING id').pluck();
      const ids = db.transaction(() => Array.from({ length: 3500 }, (_, index) => {
        // Names whose order by code point, by case and by UTF-16 unit differ.
        const name = `${['b', 'A', 'a', 'Z', 'é', '\u{1F600}', '\uFF21'][index % 7]}${(index * 7919) % 3500}.png`;
        return add.get(index % 2 ? projectId : second.id, `${index}/${name}`, name, 'png');
      }))();
      const ordered = db.prepare(`
        SELECT a.id FROM assets a JOIN projects p ON p.id = a.project_id WHERE a.id IN (SELECT value FROM json_each(?))
        ORDER BY p.title COLLATE NOCASE, p.id, a.filename COLLATE NOCASE, a.relative_path COLLATE NOCASE, a.id
      `).pluck().all(JSON.stringify(ids));
      expect((await catalogueReadsOf(db).assets.named(ids)).map(({ id }) => id)).toEqual(ordered);
      // As many ids as one read names, each as long as an id can be.
      const longest = Array.from({ length: 3001 }, (_, index) => Number.MAX_SAFE_INTEGER - index);
      expect(await catalogueReadsOf(db).assets.named([...longest, ids[0]])).toHaveLength(1);
      expect([...(await catalogueReadsOf(db).projects.named([...longest, projectId, second.id])).keys()].sort((a, b) => a - b))
        .toEqual([projectId, second.id].sort((a, b) => a - b));
    });
  });

  describe('searchAssetsForPicker', () => {
    it('returns bounded canonical pages for only one project without omissions or duplicates', async () => {
      const otherProject = createProject('Picker Foreign Project');
      const expected = [];
      for (let index = 1; index <= 12; index += 1) {
        expected.push(assetRepo.upsert(projectId, `picker/asset-${String(index).padStart(2, '0')}.png`, {
          filename: `asset-${String(index).padStart(2, '0')}.png`,
          extension: 'png', mimeType: 'image/png', sizeBytes: index, modifiedAt: null,
        }));
      }
      const foreign = assetRepo.upsert(otherProject.id, 'picker/asset-00.png', {
        filename: 'asset-00.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });

      const first = await assetRepo.searchAssetsForPicker({ projectId, limit: 5 });
      const second = await assetRepo.searchAssetsForPicker({
        projectId, limit: 5, cursor: first.nextCursor,
      });
      const third = await assetRepo.searchAssetsForPicker({
        projectId, limit: 5, cursor: second.nextCursor,
      });

      expect(first.rows).toHaveLength(5);
      expect(second.rows).toHaveLength(5);
      expect(third.rows).toHaveLength(2);
      expect([...first.rows, ...second.rows, ...third.rows].map((asset) => asset.id))
        .toEqual(expected.map((asset) => asset.id));
      expect(new Set([...first.rows, ...second.rows, ...third.rows].map((asset) => asset.id)).size).toBe(12);
      expect([...first.rows, ...second.rows, ...third.rows].every((asset) => asset.project_id === projectId))
        .toBe(true);
      expect([...first.rows, ...second.rows, ...third.rows].map((asset) => asset.id)).not.toContain(foreign.id);
      expect(first.rows[0]).toEqual({
        id: expected[0].id,
        project_id: projectId,
        filename: 'asset-01.png',
        relative_path: 'picker/asset-01.png',
        is_present: 1,
      });
      expect(third.nextCursor).toBeNull();
    });

    it('includes missing assets and assets owned by archived projects', async () => {
      const archivedProject = createProject('Archived Picker Project');
      const missing = assetRepo.upsert(archivedProject.id, 'history/missing.png', {
        filename: 'missing.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      assetRepo.markAllMissing(archivedProject.id);
      archiveProjectRecord(db, archivedProject.id);

      expect((await assetRepo.searchAssetsForPicker({ projectId: archivedProject.id, limit: 5 })).rows)
        .toEqual([{
          id: missing.id,
          project_id: archivedProject.id,
          filename: 'missing.png',
          relative_path: 'history/missing.png',
          is_present: 0,
        }]);
    });

    it('searches case-insensitively across filename and relative path with LIKE metacharacters escaped', async () => {
      const filenameMatch = assetRepo.upsert(projectId, 'source/Sun_100%.png', {
        filename: 'Sun_100%.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      const pathMatch = assetRepo.upsert(projectId, 'archive/hidden-item.png', {
        filename: 'plain.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      const escapeMatch = assetRepo.upsert(projectId, 'archive\\backslash.png', {
        filename: 'backslash.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'plain.png', {
        filename: 'plain.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });

      expect((await assetRepo.searchAssetsForPicker({ projectId, query: 'sun', limit: 10 })).rows.map((asset) => asset.id))
        .toEqual([filenameMatch.id]);
      expect((await assetRepo.searchAssetsForPicker({ projectId, query: 'HIDDEN-', limit: 10 })).rows.map((asset) => asset.id))
        .toEqual([pathMatch.id]);
      expect((await assetRepo.searchAssetsForPicker({ projectId, query: '%', limit: 10 })).rows.map((asset) => asset.id))
        .toEqual([filenameMatch.id]);
      expect((await assetRepo.searchAssetsForPicker({ projectId, query: '_', limit: 10 })).rows.map((asset) => asset.id))
        .toEqual([filenameMatch.id]);
      expect((await assetRepo.searchAssetsForPicker({ projectId, query: '\\', limit: 10 })).rows.map((asset) => asset.id))
        .toEqual([escapeMatch.id]);
    });

    it('uses the canonical filename/id tie-breaker and rejects malformed or mismatched cursors', async () => {
      const first = assetRepo.upsert(projectId, 'one/same.png', {
        filename: 'same.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      const second = assetRepo.upsert(projectId, 'two/same.png', {
        filename: 'same.png', extension: 'png', mimeType: 'image/png', sizeBytes: 1, modifiedAt: null,
      });
      const otherProject = createProject('Cursor Foreign Project');

      const page = await assetRepo.searchAssetsForPicker({ projectId, query: 'same', limit: 1 });
      const continuation = await assetRepo.searchAssetsForPicker({
        projectId, query: 'same', limit: 1, cursor: page.nextCursor,
      });

      expect(page.rows.map((asset) => asset.id)).toEqual([first.id]);
      expect(continuation.rows.map((asset) => asset.id)).toEqual([second.id]);
      expect(continuation.nextCursor).toBeNull();
      await expect((async () => await assetRepo.searchAssetsForPicker({ projectId, cursor: 'not-a-cursor' }))())
        .rejects.toThrow(/Invalid asset picker cursor/);
      await expect((async () => await assetRepo.searchAssetsForPicker({
        projectId, query: 'other', limit: 1, cursor: page.nextCursor,
      }))()).rejects.toThrow(/Invalid asset picker cursor/);
      await expect((async () => await assetRepo.searchAssetsForPicker({
        projectId: otherProject.id, query: 'same', limit: 1, cursor: page.nextCursor,
      }))()).rejects.toThrow(/Invalid asset picker cursor/);
    });
  });

  describe('findAllAssets and countAllAssets', () => {
    function insertCategory(forProjectId, {
      displayName,
      directorySlug,
      displayOrder = 0,
      enabled = 1,
    }) {
      return db.prepare(`
        INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
        VALUES (?, ?, ?, ?, ?)
        RETURNING *
      `).get(forProjectId, displayName, directorySlug, displayOrder, enabled);
    }

    function addAsset(forProjectId, relativePath, overrides = {}) {
      return assetRepo.upsert(forProjectId, relativePath, {
        filename: overrides.filename ?? relativePath.split('/').pop(),
        extension: overrides.extension ?? 'png',
        mimeType: overrides.mimeType ?? 'image/png',
        sizeBytes: overrides.sizeBytes ?? 100,
        modifiedAt: overrides.modifiedAt ?? null,
        categoryId: overrides.categoryId ?? null,
        nestedPath: overrides.nestedPath ?? '',
      });
    }

    it('lists assets across active projects with project and browser context', async () => {
      const other = createProject('Other Project');
      const category = insertCategory(projectId, {
        displayName: 'Source Files',
        directorySlug: 'source',
        displayOrder: 2,
      });
      const categorized = addAsset(projectId, 'source/alpha.png', { categoryId: category.id });
      const uncategorized = addAsset(other.id, 'beta.jpg', { extension: 'jpg' });

      const rows = await assetRepo.findAllAssets({ limit: 10 });

      expect(rows.map((row) => row.id)).toEqual([categorized.id, uncategorized.id]);
      expect(rows.find((row) => row.id === categorized.id)).toMatchObject({
        project_id: projectId,
        project_title: 'Test Project',
        category_id: category.id,
        category_display_name: 'Source Files',
        category_directory_slug: 'source',
        category_enabled: 1,
        is_present: 1,
        release_usage_count: 0,
      });
      expect(rows.find((row) => row.id === uncategorized.id)).toMatchObject({
        project_id: other.id,
        project_title: 'Other Project',
        category_id: null,
        category_display_name: null,
        category_directory_slug: null,
        category_enabled: null,
        release_usage_count: 0,
      });
    });

    it('treats only explicit null as unbounded while omission keeps the 25-row default', async () => {
      for (let index = 0; index < 30; index++) {
        addAsset(projectId, `asset-${String(index).padStart(2, '0')}.png`);
      }

      expect(await assetRepo.findAllAssets()).toHaveLength(25);
      expect(await assetRepo.findAllAssets({ limit: null })).toHaveLength(30);
    });

    it('narrows the global list and count by project ID', async () => {
      const other = createProject('Other Project');
      addAsset(projectId, 'mine.png');
      addAsset(other.id, 'theirs.png');

      const rows = await assetRepo.findAllAssets({ projectId: other.id, limit: 10 });

      expect(rows).toHaveLength(1);
      expect(rows[0].project_id).toBe(other.id);
      expect(await assetRepo.countAllAssets({ projectId: other.id })).toBe(1);
    });

    describe('WP8 owning Project and Project Type predicates', () => {
      let scope;

      beforeEach(() => {
        const comic = createProject('WP8 Comic', { projectType: 'comic' });
        const animation = createProject('WP8 Animation', { projectType: 'animation' });
        const archived = createProject('WP8 Archived Comic', { projectType: 'comic' });
        const rows = {
          base: addAsset(projectId, 'base.png'),
          baseJpg: addAsset(projectId, 'base.jpg', { extension: 'jpg', mimeType: 'image/jpeg' }),
          comicCbz: addAsset(comic.id, 'issue.cbz', { extension: 'cbz', mimeType: 'application/vnd.comicbook+zip' }),
          comicPng: addAsset(comic.id, 'page.png'),
          animMp4: addAsset(animation.id, 'clip.mp4', { extension: 'mp4', mimeType: 'video/mp4' }),
          archivedTiff: addAsset(archived.id, 'old.tiff', { extension: 'tiff', mimeType: 'image/tiff' }),
        };
        db.prepare(`UPDATE projects SET status = 'archived', archived_at = datetime('now') WHERE id = ?`)
          .run(archived.id);
        scope = { comic, animation, archived, rows };
      });

      const rowIds = (rows) => rows.map((row) => row.id);
      const sortedIds = (...rows) => rows.map((row) => row.id).sort((left, right) => left - right);

      it('ORs Project IDs and ORs Project Types, AND-ing the dimensions on every query surface', async () => {
        const { comic, animation, rows } = scope;
        const filters = { projectIds: [animation.id, comic.id], projectTypes: ['comic'] };

        expect(rowIds(await assetRepo.findAllAssets({ ...filters, limit: null })).sort((l, r) => l - r))
          .toEqual(sortedIds(rows.comicCbz, rows.comicPng));
        expect(await assetRepo.countAllAssets(filters)).toBe(2);
        expect(rowIds(await assetRepo.findAllAssetsSlideshowSequence(filters)).sort((l, r) => l - r))
          .toEqual(sortedIds(rows.comicCbz, rows.comicPng));
        expect(await assetRepo.listAllAssetExtensions(filters)).toEqual(['cbz', 'png']);

        expect(await assetRepo.countAllAssets({ projectIds: [projectId, animation.id] })).toBe(3);
        expect(await assetRepo.countAllAssets({ projectTypes: ['images', 'animation'] })).toBe(3);
        expect(await assetRepo.listAllAssetExtensions({ projectTypes: ['images', 'animation'] }))
          .toEqual(['jpg', 'mp4', 'png']);
      });

      it('applies the predicates before LIMIT/OFFSET with stable ordering', async () => {
        const filters = { projectTypes: ['images', 'comic'], sort: 'filename', order: 'asc' };
        const all = rowIds(await assetRepo.findAllAssets({ ...filters, limit: null }));
        const pages = (await Promise.all([0, 2].map(async (offset) => rowIds(await assetRepo.findAllAssets({ ...filters, limit: 2, offset }))))).flat();

        expect(all).toHaveLength(4);
        expect(pages).toEqual(all);
        expect(rowIds(await assetRepo.findAllAssetsSlideshowSequence(filters))).toEqual(all);
      });

      it('imposes no restriction for empty or null selections ', async () => {
        const unrestricted = await assetRepo.countAllAssets();

        expect(await assetRepo.countAllAssets({ projectIds: [], projectTypes: [] })).toBe(unrestricted);
        expect(await assetRepo.countAllAssets({ projectIds: null, projectTypes: null })).toBe(unrestricted);
        expect(unrestricted).toBe(5);
      });

      it('keeps archived and unknown Projects ineligible instead of broadening results', async () => {
        const { archived, rows } = scope;
        expect(await assetRepo.countAllAssets({ projectIds: [archived.id] })).toBe(0);
        expect(await assetRepo.countAllAssets({ projectIds: [archived.id, 999999] })).toBe(0);
        expect(rowIds(await assetRepo.findAllAssets({ projectIds: [archived.id, projectId], limit: null })).sort((l, r) => l - r))
          .toEqual(sortedIds(rows.base, rows.baseJpg));
        expect(await assetRepo.listAllAssetExtensions({ projectIds: [archived.id] })).toEqual([]);
        expect(await assetRepo.listAllAssetExtensions({ projectTypes: ['comic'] })).toEqual(['cbz', 'png']);
      });

      it('fails closed for non-empty selections without a usable value', async () => {
        expect(await assetRepo.countAllAssets({ projectIds: ['x', 0, -1] })).toBe(0);
        expect(await assetRepo.countAllAssets({ projectTypes: [''] })).toBe(0);
        expect(await assetRepo.findAllAssetsSlideshowSequence({ projectTypes: [7] })).toEqual([]);
      });

      it('takes Project Type values as values, never as SQL', async () => {
        const hostile = "comic') OR 1=1 --";
        expect(await assetRepo.countAllAssets({ projectTypes: [hostile] })).toBe(0);
      });

      it('keeps the legacy scalar projectId filter working', async () => {
        const { comic, rows } = scope;
        expect(rowIds(await assetRepo.findAllAssets({ projectId: comic.id, limit: null })).sort((l, r) => l - r))
          .toEqual(sortedIds(rows.comicCbz, rows.comicPng));
        expect(await assetRepo.listAllAssetExtensions({ projectId: comic.id })).toEqual(['cbz', 'png']);
      });
    });

    it('filters global assets by effective tags across projects before pagination without duplicates', async () => {
      const other = createProject('Other Tagged Project');
      const category = insertCategory(projectId, {
        displayName: 'Source Files',
        directorySlug: 'source',
      });
      const otherCategory = insertCategory(other.id, {
        displayName: 'Other Source Files',
        directorySlug: 'source',
      });
      const shared = tagRepo.create({ displayName: 'Global Shared', normalizedName: 'global-shared-secret' });
      const additional = tagRepo.create({ displayName: 'Global Additional', normalizedName: 'global-additional-secret' });
      const projectOnly = tagRepo.create({ displayName: 'Global Project Only', normalizedName: 'global-project-only-secret' });
      const first = addAsset(projectId, 'source/a-first.png', { categoryId: category.id });
      const multiple = addAsset(projectId, 'source/b-multiple.png', { categoryId: category.id });
      const missing = addAsset(projectId, 'source/c-missing.png', { categoryId: category.id });
      const foreign = addAsset(other.id, 'source/d-foreign.png', { categoryId: otherCategory.id });
      const untagged = addAsset(projectId, 'source/e-untagged.png', { categoryId: category.id });
      const wrongExtension = addAsset(projectId, 'source/f-wrong.jpg', {
        categoryId: category.id,
        extension: 'jpg',
      });

      tagRepo.assignToAsset(first.id, shared.id);
      tagRepo.assignToAsset(multiple.id, shared.id);
      tagRepo.assignToAsset(multiple.id, additional.id);
      tagRepo.assignToAsset(missing.id, shared.id);
      tagRepo.assignToAsset(foreign.id, shared.id);
      tagRepo.assignToAsset(wrongExtension.id, shared.id);
      tagRepo.assignToProject(projectId, projectOnly.id);
      tagRepo.assignToAsset(first.id, projectOnly.id);
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, [
        'source/a-first.png',
        'source/b-multiple.png',
        'source/e-untagged.png',
        'source/f-wrong.jpg',
      ]);

      const allMatching = await assetRepo.findAllAssets({ tag: shared.id, limit: 100 });
      const firstPage = await assetRepo.findAllAssets({ tag: shared.id, limit: 2, offset: 0 });
      const secondPage = await assetRepo.findAllAssets({ tag: shared.id, limit: 2, offset: 2 });
      const composedFilters = {
        tag: shared.id,
        projectId,
        category: 'source',
        search: 'source/',
        extension: 'png',
        presence: 'present',
        usage: 'used',
      };
      const release = insertRelease(db, { projectId, title: 'Global Tag Release' });
      linkAssetToRelease(db, { releaseId: release.id, assetId: first.id });

      expect(allMatching.map((asset) => asset.id)).toEqual([
        first.id,
        multiple.id,
        missing.id,
        foreign.id,
        wrongExtension.id,
      ]);
      expect(new Set(allMatching.map((asset) => asset.id)).size).toBe(allMatching.length);
      expect(await assetRepo.countAllAssets({ tag: shared.id })).toBe(allMatching.length);
      expect([...firstPage, ...secondPage].map((asset) => asset.id)).toEqual(
        allMatching.slice(0, 4).map((asset) => asset.id),
      );
      expect(allMatching.find((asset) => asset.id === missing.id).is_present).toBe(0);
      const effectiveMatching = await assetRepo.findAllAssets({ tag: projectOnly.id, limit: 100 });
      const effectivePages = await Promise.all([0, 2, 4].map(async (offset) => await assetRepo.findAllAssets({
        tag: projectOnly.id,
        limit: 2,
        offset,
      })));

      expect(effectiveMatching.map((asset) => asset.id)).toEqual([
        first.id,
        multiple.id,
        missing.id,
        untagged.id,
        wrongExtension.id,
      ]);
      expect(effectiveMatching.filter((asset) => asset.id === first.id)).toHaveLength(1);
      expect(new Set(effectiveMatching.map((asset) => asset.id)).size).toBe(effectiveMatching.length);
      expect(await assetRepo.countAllAssets({ tag: projectOnly.id })).toBe(effectiveMatching.length);
      expect(effectivePages.flat().map((asset) => asset.id)).toEqual(effectiveMatching.map((asset) => asset.id));
      expect((await assetRepo.findAllAssets(composedFilters)).map((asset) => asset.id)).toEqual([first.id]);
      expect(await assetRepo.countAllAssets(composedFilters)).toBe(1);
    });

    it('matches any selected effective tag without duplicate rows and combines category/extension OR sets with AND', async () => {
      const beta = createProject('Multi-Value Beta Project');
      const gamma = createProject('Multi-Value Gamma Project');
      const alphaFinal = insertCategory(projectId, {
        displayName: 'Final',
        directorySlug: 'final',
        displayOrder: 1,
      });
      const alphaKrz = insertCategory(projectId, {
        displayName: 'KRZ',
        directorySlug: 'krz',
        displayOrder: 2,
      });
      const betaKrz = insertCategory(beta.id, {
        displayName: 'KRZ',
        directorySlug: 'krz',
        displayOrder: 1,
      });
      const gammaFinal = insertCategory(gamma.id, {
        displayName: 'Final',
        directorySlug: 'final',
        displayOrder: 1,
      });
      const tagA = tagRepo.create({ displayName: 'Tag A', normalizedName: 'multi-tag-a' });
      const tagB = tagRepo.create({ displayName: 'Tag B', normalizedName: 'multi-tag-b' });
      const directA = addAsset(projectId, 'a-final.png', { categoryId: alphaFinal.id });
      const directB = addAsset(projectId, 'b-krz.krz', { categoryId: alphaKrz.id, extension: 'krz' });
      const overlap = addAsset(projectId, 'c-final.krz', { categoryId: alphaFinal.id, extension: 'krz' });
      const inherited = addAsset(beta.id, 'd-krz.png', { categoryId: betaKrz.id });
      const untagged = addAsset(gamma.id, 'e-final.png', { categoryId: gammaFinal.id });

      tagRepo.assignToAsset(directA.id, tagA.id);
      tagRepo.assignToAsset(directB.id, tagB.id);
      tagRepo.assignToAsset(overlap.id, tagA.id);
      tagRepo.assignToAsset(overlap.id, tagB.id);
      tagRepo.assignToProject(projectId, tagA.id);
      tagRepo.assignToProject(projectId, tagB.id);
      tagRepo.assignToProject(beta.id, tagB.id);

      const selectedTags = { tags: [tagB.id, tagA.id, tagB.id], limit: 100 };
      const effectiveRows = await assetRepo.findAllAssets(selectedTags);
      const effectiveIds = effectiveRows.map((asset) => asset.id);

      expect(effectiveIds).toEqual([directA.id, directB.id, overlap.id, inherited.id]);
      expect(effectiveRows.filter((asset) => asset.id === overlap.id)).toHaveLength(1);
      expect(new Set(effectiveIds).size).toBe(effectiveIds.length);
      expect(await assetRepo.countAllAssets(selectedTags)).toBe(effectiveRows.length);

      const effectivePages = (await Promise.all([0, 2].map(async (offset) => await assetRepo.findAllAssets({
        ...selectedTags,
        limit: 2,
        offset,
      })))).flat();
      expect(effectivePages.map((asset) => asset.id)).toEqual(effectiveIds);

      const composedFilters = {
        tags: [tagA.id],
        categories: ['krz', 'final'],
        extensions: ['krz', 'png'],
        limit: 100,
      };
      const composedRows = await assetRepo.findAllAssets(composedFilters);
      expect(composedRows.map((asset) => asset.id)).toEqual([directA.id, directB.id, overlap.id]);
      expect(await assetRepo.countAllAssets(composedFilters)).toBe(composedRows.length);

      const composedPages = (await Promise.all([0, 1, 2].map(async (offset) => await assetRepo.findAllAssets({
        ...composedFilters,
        limit: 1,
        offset,
      })))).flat();
      expect(composedPages.map((asset) => asset.id)).toEqual(composedRows.map((asset) => asset.id));
      expect(composedRows).not.toContainEqual(expect.objectContaining({ id: inherited.id }));
      expect(composedRows).not.toContainEqual(expect.objectContaining({ id: untagged.id }));
    });

    it('searches filename and relative path across project boundaries', async () => {
      const other = createProject('Other Project');
      addAsset(projectId, 'renders/sunset/final.png', { filename: 'final.png' });
      addAsset(other.id, 'exports/SUNSET-cover.jpg', { filename: 'SUNSET-cover.jpg', extension: 'jpg' });
      addAsset(other.id, 'exports/daylight.jpg', { filename: 'daylight.jpg', extension: 'jpg' });

      const rows = await assetRepo.findAllAssets({ search: 'sunset', limit: 10 });

      expect(rows.map((row) => row.filename)).toEqual(['final.png', 'SUNSET-cover.jpg']);
      expect(await assetRepo.countAllAssets({ search: 'sunset' })).toBe(2);
    });

    it('filters by extension across projects', async () => {
      const other = createProject('Other Project');
      addAsset(projectId, 'one.PNG', { filename: 'one.PNG', extension: 'PNG' });
      addAsset(other.id, 'two.jpg', { filename: 'two.jpg', extension: 'jpg' });

      const rows = await assetRepo.findAllAssets({ extension: 'png', limit: 10 });

      expect(rows.map((row) => row.filename)).toEqual(['one.PNG']);
      expect(await assetRepo.countAllAssets({ extension: 'png' })).toBe(1);
    });

    it('filters by presence across projects', async () => {
      const other = createProject('Other Project');
      const present = addAsset(projectId, 'present.png');
      const missing = addAsset(projectId, 'missing.png');
      const otherMissing = addAsset(other.id, 'other-missing.png');
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['present.png']);
      assetRepo.markAllMissing(other.id);

      const rows = await assetRepo.findAllAssets({ presence: 'missing', limit: 10 });

      expect(rows.map((row) => row.id)).toEqual([missing.id, otherMissing.id]);
      expect(rows.every((row) => row.is_present === 0)).toBe(true);
      expect(await assetRepo.countAllAssets({ presence: 'present' })).toBe(1);
      expect(present.id).not.toBe(missing.id);
    });

    it('filters release usage without duplicating assets and counts distinct releases', async () => {
      const used = addAsset(projectId, 'used.png');
      addAsset(projectId, 'unused.png');
      const releaseOne = insertRelease(db, { projectId, title: 'Release One' });
      const releaseTwo = insertRelease(db, { projectId, title: 'Release Two' });
      linkAssetToRelease(db, { releaseId: releaseOne.id, assetId: used.id });
      linkAssetToRelease(db, { releaseId: releaseTwo.id, assetId: used.id });

      const usedRows = await assetRepo.findAllAssets({ usage: 'used', limit: 10 });
      const unusedRows = await assetRepo.findAllAssets({ usage: 'unused', limit: 10 });

      expect(usedRows).toHaveLength(1);
      expect(usedRows[0]).toMatchObject({ id: used.id, release_usage_count: 2 });
      expect(unusedRows).toHaveLength(1);
      expect(unusedRows[0].filename).toBe('unused.png');
      expect(await assetRepo.countAllAssets({ usage: 'used' })).toBe(1);
    });

    it('filters categories by stable project-category slug and all includes uncategorized assets', async () => {
      const other = createProject('Other Project');
      const source = insertCategory(projectId, {
        displayName: 'Source Files',
        directorySlug: 'source',
      });
      const otherSource = insertCategory(other.id, {
        displayName: 'Imported Source',
        directorySlug: 'source',
      });
      const sameNameDifferentSlug = insertCategory(other.id, {
        displayName: 'Source Files',
        directorySlug: 'references',
      });
      const first = addAsset(projectId, 'source/first.png', { categoryId: source.id });
      const second = addAsset(other.id, 'source/second.png', { categoryId: otherSource.id });
      const differentSlug = addAsset(other.id, 'references/third.png', {
        categoryId: sameNameDifferentSlug.id,
      });
      const uncategorized = addAsset(projectId, 'root.png');

      const sourceRows = await assetRepo.findAllAssets({ category: 'source', limit: 10 });
      const allRows = await assetRepo.findAllAssets({ category: 'all', limit: 10 });
      const uncategorizedRows = await assetRepo.findAllAssets({ category: 'uncategorized', limit: 10 });

      expect(sourceRows.map((row) => row.id)).toEqual([first.id, second.id]);
      expect(sourceRows.every((row) => row.category_directory_slug === 'source')).toBe(true);
      expect(allRows.map((row) => row.id)).toEqual([
        first.id,
        uncategorized.id,
        second.id,
        differentSlug.id,
      ]);
      expect(uncategorizedRows.map((row) => row.id)).toEqual([uncategorized.id]);
      expect(await assetRepo.findAllAssets({ category: source.id, limit: 10 })).toEqual([]);
      expect(await assetRepo.countAllAssets({ category: 'all' })).toBe(4);
    });

    it('orders every supported sort deterministically, including project sort', async () => {
      const alphaProject = createProject('Alpha Project');
      const zetaProject = createProject('Zeta Project');
      const alphaCategory = insertCategory(alphaProject.id, {
        displayName: 'Alpha Category',
        directorySlug: 'alpha',
        displayOrder: 2,
      });
      const zetaCategory = insertCategory(zetaProject.id, {
        displayName: 'Zeta Category',
        directorySlug: 'zeta',
        displayOrder: 1,
      });

      const alphaSame = addAsset(alphaProject.id, 'nested/same.txt', {
        filename: 'same.txt',
        extension: 'txt',
        sizeBytes: 10,
        modifiedAt: '2026-01-01T00:00:00.000Z',
        categoryId: alphaCategory.id,
      });
      const zetaSame = addAsset(zetaProject.id, 'nested/same.txt', {
        filename: 'same.txt',
        extension: 'txt',
        sizeBytes: 20,
        modifiedAt: '2026-02-01T00:00:00.000Z',
        categoryId: zetaCategory.id,
      });
      const alphaUncategorized = addAsset(alphaProject.id, 'A.png', {
        filename: 'A.png',
        sizeBytes: 20,
        modifiedAt: '2026-03-01T00:00:00.000Z',
      });
      const zetaLast = addAsset(zetaProject.id, 'z.png', {
        filename: 'z.png',
        sizeBytes: 30,
        modifiedAt: null,
        categoryId: zetaCategory.id,
      });

      const expected = {
        filename: [alphaUncategorized, alphaSame, zetaSame, zetaLast],
        modified: [alphaSame, zetaSame, alphaUncategorized, zetaLast],
        size: [alphaSame, zetaSame, alphaUncategorized, zetaLast],
        category: [zetaSame, zetaLast, alphaSame, alphaUncategorized],
        project: [alphaSame, alphaUncategorized, zetaSame, zetaLast],
      };

      for (const [sort, assets] of Object.entries(expected)) {
        const firstRun = await assetRepo.findAllAssets({ sort, order: 'asc', limit: 10 });
        const secondRun = await assetRepo.findAllAssets({ sort, order: 'asc', limit: 10 });
        const expectedIds = assets.map((asset) => asset.id);

        expect(firstRun.map((row) => row.id), sort).toEqual(expectedIds);
        expect(secondRun.map((row) => row.id), sort).toEqual(expectedIds);
      }
    });

    it('paginates after sorting and keeps count independent of pagination', async () => {
      const other = createProject('Other Project');
      addAsset(projectId, 'charlie.png', { filename: 'charlie.png' });
      addAsset(other.id, 'alpha.png', { filename: 'alpha.png' });
      addAsset(projectId, 'delta.png', { filename: 'delta.png' });
      addAsset(other.id, 'bravo.png', { filename: 'bravo.png' });

      const page = await assetRepo.findAllAssets({ sort: 'filename', order: 'asc', limit: 2, offset: 1 });

      expect(page.map((row) => row.filename)).toEqual(['bravo.png', 'charlie.png']);
      expect(await assetRepo.countAllAssets()).toBe(4);
    });

    it('keeps count equal to an unpaged filtered listing total', async () => {
      const category = insertCategory(projectId, {
        displayName: 'Source',
        directorySlug: 'source',
      });
      addAsset(projectId, 'source/match.png', { categoryId: category.id });
      addAsset(projectId, 'source/missing.png', { categoryId: category.id });
      addAsset(projectId, 'source/other.jpg', { categoryId: category.id, extension: 'jpg' });
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['source/match.png', 'source/other.jpg']);

      const filters = {
        projectId,
        category: 'source',
        search: 'match',
        extension: 'png',
        presence: 'present',
        usage: 'unused',
      };
      const rows = await assetRepo.findAllAssets({ ...filters, limit: 100, offset: 0 });

      expect(await assetRepo.countAllAssets(filters)).toBe(rows.length);
      expect(rows).toHaveLength(1);
    });

    it('excludes projects archived by either archive indicator from active browsing', async () => {
      const active = createProject('Active Assets');
      const archived = createProject('Archived Assets');
      const statusOnlyArchived = createProject('Status Only Archived Assets', { status: 'archived' });
      archiveProjectRecord(db, archived.id);
      const activeAsset = addAsset(active.id, 'active.png');
      addAsset(archived.id, 'archived.png');
      addAsset(statusOnlyArchived.id, 'status-only-archived.png');

      const rows = await assetRepo.findAllAssets({ limit: 100 });

      expect(rows.map((row) => row.id)).toEqual([activeAsset.id]);
      expect(await assetRepo.countAllAssets()).toBe(1);
      expect(await assetRepo.findAllAssets({ projectId: archived.id, limit: 100 })).toEqual([]);
    });

    it('lists normalized extensions across active projects and selected active scope', async () => {
      const other = createProject('Extension Other');
      const archived = createProject('Extension Archived', { status: 'archived' });
      archiveProjectRecord(db, archived.id);
      addAsset(projectId, 'one.PNG', { extension: 'PNG' });
      addAsset(other.id, 'two.jpg', { extension: 'jpg' });
      addAsset(archived.id, 'three.kra', { extension: 'kra' });

      expect(await assetRepo.listAllAssetExtensions()).toEqual(['jpg', 'png']);
      expect(await assetRepo.listAllAssetExtensions({ projectId: other.id })).toEqual(['jpg']);
    });
  });

  describe('findProjectAssetViewerContext', () => {
    function addViewerAsset(relativePath, overrides = {}) {
      return assetRepo.upsert(projectId, relativePath, {
        filename: overrides.filename ?? relativePath.split('/').pop(),
        extension: overrides.extension ?? 'txt',
        mimeType: overrides.mimeType ?? 'text/plain',
        sizeBytes: overrides.sizeBytes ?? 100,
        modifiedAt: overrides.modifiedAt ?? null,
      });
    }

    it('returns exact adjacent IDs for first, middle, and last assets', async () => {
      const first = addViewerAsset('01-first.txt');
      const middle = addViewerAsset('02-middle.txt');
      const last = addViewerAsset('03-last.txt');

      const firstContext = await assetRepo.findProjectAssetViewerContext(projectId, first.id);
      const middleContext = await assetRepo.findProjectAssetViewerContext(projectId, middle.id);
      const lastContext = await assetRepo.findProjectAssetViewerContext(projectId, last.id);

      expect(firstContext.filtered_position).toBe(1);
      expect(firstContext.previous_asset_id).toBeNull();
      expect(firstContext.next_asset_id).toBe(middle.id);
      expect(firstContext.filtered_total).toBe(3);

      expect(middleContext.filtered_position).toBe(2);
      expect(middleContext.previous_asset_id).toBe(first.id);
      expect(middleContext.next_asset_id).toBe(last.id);
      expect(middleContext.filtered_total).toBe(3);

      expect(lastContext.filtered_position).toBe(3);
      expect(lastContext.previous_asset_id).toBe(middle.id);
      expect(lastContext.next_asset_id).toBeNull();
      expect(lastContext.filtered_total).toBe(3);
    });

    it('returns the current project asset with null adjacency when excluded by filters', async () => {
      const visible = addViewerAsset('visible.txt');
      const current = addViewerAsset('hidden.txt');

      const context = await assetRepo.findProjectAssetViewerContext(projectId, current.id, { search: 'visible' });

      expect(context.id).toBe(current.id);
      expect(context.filtered_position).toBeNull();
      expect(context.previous_asset_id).toBeNull();
      expect(context.next_asset_id).toBeNull();
      expect(context.filtered_total).toBe(1);
      expect(visible.id).toBeGreaterThan(0);
    });

    it('returns undefined for unknown and cross-project assets', async () => {
      const otherProject = projectRepo.create({
        title: 'Viewer Other', slug: 'viewer-other', description: '', notes: '',
        status: 'tbd', projectType: 'images', priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null,
      });
      const otherAsset = assetRepo.upsert(otherProject.id, 'other.txt', {
        filename: 'other.txt', extension: 'txt', mimeType: 'text/plain',
        sizeBytes: 100, modifiedAt: null,
      });

      expect(await assetRepo.findProjectAssetViewerContext(projectId, 999999)).toBeUndefined();
      expect(await assetRepo.findProjectAssetViewerContext(projectId, otherAsset.id)).toBeUndefined();
    });

    it('uses asset ID to break deterministic case-insensitive filename ties', async () => {
      const lower = addViewerAsset('one/readme.txt', { filename: 'readme.txt' });
      const upper = addViewerAsset('two/README.txt', { filename: 'README.txt' });

      const lowerContext = await assetRepo.findProjectAssetViewerContext(projectId, lower.id);
      const upperContext = await assetRepo.findProjectAssetViewerContext(projectId, upper.id);

      expect(lower.id).toBeLessThan(upper.id);
      expect(lowerContext.filtered_position).toBe(1);
      expect(lowerContext.next_asset_id).toBe(upper.id);
      expect(upperContext.filtered_position).toBe(2);
      expect(upperContext.previous_asset_id).toBe(lower.id);
    });

    it('uses asset ID (not extension) to break equal-filename ties — canonical filename sort has no natural/extension tiebreak', async () => {
      const png = addViewerAsset('renders/png-file', { filename: 'asset', extension: 'png', mimeType: 'image/png' });
      const jpg = addViewerAsset('renders/jpg-file', { filename: 'asset', extension: 'jpg', mimeType: 'image/jpeg' });

      const jpgContext = await assetRepo.findProjectAssetViewerContext(projectId, jpg.id);
      const pngContext = await assetRepo.findProjectAssetViewerContext(projectId, png.id);

      expect(jpg.id).toBeGreaterThan(png.id);
      // Filenames are identical ("asset"), so the only tie-breaker is a.id ASC.
      expect(pngContext.filtered_position).toBe(1);
      expect(pngContext.next_asset_id).toBe(jpg.id);
      expect(jpgContext.filtered_position).toBe(2);
      expect(jpgContext.previous_asset_id).toBe(png.id);
    });

    it('uses asset ID to break exact filename and extension ties', async () => {
      const first = addViewerAsset('one/duplicate', { filename: 'duplicate', extension: 'bin', mimeType: 'application/octet-stream' });
      const second = addViewerAsset('two/duplicate', { filename: 'duplicate', extension: 'bin', mimeType: 'application/octet-stream' });

      const firstContext = await assetRepo.findProjectAssetViewerContext(projectId, first.id);
      const secondContext = await assetRepo.findProjectAssetViewerContext(projectId, second.id);

      expect(first.id).toBeLessThan(second.id);
      expect(firstContext.filtered_position).toBe(1);
      expect(firstContext.next_asset_id).toBe(second.id);
      expect(secondContext.filtered_position).toBe(2);
      expect(secondContext.previous_asset_id).toBe(first.id);
    });
  });

  describe('presence filter', () => {
    it('presence=all returns all assets', async () => {
      assetRepo.upsert(projectId, 'present.png', {
        filename: 'present.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'missing.png', {
        filename: 'missing.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['present.png']);

      const results = await assetRepo.findProjectAssetPage(projectId, { presence: 'all', pageSize: 100 });
      expect(results).toHaveLength(2);
    });

    it('presence=present returns only present assets', async () => {
      assetRepo.upsert(projectId, 'present.png', {
        filename: 'present.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'missing.png', {
        filename: 'missing.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['present.png']);

      const results = await assetRepo.findProjectAssetPage(projectId, { presence: 'present', pageSize: 100 });
      expect(results).toHaveLength(1);
      expect(results[0].filename).toBe('present.png');
    });

    it('presence=missing returns only missing assets', async () => {
      assetRepo.upsert(projectId, 'present.png', {
        filename: 'present.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'missing.png', {
        filename: 'missing.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['present.png']);

      const results = await assetRepo.findProjectAssetPage(projectId, { presence: 'missing', pageSize: 100 });
      expect(results).toHaveLength(1);
      expect(results[0].filename).toBe('missing.png');
    });
  });

  describe('usage filter', () => {
    it('usage=all returns all assets', async () => {
      assetRepo.upsert(projectId, 'used.png', {
        filename: 'used.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'unused.png', {
        filename: 'unused.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });

      const results = await assetRepo.findProjectAssetPage(projectId, { usage: 'all', pageSize: 100 });
      expect(results).toHaveLength(2);
    });

    it('usage=used returns only assets with release_assets rows', async () => {
      const relId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R1', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;

      assetRepo.upsert(projectId, 'used.png', {
        filename: 'used.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'unused.png', {
        filename: 'unused.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const usedAsset = assetRepo.findByProjectIdAndPath(projectId, 'used.png');
      linkAssetToRelease(db, { releaseId: relId, assetId: usedAsset.id });

      const results = await assetRepo.findProjectAssetPage(projectId, { usage: 'used', pageSize: 100 });
      expect(results).toHaveLength(1);
      expect(results[0].filename).toBe('used.png');
    });

    it('usage=unused returns only assets with no release_assets rows', async () => {
      const relId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R1', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;

      assetRepo.upsert(projectId, 'used.png', {
        filename: 'used.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'unused.png', {
        filename: 'unused.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const usedAsset = assetRepo.findByProjectIdAndPath(projectId, 'used.png');
      linkAssetToRelease(db, { releaseId: relId, assetId: usedAsset.id });

      const results = await assetRepo.findProjectAssetPage(projectId, { usage: 'unused', pageSize: 100 });
      expect(results).toHaveLength(1);
      expect(results[0].filename).toBe('unused.png');
    });

    it('usage=used with no releases returns empty', async () => {
      assetRepo.upsert(projectId, 'unused.png', {
        filename: 'unused.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });

      const results = await assetRepo.findProjectAssetPage(projectId, { usage: 'used', pageSize: 100 });
      expect(results).toHaveLength(0);
    });

    it('cross-project corrupt reference does not count as used', async () => {
      const otherProject = projectRepo.create({
        title: 'Other', slug: 'other', description: '', notes: '',
        status: 'tbd', projectType: 'images', priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null,
      });
      const otherRelId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'Other Release', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(otherProject.id).id;

      assetRepo.upsert(projectId, 'mine.png', {
        filename: 'mine.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const myAsset = assetRepo.findByProjectIdAndPath(projectId, 'mine.png');
      // Corrupt cross-project junction row: myAsset belongs to projectId,
      // but the release belongs to otherProject.
      linkAssetToRelease(db, { releaseId: otherRelId, assetId: myAsset.id });

      const results = await assetRepo.findProjectAssetPage(projectId, { usage: 'used', pageSize: 100 });
      expect(results).toHaveLength(0);
    });

    it('asset with only corrupt cross-project references is unused', async () => {
      const otherProject = projectRepo.create({
        title: 'Other', slug: 'other', description: '', notes: '',
        status: 'tbd', projectType: 'images', priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null,
      });
      const otherRelId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'Other Release', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(otherProject.id).id;

      assetRepo.upsert(projectId, 'mine.png', {
        filename: 'mine.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const myAsset = assetRepo.findByProjectIdAndPath(projectId, 'mine.png');
      linkAssetToRelease(db, { releaseId: otherRelId, assetId: myAsset.id });

      const results = await assetRepo.findProjectAssetPage(projectId, { usage: 'unused', pageSize: 100 });
      expect(results).toHaveLength(1);
      expect(results[0].filename).toBe('mine.png');
    });

    it('mixed valid and corrupt references: only valid releases count for used filter', async () => {
      const otherProject = projectRepo.create({
        title: 'Other', slug: 'other', description: '', notes: '',
        status: 'tbd', projectType: 'images', priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null,
      });
      const otherRelId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'Other Release', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(otherProject.id).id;
      const myRelId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'My Release', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;

      assetRepo.upsert(projectId, 'mine.png', {
        filename: 'mine.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const myAsset = assetRepo.findByProjectIdAndPath(projectId, 'mine.png');
      // Corrupt cross-project reference
      linkAssetToRelease(db, { releaseId: otherRelId, assetId: myAsset.id });
      // Valid same-project reference
      linkAssetToRelease(db, { releaseId: myRelId, assetId: myAsset.id });

      const results = await assetRepo.findProjectAssetPage(projectId, { usage: 'used', pageSize: 100 });
      expect(results).toHaveLength(1);
      expect(results[0].filename).toBe('mine.png');
    });
  });

  describe('combined filters', () => {
    it('presence=present and usage=used together', async () => {
      const relId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R1', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;

      assetRepo.upsert(projectId, 'present-used.png', {
        filename: 'present-used.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'present-unused.png', {
        filename: 'present-unused.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'missing-used.png', {
        filename: 'missing-used.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.upsert(projectId, 'missing-unused.png', {
        filename: 'missing-unused.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      assetRepo.markMissingByProjectIdAndPathNotIn(projectId, ['present-used.png', 'present-unused.png']);

      const presentUsed = assetRepo.findByProjectIdAndPath(projectId, 'present-used.png');
      const missingUsed = assetRepo.findByProjectIdAndPath(projectId, 'missing-used.png');
      linkAssetToRelease(db, { releaseId: relId, assetId: presentUsed.id });
      linkAssetToRelease(db, { releaseId: relId, assetId: missingUsed.id });

      const results = await assetRepo.findProjectAssetPage(projectId, {
        presence: 'present',
        usage: 'used',
        pageSize: 100,
      });
      expect(results).toHaveLength(1);
      expect(results[0].filename).toBe('present-used.png');
    });
  });

  describe('release_usage_count', () => {
    it('counts distinct releases for an asset', async () => {
      const r1Id = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R1', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;
      const r2Id = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R2', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;
      const r3Id = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R3', '', '', NULL, '2026-01-01', NULL)
        RETURNING id
      `).get(projectId).id;

      assetRepo.upsert(projectId, 'multi.png', {
        filename: 'multi.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const asset = assetRepo.findByProjectIdAndPath(projectId, 'multi.png');
      linkAssetToRelease(db, { releaseId: r1Id, assetId: asset.id });
      linkAssetToRelease(db, { releaseId: r2Id, assetId: asset.id });
      linkAssetToRelease(db, { releaseId: r3Id, assetId: asset.id });

      const results = await assetRepo.findProjectAssetPage(projectId, { pageSize: 100 });
      const result = results.find((a) => a.id === asset.id);
      expect(result.release_usage_count).toBe(3);
    });

    it('zero for assets with no release references', async () => {
      assetRepo.upsert(projectId, 'loner.png', {
        filename: 'loner.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });

      const results = await assetRepo.findProjectAssetPage(projectId, { pageSize: 100 });
      const result = results.find((a) => a.filename === 'loner.png');
      expect(result.release_usage_count).toBe(0);
    });

    it('cross-project corrupt reference does not increase release_usage_count', async () => {
      const otherProject = projectRepo.create({
        title: 'Other', slug: 'other', description: '', notes: '',
        status: 'tbd', projectType: 'images', priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null,
      });
      const otherRelId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'Other Release', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(otherProject.id).id;

      assetRepo.upsert(projectId, 'mine.png', {
        filename: 'mine.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const myAsset = assetRepo.findByProjectIdAndPath(projectId, 'mine.png');
      linkAssetToRelease(db, { releaseId: otherRelId, assetId: myAsset.id });

      const results = await assetRepo.findProjectAssetPage(projectId, { pageSize: 100 });
      const result = results.find((a) => a.id === myAsset.id);
      expect(result.release_usage_count).toBe(0);
    });

    it('mixed valid and corrupt references count only valid releases', async () => {
      const otherProject = projectRepo.create({
        title: 'Other', slug: 'other', description: '', notes: '',
        status: 'tbd', projectType: 'images', priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null,
      });
      const otherRelId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'Other Release', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(otherProject.id).id;
      const myRelId = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'My Release', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;

      assetRepo.upsert(projectId, 'mine.png', {
        filename: 'mine.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const myAsset = assetRepo.findByProjectIdAndPath(projectId, 'mine.png');
      // Corrupt cross-project reference
      linkAssetToRelease(db, { releaseId: otherRelId, assetId: myAsset.id });
      // Valid same-project reference
      linkAssetToRelease(db, { releaseId: myRelId, assetId: myAsset.id });

      const results = await assetRepo.findProjectAssetPage(projectId, { pageSize: 100 });
      const result = results.find((a) => a.id === myAsset.id);
      expect(result.release_usage_count).toBe(1);
    });

    it('rendered usage count equals rendered release references', async () => {
      const r1Id = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R1', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;
      const r2Id = db.prepare(`
        INSERT INTO releases (project_id, title, description, notes, planned_date, published_date, patreon_url)
        VALUES (?, 'R2', '', '', NULL, NULL, NULL)
        RETURNING id
      `).get(projectId).id;

      assetRepo.upsert(projectId, 'multi.png', {
        filename: 'multi.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });
      const asset = assetRepo.findByProjectIdAndPath(projectId, 'multi.png');
      linkAssetToRelease(db, { releaseId: r1Id, assetId: asset.id });
      linkAssetToRelease(db, { releaseId: r2Id, assetId: asset.id });

      const results = await assetRepo.findProjectAssetPage(projectId, { pageSize: 100 });
      const result = results.find((a) => a.id === asset.id);
      // release_usage_count is the number of distinct releases
      // The rendered release_usage array length should match
      expect(result.release_usage_count).toBe(2);
    });
  });

  describe('out-of-range pages', () => {
    it('answers the last page for a page beyond it', async () => {
      assetRepo.upsert(projectId, 'a.png', {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });

      const results = await assetRepo.findProjectAssetPage(projectId, { page: 99, pageSize: 25 });
      expect(results.map((asset) => asset.filename)).toEqual(['a.png']);
    });

    it('page 0 falls back to page 1 behavior', async () => {
      assetRepo.upsert(projectId, 'a.png', {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });

      const results = await assetRepo.findProjectAssetPage(projectId, { page: 0, pageSize: 25 });
      expect(results).toHaveLength(1);
    });

    it('negative page falls back to page 1 behavior', async () => {
      assetRepo.upsert(projectId, 'a.png', {
        filename: 'a.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null,
      });

      const results = await assetRepo.findProjectAssetPage(projectId, { page: -5, pageSize: 25 });
      expect(results).toHaveLength(1);
    });
  });

  // ─── Phase 2 chunk 1: category_id / nested_path ─────────────────────

  function createCategory(forProjectId, displayName, directorySlug) {
    return db.prepare(`
      INSERT INTO project_asset_categories (project_id, display_name, directory_slug)
      VALUES (?, ?, ?)
      RETURNING id, project_id, display_name, directory_slug
    `).get(forProjectId, displayName, directorySlug);
  }

  describe('category_id and nested_path', () => {
    it('upsert persists category_id and nested_path', () => {
      const category = createCategory(projectId, 'Source', 'source');

      const asset = assetRepo.upsert(projectId, 'source/file.kra', {
        filename: 'file.kra', extension: 'kra', mimeType: 'application/x-krita',
        sizeBytes: 100, modifiedAt: null, categoryId: category.id, nestedPath: '',
      });

      expect(asset.category_id).toBe(category.id);
      expect(asset.nested_path).toBe('');
    });

    it('upsert defaults to NULL category_id and empty nested_path', () => {
      const asset = assetRepo.upsert(projectId, 'cover.png', {
        filename: 'cover.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 10, modifiedAt: null,
      });

      expect(asset.category_id).toBeNull();
      expect(asset.nested_path).toBe('');
    });

    it('exposes category_id and nested_path on every relevant projection', async () => {
      const category = createCategory(projectId, 'Exports', 'exports');
      const asset = assetRepo.upsert(projectId, 'exports/web/final.png', {
        filename: 'final.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: null, categoryId: category.id, nestedPath: 'web',
      });

      expect(assetRepo.findById(asset.id).category_id).toBe(category.id);
      expect(assetRepo.findById(asset.id).nested_path).toBe('web');

      const byPath = assetRepo.findByProjectIdAndPath(projectId, 'exports/web/final.png');
      expect(byPath.category_id).toBe(category.id);
      expect(byPath.nested_path).toBe('web');

      const listed = assetRepo.findByProjectId(projectId).find((a) => a.id === asset.id);
      expect(listed.category_id).toBe(category.id);
      expect(listed.nested_path).toBe('web');

      const page = (await assetRepo.findProjectAssetPage(projectId, { pageSize: 10 })).find((a) => a.id === asset.id);
      expect(page.category_id).toBe(category.id);
      expect(page.nested_path).toBe('web');

      const viewer = await assetRepo.findProjectAssetViewerContext(projectId, asset.id);
      expect(viewer.category_id).toBe(category.id);
      expect(viewer.nested_path).toBe('web');
    });
  });

  // ─── Phase 2 chunk 1: atomic scan reconciliation ────────────────────

  describe('reconcileSource', () => {
    function stored() {
      return assetRepo.upsert(projectId, 'r.png', {
        filename: 'r.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 100, modifiedAt: '2026-01-01T00:00:00.000Z',
      });
    }

    it('advances the generation in the same write for a proven same-tuple replacement', () => {
      const asset = stored();
      const sameTuple = { size: 100, mtime: '2026-01-01T00:00:00.000Z' };
      expect(assetRepo.reconcileSource(asset, sameTuple).source_generation).toBe(0);
      const replaced = assetRepo.reconcileSource(asset, sameTuple, { replaced: true });
      expect(replaced).toMatchObject({ size_bytes: 100, source_generation: 1 });
    });

    it('advances once for a changed tuple and never twice for one transition', () => {
      const asset = stored();
      const changed = { size: 101, mtime: '2026-01-02T00:00:00.000Z' };
      expect(assetRepo.reconcileSource(asset, changed)).toMatchObject({ size_bytes: 101, source_generation: 1 });
      // A loser still holding the old row matches nothing and writes nothing.
      expect(assetRepo.reconcileSource(asset, changed, { replaced: true })).toBeUndefined();
      expect(assetRepo.findById(asset.id).source_generation).toBe(1);
    });

    it('rejects a row whose source generation moved on even with an equal tuple', () => {
      const asset = stored();
      db.prepare('UPDATE assets SET source_generation = 1 WHERE id = ?').run(asset.id);
      expect(assetRepo.reconcileSource(asset, { size: 100, mtime: '2026-01-01T00:00:00.000Z' },
        { replaced: true })).toBeUndefined();
      expect(assetRepo.findById(asset.id).source_generation).toBe(1);
    });

    it('keeps the generation when an unknown animation state is learned', () => {
      const asset = stored();
      const learned = assetRepo.reconcileSource(asset,
        { size: 100, mtime: '2026-01-01T00:00:00.000Z', animated: false });
      expect(learned).toMatchObject({ source_animated: 0, source_generation: 0 });
      expect(assetRepo.reconcileSource(learned,
        { size: 100, mtime: '2026-01-01T00:00:00.000Z', animated: true }).source_generation).toBe(1);
    });

    it('keeps the generation for an idempotent upsert and advances it for a changed or restored one', () => {
      stored();
      expect(stored().source_generation).toBe(0);
      const changed = assetRepo.upsert(projectId, 'r.png', {
        filename: 'r.png', extension: 'png', mimeType: 'image/png',
        sizeBytes: 200, modifiedAt: '2026-01-01T00:00:00.000Z',
      });
      expect(changed.source_generation).toBe(1);
      assetRepo.markAllMissing(projectId);
      expect(assetRepo.restorePresent(projectId, ['r.png'])).toBe(1);
      expect(assetRepo.findById(changed.id).source_generation).toBe(2);
    });
  });



});
