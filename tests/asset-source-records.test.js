// What a request found an asset's source to be is recorded by one statement,
// which writes nothing while recovery still protects a path it concerns.
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomBytes } from 'node:crypto';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createProjectRepository, formatProjectDirName } from './helpers/project-records.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { createSourceAnimationService } from '../src/services/source-animation-service.js';
import { bindTestProjectOwnership } from './helpers/project-ownership.js';
import { openTestDatabase } from './helpers/database.js';
import { pathsIntersect, pendingConflicts } from './helpers/pending-paths.js';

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
describe('the records of a source observed by a request', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let projectRepo;
  let assetRepository;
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
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-source-records-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(tmpDir, 'app.db'));
    projectRepo = createProjectRepository(db);
    assetRepository = createAssetRepository(db);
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
  it('withholds request-time catalogue writes from a protected source and keeps unrelated ones', () => {
    writeFile('pending.png', 'changed bytes');
    writeFile('free.png', 'changed bytes');
    const pending = indexAsset('pending.png');
    const free = indexAsset('free.png');
    seedOperation({ items: [{ path: 'pending.png' }] });
    const sources = createSourceAnimationService({
      assetRepository, projectRepository: projectRepo, projectsRoot,
      projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
    });

    expect(sources.reconcileSource(pending)).toBeNull();
    expect(assetRepository.findById(pending.id)).toEqual(pending);
    expect(sources.reconcileSource(free)).toMatchObject({ size_bytes: 13, source_generation: 1 });
  });

  // [the item, the asset's path, whether the item protects it]
  const cases = [
    ['the path itself', { path: 'art/a.gif' }, 'art/a.gif', true],
    ['a directory above it', { path: 'art' }, 'art/sub/a.gif', true],
    ['something beneath it', { path: 'art/a.gif/part.tmp' }, 'art/a.gif', true],
    ['the source of a movement', { effect: 'move', path: 'out/b.gif', sourcePath: 'art/a.gif' }, 'art/a.gif', true],
    ['a directory above it, moved away', { effect: 'move', path: 'out', sourcePath: 'art' }, 'art/a.gif', true],
    ['another case', { path: 'ART/A.GIF' }, 'art/a.gif', true],
    ['another case beyond ASCII', { path: 'ÉTÉ' }, 'été/a.gif', true],
    ['a final sigma', { path: 'ΟΔΟΣ/a.gif' }, 'οδος/a.gif', true],
    ['a name that only begins alike', { path: 'a/b' }, 'a/bc', false],
    ['a directory that only begins alike', { path: 'art' }, 'artwork/a.gif', false],
    ['a longer name of the same file', { path: 'art/a.gif.bak' }, 'art/a.gif', false],
    ['a sibling', { effect: 'move', path: 'art/b.gif', sourcePath: 'art/c.gif' }, 'art/a.gif', false],
    ['wildcards of SQL', { path: 'a_t/%' }, 'art/a.gif', false],
    ['a path no longer pending', { path: 'art/a.gif', state: 'not_applied', pending: false }, 'art/a.gif', false],
  ];

  it.each(cases)('are withheld exactly where the application finds a conflict: %s', (_name, item, relativePath, protectedPath) => {
    const asset = indexAsset(relativePath, { extension: 'gif', sizeBytes: 5 });
    seedOperation({ items: [item] });
    expect(pendingConflicts(db, project.id, [relativePath]).length > 0).toBe(protectedPath);

    const known = assetRepository.setSourceAnimationIfUnknown(asset, 1);
    expect(known === undefined).toBe(protectedPath);
    const reconciled = assetRepository.reconcileSource(known ?? asset, { size: 6, mtime: '2026-01-01T00:00:00.000Z', animated: true });
    expect(reconciled === undefined).toBe(protectedPath);
    expect(assetRepository.findById(asset.id)).toEqual(protectedPath
      ? asset
      : { ...asset, source_animated: 1, size_bytes: 6, modified_at: '2026-01-01T00:00:00.000Z', source_generation: 1 });
  });

  it('compare any two paths as the application does', () => {
    const overlap = db.prepare('SELECT cc_paths_overlap(?, ?)').pluck();
    const paths = ['', 'a', 'A/', '/a/b', 'a\\B', 'a/bc', 'a/b/c.png', 'İ/x', 'i̇/X', 'ẞ', 'ß', 'ΣΑΣ', 'σας', 'K', 'k', 'a_b', 'a%b'];
    for (const left of paths) {
      for (const right of paths) expect([left, right, overlap.get(left, right)]).toEqual([left, right, Number(pathsIntersect(left, right))]);
      expect([overlap.get(null, left), overlap.get(left, null)]).toEqual([0, 0]);
    }
  });

  it('look only at unsettled operations on this project\'s own directory, of any generation', () => {
    const asset = indexAsset('art/a.gif', { extension: 'gif' });
    const other = projectRepo.create({
      title: 'Other', slug: 'other', description: '', notes: '', status: 'tbd', projectType: 'images',
      priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null,
    });
    const items = [{ path: 'art/a.gif' }];
    seedOperation({ items, projectId: other.id });
    seedOperation({ items, rootLabel: 'watermarks' });
    settle(seedOperation({ items }));
    expect(pendingConflicts(db, project.id, ['art/a.gif'])).toEqual([]);
    const known = assetRepository.setSourceAnimationIfUnknown(asset, 0);
    expect(known).toMatchObject({ id: asset.id, source_animated: 0 });

    const older = seedOperation({ items, generation: hex() });
    const observed = { size: 9, mtime: null, animated: false };
    expect(assetRepository.reconcileSource(known, observed)).toBeUndefined();
    settle(older);
    expect(assetRepository.reconcileSource(known, observed)).toMatchObject({ size_bytes: 9 });
  });

  it('are each one statement, with no transaction to begin', () => {
    const asset = indexAsset('art/a.gif', { extension: 'gif' });
    const transaction = vi.spyOn(db, 'transaction');
    const exec = vi.spyOn(db, 'exec');
    expect(assetRepository.setSourceAnimationIfUnknown(asset, 1)).toMatchObject({ source_animated: 1 });
    expect(transaction).not.toHaveBeenCalled();
    expect(exec).not.toHaveBeenCalled();
  });
});
