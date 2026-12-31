// Native pending-path protection read by the existing callers through their
// optional (dormant) composition seam, against the exact candidate schema.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { randomBytes } from 'node:crypto';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import { createProjectRepository, createProjectService, formatProjectDirName } from './helpers/project-records.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { UNCATEGORIZED } from '../src/native/asset-action-client.js';
import { assetActionClientOf } from './helpers/catalogue-changes-core.js';
import { coreScansOf } from './helpers/core-scans.js';
import { readLive } from './helpers/catalogue-core.js';
import { createSourceAnimationService } from '../src/services/source-animation-service.js';
import { createPreviewService, PreviewPublicationJournalError } from '../src/services/preview-service.js';
import { createProjectImageSettingsService } from '../src/services/project-image-settings-service.js';
import { createGeneratedImagePublicationRepository } from '../src/data/generated-image-publication-repository.js';
import { createGeneratedImagePublicationLifecycleRepository } from '../src/data/generated-image-publication-lifecycle-repository.js';
import { createGeneratedImagePublicationLifecycleService } from '../src/services/generated-image-publication-lifecycle-service.js';
import { createManagedUploadTracker } from '../src/services/managed-upload-tracker.js';
import { createProcessingJobService } from '../src/services/processing-job-service.js';
import { getCacheDir, readCurrentPointer } from '../src/storage/preview-cache.js';
import { createMediaService } from '../src/services/media-service.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { createNativePendingPaths, pathsIntersect, NativePathPendingError } from '../src/native/pending-paths.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { bindTestProjectOwnership } from './helpers/project-ownership.js';
import { openTestDatabase } from './helpers/database.js';

const ROOT_LABEL = 'projects';
const hex = () => randomBytes(16).toString('hex');

describe('pathsIntersect', () => {
  it('matches whole path segments only', () => {
    expect(pathsIntersect('art/a.png', 'art/a.png')).toBe(true);
    expect(pathsIntersect('art', 'art/a.png')).toBe(true);
    expect(pathsIntersect('art/a.png', 'art')).toBe(true);
    expect(pathsIntersect('', 'art/a.png')).toBe(true);
    expect(pathsIntersect('art\\a.png', 'art/a.png/')).toBe(true);
    expect(pathsIntersect('art/a.png', 'art/a.png.bak')).toBe(false);
    expect(pathsIntersect('art', 'artwork/a.png')).toBe(false);
    expect(pathsIntersect('art/a', 'art/b')).toBe(false);
  });

  // Storage that ignores case may be served to a Linux process, so native
  // admission treats these as one entry on every host.
  it('compares names as native admission does, whatever the host', () => {
    expect(pathsIntersect('Exports/Cover.png', 'exports/cover.png')).toBe(true);
    expect(pathsIntersect('EXPORTS', 'exports/cover.png')).toBe(true);
    expect(pathsIntersect('ÉTÉ/x', 'été/x')).toBe(true);
    expect(pathsIntersect('ΟΔΟΣ', 'οδοσ')).toBe(true);
    expect(pathsIntersect('ΟΔΟΣ', 'οδος')).toBe(true);
    expect(pathsIntersect('Art/a', 'art/ab')).toBe(false);
  });
});

describe('native pending paths through existing callers', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let fence;
  let projectService;
  let projectRepo;
  let assetRepository;
  let coordinator;
  let project;
  let absPath;

  const currentGeneration = () => db.prepare("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'")
    .pluck().get();

  function seedOperation({ projectId = project.id, rootLabel = ROOT_LABEL, phase = 'executing', generation, items,
    origin = 'native' }) {
    const id = hex();
    const now = Date.now();
    db.prepare(`
      INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir,
        phase, outcome, created_at, updated_at, origin, legacy)
      VALUES (?, ?, 'Fixture', ?, ?, ?, ?, ?, ?, ?, ?, ?)
    `).run(id, generation ?? currentGeneration(),
      projectId, rootLabel, `op-${id}`, phase, phase === 'settled' ? 'resolved' : null, now, now,
      origin, origin === 'legacy' ? '{}' : null);
    items.forEach((item, ordinal) => {
      db.prepare(`
        INSERT INTO native_operation_items (operation_id, ordinal, effect, path, source_path, state, pending)
        VALUES (?, ?, ?, ?, ?, ?, ?)
      `).run(id, ordinal, item.effect ?? 'publish', item.path, item.sourcePath ?? null,
        item.state ?? 'uncertain', item.pending === false ? 0 : 1);
    });
    return id;
  }

  function settle(operationId) {
    db.prepare("UPDATE native_operations SET phase = 'settled', outcome = 'resolved' WHERE operation_id = ?").run(operationId);
  }

  // Core serves the database file itself, and binds the workspace the seeded
  // operations then belong to before anything is held.
  async function served() {
    readLive(db);
    await coreScansOf(db, projectsRoot).scanScheduledProject(project.id);
  }

  function writeFile(relativePath, content = 'bytes') {
    const target = path.join(absPath, relativePath);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content);
  }

  function indexAsset(relativePath, overrides = {}) {
    const filename = relativePath.split('/').pop();
    const extension = filename.split('.').pop();
    return assetRepository.upsert(project.id, relativePath, {
      filename, extension, mimeType: 'image/png', sizeBytes: 5, modifiedAt: null,
      categoryId: null, nestedPath: '', ...overrides,
    });
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-native-pending-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(tmpDir, 'app.db'));
    fence = createNativePendingPaths(db, { rootLabel: ROOT_LABEL });

    const assetCategoryService = createAssetCategoryService(createAssetCategoryRepository(db));
    projectService = createProjectService(db, projectsRoot, {
      assetCategoryService,
      projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
    });
    projectRepo = createProjectRepository(db);
    assetRepository = createAssetRepository(db);
    coordinator = createProjectOperationCoordinator();

    project = projectRepo.create({
      title: 'Pending', slug: 'pending', description: '', notes: '', status: 'tbd', projectType: 'images',
      priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null,
    });
    const dirName = formatProjectDirName(project.id, project.slug);
    absPath = path.join(projectsRoot, dirName);
    fs.mkdirSync(absPath);
    project = projectRepo.setProjectDir(project.id, dirName);
    bindTestProjectOwnership(db, project.id, absPath);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('reads the native projection: pending items of unsettled operations in one scope, any generation', () => {
    const older = seedOperation({ generation: hex(), items: [{ path: 'old.png' }] });
    seedOperation({ items: [{ path: 'residue.png', state: 'not_applied', pending: false }] });
    const settled = seedOperation({ items: [{ path: 'done.png' }] });
    settle(settled);
    seedOperation({ rootLabel: 'watermarks', items: [{ path: 'other-root.png' }] });
    const moving = seedOperation({ items: [{ effect: 'move', path: 'art/moved.png', sourcePath: 'moved.png' }] });

    expect(fence.read(project.id)).toEqual([
      { operationId: older, ordinal: 0, path: 'old.png', sourcePath: null },
      { operationId: moving, ordinal: 0, path: 'art/moved.png', sourcePath: 'moved.png' },
    ]);
    expect(fence.read(project.id + 1)).toEqual([]);
    expect(fence.conflicts(project.id, ['moved.png', 'done.png', 'residue.png', 'old.png.txt'])
      .map((hit) => hit.path)).toEqual(['moved.png']);
    expect(() => fence.assertClear(project.id, ['old.png'])).toThrow(NativePathPendingError);
  });

  describe('asset mutations', () => {
    const actions = () => assetActionClientOf(db, projectsRoot, { projectOperationCoordinator: coordinator });

    it('refuses a move touching a pending source or destination and leaves the file in place', async () => {
      await served();
      for (const name of ['a.png', 'b.png', 'a.png.bak']) writeFile(`art/${name}`);
      const pending = indexAsset('art/a.png');
      const intoSource = indexAsset('art/b.png');
      const similar = indexAsset('art/a.png.bak');
      // A native movement took b.png to out/b.png; both ends stay protected.
      seedOperation({ items: [{ path: 'art/a.png' }, { effect: 'move', path: 'out/b.png', sourcePath: 'b.png' }] });
      const service = actions();

      for (const asset of [pending, intoSource]) {
        await expect(service.moveAssets(project.id, [asset.id], UNCATEGORIZED))
          .rejects.toEqual(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
        expect(fs.existsSync(path.join(absPath, asset.relative_path))).toBe(true);
        expect(assetRepository.findById(asset.id).relative_path).toBe(asset.relative_path);
      }

      // A similarly named neighbour is not a segment match.
      expect((await service.moveAssets(project.id, [similar.id], UNCATEGORIZED)).movedCount).toBe(1);
    });

    it('releases the restriction once the operation settles', async () => {
      await served();
      writeFile('a.png');
      const asset = indexAsset('a.png');
      const operationId = seedOperation({ items: [{ path: 'a.png' }] });
      const service = actions();
      await expect(service.deleteAssets(project.id, [asset.id])).rejects.toEqual(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
      settle(operationId);
      expect((await service.deleteAssets(project.id, [asset.id])).deletedCount).toBe(1);
    });

    it('refuses a destination that differs from a vacated pending path only in case', async () => {
      await served();
      // The operation holds the original elsewhere, so nothing on disk says
      // the name is taken; storage that ignores case would lose it its place.
      writeFile('art/cover.png');
      const draft = indexAsset('art/cover.png');
      seedOperation({ items: [{ effect: 'capture', path: 'Cover.png', state: 'applied' }] });
      await expect(actions().moveAssets(project.id, [draft.id], UNCATEGORIZED))
        .rejects.toEqual(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
      expect(fs.readdirSync(path.join(absPath, 'art'))).toEqual(['cover.png']);
    });

  });

  it('withholds request-time catalogue writes from a protected source and keeps unrelated ones', () => {
    writeFile('pending.png', 'changed bytes');
    writeFile('free.png', 'changed bytes');
    const pending = indexAsset('pending.png');
    const free = indexAsset('free.png');
    seedOperation({ items: [{ path: 'pending.png' }] });
    const sources = createSourceAnimationService({
      assetRepository, projectRepository: projectRepo, projectsRoot,
      projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
      nativePendingPaths: fence,
    });

    expect(sources.reconcileSource(pending)).toBeNull();
    expect(assetRepository.findById(pending.id)).toEqual(pending);
    expect(sources.reconcileSource(free)).toMatchObject({ size_bytes: 13, source_generation: 1 });
  });

  it('keeps ordinary original delivery available for a protected asset', async () => {
    writeFile('pending.png', 'original bytes');
    const pending = indexAsset('pending.png', { sizeBytes: 14 });
    seedOperation({ items: [{ path: 'pending.png' }] });
    const previewRoot = path.join(tmpDir, 'previews');
    fs.mkdirSync(previewRoot);
    const media = createMediaService({
      previewService: createPreviewService({ db, projectsRoot, previewRoot, nativePendingPaths: fence,
        projectOperationCoordinator: coordinator }),
      projectsRoot,
      previewRoot,
    });

    const response = media.prepareOriginalResponse(project.id, pending.id);
    const chunks = [];
    for await (const chunk of response.stream) chunks.push(chunk);
    expect(Buffer.concat(chunks).toString()).toBe('original bytes');
  });

  describe('queued Rename', () => {
    it('refuses before the first file when a later selected source or destination is pending', async () => {
      await served();
      for (const name of ['one.png', 'two.png', 'three.png']) writeFile(name);
      const assets = ['one.png', 'two.png', 'three.png'].map((name) => indexAsset(name));
      const executor = assetActionClientOf(db, projectsRoot, { projectOperationCoordinator: coordinator });
      const jobs = createProcessingJobService({ projectOperationCoordinator: coordinator });
      const renames = assets.map((asset, index) => ({ assetId: asset.id, basename: `renamed-${index}` }));
      async function queuedRename() {
        let error = null;
        const jobId = jobs.enqueue({
          projectId: project.id, operation: 'rename', assetCount: renames.length,
          execute: async ({ updateProgress }) => {
            try {
              return await executor.renameAssets(project.id, renames.map((entry) => entry.assetId), { renames }, updateProgress);
            } catch (err) { error = err; throw err; }
          },
        });
        await jobs.waitForIdle();
        return { job: jobs.getJob(jobId), error };
      }
      const unchanged = () => {
        expect(fs.readdirSync(absPath).filter((name) => name.endsWith('.png')).sort())
          .toEqual(['one.png', 'three.png', 'two.png']);
        expect(assets.map((asset) => assetRepository.findById(asset.id).relative_path))
          .toEqual(['one.png', 'two.png', 'three.png']);
      };

      const destination = seedOperation({ items: [{ path: 'renamed-2.png' }] });
      let outcome = await queuedRename();
      expect(outcome.job.state).toBe('failed');
      expect(outcome.error).toMatchObject({ code: 'NATIVE_PATH_PENDING' });
      unchanged();
      settle(destination);

      const source = seedOperation({ items: [{ effect: 'move', path: 'out/three.png', sourcePath: 'three.png' }] });
      outcome = await queuedRename();
      expect(outcome.job.state).toBe('failed');
      expect(outcome.error).toMatchObject({ code: 'NATIVE_PATH_PENDING' });
      unchanged();
      settle(source);

      outcome = await queuedRename();
      expect(outcome.job).toMatchObject({ state: 'succeeded', result: { requestedCount: 3, changedCount: 3 } });
      expect(assets.map((asset) => assetRepository.findById(asset.id).relative_path))
        .toEqual(['renamed-0.png', 'renamed-1.png', 'renamed-2.png']);
    });
  });

  describe('derivative publication', () => {
    let previewRoot;
    let imageSettings;
    let publications;

    beforeEach(() => {
      previewRoot = path.join(tmpDir, 'previews');
      fs.mkdirSync(previewRoot);
      imageSettings = createProjectImageSettingsService({ settings: createAppMetaRepository(db) });
      publications = createGeneratedImagePublicationRepository(db);
    });

    function previews(overrides = {}) {
      return createPreviewService({
        db, projectsRoot, previewRoot, projectImageSettingsService: imageSettings,
        generatedImagePublicationRepository: publications,
        nativePendingPaths: fence, projectOperationCoordinator: coordinator, ...overrides,
      });
    }

    function lifecycle() {
      return createGeneratedImagePublicationLifecycleService({
        repository: createGeneratedImagePublicationLifecycleRepository(db), publications,
        previewService: previews(), managedUploadTracker: createManagedUploadTracker(),
        schedule: () => null, nativePendingPaths: fence,
      });
    }

    async function runLifecycle(service) {
      service.prepare();
      service.signal();
      await service.waitForIdle();
      return service.readiness();
    }

    async function publishedAsset(name) {
      const sharp = (await import('sharp')).default;
      writeFile(name, await sharp({ create: { width: 64, height: 48, channels: 3, background: { r: 80, g: 120, b: 200 } } })
        .png().toBuffer());
      const stat = fs.statSync(path.join(absPath, name));
      const asset = indexAsset(name, { sizeBytes: stat.size, modifiedAt: stat.mtime.toISOString() });
      await previews().getPreview(project.id, asset.id);
      return { asset, committed: publications.findPublication(project.id, asset.id) };
    }

    const regenerate = (service, asset) => service.ensureTargetGeneration(
      project.id, asset.id, imageSettings.getPolicy(), () => true, { force: true });
    const pointerDir = (asset) => readCurrentPointer(previewRoot, project.id, asset.id).pointer.dir;

    it('refuses the final pointer and index publication once a hold begins after the intent', async () => {
      const { asset, committed } = await publishedAsset('art.png');
      expect(committed.directoryName).toBe(pointerDir(asset));

      let operationId;
      const racing = previews({ _hooks: { beforePointerWrite: () => {
        expect(publications.findIntent(project.id, asset.id)).not.toBeNull();
        operationId = seedOperation({ items: [{ path: 'art.png' }] });
      } } });
      await expect(regenerate(racing, asset)).rejects.toMatchObject({ code: 'NATIVE_PATH_PENDING' });

      // The published derivative is untouched; the candidate and its intent are gone.
      expect(pointerDir(asset)).toBe(committed.directoryName);
      expect(publications.findPublication(project.id, asset.id)).toEqual(committed);
      expect(publications.findIntent(project.id, asset.id)).toBeNull();
      expect(fs.readdirSync(getCacheDir(previewRoot, project.id, asset.id)).filter((name) => /^(r|tmp)-/.test(name)))
        .toEqual([committed.directoryName]);

      settle(operationId);
      await regenerate(previews(), asset);
      expect(pointerDir(asset)).not.toBe(committed.directoryName);
      expect(publications.findPublication(project.id, asset.id).directoryName).toBe(pointerDir(asset));
    });

    it('refuses rather than waits while other project work holds the coordinator', async () => {
      const { asset, committed } = await publishedAsset('art.png');
      let release;
      const busy = previews({ _hooks: { beforePointerWrite: () => {
        coordinator.runAsync(project.id, () => new Promise((resolve) => { release = resolve; }));
      } } });
      await expect(regenerate(busy, asset)).rejects.toMatchObject({ code: 'PROJECT_OPERATION_IN_PROGRESS' });
      release();
      expect(pointerDir(asset)).toBe(committed.directoryName);
      expect(publications.findIntent(project.id, asset.id)).toBeNull();
    });

    it('retains a recovered finalization while its source is protected', async () => {
      const { asset, committed } = await publishedAsset('art.png');
      const failing = { ...publications, finalizePublication: () => { throw new Error('database unavailable'); } };
      await expect(regenerate(previews({ generatedImagePublicationRepository: failing }), asset))
        .rejects.toBeInstanceOf(PreviewPublicationJournalError);
      const intent = publications.findIntent(project.id, asset.id);
      expect(pointerDir(asset)).toBe(intent.candidateDirectoryName);

      const operationId = seedOperation({ items: [{ path: 'art.png' }] });
      const service = lifecycle();
      expect((await runLifecycle(service)).recovery.retained).toEqual([{ assetId: asset.id, reason: 'native-pending' }]);
      expect(publications.findPublication(project.id, asset.id)).toEqual(committed);
      expect(publications.findIntent(project.id, asset.id)).toMatchObject({ intentId: intent.intentId });

      settle(operationId);
      expect((await runLifecycle(service)).recovery.unresolvedAssetIds).toEqual([]);
      expect(publications.findPublication(project.id, asset.id).directoryName).toBe(intent.candidateDirectoryName);
      expect(publications.findIntent(project.id, asset.id)).toBeNull();
    });

    it('does not import a legacy pair for a protected source', async () => {
      const held = await publishedAsset('held.png');
      const free = await publishedAsset('free.png');
      db.prepare('DELETE FROM generated_image_publications').run();
      seedOperation({ items: [{ path: 'held.png' }] });

      const readiness = await runLifecycle(lifecycle());

      expect(readiness.backfill).toMatchObject({ phase: 'completed', repairRequired: true });
      expect(readiness.backfill.counts).toMatchObject({ imported: 1, stale: 1 });
      expect(publications.findPublication(project.id, held.asset.id)).toBeNull();
      expect(pointerDir(held.asset)).toBe(held.committed.directoryName);
      expect(publications.findPublication(project.id, free.asset.id).directoryName).toBe(free.committed.directoryName);
    });
  });

  // That an application without the native composition restricts nothing is
  // shown by native-crossing-protection.test.js.
  it('is composed by nothing ordinary startup loads', () => {
    for (const file of ['../src/app.js', '../src/app-context.js', '../src/server.js']) {
      const source = fs.readFileSync(fileURLToPath(new URL(file, import.meta.url)), 'utf8');
      expect(source).not.toMatch(/native\/pending-paths|createNativePendingPaths/);
    }
  });
});
