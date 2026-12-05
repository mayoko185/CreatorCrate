import { processingRecoveryEvidenceDependencies } from './helpers/processing-recovery-evidence.js';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import { createHash } from 'node:crypto';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import sharp from 'sharp';
import { closeDatabase, openDatabase, runMigrations } from '../src/db.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createAssetRepository } from '../src/data/asset-repository.js';
import { createAssetBrowserPreferenceRepository } from '../src/data/asset-browser-preference-repository.js';
import { createGeneratedArtifactRepository } from '../src/data/generated-artifact-repository.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { createProjectService } from '../src/services/project-service.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { createAssetProcessingService } from '../src/services/asset-processing-service.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { createProcessingConcurrencyService } from '../src/services/processing-concurrency-service.js';
import { createTestProjectOptionCatalogueService } from './helpers/project-option-catalogue.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

// The facts the native operation records with a published archive's item, read as the
// operation reads them from its stage.
function publishedFacts(absPath, planContext) {
  const stats = fs.statSync(absPath, { bigint: true });
  const bytes = fs.readFileSync(absPath);
  return JSON.stringify({
    plan: planContext,
    sha256: sha256(bytes),
    size_bytes: bytes.length,
    modified: { seconds: Number(stats.mtimeNs / 1000000000n), nanoseconds: Number(stats.mtimeNs % 1000000000n) },
    provenance: `v1:${stats.dev}:${stats.ino}:${stats.birthtimeNs}`,
  });
}

describe('native Archive planning and registration', () => {
  let tmpDir;
  let db;
  let assetRepository;
  let generatedArtifactRepository;
  let service;
  let serviceDependencies;
  let project;
  let projectDir;
  let source;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-native-archive-'));
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    db = openDatabase(path.join(tmpDir, 'test.db'));
    runMigrations(db, MIGRATIONS_DIR);
    const projectRepository = createProjectRepository(db);
    assetRepository = createAssetRepository(db);
    generatedArtifactRepository = createGeneratedArtifactRepository(db);
    const categoryRepository = createAssetCategoryRepository(db);
    const assetCategoryService = createAssetCategoryService(categoryRepository);
    const projectService = createProjectService(db, projectsRoot, {
      assetCategoryService,
      assetBrowserPreferenceRepository: createAssetBrowserPreferenceRepository(db),
      projectOptionCatalogueService: createTestProjectOptionCatalogueService(db),
    });
    project = projectService.create({
      title: 'Native Archive', description: '', notes: '', status: 'tbd', priority: 'normal',
      plannedDate: null, publishedDate: null, patreonUrl: null,
    });
    projectDir = path.join(projectsRoot, project.project_dir);
    serviceDependencies = {
      ...processingRecoveryEvidenceDependencies(db),
      projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
      projectRepository,
      assetRepository,
      generatedArtifactRepository,
      assetCategoryService,
      projectsRoot,
      projectOperationCoordinator: createProjectOperationCoordinator(),
      processingConcurrencyService: createProcessingConcurrencyService({ concurrency: 1 }),
      watermarkPath: path.join(tmpDir, 'watermark.png'),
      watermarkRoot: tmpDir,
    };
    service = createAssetProcessingService(serviceDependencies);
    const finalCategory = categoryRepository.listProjectCategories(project.id)
      .find((category) => category.directory_slug === 'final');
    const target = path.join(projectDir, 'Final', 'page.png');
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, await sharp({
      create: { width: 40, height: 30, channels: 3, background: { r: 20, g: 100, b: 180 } },
    }).png().toBuffer());
    const stats = fs.statSync(target);
    source = assetRepository.upsert(project.id, 'Final/page.png', {
      categoryId: finalCategory.id, nestedPath: '', filename: 'page.png', extension: 'png',
      mimeType: 'image/png', sizeBytes: stats.size, modifiedAt: stats.mtime.toISOString(),
    });
  });

  afterEach(() => {
    if (db) closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  async function planned(options) {
    const job = service.archiveCreateJob(project.id, [source.id], options);
    const { specification, paths } = await job.plan({ projectId: project.id, project });
    return { job, specification: JSON.parse(specification), paths };
  }

  function register(specification, items) {
    return db.transaction(() => service.registerNativeArchives({
      operation: {
        operationId: 'a'.repeat(32),
        projectId: project.id,
        label: 'Archive',
        context: JSON.stringify(specification.registration),
      },
      round: 1,
      items,
    }))();
  }

  it('plans free destinations with their registration context and no replacement authority', async () => {
    const { job, specification, paths } = await planned({ setName: 'Native' });
    expect(job.kind).toBe('archive_create');
    expect(paths).toBe(specification.archives.length);
    expect(specification.registration).toEqual({ operation: 'archives', version: 1 });
    expect(specification.scope).toEqual({ project_id: project.id, directory: project.project_dir, archived: false });
    for (const archive of specification.archives) {
      expect(archive.incumbent).toBeUndefined();
      expect(archive.registration).toEqual({
        relativePath: archive.path, kind: expect.any(String), artifact: null, comicSourceUpdate: null,
      });
      expect(archive.entries).toEqual([expect.objectContaining({ source: 'Final/page.png' })]);
    }
  });

  it('offers only a recorded generated archive for replacement, and only when enabled', async () => {
    const existing = await service.createArchives(project.id, [source.id], { setName: 'Owned' });
    await expect(planned({ setName: 'Owned' })).rejects.toMatchObject({ code: 'ARCHIVE_DESTINATION_CONFLICT' });

    const { specification } = await planned({ setName: 'Owned', replaceExistingArchives: true });
    expect(specification.archives).toHaveLength(existing.artifacts.length);
    for (const archive of specification.archives) {
      const row = generatedArtifactRepository.findByProjectIdAndPath(project.id, archive.path);
      expect(archive.incumbent).toEqual({ sha256: row.sha256.toLowerCase() });
      expect(archive.registration.artifact).toEqual({
        id: row.id, sha256: row.sha256, output_provenance: row.output_provenance,
      });
    }

    // No recorded filesystem identity is required: a byte-identical copy substituted between
    // operations, with no recorded provenance, is still offered with the recorded digest,
    // which the native operation verifies. A different size is refused without reading it.
    const [owned] = specification.archives;
    const ownedPath = path.join(projectDir, owned.path);
    fs.writeFileSync(`${ownedPath}.copy`, fs.readFileSync(ownedPath));
    fs.renameSync(`${ownedPath}.copy`, ownedPath);
    db.prepare('UPDATE generated_artifacts SET output_provenance = NULL WHERE project_id = ? AND relative_path = ?')
      .run(project.id, owned.path);
    const { specification: substituted } = await planned({ setName: 'Owned', replaceExistingArchives: true });
    expect(substituted.archives[0].incumbent).toEqual(owned.incumbent);
    fs.appendFileSync(ownedPath, 'edited');
    await expect(planned({ setName: 'Owned', replaceExistingArchives: true }))
      .rejects.toMatchObject({ code: 'ARCHIVE_DESTINATION_CONFLICT' });

    // A file CreatorCrate never recorded is never offered, whatever the request enables.
    const { specification: fresh } = await planned({ setName: 'Foreign' });
    fs.writeFileSync(path.join(projectDir, fresh.archives[0].path), 'not CreatorCrate\'s');
    await expect(planned({ setName: 'Foreign', replaceExistingArchives: true }))
      .rejects.toMatchObject({ code: 'ARCHIVE_DESTINATION_CONFLICT' });
  });

  it('refuses a plan whose sources or destinations an unsettled native operation protects', async () => {
    const pending = new Set();
    const checked = [];
    service = createAssetProcessingService({
      ...serviceDependencies,
      nativePendingPaths: {
        conflicts: (projectId, paths) => {
          checked.push({ projectId, paths });
          return paths.filter((candidate) => pending.has(candidate)).map((candidate) => ({ path: candidate }));
        },
      },
    });
    const { specification } = await planned({ setName: 'Native' });
    const destinations = specification.archives.map((archive) => archive.path);
    expect(checked).toEqual([{ projectId: project.id, paths: ['Final/page.png', ...destinations] }]);

    for (const protectedPath of ['Final/page.png', destinations.at(-1)]) {
      pending.clear();
      pending.add(protectedPath);
      await expect(planned({ setName: 'Native' })).rejects.toMatchObject({
        code: 'NATIVE_PATH_PENDING', conflicts: [{ path: protectedPath }],
      });
    }
  });

  it('registers published and replacing items from their recorded facts and presents the result', async () => {
    const { job, specification } = await planned({ setName: 'Native' });
    const items = specification.archives.map((archive, ordinal) => {
      const absPath = path.join(projectDir, archive.path);
      fs.mkdirSync(path.dirname(absPath), { recursive: true });
      fs.writeFileSync(absPath, `published ${ordinal}`);
      return {
        ordinal, effect: 'publish', path: archive.path, sourcePath: null,
        context: publishedFacts(absPath, archive.registration),
      };
    });
    const reply = register(specification, items);
    expect(reply.artifacts.map((artifact) => artifact.relativePath))
      .toEqual(specification.archives.map((archive) => archive.path));
    for (const [index, archive] of specification.archives.entries()) {
      const row = generatedArtifactRepository.findByProjectIdAndPath(project.id, archive.path);
      const facts = JSON.parse(items[index].context);
      expect(row).toMatchObject({
        id: reply.artifacts[index].id, sha256: facts.sha256, size_bytes: facts.size_bytes,
        generated_by: 'archives', output_provenance: facts.provenance,
      });
    }

    const archives = (states) => items.map((item, index) => {
      const facts = JSON.parse(item.context);
      return { path: item.path, state: states[index], size_bytes: facts.size_bytes, sha256: facts.sha256 };
    });
    const published = items.map(() => 'published');
    const result = job.present({ operation: 'archive_create', registered: true, archives: archives(published) });
    expect(result).toMatchObject({ status: 'completed', operation: 'archives', generatedCount: items.length });
    expect(result.artifacts.map((artifact) => artifact.id)).toEqual(reply.artifacts.map((artifact) => artifact.id));
    expect(result.artifacts.every((artifact) => artifact.status === 'written')).toBe(true);

    // A job that failed or was stopped after it began presents what it established.
    const [first, ...rest] = items.map((item) => item.path);
    const stopped = job.present({
      operation: 'archive_create', registered: true,
      archives: archives(['published', ...rest.map(() => 'stopped')]),
    });
    expect(stopped).toMatchObject({ status: 'incomplete', generatedCount: 1, generatedPaths: [first] });
    expect(stopped.artifacts.map((artifact) => [artifact.status, artifact.sha256 === null]))
      .toEqual([['written', false], ...rest.map(() => ['not-written', true])]);
    const unregistered = job.present({
      operation: 'archive_create', registered: false,
      archives: archives(['replaced', ...rest.map(() => 'uncertain')]),
    });
    expect(unregistered).toMatchObject({ status: 'incomplete', generatedCount: 0, generatedPaths: [] });
    expect(unregistered.artifacts.map((artifact) => [artifact.status, artifact.id]))
      .toEqual([['registration-pending', null], ...rest.map(() => ['uncertain', null])]);
    expect(job.present({ operation: 'archive_create', registered: null, archives: [] })).toBeNull();

    // A replacement round: the capture registers nothing; the replacement updates the
    // recorded artifact under its recorded expectations.
    const { specification: again } = await planned({ setName: 'Native', replaceExistingArchives: true });
    const archive = again.archives[0];
    const absPath = path.join(projectDir, archive.path);
    fs.rmSync(absPath);
    fs.writeFileSync(absPath, 'replacement bytes');
    const replaced = register(again, [
      { ordinal: 0, effect: 'capture', path: archive.path, sourcePath: null, context: null },
      { ordinal: 1, effect: 'replace', path: archive.path, sourcePath: null,
        context: publishedFacts(absPath, archive.registration) },
    ]);
    expect(replaced.artifacts).toEqual([{ id: archive.registration.artifact.id, relativePath: archive.path }]);
    expect(generatedArtifactRepository.findByProjectIdAndPath(project.id, archive.path).sha256)
      .toBe(sha256(Buffer.from('replacement bytes')));
  });

  it('refuses a round it does not recognize and commits nothing', async () => {
    const { specification } = await planned({ setName: 'Native' });
    const archive = specification.archives[0];
    const absPath = path.join(projectDir, archive.path);
    fs.mkdirSync(path.dirname(absPath), { recursive: true });
    fs.writeFileSync(absPath, 'published');
    const item = { ordinal: 0, effect: 'publish', path: archive.path, sourcePath: null,
      context: publishedFacts(absPath, archive.registration) };
    const cases = [
      () => service.registerNativeArchives({
        operation: { projectId: project.id, label: 'Watermark', context: JSON.stringify(specification.registration) },
        items: [item],
      }),
      () => register(specification, [{ ...item, path: 'elsewhere.cbz' }]),
      () => register(specification, [{ ...item, context: JSON.stringify({ ...JSON.parse(item.context), sha256: 'x' }) }]),
      () => register(specification, [{ ...item, effect: 'replace' }]),
      () => register(specification, [{ ...item, effect: 'move' }]),
    ];
    for (const attempt of cases) {
      expect(attempt).toThrow(expect.objectContaining({ code: 'NATIVE_REGISTRATION_INVALID' }));
    }
    expect(generatedArtifactRepository.findByProjectIdAndPath(project.id, archive.path)).toBeFalsy();
  });
});
