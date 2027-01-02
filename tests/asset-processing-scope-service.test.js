import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createProjectRepository } from './helpers/project-records.js';
import {
  AssetProcessingScopeError,
  createAssetProcessingScopeService,
} from '../src/services/asset-processing-scope-service.js';
import { openTestDatabase } from './helpers/database.js';
import { categoryRecords, createAssetCategoryRepository } from './helpers/category-records.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';

describe('asset processing scope service', () => {
  let tmpDir;
  let db;
  let assetRepository;
  let projectRepository;
  let scopeService;
  let projectId;
  let projectSequence;

  function createProject(title = `Scope Project ${projectSequence}`) {
    projectSequence += 1;
    return projectRepository.create({
      title,
      slug: `scope-project-${projectSequence}`,
      description: '',
      notes: '',
      status: 'tbd',
      projectType: 'images',
      priority: 'normal',
      plannedDate: null,
      publishedDate: null,
      patreonUrl: null,
    });
  }

  function addAsset(ownerProjectId, relativePath, { isPresent = 1 } = {}) {
    const filename = relativePath.split('/').at(-1);
    const extension = filename.includes('.') ? filename.split('.').at(-1) : '';
    const asset = assetRepository.upsert(ownerProjectId, relativePath, {
      filename,
      extension,
      mimeType: 'application/octet-stream',
      sizeBytes: 100,
      modifiedAt: null,
    });
    if (isPresent === 0) {
      db.prepare('UPDATE assets SET is_present = 0, missing_since = datetime(\'now\') WHERE id = ?')
        .run(asset.id);
    }
    return assetRepository.findById(asset.id);
  }

  function addReferenceAssets() {
    return {
      root: addAsset(projectId, 'root.png'),
      finalA: addAsset(projectId, 'Final/a.png'),
      finalB: addAsset(projectId, 'Final/b.webp'),
      subC: addAsset(projectId, 'Final/sub/c.png'),
      deeperD: addAsset(projectId, 'Final/sub/deeper/d.png'),
      otherE: addAsset(projectId, 'Other/e.png'),
    };
  }

  function assetSnapshot() {
    return JSON.stringify(db.prepare(`
      SELECT id, project_id, relative_path, is_present, last_seen_at, missing_since, updated_at
      FROM assets
      ORDER BY id ASC
    `).all());
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-scope-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    assetRepository = createAssetRepository(db);
    projectRepository = createProjectRepository(db);
    projectSequence = 0;
    projectId = createProject().id;
    scopeService = createAssetProcessingScopeService({ reads: catalogueReadsOf(db).assets });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('preserves explicit selected order and returns full indexed records', async () => {
    const first = addAsset(projectId, 'first.png');
    const second = addAsset(projectId, 'second.png');

    const resolved = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'selected',
      assetIds: [second.id, first.id],
    });

    expect(resolved.scope).toEqual({ type: 'selected', assetIds: [second.id, first.id] });
    expect(resolved.assetIds).toEqual([second.id, first.id]);
    expect(resolved.assets.map((asset) => asset.relative_path)).toEqual([
      'second.png',
      'first.png',
    ]);
  });

  it('rejects foreign, missing, and not-present explicit assets', async () => {
    const foreignProject = createProject('Foreign Scope Project');
    const foreign = addAsset(foreignProject.id, 'foreign.png');
    const missing = addAsset(projectId, 'missing.png', { isPresent: 0 });

    await expect(scopeService.resolveAssetProcessingScope(projectId, {
      type: 'selected', assetIds: [foreign.id],
    })).rejects.toThrow(AssetProcessingScopeError);
    await expect(scopeService.resolveAssetProcessingScope(projectId, {
      type: 'selected', assetIds: [foreign.id],
    })).rejects.toThrow(expect.objectContaining({ code: 'ASSET_PROJECT_MISMATCH' }));
    await expect(scopeService.resolveAssetProcessingScope(projectId, {
      type: 'selected', assetIds: [999999],
    })).rejects.toThrow(expect.objectContaining({ code: 'ASSET_NOT_FOUND' }));
    await expect(scopeService.resolveAssetProcessingScope(projectId, {
      type: 'selected', assetIds: [missing.id],
    })).rejects.toThrow(expect.objectContaining({ code: 'ASSET_MISSING' }));
  });

  it('rejects invalid and duplicate selected IDs', async () => {
    const asset = addAsset(projectId, 'asset.png');
    for (const assetId of [0, -1, 1.5, '1', null, undefined, Number.MAX_SAFE_INTEGER + 1]) {
      await expect(scopeService.resolveAssetProcessingScope(projectId, {
        type: 'selected', assetIds: [assetId],
      })).rejects.toThrow(expect.objectContaining({ code: 'INVALID_ASSET_ID' }));
    }

    await expect(scopeService.resolveAssetProcessingScope(projectId, {
      type: 'selected', assetIds: [asset.id, asset.id],
    })).rejects.toThrow(expect.objectContaining({ code: 'DUPLICATE_ASSET_SELECTION' }));
    await expect(scopeService.resolveAssetProcessingScope(projectId, {
      type: 'selected', assetIds: [],
    })).rejects.toThrow(expect.objectContaining({ code: 'INVALID_SCOPE' }));
  });

  it('maps Convert and Watermark non-recursive and recursive directory scopes', async () => {
    addReferenceAssets();

    const nonRecursive = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Final', recursive: false,
    });
    const recursive = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Final', recursive: true,
    });

    expect(nonRecursive.assets.map((asset) => asset.relative_path)).toEqual([
      'Final/a.png',
      'Final/b.webp',
    ]);
    expect(recursive.assets.map((asset) => asset.relative_path)).toEqual([
      'Final/a.png',
      'Final/b.webp',
      'Final/sub/c.png',
      'Final/sub/deeper/d.png',
    ]);
  });

  it('resolves nested directories and normalizes Windows separators', async () => {
    addReferenceAssets();

    const nonRecursive = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Final\\sub', recursive: false,
    });
    const recursive = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Final\\sub', recursive: true,
    });

    expect(nonRecursive.scope.relativePath).toBe('Final/sub');
    expect(nonRecursive.assets.map((asset) => asset.relative_path)).toEqual(['Final/sub/c.png']);
    expect(recursive.assets.map((asset) => asset.relative_path)).toEqual([
      'Final/sub/c.png',
      'Final/sub/deeper/d.png',
    ]);
  });

  it('resolves root non-recursively and recursively using deterministic repository order', async () => {
    addReferenceAssets();

    const root = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: '', recursive: false,
    });
    const project = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: '', recursive: true,
    });

    expect(root.assets.map((asset) => asset.relative_path)).toEqual(['root.png']);
    expect(project.assets.map((asset) => asset.relative_path)).toEqual([
      'Final/a.png',
      'Final/b.webp',
      'Final/sub/c.png',
      'Final/sub/deeper/d.png',
      'Other/e.png',
      'root.png',
    ]);
  });

  it('uses directory boundaries for prefix safety', async () => {
    addReferenceAssets();
    const finalized = addAsset(projectId, 'Finalized/foo.png');
    const submarine = addAsset(projectId, 'Final/submarine/g.png');

    const finalDirect = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Final', recursive: false,
    });
    const nestedRecursive = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Final/sub', recursive: true,
    });

    expect(finalDirect.assetIds).not.toContain(finalized.id);
    expect(nestedRecursive.assetIds).not.toContain(submarine.id);
    expect(nestedRecursive.assets.map((asset) => asset.relative_path)).toEqual([
      'Final/sub/c.png',
      'Final/sub/deeper/d.png',
    ]);
  });

  it('returns empty results for valid missing directories and excludes missing rows', async () => {
    addReferenceAssets();
    const missing = addAsset(projectId, 'Final/missing.png', { isPresent: 0 });

    const empty = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Does/not/exist', recursive: true,
    });
    const final = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Final', recursive: true,
    });

    expect(empty.assets).toEqual([]);
    expect(final.assetIds).not.toContain(missing.id);
  });

  it('rejects absolute, traversal, malformed, and non-boolean directory scopes', async () => {
    const invalidScopes = [
      { type: 'directory', relativePath: '../Other' },
      { type: 'directory', relativePath: 'Final/../Other' },
      { type: 'directory', relativePath: 'Final\\..\\Other' },
      { type: 'directory', relativePath: 'Final//sub' },
      { type: 'directory', relativePath: '/home/user/project' },
      { type: 'directory', relativePath: 'C:\\project\\Final' },
      { type: 'directory', relativePath: 'Final', recursive: 'yes' },
      { type: 'directory', recursive: false },
      { type: 'mixed', entries: [] },
      { type: 'mixed', entries: [{ type: 'directory', relativePath: '.' }] },
      { type: 'mixed', entries: [{ type: 'unknown', value: 1 }] },
      null,
      [],
    ];

    for (const scope of invalidScopes) {
      await expect(scopeService.resolveAssetProcessingScope(projectId, scope))
        .rejects.toThrow(AssetProcessingScopeError);
    }
  });

  it('maps Workflow Prompt Editor mixed inputs in entry order with stable first-occurrence deduplication', async () => {
    const root = addAsset(projectId, 'root.png');
    const finalA = addAsset(projectId, 'Final/a.png');
    const finalB = addAsset(projectId, 'Final/b.webp');
    const subC = addAsset(projectId, 'Final/sub/c.png');
    const deeperD = addAsset(projectId, 'Final/sub/deeper/d.png');

    const resolved = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'mixed',
      entries: [
        { type: 'asset', assetId: subC.id },
        { type: 'directory', relativePath: 'Final', recursive: false },
        { type: 'directory', relativePath: 'Final/sub', recursive: true },
        { type: 'asset', assetId: finalA.id },
        { type: 'asset', assetId: root.id },
      ],
    });

    expect(resolved.assetIds).toEqual([
      subC.id,
      finalA.id,
      finalB.id,
      deeperD.id,
      root.id,
    ]);
    expect(new Set(resolved.assetIds).size).toBe(resolved.assetIds.length);
  });

  it('tells a project that does not exist before what is wrong with the scope, and changes nothing of either', async () => {
    const asset = addAsset(projectId, 'asset.png');
    for (const scope of [{ type: 'selected', assetIds: [asset.id] }, { type: 'directory', relativePath: '../out' }, null]) {
      await expect(scopeService.resolveAssetProcessingScope(projectId + 100, scope))
        .rejects.toThrow(expect.objectContaining({ code: 'PROJECT_NOT_FOUND' }));
    }
    await expect(scopeService.resolveAssetProcessingScope(0, { type: 'selected', assetIds: [asset.id] }))
      .rejects.toThrow(expect.objectContaining({ code: 'INVALID_PROJECT_ID' }));
  });

  it('gives whole records with the project and its categories, a disabled one included', async () => {
    const asset = addAsset(projectId, 'Final/a.png');
    const categories = categoryRecords(db);
    createAssetCategoryRepository(db).addProjectCategory({ projectId, displayName: 'Final', directorySlug: 'final', displayOrder: 0, enabled: true });
    categories.addDisabled(projectId, { displayName: 'Old', directorySlug: 'old' });
    const resolved = await scopeService.resolveAssetProcessingScope(projectId, { type: 'selected', assetIds: [asset.id] });
    expect(resolved.assets).toEqual([assetRepository.findById(asset.id)]);
    expect(resolved.project).toMatchObject({ id: projectId, slug: 'scope-project-1', status: 'tbd', archived_at: null });
    expect(resolved.categories).toEqual(categories.list(projectId)
      .map(({ created_at: _created, updated_at: _updated, ...category }) => category));
  });

  it('resolves more assets and directories than one request can name, in the submitted order', async () => {
    const insert = db.prepare(`INSERT INTO assets (id, project_id, relative_path, filename, extension, is_present)
      VALUES (?, ?, ?, ?, 'png', 1)`);
    const name = (id) => `${String(id * 7919 % 10_007).padStart(5, '0')}.png`;
    const ids = Array.from({ length: 9000 }, (_, index) => 1_000_000_000 + index);
    db.transaction(() => ids.forEach((id) => insert.run(id, projectId, `d${id % 40}/${name(id)}`, name(id))))();
    const selected = [...ids].reverse();
    expect((await scopeService.resolveAssetProcessingScope(projectId, { type: 'selected', assetIds: selected })).assetIds).toEqual(selected);

    const filler = 'x'.repeat(400);
    const entries = [
      ...Array.from({ length: 200 }, (_, index) => ({ type: 'directory', relativePath: `none/${filler}${index}`, recursive: true })),
      { type: 'asset', assetId: ids[5] },
      { type: 'directory', relativePath: '', recursive: true },
      { type: 'directory', relativePath: 'y'.repeat(60_000), recursive: true },
    ];
    const whole = await scopeService.resolveAssetProcessingScope(projectId, { type: 'mixed', entries });
    const byName = [...ids].sort((left, right) => (name(left) < name(right) ? -1 : name(left) > name(right) ? 1 : left - right));
    expect(whole.assetIds).toEqual([ids[5], ...byName.filter((id) => id !== ids[5])]);
  });

  it('does not filter directory scopes by operation type', async () => {
    const kra = addAsset(projectId, 'Final/reference.kra');

    const resolved = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Final', recursive: false,
    });

    expect(resolved.assetIds).toEqual([kra.id]);
    expect(resolved.assets[0].extension).toBe('kra');
  });

  it('is read-only for both the database and filesystem', async () => {
    const marker = path.join(tmpDir, 'marker.txt');
    fs.writeFileSync(marker, 'unchanged');
    addReferenceAssets();
    const beforeDatabase = assetSnapshot();
    const beforeFiles = fs.readdirSync(tmpDir).sort();

    const resolved = await scopeService.resolveAssetProcessingScope(projectId, {
      type: 'directory', relativePath: 'Final', recursive: true,
    });

    expect(resolved.assets).toHaveLength(4);
    expect(assetSnapshot()).toBe(beforeDatabase);
    expect(fs.readdirSync(tmpDir).sort()).toEqual(beforeFiles);
    expect(fs.readFileSync(marker, 'utf8')).toBe('unchanged');
  });
});
