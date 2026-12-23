// Native pending-path protection read by the existing callers through their
// optional (dormant) composition seam, against the exact candidate schema.
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { randomBytes } from 'node:crypto';
import { closeDatabase, openDatabase } from '../src/db.js';
import { createAssetRepository } from '../src/data/asset-repository.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createAssetBrowserPreferenceRepository } from '../src/data/asset-browser-preference-repository.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { createProjectPrimaryImageRepository } from '../src/data/project-primary-image-repository.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { createProjectService } from '../src/services/project-service.js';
import { createPreviewCategorySettingsService } from '../src/services/preview-category-settings-service.js';
import { createAssetActionService } from '../src/services/asset-action-service.js';
import { createAssetScanner } from '../src/services/asset-scanner.js';
import { createSourceAnimationService } from '../src/services/source-animation-service.js';
import { createReleaseService } from '../src/services/release-service.js';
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
import { formatProjectDirName } from '../src/storage/project-storage.js';
import { createNativePendingPaths, pathsIntersect, NativePathPendingError } from '../src/native/pending-paths.js';
import { createTestProjectOptionCatalogueService } from './helpers/project-option-catalogue.js';
import { bindTestProjectOwnership } from './helpers/project-ownership.js';
import { openTestDatabase } from './helpers/database.js';

const ROOT_LABEL = 'project';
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

  function nativeSnapshot() {
    return db.prepare(`
      SELECT o.operation_id, o.phase, i.ordinal, i.state, i.pending
      FROM native_operations o JOIN native_operation_items i USING (operation_id) ORDER BY 1, 3
    `).all();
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
      assetBrowserPreferenceRepository: createAssetBrowserPreferenceRepository(db),
      projectOptionCatalogueService: createTestProjectOptionCatalogueService(db),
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
    function actions(nativePendingPaths) {
      return createAssetActionService({
        projectRepository: projectRepo,
        assetRepository,
        assetCategoryRepository: createAssetCategoryRepository(db),
        projectsRoot,
        projectOperationCoordinator: coordinator,
        projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
        nativePendingPaths,
      });
    }

    it('refuses a rename touching a pending source or destination and leaves the file in place', () => {
      writeFile('a.png');
      writeFile('c.png');
      writeFile('a.png.bak');
      const pending = indexAsset('a.png');
      const intoSource = indexAsset('c.png');
      const similar = indexAsset('a.png.bak');
      // A native movement took b.png to out/b.png; both ends stay protected.
      seedOperation({ items: [{ path: 'a.png' }, { effect: 'move', path: 'out/b.png', sourcePath: 'b.png' }] });
      const service = actions(fence);

      expect(() => service.renameAsset(project.id, pending.id, 'renamed.png'))
        .toThrow(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
      expect(fs.existsSync(path.join(absPath, 'a.png'))).toBe(true);
      expect(assetRepository.findById(pending.id).relative_path).toBe('a.png');

      expect(() => service.renameAsset(project.id, intoSource.id, 'b.png'))
        .toThrow(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
      expect(fs.existsSync(path.join(absPath, 'c.png'))).toBe(true);

      // A similarly named neighbour is not a segment match.
      expect(service.renameAsset(project.id, similar.id, 'a-copy.png').relative_path).toBe('a-copy.png');
      // The same service without the fence keeps its existing behavior.
      expect(actions(null).renameAsset(project.id, intoSource.id, 'b.png').relative_path).toBe('b.png');
    });

    it('releases the restriction once the operation settles', () => {
      writeFile('a.png');
      const asset = indexAsset('a.png');
      const operationId = seedOperation({ items: [{ path: 'a.png' }] });
      const service = actions(fence);
      expect(() => service.deleteAssets(project.id, [asset.id])).toThrow(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
      settle(operationId);
      expect(service.deleteAssets(project.id, [asset.id]).deletedCount).toBe(1);
    });

    it('refuses a destination that differs from a vacated pending path only in case', () => {
      // The operation holds the original elsewhere, so nothing on disk says
      // the name is taken; storage that ignores case would lose it its place.
      writeFile('art/draft.png');
      const draft = indexAsset('art/draft.png');
      seedOperation({ items: [{ effect: 'capture', path: 'art/Cover.png', state: 'applied' }] });
      expect(() => actions(fence).renameAsset(project.id, draft.id, 'cover.png'))
        .toThrow(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
      expect(fs.readdirSync(path.join(absPath, 'art'))).toEqual(['draft.png']);
    });

    it('decides and removes missing rows in one write transaction no hold can begin inside', () => {
      const missing = indexAsset('missing.png');
      db.prepare('UPDATE assets SET is_present = 0 WHERE id = ?').run(missing.id);
      const other = openDatabase(path.join(tmpDir, 'app.db'));
      other.pragma('busy_timeout = 0');
      try {
        let refused;
        const racing = { ...fence, heldBy: (...args) => {
          const held = fence.heldBy(...args);
          try {
            other.prepare("UPDATE native_operations SET phase = phase").run();
            other.exec('BEGIN IMMEDIATE; COMMIT');
          } catch (err) { refused = err.code; }
          return held;
        } };
        expect(actions(racing).removeMissingAssets(project.id)).toMatchObject({ removedCount: 1 });
        expect(refused).toBe('SQLITE_BUSY');
      } finally {
        closeDatabase(other);
      }
    });

    it('does not settle a protected missing row through Remove Missing', () => {
      const retained = indexAsset('retained.png');
      const gone = indexAsset('gone.png');
      assetRepository.markMissingByProjectIdAndPathNotIn(project.id, []);
      seedOperation({ items: [{ effect: 'capture', path: 'retained.png', state: 'applied' }] });
      const result = actions(fence).removeMissingAssets(project.id);
      expect(result.removedAssetIds).toEqual([gone.id]);
      expect(assetRepository.findById(retained.id)).toBeTruthy();
    });
  });

  describe('scanning', () => {
    // `duringScan` runs once, after the traversal and before the reconciliation.
    function scanner(nativePendingPaths, duringScan = null) {
      const categories = createAssetCategoryService(createAssetCategoryRepository(db));
      let pending = duringScan;
      const assetCategoryService = { ...categories, listProjectCategories: (...args) => {
        const hook = pending;
        pending = null;
        hook?.();
        return categories.listProjectCategories(...args);
      } };
      return createAssetScanner(db, projectsRoot, {
        projectService,
        assetCategoryService,
        projectOperationCoordinator: coordinator,
        previewCategorySettingsService: createPreviewCategorySettingsService({
          appMetaRepository: createAppMetaRepository(db), assetCategoryService,
        }),
        projectPrimaryImageRepository: createProjectPrimaryImageRepository(db),
        projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
        nativePendingPaths,
      });
    }

    it('keeps unsettled native effects out of the catalogue and reconciles them after settlement', () => {
      // A captured original awaiting restoration is absent from its path; an
      // unregistered output is present. Neither is a settled fact.
      const retained = indexAsset('retained.png');
      indexAsset('gone.png');
      writeFile('out/new.cbz');
      writeFile('free.png');
      const operationId = seedOperation({ items: [
        { effect: 'capture', path: 'retained.png', state: 'applied' },
        { path: 'out', state: 'applied' },
      ] });
      const before = nativeSnapshot();

      const result = scanner(fence).scanProjectAssets(project.id);
      expect(result).toMatchObject({ added: 1, removed: 1, held: 1 });
      expect(assetRepository.findById(retained.id).is_present).toBe(1);
      expect(assetRepository.findByProjectIdAndPath(project.id, 'out/new.cbz')).toBeUndefined();
      expect(assetRepository.findByProjectIdAndPath(project.id, 'free.png')).toBeTruthy();
      expect(assetRepository.findByProjectIdAndPath(project.id, 'gone.png').is_present).toBe(0);
      // Scanning never touches native records.
      expect(nativeSnapshot()).toEqual(before);

      settle(operationId);
      const after = scanner(fence).scanProjectAssets(project.id);
      expect(after).toMatchObject({ added: 1, removed: 1, held: 0 });
      expect(assetRepository.findByProjectIdAndPath(project.id, 'out/new.cbz')).toBeTruthy();
      expect(assetRepository.findById(retained.id).is_present).toBe(0);
    });

    // The request Rust `legacy::reconciliation_request` makes for `ordinals`.
    function request(operationId, ordinals, overrides = {}) {
      const items = db.prepare(`SELECT ordinal, path, source_path, state FROM native_operation_items
        WHERE operation_id = ? ORDER BY ordinal`).all(operationId)
        .filter((item) => ordinals.includes(item.ordinal))
        .map((item) => ({ ordinal: item.ordinal, state: item.state,
          paths: item.source_path == null ? [item.path] : [item.path, item.source_path] }));
      return { operationId, projectId: project.id, rootLabel: ROOT_LABEL, generation: currentGeneration(),
        items, acceptance: false, ...overrides };
    }

    it('reconciles only the requested items and reports what the scan actually covered', () => {
      // An adopted legacy record awaiting reconciliation protects a published
      // output the catalogue never registered, a removed output, a generic
      // ZIP the scanner never indexes, an output another operation also
      // protects, and a path whose protection is not a scan obligation.
      writeFile('out/legacy.cbz');
      writeFile('out/book.zip');
      writeFile('shared.png');
      const gone = indexAsset('gone.png');
      const kept = indexAsset('kept.png');
      const retained = indexAsset('retained.png');
      const legacy = seedOperation({ phase: 'attention', origin: 'legacy', items: [
        { path: 'out/legacy.cbz', state: 'uncertain' },
        { path: 'gone.png', state: 'uncertain' },
        { path: 'out/book.zip', state: 'uncertain' },
        { path: 'shared.png', state: 'uncertain' },
        { path: 'kept.png', state: 'uncertain' },
      ] });
      seedOperation({ items: [
        { effect: 'capture', path: 'retained.png', state: 'applied' },
        { path: 'shared.png' },
      ] });
      const before = nativeSnapshot();

      const held = scanner(fence).scanProjectAssets(project.id);
      expect(held).toMatchObject({ added: 0, removed: 0, held: 2 });
      expect(held.nativeReconciliation).toBeUndefined();

      const result = scanner(fence).scanProjectAssets(project.id,
        { reconcileNativeOperation: request(legacy, [0, 1, 2, 3]) });
      expect(result.nativeReconciliation).toEqual({ operationId: legacy, acceptance: false, project: 'incomplete', coverage: [
        { path: 'out/legacy.cbz', coverage: 'reconciled' },
        { path: 'gone.png', coverage: 'missing' },
        { path: 'out/book.zip', coverage: 'excluded' },
        { path: 'shared.png', coverage: 'held' },
      ] });
      expect(assetRepository.findByProjectIdAndPath(project.id, 'out/legacy.cbz')).toBeTruthy();
      expect(assetRepository.findById(gone.id).is_present).toBe(0);
      // Neither the other operation's hold nor the unrequested item's own
      // protection is lifted.
      expect(assetRepository.findByProjectIdAndPath(project.id, 'shared.png')).toBeUndefined();
      expect(assetRepository.findById(kept.id).is_present).toBe(1);
      expect(assetRepository.findById(retained.id).is_present).toBe(1);
      // The scan reconciles the catalogue only; settlement stays native.
      expect(nativeSnapshot()).toEqual(before);
      expect(() => fence.heldBy(project.id, { exempt: { items: new Set([`${legacy}/4`]) } })).toThrow(TypeError);
    });

    it('leaves a path held when the traversal began, though its operation settled meanwhile', () => {
      // The file was away while the traversal looked and is back since.
      const restored = indexAsset('restored.png');
      const gone = indexAsset('gone.png');
      writeFile('free.png');
      const operationId = seedOperation({ items: [{ effect: 'capture', path: 'restored.png', state: 'applied' }] });

      const result = scanner(fence, () => { writeFile('restored.png'); settle(operationId); }).scanProjectAssets(project.id);
      expect(result).toMatchObject({ added: 1, removed: 1 });
      expect(assetRepository.findById(restored.id).is_present).toBe(1);
      expect(assetRepository.findById(gone.id).is_present).toBe(0);

      // The next scan observes the settled file.
      expect(scanner(fence).scanProjectAssets(project.id)).toMatchObject({ added: 0, removed: 0, held: 0 });
      expect(assetRepository.findById(restored.id).is_present).toBe(1);
    });

    it('leaves a path whose hold begins during the traversal and reconciles the rest of the project', () => {
      const captured = indexAsset('art/captured.png');
      writeFile('art/new.png');
      writeFile('other/free.png');
      const result = scanner(fence, () => {
        seedOperation({ items: [{ effect: 'capture', path: 'art', state: 'uncertain' }] });
      }).scanProjectAssets(project.id);
      expect(result).toMatchObject({ added: 1, removed: 0, held: 1 });
      expect(assetRepository.findById(captured.id).is_present).toBe(1);
      expect(assetRepository.findByProjectIdAndPath(project.id, 'art/new.png')).toBeUndefined();
      expect(assetRepository.findByProjectIdAndPath(project.id, 'other/free.png')).toBeTruthy();
    });

    it('reads the protection and reconciles in one write transaction no hold can begin inside', () => {
      writeFile('free.png');
      const other = openDatabase(path.join(tmpDir, 'app.db'));
      other.pragma('busy_timeout = 0');
      try {
        let refused;
        const racing = { ...fence, atomically: (write) => fence.atomically(() => {
          const value = write();
          try { other.exec('BEGIN IMMEDIATE; COMMIT'); } catch (err) { refused = err.code; }
          return value;
        }) };
        expect(scanner(racing).scanProjectAssets(project.id)).toMatchObject({ added: 1 });
        expect(refused).toBe('SQLITE_BUSY');
      } finally {
        closeDatabase(other);
      }
    });

    it('reconciles nothing for a request that stops being current during the traversal', () => {
      writeFile('out/legacy.cbz');
      writeFile('free.png');
      const gone = indexAsset('gone.png');
      const change = {
        settled: (id) => settle(id),
        released: (id) => db.prepare('UPDATE native_operation_items SET pending = 0 WHERE operation_id = ? AND ordinal = 0').run(id),
        restated: (id) => db.prepare("UPDATE native_operation_items SET state = 'applied' WHERE operation_id = ? AND ordinal = 0").run(id),
      };
      for (const [name, apply] of Object.entries(change)) {
        const legacy = seedOperation({ phase: 'attention', origin: 'legacy', items: [{ path: 'out/legacy.cbz' }, { path: 'gone.png' }] });
        const target = request(legacy, [0, 1]);
        expect(() => scanner(fence, () => apply(legacy)).scanProjectAssets(project.id, { reconcileNativeOperation: target }), name)
          .toThrow(expect.objectContaining({ code: 'NATIVE_RECONCILIATION_REFUSED' }));
        // Refused as a whole: unrelated files wait for the next scan too.
        expect(assetRepository.findByProjectIdAndPath(project.id, 'out/legacy.cbz')).toBeUndefined();
        expect(assetRepository.findByProjectIdAndPath(project.id, 'free.png')).toBeUndefined();
        expect(assetRepository.findById(gone.id).is_present).toBe(1);
        settle(legacy);
      }
    });

    it("keeps another operation's hold on a requested path, whenever that hold stood", () => {
      writeFile('ended.png');
      writeFile('begun.png');
      writeFile('own.png');
      const legacy = seedOperation({ phase: 'attention', origin: 'legacy',
        items: [{ path: 'ended.png' }, { path: 'begun.png' }, { path: 'own.png' }] });
      const ended = seedOperation({ items: [{ path: 'ended.png' }] });
      const result = scanner(fence, () => {
        settle(ended);
        seedOperation({ items: [{ path: 'begun.png' }] });
      }).scanProjectAssets(project.id, { reconcileNativeOperation: request(legacy, [0, 1, 2]) });
      expect(result.nativeReconciliation).toMatchObject({ project: 'incomplete', coverage: [
        { path: 'ended.png', coverage: 'held' },
        { path: 'begun.png', coverage: 'held' },
        { path: 'own.png', coverage: 'reconciled' },
      ] });
      expect(assetRepository.findByProjectIdAndPath(project.id, 'ended.png')).toBeUndefined();
      expect(assetRepository.findByProjectIdAndPath(project.id, 'begun.png')).toBeUndefined();
    });

    it('protects the paths of an older generation as any other', () => {
      const kept = indexAsset('kept.png');
      seedOperation({ generation: hex(), items: [{ effect: 'capture', path: 'kept.png', state: 'applied' }] });
      scanner(fence).scanProjectAssets(project.id);
      expect(assetRepository.findById(kept.id).is_present).toBe(1);
    });

    it('refuses a reconciliation target that is not current before scanning anything', () => {
      writeFile('out/legacy.cbz');
      writeFile('new.png');
      const legacy = seedOperation({ phase: 'attention', origin: 'legacy', items: [
        { path: 'out/legacy.cbz', state: 'uncertain' },
        { path: 'released.png', state: 'not_applied', pending: false },
      ] });
      const native = seedOperation({ phase: 'attention', items: [{ path: 'out/legacy.cbz', state: 'applied' }] });
      const historical = hex();
      const older = seedOperation({ phase: 'attention', origin: 'legacy', generation: historical,
        items: [{ path: 'out/legacy.cbz', state: 'uncertain' }] });
      const before = nativeSnapshot();
      const valid = request(legacy, [0]);
      for (const refused of [
        request(legacy, [1]),
        { ...valid, items: [{ ...valid.items[0], state: 'applied' }] },
        { ...valid, items: [{ ...valid.items[0], paths: ['out'] }] },
        { ...valid, projectId: project.id + 1 },
        request(native, [0]),
        // A request is never restamped with the current generation, and an
        // older record is reconciled only for an explicit acceptance.
        request(older, [0], { generation: currentGeneration() }),
        request(older, [0], { generation: historical }),
        request(older, [0], { generation: historical, accepted: [] }),
        { ...valid, generation: historical },
        { ...valid, accepted: 'all' },
        request(legacy, []),
      ]) {
        expect(() => scanner(fence).scanProjectAssets(project.id, { reconcileNativeOperation: refused }))
          .toThrow(expect.objectContaining({ code: 'NATIVE_RECONCILIATION_REFUSED' }));
      }
      expect(assetRepository.findByProjectIdAndPath(project.id, 'new.png')).toBeUndefined();
      expect(nativeSnapshot()).toEqual(before);
    });

    it('reconciles nothing for a project archived after its reconciliation was requested', () => {
      writeFile('out/legacy.cbz');
      const gone = indexAsset('gone.png');
      const legacy = seedOperation({ phase: 'attention', origin: 'legacy', items: [
        { path: 'out/legacy.cbz', state: 'uncertain' },
        { path: 'gone.png', state: 'uncertain' },
      ] });
      const requested = request(legacy, [0, 1]);
      projectService.archive(project.id);
      const before = nativeSnapshot();

      expect(() => scanner(fence).scanProjectAssets(project.id, { reconcileNativeOperation: requested }))
        .toThrow(expect.objectContaining({ code: 'NATIVE_RECONCILIATION_REFUSED', message: expect.stringMatching(/archived/) }));
      expect(assetRepository.findByProjectIdAndPath(project.id, 'out/legacy.cbz')).toBeUndefined();
      expect(assetRepository.findById(gone.id).is_present).toBe(1);
      expect(nativeSnapshot()).toEqual(before);
      expect(coordinator.isActive(project.id)).toBe(false);
      // An ordinary scan of the archived project is unchanged.
      expect(scanner(fence).scanProjectAssets(project.id)).toMatchObject({ added: 0, removed: 0 });
      expect(assetRepository.findById(gone.id).is_present).toBe(1);
    });

    it("validates an older generation's record by its own generation for an explicit acceptance only", () => {
      writeFile('out/legacy.cbz');
      const historical = hex();
      const older = seedOperation({ phase: 'attention', origin: 'legacy', generation: historical,
        items: [{ path: 'out/legacy.cbz', state: 'uncertain' }] });
      const checkpoint = seedOperation({ phase: 'attention', origin: 'legacy', generation: historical,
        items: [{ path: 'elsewhere/x.png', state: 'uncertain', pending: false }] });
      const before = nativeSnapshot();

      // "Accept current situation" carries the obligations it accepts.
      const accepted = scanner(fence).scanProjectAssets(project.id, { reconcileNativeOperation:
        request(older, [0], { generation: historical, accepted: [['unreconciled', 0, 'out/legacy.cbz']] }) });
      expect(accepted.nativeReconciliation).toEqual({ operationId: older, acceptance: false, project: 'complete',
        coverage: [{ path: 'out/legacy.cbz', coverage: 'reconciled' }] });
      // "Accept current files" of an older checkpoint.
      const files = scanner(fence).scanProjectAssets(project.id, { reconcileNativeOperation:
        request(checkpoint, [], { generation: historical, acceptance: true }) });
      expect(files.nativeReconciliation).toMatchObject({ operationId: checkpoint, acceptance: true, coverage: [] });
      // Validation and the scan never settle or restamp the records.
      expect(nativeSnapshot()).toEqual(before);
      expect(db.prepare('SELECT DISTINCT generation FROM native_operations').pluck().all()).toEqual([historical]);
      expect(fence.generation()).toBe(currentGeneration());
    });

    it('exempts an older native record only for the acceptance that names its pending footprints', () => {
      writeFile('art/p.png');
      writeFile('art/q.png');
      writeFile('art/m.png');
      // A root directory the traversal skips without reading it, and a file
      // inside it the scanner's policy excludes.
      writeFile('.cache/thumb.png');
      // A nested directory the traversal skips, whose name alone excludes
      // nothing because a regular file of that name would be indexed.
      writeFile('art/.cache/thumb.png');
      const historical = hex();
      const older = seedOperation({ phase: 'executing', generation: historical, items: [
        { effect: 'capture', path: 'art/p.png', state: 'applied' },
        { effect: 'replace', path: 'art/p.png', state: 'not_applied' },
        { path: 'art/q.png', state: 'applied' },
        { effect: 'move', path: 'art/m.png', sourcePath: 'art/s.png', state: 'applied' },
        { path: '.cache', state: 'applied' },
        { path: '.cache/thumb.png', state: 'applied' },
        { path: 'art/.cache', state: 'applied' },
      ] });
      // An independent current operation also protects art/q.png.
      const current = seedOperation({ phase: 'attention', items: [{ path: 'art/q.png' }] });
      const accepted = [['unreconciled', 0, 'art/p.png'], ['unreconciled', 1, 'art/p.png'], ['unreconciled', 2, 'art/q.png'],
        ['unreconciled', 3, 'art/m.png'], ['unreconciled', 3, 'art/s.png'], ['unreconciled', 4, '.cache'],
        ['unreconciled', 5, '.cache/thumb.png'], ['unreconciled', 6, 'art/.cache']];
      const valid = request(older, [0, 1, 2, 3, 4, 5, 6], { generation: historical, accepted });
      const before = nativeSnapshot();
      const refuses = (refused) => expect(() => scanner(fence).scanProjectAssets(project.id,
        { reconcileNativeOperation: refused })).toThrow(expect.objectContaining({ code: 'NATIVE_RECONCILIATION_REFUSED' }));
      for (const refused of [
        request(older, [0, 1, 2], { generation: historical }),
        { ...valid, generation: currentGeneration() },
        { ...valid, acceptance: true },
        { ...valid, accepted: accepted.slice(0, 2) },
        // The movement's source is part of what its acceptance must name.
        { ...valid, accepted: accepted.filter(([, ordinal, named]) => !(ordinal === 3 && named === 'art/s.png')) },
        { ...valid, accepted: accepted.map((obligation) => (obligation[2] === 'art/s.png' ? accepted[3] : obligation)) },
        { ...valid, accepted: [...accepted, ['unreconciled', 3, 'art/r.png']] },
        { ...valid, accepted: accepted.map(([, ordinal, named]) => ['uncertain', ordinal, named]) },
        request(current, [0], { accepted: [['unreconciled', 0, 'art/q.png']] }),
      ]) refuses(refused);
      expect(assetRepository.findByProjectIdAndPath(project.id, 'art/p.png')).toBeUndefined();

      const result = scanner(fence).scanProjectAssets(project.id, { reconcileNativeOperation: valid });
      expect(result.nativeReconciliation).toEqual({ operationId: older, acceptance: false, project: 'incomplete', coverage: [
        { path: 'art/p.png', coverage: 'reconciled' },
        { path: 'art/q.png', coverage: 'held' },
        { path: 'art/m.png', coverage: 'reconciled' },
        { path: 'art/s.png', coverage: 'missing' },
        // A directory the traversal skipped is never coverage, unlike the
        // excluded file inside it.
        { path: '.cache', coverage: 'indeterminate' },
        { path: '.cache/thumb.png', coverage: 'excluded' },
        { path: 'art/.cache', coverage: 'indeterminate' },
      ] });
      expect(assetRepository.findByProjectIdAndPath(project.id, 'art/.cache')).toBeUndefined();
      expect(assetRepository.findByProjectIdAndPath(project.id, 'art/p.png')).toBeTruthy();
      expect(assetRepository.findByProjectIdAndPath(project.id, 'art/q.png')).toBeUndefined();
      expect(nativeSnapshot()).toEqual(before);
      settle(older);
      refuses(valid);
    });

    it('reports an acceptance complete only once no other hold kept part of the project unreconciled', () => {
      writeFile('out/legacy.cbz');
      writeFile('free.png');
      const accepted = seedOperation({ phase: 'attention', origin: 'legacy',
        items: [{ path: 'elsewhere/x.png', state: 'uncertain', pending: false }] });
      const other = seedOperation({ items: [{ path: 'out/legacy.cbz' }] });
      const accept = () => scanner(fence).scanProjectAssets(project.id,
        { reconcileNativeOperation: request(accepted, [], { acceptance: true }) });

      // The scan succeeds and nothing was requested, yet a held file was
      // skipped: the project was not reconciled.
      expect(accept()).toMatchObject({ added: 1, held: 1,
        nativeReconciliation: { operationId: accepted, acceptance: true, project: 'incomplete', coverage: [] } });
      expect(assetRepository.findByProjectIdAndPath(project.id, 'out/legacy.cbz')).toBeUndefined();

      settle(other);
      expect(accept()).toMatchObject({ added: 1, held: 0,
        nativeReconciliation: { operationId: accepted, acceptance: true, project: 'complete', coverage: [] } });
      expect(assetRepository.findByProjectIdAndPath(project.id, 'out/legacy.cbz').is_present).toBe(1);
    });

    it('withholds missing coverage beneath a branch that vanished mid-walk and at a directory', () => {
      writeFile('art/sub/a.png');
      writeFile('free.png');
      indexAsset('art/sub/a.png');
      fs.mkdirSync(path.join(absPath, 'gone.png'));
      indexAsset('gone.png');
      // Names the traversal would exclude as archives, at a directory and
      // beneath the vanishing branch.
      fs.mkdirSync(path.join(absPath, 'book.zip'));
      writeFile('art/sub/b.zip');
      const legacy = seedOperation({ phase: 'attention', origin: 'legacy', items: [
        { path: 'art/sub/a.png', state: 'uncertain' },
        { path: 'gone.png', state: 'uncertain' },
        { path: 'free.png', state: 'uncertain' },
        { path: 'book.zip', state: 'uncertain' },
        { path: 'art/sub/b.zip', state: 'uncertain' },
      ] });
      const accepted = seedOperation({ phase: 'attention', origin: 'legacy',
        items: [{ path: 'elsewhere/x.png', state: 'uncertain', pending: false }] });

      // `art/sub` disappears after its parent listed it and before the walk
      // reads it, which the walk tolerates as an empty branch.
      const vanishing = path.join(absPath, 'art', 'sub');
      const readdir = fs.readdirSync;
      let vanished = false;
      const spy = vi.spyOn(fs, 'readdirSync').mockImplementation((target, ...rest) => {
        if (!vanished && path.basename(target) === 'sub' && path.basename(path.dirname(target)) === 'art') {
          vanished = true;
          fs.rmSync(vanishing, { recursive: true, force: true });
        }
        return readdir.call(fs, target, ...rest);
      });
      let result;
      let acceptance;
      try {
        result = scanner(fence).scanProjectAssets(project.id,
          { reconcileNativeOperation: request(legacy, [0, 1, 2, 3, 4]) });
        // The catalogue reconciled what the walk saw.
        expect(assetRepository.findByProjectIdAndPath(project.id, 'art/sub/a.png').is_present).toBe(0);
        // With nothing else held, the vanished branch alone keeps an
        // acceptance incomplete.
        settle(legacy);
        writeFile('art/sub/a.png');
        vanished = false;
        acceptance = scanner(fence).scanProjectAssets(project.id,
          { reconcileNativeOperation: request(accepted, [], { acceptance: true }) });
      } finally {
        spy.mockRestore();
      }
      writeFile('art/sub/a.png');
      const complete = scanner(fence).scanProjectAssets(project.id,
        { reconcileNativeOperation: request(accepted, [], { acceptance: true }) });
      expect(vanished).toBe(true);
      // Coverage claims nothing the walk did not observe, and the genuinely
      // covered item still is.
      expect(result.nativeReconciliation).toEqual({ operationId: legacy, acceptance: false, project: 'incomplete',
        coverage: [
          { path: 'art/sub/a.png', coverage: 'indeterminate' },
          { path: 'gone.png', coverage: 'indeterminate' },
          { path: 'free.png', coverage: 'reconciled' },
          { path: 'book.zip', coverage: 'indeterminate' },
          { path: 'art/sub/b.zip', coverage: 'indeterminate' },
        ] });
      expect(acceptance.nativeReconciliation).toMatchObject({ acceptance: true, project: 'incomplete' });
      expect(complete.nativeReconciliation).toMatchObject({ acceptance: true, project: 'complete' });
    });

    it('fails a reconciliation scan of storage that does not answer without changing anything', () => {
      writeFile('out/legacy.cbz');
      const legacy = seedOperation({ phase: 'attention', origin: 'legacy',
        items: [{ path: 'out/legacy.cbz', state: 'uncertain' }] });
      const before = nativeSnapshot();
      const away = `${absPath}-away`;
      fs.renameSync(absPath, away);
      try {
        expect(() => scanner(fence).scanProjectAssets(project.id, { reconcileNativeOperation: request(legacy, [0]) }))
          .toThrow();
      } finally {
        fs.renameSync(away, absPath);
      }
      expect(assetRepository.findByProjectIdAndPath(project.id, 'out/legacy.cbz')).toBeUndefined();
      expect(nativeSnapshot()).toEqual(before);
      // Without the protection there is nothing to scope the exemption to.
      expect(() => scanner(null).scanProjectAssets(project.id, { reconcileNativeOperation: request(legacy, [0]) }))
        .toThrow(/native pending-path protection/);
    });

    it('scans exactly as before without the fence', () => {
      indexAsset('retained.png');
      writeFile('out/new.cbz');
      seedOperation({ items: [{ effect: 'capture', path: 'retained.png', state: 'applied' }, { path: 'out' }] });
      expect(scanner(null).scanProjectAssets(project.id)).toEqual({ added: 1, updated: 0, removed: 1, total: 2 });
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

  it('refuses to attach a protected asset to a Release and attaches unrelated ones', () => {
    const pending = indexAsset('pending.png');
    const free = indexAsset('free.png');
    seedOperation({ items: [{ path: 'pending.png' }] });
    const releases = createReleaseService({ db, nativePendingPaths: fence });
    const release = releases.createRelease(project.id, { title: 'Fenced release' });

    expect(() => releases.addAssetToRelease(release.id, pending.id))
      .toThrow(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
    expect(() => releases.addAssetsToRelease(release.id, project.id, [free.id, pending.id]))
      .toThrow(expect.objectContaining({ code: 'NATIVE_PATH_PENDING' }));
    expect(releases.addAssetToRelease(release.id, free.id)).toMatchObject({ asset_id: free.id });
    expect(createReleaseService({ db }).addAssetToRelease(release.id, pending.id)).toMatchObject({ asset_id: pending.id });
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
      for (const name of ['one.png', 'two.png', 'three.png']) writeFile(name);
      const assets = ['one.png', 'two.png', 'three.png'].map((name) => indexAsset(name));
      const capability = Object.freeze({});
      const executor = createAssetActionService({
        projectRepository: projectRepo,
        assetRepository,
        assetCategoryRepository: createAssetCategoryRepository(db),
        projectsRoot,
        projectOperationCoordinator: coordinator,
        alreadyCoordinatedCapability: capability,
        projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
        nativePendingPaths: fence,
      }).createAlreadyCoordinatedExecutor(capability);
      const jobs = createProcessingJobService({ projectOperationCoordinator: coordinator });
      const renames = assets.map((asset, index) => ({ assetId: asset.id, basename: `renamed-${index}` }));
      async function queuedRename() {
        let error = null;
        const jobId = jobs.enqueue({
          projectId: project.id, operation: 'rename', assetCount: renames.length,
          execute: ({ updateProgress }) => {
            try {
              return executor.renameAssets(project.id, renames.map((entry) => entry.assetId), { renames }, updateProgress);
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
      imageSettings = createProjectImageSettingsService({ appMetaRepository: createAppMetaRepository(db) });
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
