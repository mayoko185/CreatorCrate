/**
 * PM-1B ownership-coverage correction.
 *
 * Every operation that mutates project-root files, or reads project-root
 * bytes and then changes SQLite authority, first proves (once per project per
 * logical operation) that the stored root is this project's bound, marked
 * directory. These tests substitute project B's real directory — B's marker
 * included — at project A's stored pathname and verify that A's operations
 * refuse it before touching anything, while ordinary external edits inside a
 * correctly owned root (the SMB workflow) keep working.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import sharp from 'sharp';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createProjectRepository, createProjectService, formatProjectDirName } from './helpers/project-records.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { UNCATEGORIZED } from '../src/native/asset-action-client.js';
import { createAssetProcessingService } from '../src/services/asset-processing-service.js';
import { createAssetProcessingPlanner } from '../src/services/asset-processing-planner.js';
import { createAssetProcessingScopeService } from '../src/services/asset-processing-scope-service.js';
import { AUTO_RENAME_ERROR_CODES } from '../src/native/auto-rename-client.js';
import { coreScansOf } from './helpers/core-scans.js';
import { createAutomaticProjectScanScheduler } from '../src/services/automatic-project-scan-scheduler.js';
import { createSourceAnimationService } from '../src/services/source-animation-service.js';
import { createPreviewService } from '../src/services/preview-service.js';
import { createMediaService } from '../src/services/media-service.js';
import { PRIMARY_IMAGE_PROVENANCE } from '../src/services/project-primary-image-service.js';
import { primaryImagesOf, storedPrimaryImages } from './helpers/project-primary-images.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { createProcessingConcurrencyService } from '../src/services/processing-concurrency-service.js';
import {
  assertSameDirectory,
  createProjectDirectoryOwnershipVerifier,
  isKnownDirectoryIdentity,
  ProjectOwnershipError,
} from '../src/services/project-directory-ownership.js';
import { createPngChunk, PNG_SIGNATURE } from '../src/services/workflow-prompt-editor.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';
import { PROJECT_OWNERSHIP_MARKER_FILENAME } from '../src/storage/project-ownership-marker.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { processingRecoveryEvidenceDependencies } from './helpers/processing-recovery-evidence.js';
import { makeZip } from './helpers/zip-fixture.js';
import { makeAnimatedWebp } from './helpers/animated-webp.js';
import { adoptionRecords, countMarkerOpens, snapshotTree, substituteProjectRoot } from './helpers/project-ownership.js';
import { openTestDatabase } from './helpers/database.js';
import { assetActionClientOf, autoRenameClientOf } from './helpers/catalogue-changes-core.js';

function projectInput(title) {
  return {
    title, description: '', notes: '', status: 'tbd', priority: 'normal',
    plannedDate: null, publishedDate: null, patreonUrl: null,
  };
}

const ownershipFailure = (code) => expect.objectContaining({ name: 'ProjectOwnershipError', code });

describe('PM-1B ownership coverage', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let projectRepository;
  let assetRepository;
  let assetCategoryRepository;
  let assetCategoryService;
  let ownershipRepository;
  let primaryImageRepository;
  let projectService;
  let coordinator;
  let capability;
  let projectA;
  let projectB;
  let aDir;
  let bDir;
  let finalA;
  let pngBytes;
  let substitution;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-ownership-coverage-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    projectRepository = createProjectRepository(db);
    assetRepository = createAssetRepository(db);
    assetCategoryRepository = createAssetCategoryRepository(db);
    assetCategoryService = createAssetCategoryService(assetCategoryRepository);
    ownershipRepository = createProjectDirectoryOwnershipRepository(db);
    primaryImageRepository = storedPrimaryImages(db);
    projectService = createProjectService(db, projectsRoot, {
      assetCategoryService,
      projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
      projectDirectoryOwnershipRepository: ownershipRepository,
    });
    // Real creation binds both projects: token A and token B on disk.
    projectA = projectService.create(projectInput('Alpha'));
    projectB = projectService.create(projectInput('Beta'));
    aDir = resolveProjectDir(projectsRoot, projectA.project_dir);
    bDir = resolveProjectDir(projectsRoot, projectB.project_dir);
    finalA = assetCategoryRepository.listProjectCategories(projectA.id)
      .find((category) => category.directory_slug === 'final');
    coordinator = createProjectOperationCoordinator();
    capability = Object.freeze({});
    pngBytes = await sharp({
      create: { width: 4, height: 4, channels: 4, background: { r: 200, g: 40, b: 40, alpha: 1 } },
    }).png().toBuffer();
    substitution = null;
  });

  afterEach(() => {
    vi.restoreAllMocks();
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // ── fixtures ──────────────────────────────────────────────────────────

  function writeFile(dir, relativePath, bytes) {
    const target = path.join(dir, ...relativePath.split('/'));
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, bytes);
    return target;
  }

  function index(project, dir, relativePath, bytes, { categoryId = null, mimeType = 'image/png' } = {}) {
    const target = writeFile(dir, relativePath, bytes);
    const stats = fs.statSync(target);
    const filename = relativePath.split('/').pop();
    return assetRepository.upsert(project.id, relativePath, {
      categoryId,
      nestedPath: '',
      filename,
      extension: filename.slice(filename.lastIndexOf('.') + 1).toLowerCase(),
      mimeType,
      sizeBytes: stats.size,
      modifiedAt: stats.mtime.toISOString(),
    });
  }

  function assetRows(projectId) {
    return db.prepare('SELECT * FROM assets WHERE project_id = ? ORDER BY id').all(projectId);
  }

  // B's real directory, B's marker included, now sits at A's stored path.
  function substituteBUnderA() {
    substitution = substituteProjectRoot(aDir, bDir);
    return snapshotTree(aDir);
  }

  function expectNoStagingResidue(...dirs) {
    for (const dir of dirs) {
      const residue = fs.readdirSync(dir).filter((name) => name.startsWith('.creatorcrate-')
        && name !== PROJECT_OWNERSHIP_MARKER_FILENAME);
      expect(residue).toEqual([]);
    }
  }

  function createProcessing(overrides = {}) {
    return createAssetProcessingService({
      projectRepository,
      assetRepository,
      assetCategoryService,
      projectsRoot,
      projectOperationCoordinator: coordinator,
      processingConcurrencyService: createProcessingConcurrencyService({ concurrency: 1 }),
      alreadyCoordinatedCapability: capability,
      projectDirectoryOwnershipRepository: ownershipRepository,
      ...processingRecoveryEvidenceDependencies(db),
      ...overrides,
    });
  }

  function createPlanner() {
    return createAssetProcessingPlanner({
      scopeService: createAssetProcessingScopeService({ projectRepository, assetRepository }),
      projectRepository,
      assetRepository,
      assetCategoryService,
      projectsRoot,
      projectDirectoryOwnershipRepository: ownershipRepository,
    });
  }

  function createAutoRename() {
    return autoRenameClientOf(db, projectsRoot, { projectOperationCoordinator: coordinator });
  }

  function promptPng(value) {
    return Buffer.concat([
      PNG_SIGNATURE,
      createPngChunk('IHDR', Buffer.alloc(13)),
      createPngChunk('tEXt', Buffer.concat([Buffer.from('prompt', 'ascii'), Buffer.from([0]), Buffer.from(value, 'utf8')])),
      createPngChunk('IEND'),
    ]);
  }

  // ── 1. Asset mutations ────────────────────────────────────────────────

  describe('asset actions', () => {
    it('reject rename, move, copy, and delete (single and batch) under a substituted root before any mutation', async () => {
      const core = assetActionClientOf(db, projectsRoot);
      const one = index(projectA, aDir, 'one.png', pngBytes);
      const two = index(projectA, aDir, 'two.png', pngBytes);
      const three = index(projectA, aDir, 'three.png', pngBytes);
      // B carries files at the same relative paths, so an unverified
      // operation would succeed against B's bytes.
      for (const name of ['one.png', 'two.png', 'three.png']) writeFile(bDir, name, Buffer.from(`B:${name}`));
      const rowsBefore = assetRows(projectA.id);
      const bOriginal = snapshotTree(bDir);
      const substituted = substituteBUnderA();

      const attempts = [
        () => core.moveAssets(projectA.id, [one.id, two.id, three.id], finalA.id),
        () => core.copyAssets(projectA.id, [one.id], finalA.id),
        () => core.copyAssets(projectA.id, [one.id, two.id, three.id], finalA.id),
        () => core.deleteAssets(projectA.id, [one.id]),
        () => core.deleteAssets(projectA.id, [one.id, two.id, three.id]),
        () => core.renameAssets(
          projectA.id,
          [one.id, two.id],
          { renames: [{ assetId: one.id, basename: 'x1' }, { assetId: two.id, basename: 'x2' }] },
        ),
        () => core.inspectRenames(projectA.id, [one.id, two.id], ['x1', 'x2']),
        () => core.renameAsset(projectA.id, one.id, 'renamed.png'),
        () => core.renameAssetBasename(projectA.id, one.id, 'renamed'),
        () => core.moveAsset(projectA.id, one.id, finalA.id),
      ];
      for (const attempt of attempts) {
        // eslint-disable-next-line no-await-in-loop
        await expect(attempt()).rejects.toThrowError(ownershipFailure('MARKER_MISMATCH'));
      }

      expect(snapshotTree(aDir)).toEqual(substituted);
      expect(snapshotTree(bDir)).toEqual(bOriginal);
      expect(assetRows(projectA.id)).toEqual(rowsBefore);
      expectNoStagingResidue(aDir, bDir);
    });

    it('fails an unreadable marker safely and succeeds on retry once it is readable (transient share I/O)', async () => {
      const core = assetActionClientOf(db, projectsRoot);
      const asset = index(projectA, aDir, 'art.png', pngBytes);
      const marker = path.join(aDir, PROJECT_OWNERSHIP_MARKER_FILENAME);
      fs.chmodSync(marker, 0o000);
      try {
        await expect(core.moveAssets(projectA.id, [asset.id], finalA.id)).rejects.toThrowError(ownershipFailure('MARKER_UNREADABLE'));
      } finally {
        fs.chmodSync(marker, 0o600);
      }
      expect(fs.existsSync(path.join(aDir, 'art.png'))).toBe(true);
      expect(assetRepository.findById(asset.id).relative_path).toBe('art.png');

      await core.moveAssets(projectA.id, [asset.id], finalA.id);
      expect(assetRepository.findById(asset.id).relative_path).toMatch(/\/art\.png$/);
      expect(fs.existsSync(path.join(aDir, 'art.png'))).toBe(false);
    });

    it('fails closed for an unbound legacy project', async () => {
      const legacy = projectRepository.create({ ...projectInput('Legacy'), slug: 'legacy', projectType: 'images' });
      const relPath = formatProjectDirName(legacy.id, legacy.slug);
      const legacyDir = path.join(projectsRoot, relPath);
      fs.mkdirSync(legacyDir);
      projectRepository.setProjectDir(legacy.id, relPath);
      const asset = index(legacy, legacyDir, 'x.png', pngBytes);

      await expect(assetActionClientOf(db, projectsRoot).deleteAssets(legacy.id, [asset.id]))
        .rejects.toThrowError(ownershipFailure('UNBOUND'));
      await expect(assetActionClientOf(db, projectsRoot).renameAsset(legacy.id, asset.id, 'y.png'))
        .rejects.toThrowError(ownershipFailure('UNBOUND'));
      expect(fs.existsSync(path.join(legacyDir, 'x.png'))).toBe(true);
    });
  });

  // ── 2/3/4. Processing execution and planning ─────────────────────────

  describe('processing', () => {
    it('rejects every processing mutation architecture under a substituted root before staging or publishing', async () => {
      const watermarkRoot = path.join(tmpDir, 'watermarks');
      const watermarkPath = writeFile(watermarkRoot, 'mark.png', pngBytes);
      const processing = createProcessing({ watermarkPath, watermarkRoot });
      const png = index(projectA, aDir, 'final/png-source.png', pngBytes, { categoryId: finalA.id });
      const prompt = index(projectA, aDir, 'final/prompt.png', promptPng('portrait'), { categoryId: finalA.id });
      writeFile(bDir, 'final/png-source.png', pngBytes);
      writeFile(bDir, 'final/prompt.png', promptPng('portrait'));
      const rowsBefore = assetRows(projectA.id);
      const bOriginal = snapshotTree(bDir);
      const substituted = substituteBUnderA();

      const attempts = [
        // Same-extension re-encode (in-place replacement).
        () => processing.convertAssets(projectA.id, [png.id], { format: 'png', quality: 85, originalHandling: 'keep' }),
        // Sibling output plus Originals move / source deletion.
        () => processing.convertAssets(projectA.id, [png.id], { format: 'webp', quality: 85, originalHandling: 'move' }),
        () => processing.convertAssets(projectA.id, [png.id], { format: 'webp', quality: 85, originalHandling: 'delete' }),
        // Watermark publication with source deletion.
        () => processing.watermarkAssets(projectA.id, [png.id], {
          mode: 'patreon', outputFormat: 'png', deleteSource: true, outputCategorySlug: 'wm',
        }),
        // Archive generation.
        () => processing.createArchives(projectA.id, [png.id], { makeCbz: true, setName: 'Set' }),
        // Workflow/prompt source rewrite.
        () => processing.editWorkflowPrompts(projectA.id, [prompt.id], {
          positive: { rules: [{ type: 'append', text: 'detailed' }] },
        }),
      ];
      for (const attempt of attempts) {
        await expect(attempt()).rejects.toMatchObject({ name: 'ProjectOwnershipError', code: 'MARKER_MISMATCH' });
      }

      expect(snapshotTree(aDir)).toEqual(substituted);
      expect(snapshotTree(bDir)).toEqual(bOriginal);
      expect(assetRows(projectA.id)).toEqual(rowsBefore);
      expectNoStagingResidue(aDir, bDir);
    });

    it('verifies once per execution and still processes a correctly owned project', async () => {
      const processing = createProcessing();
      const first = index(projectA, aDir, 'final/one.png', pngBytes, { categoryId: finalA.id });
      const second = index(projectA, aDir, 'final/two.png', pngBytes, { categoryId: finalA.id });

      const opens = await countMarkerOpens(vi, () => processing.convertAssets(
        projectA.id, [first.id, second.id], { format: 'webp', quality: 85, originalHandling: 'keep' },
      ));
      expect(opens).toBe(1);
      expect(fs.existsSync(path.join(aDir, 'final', 'one.webp'))).toBe(true);
      expect(fs.existsSync(path.join(aDir, 'final', 'two.webp'))).toBe(true);
    });

    it('verifies at planning, and a valid plan is not an ownership witness for later execution', async () => {
      const planner = createPlanner();
      const processing = createProcessing();
      const png = index(projectA, aDir, 'final/art.png', pngBytes, { categoryId: finalA.id });
      const other = index(projectA, aDir, 'final/other.png', pngBytes, { categoryId: finalA.id });
      const scope = { type: 'selected', assetIds: [png.id, other.id] };

      const plan = await planner.planConvert(projectA.id, scope, { format: 'webp', quality: 85, originalHandling: 'keep' });
      expect(plan.items.every((item) => item.status === 'ready')).toBe(true);

      substituteBUnderA();
      await expect(planner.planConvert(projectA.id, scope, { format: 'webp', quality: 85, originalHandling: 'keep' }))
        .rejects.toMatchObject({ name: 'ProjectOwnershipError', code: 'MARKER_MISMATCH' });
      await expect(processing.convertAssets(projectA.id, [png.id, other.id], {
        format: 'webp', quality: 85, originalHandling: 'keep',
      })).rejects.toMatchObject({ name: 'ProjectOwnershipError', code: 'MARKER_MISMATCH' });
      await expect(processing.createAlreadyCoordinatedExecutor(capability).convertAssets(projectA.id, [png.id], {
        format: 'webp', quality: 85, originalHandling: 'keep',
      })).rejects.toMatchObject({ name: 'ProjectOwnershipError', code: 'MARKER_MISMATCH' });
      expect(fs.readdirSync(path.join(aDir, 'final'))).toEqual([]);
    });
  });

  // ── 5. Auto Rename ────────────────────────────────────────────────────

  describe('Auto Rename', () => {
    function seed() {
      const first = index(projectA, aDir, 'final/zeta.png', Buffer.from('zeta'), { categoryId: finalA.id });
      const second = index(projectA, aDir, 'final/alpha.png', Buffer.from('alpha'), { categoryId: finalA.id });
      const order = assetRepository.findProjectAssetsByCategoryInBrowserOrder(projectA.id, finalA.id).map((row) => row.id);
      return { first, second, order };
    }

    it('refuses Preview under a substituted root', async () => {
      const service = createAutoRename();
      const { order } = seed();
      substituteBUnderA();

      await expect(service.buildPlan({ projectId: projectA.id, categoryId: finalA.id, orderedAssetIds: order }))
        .rejects.toThrowError(expect.objectContaining({
          code: AUTO_RENAME_ERROR_CODES.PROJECT_OWNERSHIP_UNAVAILABLE,
          details: { ownershipCode: 'MARKER_MISMATCH' },
          cause: expect.any(ProjectOwnershipError),
        }));
    });

    it('re-verifies at Apply: a valid Preview does not authorize a substituted root', async () => {
      const service = createAutoRename();
      const { order } = seed();
      const plan = await service.buildPlan({ projectId: projectA.id, categoryId: finalA.id, orderedAssetIds: order });
      expect(plan.canApply).toBe(true);
      const rowsBefore = assetRows(projectA.id);
      const bOriginal = snapshotTree(bDir);
      const substituted = substituteBUnderA();

      await expect(service.applyPlan(projectA.id, plan.token)).rejects.toThrowError(expect.objectContaining({
        code: AUTO_RENAME_ERROR_CODES.PROJECT_OWNERSHIP_UNAVAILABLE,
      }));
      expect(snapshotTree(aDir)).toEqual(substituted);
      expect(snapshotTree(bDir)).toEqual(bOriginal);
      expect(assetRows(projectA.id)).toEqual(rowsBefore);
    });

    it('leaves the proof of the folder to Core, for Preview and for Apply', async () => {
      const service = createAutoRename();
      const { order } = seed();
      let plan;
      expect(await countMarkerOpens(vi, async () => {
        plan = await service.buildPlan({ projectId: projectA.id, categoryId: finalA.id, orderedAssetIds: order });
      })).toBe(0);
      let result;
      expect(await countMarkerOpens(vi, async () => { result = await service.applyPlan(projectA.id, plan.token); })).toBe(0);
      expect(result.renamed).toBe(2);
    });
  });

  // ── 6/17. Project scans, CreatorCrate Core's ──────────────────────────

  describe('project scans', () => {
    const refusal = (code) => expect.objectContaining({ name: 'ProjectScanError', code });

    it('reconcile nothing of a substituted root', async () => {
      const scans = coreScansOf(db, projectsRoot);
      writeFile(aDir, 'art.png', pngBytes);
      writeFile(aDir, 'final/keep.png', pngBytes);
      await scans.scanScheduledProject(projectA.id);
      const kept = assetRepository.findByProjectIdAndPath(projectA.id, 'final/keep.png');
      primaryImageRepository.setPrimaryImage(projectA.id, kept.id, PRIMARY_IMAGE_PROVENANCE.AUTOMATIC);
      // B has different bytes at A's paths plus files A never had.
      writeFile(bDir, 'art.png', Buffer.from('B replaces art'));
      writeFile(bDir, 'b-only.png', pngBytes);
      const rowsBefore = assetRows(projectA.id);
      const primaryBefore = primaryImageRepository.findByProjectId(projectA.id);
      substituteBUnderA();

      await expect(scans.scanScheduledProject(projectA.id)).rejects.toEqual(refusal('MARKER_MISMATCH'));

      expect(assetRows(projectA.id)).toEqual(rowsBefore); // nothing missing, no generation advance
      expect(assetRepository.findByProjectIdAndPath(projectA.id, 'b-only.png')).toBeFalsy();
      expect(primaryImageRepository.findByProjectId(projectA.id)).toEqual(primaryBefore);
    });

    it('treats only a usable file ID as continuity proof', () => {
      expect(isKnownDirectoryIdentity({ dev: 1, ino: 42 })).toBe(true);
      expect(isKnownDirectoryIdentity({ dev: 1, ino: 42n })).toBe(true);
      expect(isKnownDirectoryIdentity({ dev: 0, ino: 0 })).toBe(false);
      expect(isKnownDirectoryIdentity({ dev: 1, ino: 0n })).toBe(false);
      expect(isKnownDirectoryIdentity({ dev: 1, ino: 2 ** 53 + 2 })).toBe(false); // precision lost
      expect(isKnownDirectoryIdentity({ dev: 1, ino: undefined })).toBe(false);
      expect(isKnownDirectoryIdentity(null)).toBe(false);
    });

    it('tells a replaced root by its identity alone, and by one marker read when it is verified again', async () => {
      const verifier = createProjectDirectoryOwnershipVerifier({ ownershipRepository, projectsRoot });
      const { absPath, identity } = verifier.verifyProject(projectA);
      // The verified identity still holds, and another one fails, without a marker read.
      expect(await countMarkerOpens(vi, () => {
        assertSameDirectory(absPath, identity);
        expect(() => assertSameDirectory(absPath, { dev: identity.dev, ino: 1 })).toThrowError(ownershipFailure('IDENTITY_CHANGED'));
      })).toBe(0);
      // Without a usable identity only a verification tells: A itself passes…
      expect(await countMarkerOpens(vi, () => verifier.verifyProject(projectA))).toBe(1);
      // …a changed stored path does not…
      expect(() => verifier.verifyProject({ ...projectA, project_dir: projectB.project_dir }))
        .toThrowError(ownershipFailure('PROJECT_DIRECTORY_INVALID'));
      // …and B's root at A's pathname fails both ways.
      substitution = substituteProjectRoot(aDir, bDir);
      expect(() => assertSameDirectory(absPath, identity)).toThrowError(ownershipFailure('IDENTITY_CHANGED'));
      expect(() => verifier.verifyProject(projectA)).toThrowError(ownershipFailure('MARKER_MISMATCH'));
    });

    it('fail while the root is away or its marker unreadable, keep the snapshot and recover on retry', async () => {
      const scans = coreScansOf(db, projectsRoot);
      writeFile(aDir, 'art.png', pngBytes);
      writeFile(aDir, 'final/more.png', pngBytes);
      await scans.scanScheduledProject(projectA.id);
      const rowsBefore = assetRows(projectA.id);

      // Share disconnected: the whole root is momentarily gone.
      const offline = `${aDir}.offline`;
      fs.renameSync(aDir, offline);
      await expect(scans.scanScheduledProject(projectA.id)).rejects.toEqual(refusal('PROJECT_DIRECTORY_MISSING'));
      expect(assetRows(projectA.id)).toEqual(rowsBefore);
      fs.renameSync(offline, aDir);

      // Share reachable, but the marker cannot be read. Only an ordinary
      // POSIX user can be refused its own file.
      if (process.platform !== 'win32' && process.getuid() !== 0) {
        const marker = path.join(aDir, PROJECT_OWNERSHIP_MARKER_FILENAME);
        const { mode } = fs.statSync(marker);
        fs.chmodSync(marker, 0);
        await expect(scans.scanScheduledProject(projectA.id)).rejects.toEqual(refusal('MARKER_UNREADABLE'));
        expect(assetRows(projectA.id)).toEqual(rowsBefore);
        fs.chmodSync(marker, mode);
      }

      // Availability returns: the retry succeeds and nothing was lost.
      await expect(scans.scanScheduledProject(projectA.id)).resolves.toMatchObject({ added: 0, removed: 0, total: 2 });
      expect(assetRows(projectA.id).every((row) => row.is_present === 1)).toBe(true);
    });

    it('reconcile external edits inside an owned root', async () => {
      const scans = coreScansOf(db, projectsRoot);
      writeFile(aDir, 'art.png', pngBytes);
      writeFile(aDir, 'gone.png', pngBytes);
      await scans.scanScheduledProject(projectA.id);
      const before = assetRepository.findByProjectIdAndPath(projectA.id, 'art.png');

      // External edits: artwork rewritten, a new subfolder, a removed file.
      const edited = await sharp({ create: { width: 9, height: 9, channels: 3, background: '#00ff00' } }).png().toBuffer();
      writeFile(aDir, 'art.png', edited);
      fs.utimesSync(path.join(aDir, 'art.png'), new Date(), new Date(Date.now() + 5000));
      writeFile(aDir, 'new-folder/sketch.png', pngBytes);
      fs.rmSync(path.join(aDir, 'gone.png'));

      await expect(scans.scanScheduledProject(projectA.id)).resolves.toMatchObject({ added: 1, updated: 1, removed: 1 });
      const after = assetRepository.findByProjectIdAndPath(projectA.id, 'art.png');
      expect(after.size_bytes).toBe(edited.length);
      expect(after.source_generation).toBe(before.source_generation + 1);
      expect(assetRepository.findByProjectIdAndPath(projectA.id, 'new-folder/sketch.png')?.is_present).toBe(1);
    });

    it('go on after a project-directory rename (marker travels, no stored inode)', async () => {
      const scans = coreScansOf(db, projectsRoot);
      writeFile(aDir, 'art.png', pngBytes);
      await scans.scanScheduledProject(projectA.id);
      const renamed = projectService.update(projectA.id, { ...projectInput('Alpha Renamed') });
      expect(renamed.project_dir).not.toBe(projectA.project_dir);

      await expect(scans.scanScheduledProject(projectA.id)).resolves.toMatchObject({ removed: 0, total: 1 });
    });

    it('of the scheduler fail an unbound project alone and keep scanning healthy ones', async () => {
      const legacy = projectRepository.create({ ...projectInput('Legacy'), slug: 'legacy', projectType: 'images' });
      const relPath = formatProjectDirName(legacy.id, legacy.slug);
      fs.mkdirSync(path.join(projectsRoot, relPath));
      writeFile(path.join(projectsRoot, relPath), 'legacy.png', pngBytes);
      projectRepository.setProjectDir(legacy.id, relPath);
      writeFile(bDir, 'healthy.png', pngBytes);
      const logger = { log: vi.fn(), error: vi.fn() };
      const scheduledScans = coreScansOf(db, projectsRoot);
      adoptionRecords(db).complete();
      const scheduler = createAutomaticProjectScanScheduler({ intervalMinutes: 60, getScanDependencies: () => ({ scheduledScans }), logger });

      const summary = await scheduler.runCycle();

      expect(summary.failed).toBe(1);
      expect(summary.scanned).toBe(2); // A and B
      expect(logger.error).toHaveBeenCalledWith(expect.stringContaining(`project ${legacy.id}`));
      expect(assetRepository.findByProjectIdAndPath(projectB.id, 'healthy.png')?.is_present).toBe(1);
      expect(assetRows(legacy.id)).toEqual([]);
      // Still operational: a second cycle runs normally.
      expect(await scheduler.runCycle()).toMatchObject({ scanned: 2, failed: 1 });
    });
  });

  // ── 7/19. Source-derived DB authority ─────────────────────────────────

  describe('source reconciliation', () => {
    function createSourceAnimation() {
      return createSourceAnimationService({
        assetRepository, projectRepository, projectsRoot, projectDirectoryOwnershipRepository: ownershipRepository,
      });
    }

    it('commits no B-derived facts into A under a substituted root', async () => {
      const service = createSourceAnimation();
      const still = await sharp({ create: { width: 4, height: 4, channels: 3, background: '#123456' } }).webp().toBuffer();
      const asset = index(projectA, aDir, 'anim.webp', still, { mimeType: 'image/webp' });
      writeFile(bDir, 'anim.webp', await makeAnimatedWebp(2));
      substituteBUnderA();
      // Make A's row describe the file now at the path, so only ownership
      // stands between B's bytes and A's animation state.
      const onDisk = fs.statSync(path.join(aDir, 'anim.webp'));
      db.prepare('UPDATE assets SET size_bytes = ?, modified_at = ?, source_animated = NULL WHERE id = ?')
        .run(onDisk.size, onDisk.mtime.toISOString(), asset.id);
      const row = assetRepository.findById(asset.id);

      expect(service.ensureKnown(row)).toMatchObject({ source_animated: null });
      expect(service.reconcileSource(row, { replaced: true })).toBeNull();
      expect(assetRepository.findById(asset.id)).toEqual(row);
    });

    it('still detects and reconciles in-place source edits in an owned root', async () => {
      const service = createSourceAnimation();
      const asset = index(projectA, aDir, 'art.png', pngBytes);
      const edited = await sharp({ create: { width: 7, height: 7, channels: 3, background: '#abcdef' } }).png().toBuffer();
      writeFile(aDir, 'art.png', edited);

      const updated = service.reconcileSource(asset);
      expect(updated).toMatchObject({ size_bytes: edited.length });
      expect(updated.source_generation).toBe((asset.source_generation ?? 0) + 1);

      const animated = index(projectA, aDir, 'loop.webp', await makeAnimatedWebp(2), { mimeType: 'image/webp' });
      expect(service.ensureKnown(animated)).toMatchObject({ source_animated: 1 });
    });
  });

  // ── 8/20. Krita source-dependent selection ────────────────────────────

  describe('Krita-merged primary-image eligibility', () => {
    async function kra({ merged }) {
      const preview = await sharp({ create: { width: 8, height: 8, channels: 3, background: '#444444' } }).png().toBuffer();
      const entries = [{ name: 'preview.png', data: preview }];
      if (merged) {
        entries.push({
          name: 'mergedimage.png',
          data: await sharp({ create: { width: 16, height: 16, channels: 3, background: '#888888' } }).png().toBuffer(),
        });
      }
      return makeZip(entries);
    }

    function createServices() {
      const previewService = createPreviewService({
        db, projectsRoot, previewRoot: path.join(tmpDir, 'previews'),
        projectDirectoryOwnershipRepository: ownershipRepository,
      });
      return { previewService, primaryImages: primaryImagesOf(db, { projectsRoot }) };
    }

    it("cannot authorize A's selection from B's bytes", async () => {
      const { primaryImages } = createServices();
      const asset = index(projectA, aDir, 'draw.kra', await kra({ merged: false }), { mimeType: 'application/x-krita' });
      writeFile(bDir, 'draw.kra', await kra({ merged: true }));
      substituteBUnderA();
      // A's row now matches the substituted file, as a stale index might.
      const onDisk = fs.statSync(path.join(aDir, 'draw.kra'));
      db.prepare('UPDATE assets SET size_bytes = ?, modified_at = ? WHERE id = ?')
        .run(onDisk.size, onDisk.mtime.toISOString(), asset.id);

      await expect(primaryImages.setPrimaryImage(projectA.id, asset.id)).rejects.toMatchObject({ code: 'ASSET_UNSUPPORTED' });
      expect(primaryImageRepository.findByProjectId(projectA.id)).toBeFalsy();
    });

    it('selects an owned document through Core, and reads no marker or document here', async () => {
      const { previewService, primaryImages } = createServices();
      const asset = index(projectA, aDir, 'draw.kra', await kra({ merged: true }), { mimeType: 'application/x-krita' });

      expect(await countMarkerOpens(vi, () => primaryImages.setPrimaryImage(projectA.id, asset.id))).toBe(0);
      expect(primaryImageRepository.findByProjectId(projectA.id)).toMatchObject({ asset_id: asset.id });
      // The viewer's presentation hint stays a pure read.
      let hint;
      expect(await countMarkerOpens(vi, async () => {
        hint = await previewService.inspectKritaPreviewPresentation(projectA, asset);
      })).toBe(0);
      expect(hint.quality).toBe('merged');
    });
  });

  // ── 21. Pure read-only serving (approved residual limitation) ─────────

  describe('pure read-only source serving', () => {
    it('adds no ownership-marker read and — documented limitation — serves whatever is at the safe path', async () => {
      const previewService = createPreviewService({
        db, projectsRoot, previewRoot: path.join(tmpDir, 'previews'),
        projectDirectoryOwnershipRepository: ownershipRepository,
      });
      const media = createMediaService({ previewService, projectsRoot, previewRoot: path.join(tmpDir, 'previews') });
      const asset = index(projectA, aDir, 'art.png', pngBytes);
      const read = async () => {
        const response = media.prepareOriginalResponse(projectA.id, asset.id);
        const chunks = [];
        try {
          for await (const chunk of response.stream) chunks.push(chunk);
        } finally {
          response.cleanup();
        }
        return Buffer.concat(chunks);
      };

      let bytes;
      expect(await countMarkerOpens(vi, async () => { bytes = await read(); })).toBe(0);
      expect(bytes.equals(pngBytes)).toBe(true);

      // Residual limitation (approved): a whole-root substitution before a
      // pure read is not detected by serving; mutations and DB authority are.
      const bBytes = Buffer.from(pngBytes);
      writeFile(bDir, 'art.png', bBytes);
      substituteBUnderA();
      expect(await countMarkerOpens(vi, async () => { bytes = await read().catch(() => null); })).toBe(0);
    });
  });
});
