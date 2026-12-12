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
// operation reads them from its stage, beside the authorization its admission checked.
function publishedFacts(absPath, planContext, authorization) {
  const stats = fs.statSync(absPath, { bigint: true });
  const bytes = fs.readFileSync(absPath);
  return JSON.stringify({
    plan: planContext,
    ...(authorization ? { authorization } : {}),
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

  // The rows the worker's native registration writes for a version 2 round's new archives
  // (native `persistence::generated`, verified there), so presentation reads them.
  function registered(items) {
    const insert = db.prepare(`INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by,
      generated_mode, generated_watermark_id, sha256, size_bytes, output_provenance)
      VALUES (?, ?, ?, 'archives', 'standalone', NULL, ?, ?, ?)`);
    for (const item of items) {
      const facts = JSON.parse(item.context);
      insert.run(project.id, item.path, facts.authorization.archive.kind, facts.sha256, facts.size_bytes, facts.provenance);
    }
  }

  // RESUME3-C1 M1: the dormant compact staging specification names every
  // selected source once (its asset id and path, in selection order) with the
  // submitted owner, lists no members, and otherwise states exactly what the
  // expanded specification of the same selection states; the members the
  // native decoder derives are the expanded entries. With
  // CC_COMPACT_FIXTURES set, the specifications and their expanded members
  // are written there for the native decoder's connected check.
  it('builds the compact staging specification with the selection once and the expanded plans otherwise', async () => {
    const finalCategory = createAssetCategoryRepository(db).listProjectCategories(project.id)
      .find((category) => category.directory_slug === 'final');
    const selected = [source];
    for (const relative of ['Final/Ünï €/页 2.JPEG', 'Final/.hidden.png', 'Final/a.b.c.webp', "Final/x 'q' & 1.png"]) {
      const target = path.join(projectDir, ...relative.split('/'));
      fs.mkdirSync(path.dirname(target), { recursive: true });
      fs.writeFileSync(target, 'x');
      selected.push(assetRepository.upsert(project.id, relative, {
        categoryId: finalCategory.id, nestedPath: path.posix.dirname(relative).slice('Final'.length).replace(/^\//, ''),
        filename: path.posix.basename(relative), extension: path.posix.extname(relative).slice(1).toLowerCase(),
        mimeType: 'image/png', sizeBytes: 1, modifiedAt: new Date().toISOString(),
      }));
    }
    const owner = 'c'.repeat(64);
    const shapes = [
      { setName: 'One' },
      { archives: [
        { archiveFormat: 'cbz', imageFormat: 'jpeg', quality: 80, setName: 'Multi' },
        { archiveFormat: '7z', imageFormat: 'webp', lossless: true, setName: 'Multi' },
        { archiveFormat: 'zip', imageFormat: 'png', setName: 'Multi' },
        { archiveFormat: 'zip', imageFormat: 'webp', quality: 70, lossless: false, setName: 'Multi' },
      ] },
    ];
    const fixtures = [];
    for (const [index, options] of shapes.entries()) {
      const ids = (index === 0 ? [source] : selected).map((asset) => asset.id);
      expect(() => service.archiveStagingPlan(project.id, ids, options, {})).toThrow(/ownership token/);
      const compact = JSON.parse((await service.archiveStagingPlan(project.id, ids, options, { owner })({ project })).specification);
      const expanded = JSON.parse((await service.archiveCreateJob(project.id, ids, options).plan({ project })).specification);
      expect(compact.owner).toBe(owner);
      expect(compact.sources.ids).toEqual(ids);
      expect(compact.sources.paths).toEqual(expanded.archives[0].entries.map((entry) => entry.source));
      expect(compact.archives.every((archive) => archive.entries === undefined)).toBe(true);
      expect(compact.archives).toEqual(expanded.archives.map(({ entries, ...rest }) => rest));
      expect(expanded.archives.every((archive) => archive.entries.map((entry) => entry.source).join('\n') === compact.sources.paths.join('\n')))
        .toBe(true);
      expect({ ...compact, sources: undefined, owner: undefined, archives: undefined })
        .toEqual({ ...expanded, archives: undefined });
      fixtures.push({
        project: String(project.id),
        specification: JSON.stringify(compact),
        members: expanded.archives.map((archive) => archive.entries.map((entry) => entry.name)),
      });
    }
    const directory = process.env.CC_COMPACT_FIXTURES;
    if (directory) {
      fs.mkdirSync(directory, { recursive: true });
      fs.writeFileSync(path.join(directory, 'compact-specifications.json'), JSON.stringify(fixtures));
    }
  });

  it('refuses compact member names that collide in any plan, as the expanded planner does', async () => {
    const finalCategory = createAssetCategoryRepository(db).listProjectCategories(project.id)
      .find((category) => category.directory_slug === 'final');
    const twin = assetRepository.upsert(project.id, 'Final/PAGE.jpg', {
      categoryId: finalCategory.id, nestedPath: '', filename: 'PAGE.jpg', extension: 'jpg',
      mimeType: 'image/jpeg', sizeBytes: 1, modifiedAt: new Date().toISOString(),
    });
    fs.writeFileSync(path.join(projectDir, 'Final', 'PAGE.jpg'), 'x');
    const plan = service.archiveStagingPlan(project.id, [source.id, twin.id], { setName: 'Twin' }, { owner: 'd'.repeat(64) });
    await expect(plan({ project })).rejects.toMatchObject({ code: 'ARCHIVE_ENTRY_COLLISION' });
    await expect(service.archiveCreateJob(project.id, [source.id, twin.id], { setName: 'Twin' }).plan({ project }))
      .rejects.toMatchObject({ code: 'ARCHIVE_ENTRY_COLLISION' });
  });

  it('plans free destinations with their registration context and no replacement authority', async () => {
    const { job, specification, paths } = await planned({ setName: 'Native' });
    expect(job.kind).toBe('archive_create');
    expect(paths).toBe(specification.archives.length);
    expect(specification.registration).toEqual({ operation: 'archives', version: 2 });
    expect(specification.scope).toEqual({ project_id: project.id, directory: project.project_dir, archived: false });
    for (const archive of specification.archives) {
      expect(archive.incumbent).toBeUndefined();
      expect(archive.registration).toEqual({ relativePath: archive.path });
      // A new artifact is inserted; a comic destination expects no indexed companion.
      const comic = /.(cbz|cbr|cb7)$/i.test(archive.path);
      expect(archive.authorization).toEqual({
        archive: { kind: expect.any(String), artifact: null, ...(comic ? { comic: null } : {}) },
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
      expect(archive.authorization.archive.artifact).toEqual({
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

  it('presents the result of published items the worker registered', async () => {
    const { job, specification } = await planned({ setName: 'Native' });
    const items = specification.archives.map((archive, ordinal) => {
      const absPath = path.join(projectDir, archive.path);
      fs.mkdirSync(path.dirname(absPath), { recursive: true });
      fs.writeFileSync(absPath, `published ${ordinal}`);
      return {
        ordinal, effect: 'publish', path: archive.path, sourcePath: null,
        context: publishedFacts(absPath, archive.registration, archive.authorization),
      };
    });
    // The worker registered the round natively (its rows, as `persistence::generated` writes them).
    registered(items);
    const rows = specification.archives.map((archive) => generatedArtifactRepository.findByProjectIdAndPath(project.id, archive.path));
    for (const [index, row] of rows.entries()) {
      const facts = JSON.parse(items[index].context);
      expect(row).toMatchObject({
        sha256: facts.sha256, size_bytes: facts.size_bytes, generated_by: 'archives', generated_mode: 'standalone',
        generated_watermark_id: null, output_provenance: facts.provenance,
      });
    }

    const archives = (states, extra = () => ({})) => items.map((item, index) => {
      const facts = JSON.parse(item.context);
      return { path: item.path, state: states[index], size_bytes: facts.size_bytes, sha256: facts.sha256, ...extra(index) };
    });
    const published = items.map(() => 'published');
    const result = job.present({ operation: 'archive_create', registered: true, archives: archives(published) });
    expect(result).toMatchObject({ status: 'completed', operation: 'archives', generatedCount: items.length });
    expect(result.artifacts.map((artifact) => artifact.id)).toEqual(rows.map((row) => row.id));
    expect(result.artifacts.every((artifact) => artifact.status === 'written' && artifact.reason === undefined)).toBe(true);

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

    // An archive refused at its admission was never staged or published: its structured
    // reason and bounded detail survive presentation, its digest stays null, and its
    // independent sibling is written with its registered row.
    const refused = job.present({
      operation: 'archive_create', registered: true,
      archives: archives(['published', ...rest.map(() => 'not_published')], (index) => (index === 0 ? {} : {
        sha256: null, size_bytes: 0, reason: 'not_admitted', detail: 'not authorized: a generated artifact is now recorded at the destination',
      })),
    });
    expect(refused).toMatchObject({ status: 'incomplete', generatedCount: 1, generatedPaths: [first] });
    expect(refused.artifacts[0]).toMatchObject({ status: 'written', id: rows[0].id });
    expect(refused.artifacts[0].reason).toBeUndefined();
    for (const artifact of refused.artifacts.slice(1)) {
      expect(artifact).toMatchObject({
        status: 'not-written', id: null, sha256: null, reason: 'not_admitted',
        detail: expect.stringContaining('not authorized'),
      });
    }
  });
});
