import { normalizeProjectRelativePath } from '../storage/asset-file.js';

export class AssetProcessingScopeError extends Error {
  constructor(message, { code, cause } = {}) {
    super(message);
    this.name = 'AssetProcessingScopeError';
    this.code = code;
    if (cause !== undefined) this.cause = cause;
  }
}

function isPositiveSafeInteger(value) {
  return Number.isSafeInteger(value) && value > 0;
}

function isRecord(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function assertProjectId(projectId) {
  if (!isPositiveSafeInteger(projectId)) {
    throw new AssetProcessingScopeError('projectId must be a positive integer.', {
      code: 'INVALID_PROJECT_ID',
    });
  }
}

function assertAssetId(assetId, label = 'assetId') {
  if (!isPositiveSafeInteger(assetId)) {
    throw new AssetProcessingScopeError(`${label} must be a positive integer.`, {
      code: 'INVALID_ASSET_ID',
    });
  }
}

function normalizeDirectory(relativePath, label = 'relativePath') {
  try {
    return normalizeProjectRelativePath(relativePath, { allowEmpty: true });
  } catch (cause) {
    throw new AssetProcessingScopeError(
      `${label} must be a canonical project-relative directory.`,
      { code: 'INVALID_DIRECTORY', cause },
    );
  }
}

function normalizeRecursive(value, label) {
  if (value === undefined) return false;
  if (typeof value !== 'boolean') {
    throw new AssetProcessingScopeError(`${label} recursive must be a boolean.`, {
      code: 'INVALID_SCOPE',
    });
  }
  return value;
}

function normalizeSelectedScope(scope) {
  if (!Array.isArray(scope.assetIds) || scope.assetIds.length === 0) {
    throw new AssetProcessingScopeError('selected assetIds must be a non-empty array.', {
      code: 'INVALID_SCOPE',
    });
  }

  const assetIds = [];
  const seen = new Set();
  for (const assetId of scope.assetIds) {
    assertAssetId(assetId);
    if (seen.has(assetId)) {
      throw new AssetProcessingScopeError('Duplicate asset IDs in selected scope.', {
        code: 'DUPLICATE_ASSET_SELECTION',
      });
    }
    seen.add(assetId);
    assetIds.push(assetId);
  }

  return { type: 'selected', assetIds };
}

function normalizeDirectoryScope(scope) {
  if (!Object.hasOwn(scope, 'relativePath')) {
    throw new AssetProcessingScopeError('directory relativePath is required.', {
      code: 'INVALID_SCOPE',
    });
  }

  return {
    type: 'directory',
    relativePath: normalizeDirectory(scope.relativePath),
    recursive: normalizeRecursive(scope.recursive, 'directory'),
  };
}

function normalizeMixedScope(scope) {
  if (!Array.isArray(scope.entries) || scope.entries.length === 0) {
    throw new AssetProcessingScopeError('mixed entries must be a non-empty array.', {
      code: 'INVALID_SCOPE',
    });
  }

  const entries = scope.entries.map((entry, index) => {
    const label = `mixed entry ${index}`;
    if (!isRecord(entry) || typeof entry.type !== 'string') {
      throw new AssetProcessingScopeError(`${label} is malformed.`, { code: 'INVALID_SCOPE' });
    }

    if (entry.type === 'asset') {
      assertAssetId(entry.assetId, `${label} assetId`);
      return { type: 'asset', assetId: entry.assetId };
    }

    if (entry.type === 'directory') {
      if (!Object.hasOwn(entry, 'relativePath')) {
        throw new AssetProcessingScopeError(`${label} relativePath is required.`, {
          code: 'INVALID_SCOPE',
        });
      }
      return {
        type: 'directory',
        relativePath: normalizeDirectory(entry.relativePath, `${label} relativePath`),
        recursive: normalizeRecursive(entry.recursive, label),
      };
    }

    throw new AssetProcessingScopeError(`${label} has an unsupported type.`, {
      code: 'INVALID_SCOPE',
    });
  });

  return { type: 'mixed', entries };
}

function normalizeScope(scope) {
  if (!isRecord(scope) || typeof scope.type !== 'string') {
    throw new AssetProcessingScopeError('A valid asset processing scope is required.', {
      code: 'INVALID_SCOPE',
    });
  }

  if (scope.type === 'selected') return normalizeSelectedScope(scope);
  if (scope.type === 'directory') return normalizeDirectoryScope(scope);
  if (scope.type === 'mixed') return normalizeMixedScope(scope);

  throw new AssetProcessingScopeError(`Unsupported asset processing scope type: ${scope.type}.`, {
    code: 'INVALID_SCOPE',
  });
}

function isPresent(asset) {
  return asset?.is_present === 1 || asset?.is_present === true;
}

/**
 * Create the read-only resolver shared by the planning of every processing
 * operation. It maps Convert/Watermark directory plus
 * --recursive false/true to directory scopes. Workflow Prompt Editor's
 * explicit files, non-recursive directories, and mixed positional inputs map
 * to selected, directory, and mixed entries respectively.
 *
 * @param {object} deps
 * @param {ReturnType<import('../native/catalogue-client.js').createCatalogueReads>['assets']} deps.reads
 */
export function createAssetProcessingScopeService({ reads } = {}) {
  if (typeof reads?.processingScope !== 'function') {
    throw new Error('createAssetProcessingScopeService requires the asset reads of CreatorCrate Core.');
  }

  function projectNotFound(projectId) {
    return new AssetProcessingScopeError(`Project ${projectId} not found.`, { code: 'PROJECT_NOT_FOUND' });
  }

  function resolveExplicitAssets(projectId, assetIds, told) {
    const resolved = new Map();

    for (const assetId of assetIds) {
      const asset = told.get(assetId);
      if (!asset) {
        throw new AssetProcessingScopeError(`Asset ${assetId} not found.`, {
          code: 'ASSET_NOT_FOUND',
        });
      }
      if (asset.project_id !== projectId) {
        throw new AssetProcessingScopeError(`Asset ${assetId} does not belong to project ${projectId}.`, {
          code: 'ASSET_PROJECT_MISMATCH',
        });
      }
      if (!isPresent(asset)) {
        throw new AssetProcessingScopeError(`Asset ${assetId} is currently missing.`, {
          code: 'ASSET_MISSING',
        });
      }
      resolved.set(assetId, asset);
    }

    return resolved;
  }

  function appendUnique(target, seen, assets) {
    for (const asset of assets) {
      if (seen.has(asset.id)) continue;
      seen.add(asset.id);
      target.push(asset);
    }
  }

  // Those of the assets told, by filename, that are in one directory of the
  // scope. The read tells the assets of every directory of it once.
  function directoryAssets(projectId, entry, told) {
    const prefix = entry.relativePath === '' ? '' : `${entry.relativePath}/`;
    return told.filter((asset) => asset.project_id === projectId && isPresent(asset) && asset.relative_path.startsWith(prefix)
      && (entry.recursive || !asset.relative_path.includes('/', prefix.length)));
  }

  /**
   * Resolve only currently indexed, present assets. This method performs no
   * filesystem access, scanner invocation, database mutation, or operation
   * type filtering.
   *
   * @param {number} projectId
   * @param {{type: 'selected', assetIds: number[]}|{type: 'directory', relativePath: string, recursive?: boolean}|{type: 'mixed', entries: Array}} scope
   * @returns {Promise<{projectId: number, scope: object, assetIds: number[], assets: object[], project: object, categories: object[]}>}
   *   with the project's record and its categories, in their order, of the
   *   same snapshot
   */
  async function resolveAssetProcessingScope(projectId, scope) {
    assertProjectId(projectId);
    let normalizedScope;
    try {
      normalizedScope = normalizeScope(scope);
    } catch (err) {
      // A project that does not exist is told before what is wrong with the scope.
      if (!await reads.processingScope(projectId)) throw projectNotFound(projectId);
      throw err;
    }

    const explicitIds = normalizedScope.type === 'selected'
      ? normalizedScope.assetIds
      : normalizedScope.type === 'mixed'
        ? [...new Set(normalizedScope.entries
          .filter((entry) => entry.type === 'asset')
          .map((entry) => entry.assetId))]
        : [];
    const directories = normalizedScope.type === 'directory'
      ? [normalizedScope]
      : (normalizedScope.entries ?? []).filter((entry) => entry.type === 'directory');
    const told = await reads.processingScope(projectId, { assetIds: explicitIds, directories });
    if (!told) throw projectNotFound(projectId);
    const explicitAssets = resolveExplicitAssets(projectId, explicitIds, told.assets);
    const listed = [...told.assets.values()];

    const assets = [];
    const seen = new Set();

    if (normalizedScope.type === 'selected') {
      appendUnique(assets, seen, normalizedScope.assetIds.map((assetId) => explicitAssets.get(assetId)));
    } else if (normalizedScope.type === 'directory') {
      appendUnique(assets, seen, directoryAssets(projectId, normalizedScope, listed));
    } else {
      for (const entry of normalizedScope.entries) {
        if (entry.type === 'asset') {
          appendUnique(assets, seen, [explicitAssets.get(entry.assetId)]);
        } else {
          appendUnique(assets, seen, directoryAssets(projectId, entry, listed));
        }
      }
    }

    return {
      projectId,
      scope: normalizedScope,
      assetIds: assets.map((asset) => asset.id),
      assets,
      project: told.project,
      categories: told.categories,
    };
  }

  return { resolveAssetProcessingScope };
}
