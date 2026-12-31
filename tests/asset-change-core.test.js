/**
 * Renaming and moving one asset, asked for through the application's client
 * and carried out by CreatorCrate Core itself: real files, the application's
 * schema and a real worker. What Core does when something changes or fails in
 * between is tested where it does it
 * (native/creatorcrate-native/src/assets/tests.rs).
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createAssetCategoryRepository } from './helpers/category-records.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { createProjectRepository, createProjectService } from './helpers/project-records.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { primaryImagesOf, storedPrimaryImages } from './helpers/project-primary-images.js';
import { createWorkflowQueryService } from './helpers/workflow-queries.js';
import { AssetActionError, UNCATEGORIZED } from '../src/native/asset-action-client.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';
import { getCacheDir } from '../src/storage/preview-cache.js';
import { MANIFEST_FILENAME } from './helpers/legacy-manifest.js';
import { openTestDatabase } from './helpers/database.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { archiveProjectRecord } from './helpers/catalogue-records.js';
import { assetActionClientOf } from './helpers/catalogue-changes-core.js';
import { categoryRecords } from './helpers/category-records.js';

function symlinksSupported() {
  try {
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-symlink-probe-'));
    const target = path.join(tmp, 'target');
    const link = path.join(tmp, 'link');
    fs.mkdirSync(target);
    fs.symlinkSync(target, link, 'junction');
    fs.rmSync(tmp, { recursive: true, force: true });
    return true;
  } catch {
    return false;
  }
}

const HAS_SYMLINKS = symlinksSupported();

function validProjectInput(overrides = {}) {
  return {
    title: 'Test Project',
    description: '',
    notes: '',
    status: 'tbd',
    priority: 'normal',
    plannedDate: null,
    publishedDate: null,
    patreonUrl: null,
    ...overrides,
  };
}

describe('renaming and moving one asset', () => {
  let tmpDir;
  let projectsRoot;
  let previewRoot;
  let db;
  let projectRepository;
  let assetRepository;
  let primaryImageService;
  let workflowQueryService;
  let assetCategoryRepository;
  let projectService;
  let projectOperationCoordinator;
  let client;
  let project;
  let absPath;

  function writeFile(relPath, content = 'bytes') {
    const target = path.join(absPath, relPath);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content);
    return target;
  }

  function createAsset(relativePath, overrides = {}) {
    const filename = relativePath.split('/').pop();
    const dotIndex = filename.lastIndexOf('.');
    const extension = dotIndex > 0 ? filename.slice(dotIndex + 1) : '';
    return assetRepository.upsert(project.id, relativePath, {
      filename,
      extension,
      mimeType: 'application/octet-stream',
      sizeBytes: 5,
      modifiedAt: null,
      categoryId: null,
      nestedPath: '',
      ...overrides,
    });
  }

  function createEnabledCategory(displayName, directorySlug) {
    return categoryRecords(db).add(project.id, { displayName, directorySlug }, projectsRoot);
  }

  function createDisabledCategory(displayName, directorySlug) {
    return categoryRecords(db).addDisabled(project.id, { displayName, directorySlug });
  }

  // A category row without ever creating its directory — simulates a
  // category whose directory was removed (or never created) out from
  // under the database record.
  function createCategoryRowWithoutDir(displayName, directorySlug, displayOrder = 0) {
    return assetCategoryRepository.addProjectCategory({
      projectId: project.id, displayName, directorySlug, displayOrder, enabled: true,
    });
  }

  function insertRelease(title = 'Release') {
    return db.prepare(`
      INSERT INTO releases (project_id, title, description, notes,
                            planned_date, published_date, patreon_url, archived_at)
      VALUES (?, ?, '', '', NULL, NULL, NULL, NULL)
      RETURNING id
    `).get(project.id, title);
  }

  function linkReleaseAsset(releaseId, assetId, role = 'attachment', sortOrder = 0) {
    db.prepare(`INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?, ?, ?, ?)`)
      .run(releaseId, assetId, role, sortOrder);
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-aas-'));
    projectsRoot = path.join(tmpDir, 'projects');
    previewRoot = path.join(tmpDir, 'previews');
    fs.mkdirSync(projectsRoot, { recursive: true });
    fs.mkdirSync(previewRoot, { recursive: true });

    const dbPath = path.join(tmpDir, 'test.db');
    db = openTestDatabase(dbPath);

    projectRepository = createProjectRepository(db);
    assetCategoryRepository = createAssetCategoryRepository(db);
    assetRepository = createAssetRepository(db);
    const assetCategoryService = createAssetCategoryService(assetCategoryRepository);
    projectService = createProjectService(db, projectsRoot, {
      assetCategoryService,
      projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
    });
    projectOperationCoordinator = createProjectOperationCoordinator();
    client = assetActionClientOf(db, projectsRoot, { projectOperationCoordinator });
    primaryImageService = primaryImagesOf(db);
    workflowQueryService = createWorkflowQueryService({
      catalogueReads: catalogueReadsOf(db),
      db,
    });

    project = projectService.create(validProjectInput());
    absPath = resolveProjectDir(projectsRoot, project.project_dir);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('renameAsset', () => {
    it('renames a present root-level asset', async () => {
      writeFile('old.png', 'content');
      const asset = createAsset('old.png');

      const result = await client.renameAsset(project.id, asset.id, 'new.png');

      expect(result.relative_path).toBe('new.png');
      expect(result.filename).toBe('new.png');
      expect(fs.existsSync(path.join(absPath, 'old.png'))).toBe(false);
      expect(fs.existsSync(path.join(absPath, 'new.png'))).toBe(true);
    });

    it('preserves the asset ID', async () => {
      writeFile('old.png', 'content');
      const asset = createAsset('old.png');
      const result = await client.renameAsset(project.id, asset.id, 'new.png');
      expect(result.id).toBe(asset.id);
    });

    it('preserves the primary selection across native rename and move while refreshing the query revision', async () => {
      const sourcePath = writeFile('old.png', 'content');
      const sourceStats = fs.statSync(sourcePath);
      const asset = createAsset('old.png', {
        extension: 'png',
        mimeType: 'image/png',
        sizeBytes: sourceStats.size,
        modifiedAt: sourceStats.mtime.toISOString(),
      });
      await primaryImageService.setPrimaryImage(project.id, asset.id);
      const renders = createEnabledCategory('Renders', 'renders');

      const getPrimaryImage = async () => (await workflowQueryService.getProjectList({ limit: 25, offset: 0 }))
        .rows.find((row) => row.id === project.id).primaryImage;
      const before = await getPrimaryImage();

      const renamed = await client.renameAsset(project.id, asset.id, 'renamed.png');
      const afterRename = await getPrimaryImage();

      expect(renamed.id).toBe(asset.id);
      expect(afterRename).toMatchObject({
        selectedAssetId: asset.id,
        state: 'available',
      });
      expect(afterRename.previewUrl).toBe(
        `/projects/${project.id}/assets/${asset.id}/preview?v=${afterRename.revision}`
      );
      expect(afterRename.revision).not.toBe(before.revision);

      const moved = await client.moveAsset(project.id, asset.id, renders.id);
      const afterMove = await getPrimaryImage();

      expect(moved).toMatchObject({ id: asset.id, relative_path: 'renders/renamed.png' });
      expect(afterMove).toMatchObject({
        selectedAssetId: asset.id,
        state: 'available',
      });
      expect(afterMove.previewUrl).toBe(
        `/projects/${project.id}/assets/${asset.id}/preview?v=${afterMove.revision}`
      );
      expect(afterMove.revision).not.toBe(afterRename.revision);
      expect(storedPrimaryImages(db).findByProjectId(project.id)).toEqual({
        project_id: project.id,
        asset_id: asset.id,
        provenance: 'manual',
      });
    });

    it('updates extension and MIME type when the extension changes', async () => {
      writeFile('old.png', 'content');
      const asset = createAsset('old.png', { extension: 'png', mimeType: 'image/png' });

      const result = await client.renameAsset(project.id, asset.id, 'new.jpg');

      expect(result.extension).toBe('jpg');
      expect(result.mime_type).toBe('image/jpeg');
    });

    it('derives video MIME types from the shared mapping on rename', async () => {
      writeFile('clip.webm', 'content');
      const asset = createAsset('clip.webm', { extension: 'webm', mimeType: 'video/webm' });

      const renamed = await client.renameAsset(project.id, asset.id, 'clip.MP4');
      expect(renamed).toMatchObject({ id: asset.id, extension: 'mp4', mime_type: 'video/mp4' });

      const unsupported = await client.renameAsset(project.id, asset.id, 'clip.mov');
      expect(unsupported).toMatchObject({ extension: 'mov', mime_type: 'application/octet-stream' });
    });

    it('renames and moves comic archives under the ordinary rules, keeping identity and comic MIME', async () => {
      const category = createEnabledCategory('Comics', 'comics');
      writeFile('issue.cbr', 'content');
      // Legacy CBR row: indexed before comic recognition with the generic MIME.
      const asset = createAsset('issue.cbr', { extension: 'cbr', mimeType: 'application/octet-stream' });

      const renamed = await client.renameAsset(project.id, asset.id, 'Issue 01.CBZ');
      expect(renamed).toMatchObject({
        id: asset.id, extension: 'cbz', mime_type: 'application/vnd.comicbook+zip',
      });

      const moved = await client.moveAsset(project.id, asset.id, category.id);
      expect(moved).toMatchObject({
        id: asset.id, relative_path: 'comics/Issue 01.CBZ', category_id: category.id,
        mime_type: 'application/vnd.comicbook+zip',
      });
      expect(fs.existsSync(path.join(absPath, 'comics', 'Issue 01.CBZ'))).toBe(true);

      const generic = await client.renameAsset(project.id, asset.id, 'Issue 01.zip');
      expect(generic).toMatchObject({ id: asset.id, extension: 'zip', mime_type: 'application/octet-stream' });
    });

    it('renames from a basename while preserving the current extension', async () => {
      writeFile('archive.final.png', 'content');
      const asset = createAsset('archive.final.png');

      const result = await client.renameAssetBasename(project.id, asset.id, 'renamed');

      expect(result.relative_path).toBe('renamed.png');
      expect(result.filename).toBe('renamed.png');
      expect(fs.existsSync(path.join(absPath, 'archive.final.png'))).toBe(false);
      expect(fs.existsSync(path.join(absPath, 'renamed.png'))).toBe(true);
    });

    it('validates the reconstructed filename for basename renames', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');

      await expect(client.renameAssetBasename(project.id, asset.id, 'bad/name')).rejects.toThrow(AssetActionError);
      expect(fs.existsSync(path.join(absPath, 'a.png'))).toBe(true);
    });

    it('rejects a missing basename before reconstructing the filename', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');

      await expect(client.renameAssetBasename(project.id, asset.id, undefined)).rejects.toThrow(AssetActionError);
      expect(fs.existsSync(path.join(absPath, 'a.png'))).toBe(true);
    });

    it('preserves only the final extension for multi-dot filenames', async () => {
      writeFile('scene.v2.kra', 'content');
      const asset = createAsset('scene.v2.kra');

      const result = await client.renameAssetBasename(project.id, asset.id, 'final-scene');

      expect(result.filename).toBe('final-scene.kra');
      expect(fs.existsSync(path.join(absPath, 'final-scene.kra'))).toBe(true);
    });

    it('keeps extensionless assets extensionless', async () => {
      writeFile('README', 'content');
      const asset = createAsset('README');

      const result = await client.renameAssetBasename(project.id, asset.id, 'NOTES');

      expect(result.filename).toBe('NOTES');
      expect(result.extension).toBe('');
      expect(fs.existsSync(path.join(absPath, 'NOTES'))).toBe(true);
    });

    it('rejects invalid, unchanged, and case-only basenames before filesystem mutation', async () => {
      writeFile('photo.PNG', 'content');
      const asset = createAsset('photo.PNG');

      for (const [basename, code] of [
        ['photo', 'UNCHANGED_LOCATION'],
        ['PHOTO', 'CASE_ONLY_RENAME_UNSUPPORTED'],
        ['bad/name', 'INVALID_FILENAME'],
        ['bad.', 'INVALID_FILENAME'],
        ['CON', 'INVALID_FILENAME'],
      ]) {
        try {
          await client.renameAssetBasename(project.id, asset.id, basename);
          expect.unreachable();
        } catch (err) {
          expect(err).toBeInstanceOf(AssetActionError);
          expect(err.code).toBe(code);
        }
        expect(fs.existsSync(path.join(absPath, 'photo.PNG'))).toBe(true);
      }
    });

    it('preserves the current extension casing from the project path', async () => {
      writeFile('photo.PNG', 'content');
      const asset = createAsset('photo.PNG');

      const result = await client.renameAssetBasename(project.id, asset.id, 'renamed');

      expect(result.filename).toBe('renamed.PNG');
      expect(fs.existsSync(path.join(absPath, 'renamed.PNG'))).toBe(true);
    });

    it('preserves category_id and nested_path', async () => {
      const category = createEnabledCategory('Renders', 'renders');
      writeFile('renders/final/old.png', 'content');
      const asset = createAsset('renders/final/old.png', {
        categoryId: category.id, nestedPath: 'final',
      });

      const result = await client.renameAsset(project.id, asset.id, 'new.png');

      expect(result.relative_path).toBe('renders/final/new.png');
      expect(result.category_id).toBe(category.id);
      expect(result.nested_path).toBe('final');
    });

    it('rejects an unchanged filename', async () => {
      writeFile('same.png', 'content');
      const asset = createAsset('same.png');
      await expect(client.renameAsset(project.id, asset.id, 'same.png')).rejects.toThrow(AssetActionError);
      try {
        await client.renameAsset(project.id, asset.id, 'same.png');
      } catch (err) {
        expect(err.code).toBe('UNCHANGED_LOCATION');
      }
    });

    it('rejects a case-only rename', async () => {
      writeFile('same.png', 'content');
      const asset = createAsset('same.png');
      try {
        await client.renameAsset(project.id, asset.id, 'SAME.png');
        expect.unreachable();
      } catch (err) {
        expect(err).toBeInstanceOf(AssetActionError);
        expect(err.code).toBe('CASE_ONLY_RENAME_UNSUPPORTED');
      }
    });

    it('rejects an invalid filename', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      try {
        await client.renameAsset(project.id, asset.id, '..');
        expect.unreachable();
      } catch (err) {
        expect(err).toBeInstanceOf(AssetActionError);
        expect(err.code).toBe('INVALID_FILENAME');
      }
      // No filesystem mutation attempted.
      expect(fs.existsSync(path.join(absPath, 'a.png'))).toBe(true);
    });

    it('rejects Win32-forbidden characters before any filesystem mutation', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');

      const renameSpy = vi.spyOn(fs, 'renameSync');
      for (const badName of ['foo<bar.png', 'foo>bar.png', 'foo:bar.png', 'foo"bar.png', 'foo|bar.png', 'foo?bar.png', 'foo*bar.png', 'C:foo.png']) {
        try {
          await client.renameAsset(project.id, asset.id, badName);
          expect.unreachable();
        } catch (err) {
          expect(err).toBeInstanceOf(AssetActionError);
          expect(err.code).toBe('INVALID_FILENAME');
        }
      }

      expect(renameSpy).not.toHaveBeenCalled();
      renameSpy.mockRestore();
      expect(fs.existsSync(path.join(absPath, 'a.png'))).toBe(true);
    });

    it('rejects when another asset row already owns the destination path', async () => {
      writeFile('a.png', 'content');
      writeFile('b.png', 'content');
      const asset = createAsset('a.png');
      createAsset('b.png');

      const renameSpy = vi.spyOn(fs, 'renameSync');
      try {
        await client.renameAsset(project.id, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err).toBeInstanceOf(AssetActionError);
        expect(err.code).toBe('DESTINATION_CONFLICT');
      }
      expect(renameSpy).not.toHaveBeenCalled();
      renameSpy.mockRestore();
    });

    it('rejects when the filesystem destination exists but no database row does', async () => {
      writeFile('a.png', 'content');
      writeFile('b.png', 'filesystem-only'); // no matching asset row for b.png
      const asset = createAsset('a.png');

      const renameSpy = vi.spyOn(fs, 'renameSync');
      try {
        await client.renameAsset(project.id, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err).toBeInstanceOf(AssetActionError);
        expect(err.code).toBe('DESTINATION_CONFLICT');
      }
      expect(renameSpy).not.toHaveBeenCalled();
      renameSpy.mockRestore();
      // The pre-existing file must not have been touched.
      expect(fs.readFileSync(path.join(absPath, 'b.png'), 'utf8')).toBe('filesystem-only');
    });

    it('rejects when the filesystem destination is a directory', async () => {
      writeFile('a.png', 'content');
      fs.mkdirSync(path.join(absPath, 'b.png'));
      const asset = createAsset('a.png');

      try {
        await client.renameAsset(project.id, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('DESTINATION_CONFLICT');
      }
    });

    it.skipIf(!HAS_SYMLINKS)('rejects when the filesystem destination is a symlink', async () => {
      writeFile('a.png', 'content');
      const outside = path.join(tmpDir, 'outside.png');
      fs.writeFileSync(outside, 'evil');
      fs.symlinkSync(outside, path.join(absPath, 'b.png'), 'file');
      const asset = createAsset('a.png');

      try {
        await client.renameAsset(project.id, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('DESTINATION_CONFLICT');
      }
    });
  });

  describe('reserved ownership-marker filename', () => {
    it('refuses to rename, move, or copy an asset onto the project-root marker name', async () => {
      const category = createEnabledCategory('Renders', 'renders');
      // New projects carry a real ownership marker at the project root.
      const markerBefore = fs.readFileSync(path.join(absPath, '.creatorcrate-owner'));
      writeFile('a.png', 'content');
      const rootAsset = createAsset('a.png');
      writeFile('renders/.creatorcrate-owner', 'user content');
      const nested = createAsset('renders/.creatorcrate-owner', { categoryId: category.id });

      await expect(client.renameAsset(project.id, rootAsset.id, '.creatorcrate-owner'))
        .rejects.toThrowError(expect.objectContaining({ code: 'INVALID_FILENAME' }));
      await expect(client.renameAsset(project.id, rootAsset.id, '.CreatorCrate-Owner'))
        .rejects.toThrowError(expect.objectContaining({ code: 'INVALID_FILENAME' }));
      await expect(client.moveAsset(project.id, nested.id, UNCATEGORIZED))
        .rejects.toThrowError(expect.objectContaining({ code: 'INVALID_FILENAME' }));
      await expect(client.moveAssets(project.id, [nested.id], UNCATEGORIZED))
        .rejects.toThrowError(expect.objectContaining({ code: 'BATCH_PRECHECK_FAILED' }));
      await expect(client.copyAssets(project.id, [nested.id], UNCATEGORIZED))
        .rejects.toThrowError(expect.objectContaining({ code: 'COPY_PRECHECK_FAILED' }));

      expect(fs.readFileSync(path.join(absPath, '.creatorcrate-owner')).equals(markerBefore)).toBe(true);
      expect(fs.readFileSync(path.join(absPath, 'renders', '.creatorcrate-owner'), 'utf8')).toBe('user content');
      expect(fs.existsSync(path.join(absPath, 'a.png'))).toBe(true);
    });

    it('treats the marker name inside a category as ordinary content', async () => {
      const renders = createEnabledCategory('Renders', 'renders');
      const wip = createEnabledCategory('Sketches', 'sketches');
      const markerBefore = fs.readFileSync(path.join(absPath, '.creatorcrate-owner'));
      writeFile('renders/notes.txt', 'notes');
      writeFile('sketches/.creatorcrate-owner', 'wip content');
      const notes = createAsset('renders/notes.txt', { categoryId: renders.id });
      const wipMarkerNamed = createAsset('sketches/.creatorcrate-owner', { categoryId: wip.id });

      // Rename within a category onto the marker name.
      const renamed = await client.renameAsset(project.id, notes.id, '.creatorcrate-owner');
      expect(renamed.relative_path).toBe('renders/.creatorcrate-owner');
      expect(fs.readFileSync(path.join(absPath, 'renders', '.creatorcrate-owner'), 'utf8')).toBe('notes');

      // The nested marker-named asset stays operable: it can be renamed away…
      const renamedAway = await client.renameAsset(project.id, wipMarkerNamed.id, 'kept.txt');
      expect(renamedAway.relative_path).toBe('sketches/kept.txt');
      // …and a basename rename onto the marker name inside a category works.
      const byBasename = await client.renameAssetBasename(project.id, renamedAway.id, '.creatorcrate-owner');
      expect(byBasename.relative_path).toBe('sketches/.creatorcrate-owner.txt');

      // Move and copy into another category keep the name.
      const moved = await client.moveAsset(project.id, renamed.id, wip.id);
      expect(moved.relative_path).toBe('sketches/.creatorcrate-owner');
      const copied = await client.copyAssets(project.id, [moved.id], renders.id);
      expect(copied).toMatchObject({ copiedCount: 1, requestedCount: 1 });
      expect(fs.readFileSync(path.join(absPath, 'renders', '.creatorcrate-owner'), 'utf8')).toBe('notes');

      // Only a root-level destination is reserved; the marker is untouched.
      await expect(client.moveAsset(project.id, moved.id, UNCATEGORIZED))
        .rejects.toThrowError(expect.objectContaining({ code: 'INVALID_FILENAME' }));
      expect(fs.readFileSync(path.join(absPath, '.creatorcrate-owner')).equals(markerBefore)).toBe(true);
    });
  });

  describe('moveAsset', () => {
    it('moves an asset into an enabled category root', async () => {
      const category = createEnabledCategory('Renders', 'renders');
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');

      const result = await client.moveAsset(project.id, asset.id, category.id);

      expect(result.relative_path).toBe('renders/a.png');
      expect(result.category_id).toBe(category.id);
      expect(fs.existsSync(path.join(absPath, 'renders', 'a.png'))).toBe(true);
      expect(fs.existsSync(path.join(absPath, 'a.png'))).toBe(false);
    });

    it('moves an asset to Uncategorized (project root)', async () => {
      const category = createEnabledCategory('Renders', 'renders');
      writeFile('renders/a.png', 'content');
      const asset = createAsset('renders/a.png', { categoryId: category.id, nestedPath: '' });

      const result = await client.moveAsset(project.id, asset.id, UNCATEGORIZED);

      expect(result.relative_path).toBe('a.png');
      expect(result.category_id).toBeNull();
      expect(fs.existsSync(path.join(absPath, 'a.png'))).toBe(true);
    });

    it('resets nested_path to empty on move', async () => {
      const staging = createEnabledCategory('Staging', 'staging');
      const rendersCategory = createEnabledCategory('Renders', 'renders');
      writeFile('staging/sub/a.png', 'content');
      const asset = createAsset('staging/sub/a.png', { categoryId: staging.id, nestedPath: 'sub' });

      const result = await client.moveAsset(project.id, asset.id, rendersCategory.id);

      expect(result.nested_path).toBe('');
    });

    it('updates category_id correctly', async () => {
      const category = createEnabledCategory('Renders', 'renders');
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      const result = await client.moveAsset(project.id, asset.id, category.id);
      expect(result.category_id).toBe(category.id);
    });

    it('rejects a disabled destination category', async () => {
      const category = createDisabledCategory('Archive', 'archive');
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');

      try {
        await client.moveAsset(project.id, asset.id, category.id);
        expect.unreachable();
      } catch (err) {
        expect(err).toBeInstanceOf(AssetActionError);
        expect(err.code).toBe('DESTINATION_CATEGORY_DISABLED');
      }
    });

    it('rejects a nonexistent destination category', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      try {
        await client.moveAsset(project.id, asset.id, 999999);
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('DESTINATION_CATEGORY_INVALID');
      }
    });

    it('rejects a category owned by a different project', async () => {
      const other = projectService.create(validProjectInput({ title: 'Other Project' }));
      const otherCategory = categoryRecords(db).add(other.id, { displayName: 'Renders', directorySlug: 'renders' }, projectsRoot);

      writeFile('a.png', 'content');
      const asset = createAsset('a.png');

      try {
        await client.moveAsset(project.id, asset.id, otherCategory.id);
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('DESTINATION_CATEGORY_INVALID');
      }
    });

    it('rejects a category whose directory does not exist', async () => {
      const category = createCategoryRowWithoutDir('Ghost', 'ghost');
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');

      try {
        await client.moveAsset(project.id, asset.id, category.id);
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('DESTINATION_DIRECTORY_MISSING');
      }
    });

    it.skipIf(!HAS_SYMLINKS)('rejects a category directory that is a symlink', async () => {
      const category = createCategoryRowWithoutDir('Linked', 'linked');
      const outsideDir = path.join(tmpDir, 'outside-dir');
      fs.mkdirSync(outsideDir, { recursive: true });
      fs.symlinkSync(outsideDir, path.join(absPath, 'linked'), 'junction');

      writeFile('a.png', 'content');
      const asset = createAsset('a.png');

      try {
        await client.moveAsset(project.id, asset.id, category.id);
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('DESTINATION_DIRECTORY_UNSAFE');
      }
    });

    it('rejects an unchanged destination', async () => {
      const category = createEnabledCategory('Renders', 'renders');
      writeFile('renders/a.png', 'content');
      const asset = createAsset('renders/a.png', { categoryId: category.id, nestedPath: '' });

      try {
        await client.moveAsset(project.id, asset.id, category.id);
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('UNCHANGED_LOCATION');
      }
    });

    it('rejects an arbitrary string destination rather than treating it as a category ID', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      try {
        await client.moveAsset(project.id, asset.id, 'exports');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('DESTINATION_CATEGORY_INVALID');
      }
    });
  });

  describe('source validation', () => {
    it('rejects an asset row marked missing', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      assetRepository.markAllMissing(project.id);

      try {
        await client.renameAsset(project.id, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('ASSET_MISSING');
      }
    });

    it('rejects a missing source file', async () => {
      const asset = createAsset('missing.png'); // never written to disk
      try {
        await client.renameAsset(project.id, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('SOURCE_MISSING');
      }
    });

    it.skipIf(!HAS_SYMLINKS)('rejects a symlinked source', async () => {
      const outside = path.join(tmpDir, 'outside.png');
      fs.writeFileSync(outside, 'evil');
      fs.symlinkSync(outside, path.join(absPath, 'link.png'), 'file');
      const asset = createAsset('link.png');

      try {
        await client.renameAsset(project.id, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('SOURCE_SYMLINK');
      }
    });

    it('rejects a directory source', async () => {
      fs.mkdirSync(path.join(absPath, 'a-dir'));
      const asset = createAsset('a-dir');

      try {
        await client.renameAsset(project.id, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('SOURCE_NOT_REGULAR');
      }
    });

    it('rejects an archived project', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      archiveProjectRecord(db, project.id);

      try {
        await client.renameAsset(project.id, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('PROJECT_ARCHIVED');
      }
    });

    it('rejects an asset that does not belong to the project', async () => {
      const other = projectService.create(validProjectInput({ title: 'Other Project' }));
      const otherAbsPath = resolveProjectDir(projectsRoot, other.project_dir);
      fs.writeFileSync(path.join(otherAbsPath, 'a.png'), 'content');
      const otherAsset = assetRepository.upsert(other.id, 'a.png', {
        filename: 'a.png', extension: 'png', mimeType: 'image/png', sizeBytes: 5, modifiedAt: null,
      });

      try {
        await client.renameAsset(project.id, otherAsset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('ASSET_NOT_FOUND');
      }
    });

    it('rejects an unknown project ID', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      try {
        await client.renameAsset(999999, asset.id, 'b.png');
        expect.unreachable();
      } catch (err) {
        expect(err.code).toBe('PROJECT_NOT_FOUND');
      }
    });

    it('rejects non-positive-integer IDs', async () => {
      for (const invalid of [0, -1, 1.5, 'x', null]) {
        try {
          await client.renameAsset(invalid, 1, 'b.png');
          expect.unreachable();
        } catch (err) {
          expect(err.code).toBe('INVALID_PROJECT_ID');
        }
      }
      for (const invalid of [0, -1, 1.5, 'x', null]) {
        try {
          await client.renameAsset(project.id, invalid, 'b.png');
          expect.unreachable();
        } catch (err) {
          expect(err.code).toBe('INVALID_ASSET_ID');
        }
      }
    });
  });

  describe('preservation', () => {
    it('leaves the asset ID unchanged', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      const result = await client.renameAsset(project.id, asset.id, 'b.png');
      expect(result.id).toBe(asset.id);
      expect(assetRepository.findById(asset.id)).toBeTruthy();
    });

    it('leaves release_assets associations, roles, and sort_order unchanged', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      const release = insertRelease();
      linkReleaseAsset(release.id, asset.id, 'primary', 4);

      await client.renameAsset(project.id, asset.id, 'b.png');

      const link = db.prepare(
        'SELECT release_id, asset_id, role, sort_order FROM release_assets WHERE release_id = ? AND asset_id = ?'
      ).get(release.id, asset.id);
      expect(link).toMatchObject({ release_id: release.id, asset_id: asset.id, role: 'primary', sort_order: 4 });
    });

    it('leaves an existing legacy project.json byte-identical', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      const manifestPath = path.join(absPath, MANIFEST_FILENAME);
      fs.writeFileSync(manifestPath, '{"legacy": "sidecar"}');
      const before = fs.readFileSync(manifestPath);

      await client.renameAsset(project.id, asset.id, 'b.png');

      const after = fs.readFileSync(manifestPath);
      expect(after.equals(before)).toBe(true);
    });

    it('leaves preview-cache sentinel files unchanged', async () => {
      writeFile('a.png', 'content');
      const asset = createAsset('a.png');
      const cacheDir = getCacheDir(previewRoot, project.id, asset.id);
      fs.mkdirSync(cacheDir, { recursive: true });
      const sentinelPath = path.join(cacheDir, 'thumbnail.webp');
      fs.writeFileSync(sentinelPath, 'cached-bytes');

      await client.renameAsset(project.id, asset.id, 'b.png');

      expect(fs.readFileSync(sentinelPath, 'utf8')).toBe('cached-bytes');
    });
  });
});
