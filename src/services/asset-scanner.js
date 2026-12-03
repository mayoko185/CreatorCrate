import fs from 'node:fs';
import path from 'node:path';
import { createProjectDirectoryOwnershipVerifier } from './project-directory-ownership.js';
import { ProjectNotFoundError } from './project-service.js';
import { isProjectArchived } from './project-state.js';
import { NativeReconciliationRefusedError } from '../native/pending-paths.js';
import { createAssetRepository } from '../data/asset-repository.js';
import { PRIMARY_IMAGE_PROVENANCE } from '../data/project-primary-image-repository.js';
import { classifyComicAsset, mimeFromExtension } from './asset-metadata.js';
import { classifyPreviewable } from './preview-service.js';
import { PREVIEW_CATEGORY_DISABLED_VALUE } from './preview-category-settings-service.js';
import { classifyAssetPath } from './asset-path-classification.js';
import { inspectSourceAnimation } from './source-animation.js';
import { normalizeRelativePath, pathKey } from './asset-processing-contracts.js';
import { resolveContainedAssetPath } from '../storage/asset-file.js';

/**
 * Files to skip during scanning.
 * These are managed by CreatorCrate itself and should not be indexed as assets.
 */
const SKIP_FILENAMES = new Set([
  'project.json',
  '.DS_Store',
  'Thumbs.db',
  'desktop.ini',
]);
// Generic ZIP/7Z archives stay unindexed. Supported comics, including generated
// comics, enter the normal catalogue; artifact provenance retains replacement
// authority. Other new artifact-owned outputs are excluded in reconciliation.
const SKIP_EXTENSIONS = new Set(['zip', '7z']);

/**
 * Check if a filename is a temporary manifest file (e.g., .{hex}.project.json.tmp).
 */
function isTempManifest(name) {
  return /^\.[0-9a-f]+\.project\.json\.tmp$/.test(name);
}

function extensionOf(name) {
  return path.extname(name).toLowerCase().replace('.', '');
}

// The traversal policy, shared by the walk and by the native reconciliation's
// account of which requested paths the scanner never indexes.
function isSkippedName(name, isRoot) {
  return (isRoot && name.startsWith('.')) || SKIP_FILENAMES.has(name) || isTempManifest(name);
}

function isSkippedDirectory(name) {
  return name.startsWith('.');
}

function isSkippedFile(name) {
  return SKIP_EXTENSIONS.has(extensionOf(name));
}

/** Whether the traversal policy keeps a project-relative file path out of every scan. */
function isExcludedByTraversal(relativePath) {
  const directories = relativePath.split('/');
  const name = directories.pop();
  return directories.some((directory, index) => isSkippedName(directory, index === 0)
    || isSkippedDirectory(directory))
    || isSkippedName(name, directories.length === 0)
    || isSkippedFile(name);
}

/**
 * Categorize a filesystem error to determine how to handle it.
 * @param {NodeJS.ErrnoException} err
 * @returns {'enoent' | 'access' | 'other'} - ENOENT means file disappeared (mark missing),
 *   access means permission error (abort reconciliation), other means unexpected error (abort).
 */
function categorizeFsError(err) {
  if (err.code === 'ENOENT') return 'enoent';
  if (err.code === 'EACCES' || err.code === 'EPERM') return 'access';
  return 'other';
}

/**
 * Classify a file type for display purposes.
 * @param {string} ext
 * @returns {string}
 */
function classifyType(ext) {
  if (['png', 'webp', 'jpg', 'jpeg', 'bmp', 'gif'].includes(ext)) return 'image';
  if (['kra', 'krz'].includes(ext)) return 'krita';
  if (classifyComicAsset({ extension: ext }).comic) return 'comic';
  return 'unknown';
}

/**
 * Recursively walk a directory and collect file metadata.
 * Returns only relative paths and metadata — no absolute paths stored.
 * Throws on permission/traversal errors to prevent false missing states.
 *
 * `observed`, when given, records what a native reconciliation's coverage
 * needs beyond the indexed files: every directory read (`directories`) and
 * every entry that vanished mid-walk and was skipped (`incomplete`), as
 * project-relative paths. It never changes what the walk returns or throws.
 *
 * @param {string} dirPath - Absolute path to the directory to scan
 * @param {string} projectRelPrefix - Relative path prefix (empty string for root)
 * @param {{ directories: string[], incomplete: string[] }|null} [observed]
 * @throws {Error} if a permission or I/O error occurs during traversal
 * @returns {Array<{relativePath: string, filename: string, extension: string, mimeType: string, sizeBytes: number, modifiedAt: string|null}>}
 */
function walkDirectory(dirPath, projectRelPrefix = '', observed = null) {
  const entries = [];
  const isRoot = projectRelPrefix === '';

  let dirEntries;
  try {
    dirEntries = fs.readdirSync(dirPath, { withFileTypes: true });
  } catch (err) {
    const cat = categorizeFsError(err);
    if (cat === 'enoent') {
      if (isRoot) {
        // The project root disappearing after preflight invalidates the entire
        // snapshot. Abort so reconciliation cannot mark indexed assets missing.
        throw new Error(`Cannot read directory "${dirPath}": ${err.code || err.message}`);
      }
      // A child directory disappeared during traversal — treat it as empty.
      observed?.incomplete.push(projectRelPrefix);
      return entries;
    }
    // Permission or I/O error — abort reconciliation, do not mutate asset presence
    const rel = projectRelPrefix || dirPath;
    throw new Error(`Cannot read directory "${rel}": ${err.code || err.message}`);
  }
  observed?.directories.push(projectRelPrefix);

  for (const entry of dirEntries) {
    // Root dotfiles (hidden OS files), CreatorCrate-managed names and
    // temporary manifests are never assets.
    if (isSkippedName(entry.name, isRoot)) {
      continue;
    }

    const fullPath = path.join(dirPath, entry.name);

    if (entry.isDirectory()) {
      // Skip hidden directories (like .git, .svn)
      if (isSkippedDirectory(entry.name)) {
        continue;
      }

      const relSubDir = projectRelPrefix ? `${projectRelPrefix}/${entry.name}` : entry.name;
      // Skip symlink directories to prevent traversing outside project root
      let dirStats;
      try {
        dirStats = fs.lstatSync(fullPath);
      } catch (err) {
        const cat = categorizeFsError(err);
        if (cat === 'enoent') {
          // Symlink target disappeared — skip
          observed?.incomplete.push(relSubDir);
          continue;
        }
        // Permission or I/O error — abort
        throw new Error(`Cannot stat directory "${fullPath}": ${err.code || err.message}`);
      }
      if (dirStats.isSymbolicLink()) {
        continue;
      }

      // Recurse into subdirectories
      const subEntries = walkDirectory(fullPath, relSubDir, observed);
      entries.push(...subEntries);
    } else if (entry.isFile()) {
      const ext = extensionOf(entry.name);
      const filename = entry.name;

      let relativePath;
      if (projectRelPrefix) {
        relativePath = `${projectRelPrefix}/${filename}`;
      } else {
        relativePath = filename;
      }

      // Skip symlinks — only index real files
      let fileStats;
      try {
        fileStats = fs.lstatSync(fullPath);
      } catch (err) {
        const cat = categorizeFsError(err);
        if (cat === 'enoent') {
          // Symlink target disappeared — skip
          observed?.incomplete.push(relativePath);
          continue;
        }
        // Permission or I/O error — abort
        throw new Error(`Cannot stat file "${fullPath}": ${err.code || err.message}`);
      }
      if (fileStats.isSymbolicLink()) {
        continue;
      }

      if (isSkippedFile(entry.name)) continue;

      let sizeBytes = 0;
      let modifiedAt = null;
      try {
        const stats = fs.statSync(fullPath);
        sizeBytes = stats.size;
        modifiedAt = stats.mtime.toISOString();
      } catch (err) {
        const cat = categorizeFsError(err);
        if (cat === 'enoent') {
          // File disappeared between readdir and stat — skip this file
          observed?.incomplete.push(relativePath);
          continue;
        }
        // Permission or I/O error — abort (do not mark file as missing incorrectly)
        throw new Error(`Cannot read file "${fullPath}": ${err.code || err.message}`);
      }

      entries.push({
        relativePath,
        filename,
        extension: ext,
        mimeType: mimeFromExtension(ext),
        sizeBytes,
        modifiedAt,
        sourceAnimated: inspectSourceAnimation(fullPath, ext),
      });
    }
  }

  return entries;
}

/**
 * Create an asset scanner service.
 *
 * Responsibilities:
 * - Accept a project and resolve its directory safely.
 * - Recursively scan files (ignoring CreatorCrate metadata files).
 * - Classify each file against the project's asset categories.
 * - Reconcile the discovered snapshot with existing database records in one
 *   atomic repository transaction.
 * - Return a scan summary with counts.
 *
 * @param {import('better-sqlite3').Database} db
 * @param {string} projectsRoot
 * @param {object} deps
 * @param {import('../services/project-service.js').ProjectService} deps.projectService
 * @param {import('../services/asset-category-service.js')} deps.assetCategoryService
 * @param {ReturnType<import('./project-operation-coordinator.js').createProjectOperationCoordinator>} deps.projectOperationCoordinator
 *   Shared per-project lock (Phase: asset actions chunk 3) — also injected
 *   into the asset action service so a scan and a rename/move can never
 *   interleave for the same project.
 * @param {object} deps.previewCategorySettingsService
 * @param {object} deps.projectPrimaryImageRepository
 * @param {object} deps.projectDirectoryOwnershipRepository - PM-1B: a scan
 *   rewrites asset authority from what it finds, so it only traverses a
 *   root proven to be this project's bound, marked directory.
 * @param {object|null} [deps.nativePendingPaths] - persisted native
 *   pending-path protection. Paths an unsettled native operation protects
 *   are left exactly as the catalogue records them: their temporary state
 *   is not reconciled, and they are never chosen as an automatic primary.
 */
export function createAssetScanner(
  db,
  projectsRoot,
  {
    projectService,
    assetCategoryService,
    projectOperationCoordinator,
    previewCategorySettingsService,
    projectPrimaryImageRepository,
    projectDirectoryOwnershipRepository,
    manualScanAcceptance = null,
    applicationLogger = null,
    nativePendingPaths = null,
  }
) {
  if (!projectOperationCoordinator) {
    throw new Error('createAssetScanner requires a projectOperationCoordinator dependency.');
  }
  if (!previewCategorySettingsService || typeof previewCategorySettingsService.getPreviewCategory !== 'function') {
    throw new Error('createAssetScanner requires a previewCategorySettingsService dependency.');
  }
  if (!projectPrimaryImageRepository
    || typeof projectPrimaryImageRepository.findByProjectId !== 'function'
    || typeof projectPrimaryImageRepository.setPrimaryImage !== 'function') {
    throw new Error('createAssetScanner requires a projectPrimaryImageRepository dependency.');
  }

  if (!projectDirectoryOwnershipRepository) {
    throw new Error('createAssetScanner requires a projectDirectoryOwnershipRepository dependency.');
  }

  const repository = createAssetRepository(db);
  const ownershipVerifier = createProjectDirectoryOwnershipVerifier({
    ownershipRepository: projectDirectoryOwnershipRepository,
    projectsRoot,
  });

  function logScanCompleted(projectId, result, kind) {
    try {
      applicationLogger?.info?.({
        event: 'project.scan.completed',
        kind,
        subsystem: 'projects',
        message: 'Project asset scan completed.',
        projectId,
        context: {
          discoveredCount: result.total,
          addedCount: result.added,
          updatedCount: result.updated,
          missingCount: result.removed,
        },
      });
    } catch {
      // Scan completion logging must never alter the reconciled scan result.
    }
  }

  function isEnabledCategory(category) {
    return category?.enabled === 1 || category?.enabled === true;
  }

  function isEligibleAutomaticPreview(asset, projectId, categoryId) {
    if (!asset
      || asset.project_id !== projectId
      || asset.category_id !== categoryId
      || (asset.is_present !== 1 && asset.is_present !== true)) {
      return false;
    }

    const classification = classifyPreviewable(asset);
    return classification.supported && classification.kind === 'image';
  }

  function applyAutomaticPreviewSelection(projectId, categories, isHeld) {
    const configuredSlug = previewCategorySettingsService.getPreviewCategory();
    if (!configuredSlug || configuredSlug === PREVIEW_CATEGORY_DISABLED_VALUE) return;

    const current = projectPrimaryImageRepository.findByProjectId(projectId);
    // Legacy rows and every non-automatic provenance are authoritative. This
    // also keeps malformed/unknown provenance fail-closed as manual.
    if (current && current.provenance !== PRIMARY_IMAGE_PROVENANCE.AUTOMATIC) return;

    const globalCategory = assetCategoryService.listDefaults().find((category) => (
      category.directory_slug === configuredSlug && isEnabledCategory(category)
    ));
    if (!globalCategory) return;

    const projectCategory = categories.find((category) => (
      category.directory_slug === globalCategory.directory_slug && isEnabledCategory(category)
    ));
    if (!projectCategory) return;

    const candidate = repository
      .findProjectAssetsByCategoryInBrowserOrder(projectId, projectCategory.id)
      .find((asset) => isEligibleAutomaticPreview(asset, projectId, projectCategory.id)
        && !isHeld?.(asset.relative_path));
    if (!candidate || current?.asset_id === candidate.id) return;

    projectPrimaryImageRepository.setPrimaryImage(
      projectId,
      candidate.id,
      PRIMARY_IMAGE_PROVENANCE.AUTOMATIC,
    );
  }

  /**
   * Scan a project's directory and sync the asset index.
   *
   * `afterScan(result, acceptance)` (the manual scan's recovery acceptance only) runs under
   * the same project lock once the scan's reconciliation has committed, and only if it
   * succeeded; whatever it throws propagates without undoing the committed scan.
   * `acceptance` is a fresh one-shot authority for this project, minted by the
   * `manualScanAcceptance` grant only for this callback and dead once it returns. Scans
   * without `afterScan` (automatic, scheduled, processing refresh) mint none.
   *
   * `reconcileNativeOperation` is the native recovery's reconciliation request for
   * one adopted operation (Rust `legacy::reconciliation_request`), or the acceptance
   * scan of an adopted or older-generation native one
   * (`legacy::accept_current_situation`). It is validated
   * against the current native records before anything is traversed; only the
   * items it names are exempt from their own protection, and every other native
   * hold, another item's on the same path included, stays in force. The result's
   * `nativeReconciliation.coverage` says, per requested path, what this scan
   * actually established, and the native worker settles only what it covered. A
   * throw reports nothing covered and leaves every protection in place.
   *
   * @param {number} projectId
   * @param {{ kind?: string, afterScan?: (result: object, acceptance?: object) => any,
   *   reconcileNativeOperation?: object }} [options]
   * @returns {{ added: number, updated: number, removed: number, total: number }}
   * @throws {ProjectNotFoundError} if the project is unknown
   * @throws {Error} if the project directory is missing or unsafe
   */
  function scanProjectAssets(projectId, { kind = 'activity', afterScan, reconcileNativeOperation = null } = {}) {
    if (reconcileNativeOperation !== null && !nativePendingPaths) {
      throw new Error('A native reconciliation scan requires the native pending-path protection.');
    }
    return projectOperationCoordinator.run(projectId, () => {
      // Native admission and recovery hold the same project lock, so the
      // validated request stays current until reconciliation commits. The
      // project may have been archived since the request was made; the worker
      // settles nothing for an archived project, so its scan must not
      // reconcile the catalogue either.
      let exemption = null;
      if (reconcileNativeOperation !== null) {
        if (isProjectArchived(projectService.findById(projectId))) {
          throw new NativeReconciliationRefusedError('the project is archived');
        }
        exemption = nativePendingPaths.reconciliationExemption(projectId, reconcileNativeOperation);
      }
      const result = scanProjectAssetsLocked(projectId, kind, exemption);
      if (afterScan) {
        if (manualScanAcceptance) {
          manualScanAcceptance.withAcceptance(projectId, (acceptance) => afterScan(result, acceptance));
        } else {
          afterScan(result);
        }
      }
      return result;
    });
  }

  // Runs only while projectOperationCoordinator holds this project's lock —
  // covers project validation, filesystem traversal, and the reconciliation
  // transaction as a single protected region, so a rename/move can never
  // begin between traversal and reconciliation.
  function scanProjectAssetsLocked(projectId, kind, exemption = null) {
    const project = projectService.findById(projectId);
    if (!project) {
      throw new ProjectNotFoundError(projectId);
    }

    if (!project.project_dir) {
      throw new Error('Project has no stored directory path.');
    }

    // One ownership verification per scan. Unbound, missing, unreadable,
    // unsafe, or mismatched roots — including a share that is momentarily
    // unavailable — throw a ProjectOwnershipError here, before traversal, so
    // nothing below can reconcile the project as empty or import another
    // project's files. The previous index stays exactly as it was, and a
    // later scan simply retries.
    const verified = ownershipVerifier.verifyProject(project);
    const absPath = verified.absPath;

    // Walk the directory and collect file metadata
    // Throws on permission/I/O errors to prevent false missing states
    let discovered;
    const observed = exemption ? { directories: [], incomplete: [] } : null;
    try {
      discovered = walkDirectory(absPath, '', observed);
      // Root loss can surface as a tolerated child ENOENT when the root was
      // enumerated before it disappeared. Revalidate the root before accepting
      // the discovered snapshot for reconciliation.
      const postTraversalStats = fs.lstatSync(absPath);
      if (!postTraversalStats.isDirectory() || postTraversalStats.isSymbolicLink()) {
        throw new Error('Project root changed during traversal.');
      }
    } catch (err) {
      // Rethrow with a safe message (no path leakage)
      throw new Error('Project directory cannot be scanned.');
    }

    // Root continuity: the snapshot is accepted only if the root is still the
    // very directory verified above — by operation-local dev/ino (never
    // stored) when the filesystem reports a usable file ID, otherwise (SMB
    // without file IDs) by re-verifying the binding and marker once. A root
    // replaced mid-traversal aborts the scan before reconciliation. Child
    // files changing during the walk is ordinary external editing and keeps
    // its existing semantics.
    const current = projectService.findById(projectId);
    if (!current) {
      throw new ProjectNotFoundError(projectId);
    }
    ownershipVerifier.assertContinuity(current, verified);

    // Load project categories once per scan (including disabled ones) and
    // classify each discovered file against them. Filesystem traversal is
    // already complete at this point — no database transaction is held
    // while walking the directory.
    const categories = assetCategoryService.listProjectCategories(projectId);
    const classified = discovered.map((file) => {
      const { categoryId, nestedPath } = classifyAssetPath(file.relativePath, categories);
      return { ...file, categoryId, nestedPath };
    });

    // Reconcile the complete discovered snapshot in one atomic repository
    // transaction: insert new paths, restore/update existing ones (including
    // a path-derived-field repair when size/mtime are unchanged), and mark
    // undiscovered paths missing. Native pending paths are read under the
    // project lock, which native admission and recovery for the project must
    // also hold, so the set cannot change before reconciliation commits.
    const isHeld = nativePendingPaths
      ? nativePendingPaths.heldBy(projectId, { exempt: exemption })
      : null;
    const result = isHeld
      ? repository.reconcileScannedAssets(projectId, classified, isHeld)
      : repository.reconcileScannedAssets(projectId, classified);
    applyAutomaticPreviewSelection(projectId, categories, isHeld);
    logScanCompleted(projectId, result, kind);
    if (exemption) {
      result.nativeReconciliation = {
        operationId: exemption.operationId,
        acceptance: exemption.acceptance,
        project: projectCoverage(projectId, classified, observed, isHeld),
        coverage: reconciliationCoverage(projectId, absPath, exemption.paths, classified, observed, isHeld),
      };
    }
    return result;
  }

  /**
   * Whether this scan reconciled the whole project, which "Accept current
   * files" needs and which a successful scan alone does not establish:
   * `complete` only when no entry vanished mid-walk and no discovered file or
   * catalogue row was left unreconciled under another native hold; otherwise
   * `incomplete`.
   */
  function projectCoverage(projectId, classified, observed, isHeld) {
    const skipped = observed.incomplete.length > 0
      || classified.some((file) => isHeld(file.relativePath))
      || repository.findByProjectId(projectId).some((row) => isHeld(row.relative_path));
    return skipped ? 'incomplete' : 'complete';
  }

  /**
   * What this scan actually established for each requested path, read back
   * from the committed catalogue rather than inferred from the scan having
   * succeeded:
   * - `held`: another native hold kept it from being reconciled;
   * - `reconciled`: observed and present in the catalogue;
   * - `missing`: no file the walk indexes is there, and the catalogue holds
   *   no present row for it (missing-file handling reconciled any row). It
   *   is a catalogue fact only: a symlink the walk never indexes is missing
   *   too, and nothing about physical absence is established;
   * - `excluded`: the scanner's own policy keeps it out of the catalogue
   *   (traversal rules such as generic ZIP/7z archives, or a new
   *   artifact-owned output the reconciliation declines);
   * - `indeterminate`: anything else, such as a directory at the path (one
   *   the traversal policy skips included), a policy-excluded path that
   *   cannot be inspected, or the path at, beneath or above an entry that
   *   vanished mid-walk.
   */
  function reconciliationCoverage(projectId, root, paths, classified, observed, isHeld) {
    const discovered = new Map(classified.map((file) => [pathKey(file.relativePath), file.relativePath]));
    const directories = new Set(observed.directories.map(pathKey));
    const incomplete = observed.incomplete.map(pathKey);
    const overlaps = (a, b) => a === b || a.startsWith(`${b}/`) || b.startsWith(`${a}/`);
    const coverageOf = (requested) => {
      if (isHeld(requested)) return 'held';
      const normalized = normalizeRelativePath(requested).replace(/^\/+|\/+$/g, '');
      const key = pathKey(normalized);
      const found = discovered.get(key);
      if (found !== undefined) {
        const row = repository.findByProjectIdAndPath(projectId, found);
        if (!row) return 'excluded';
        return row.is_present === 1 ? 'reconciled' : 'indeterminate';
      }
      // Before the filename-based exclusion: a directory named like an
      // excluded archive, or anything the walk did not finish observing, is
      // not established as excluded.
      if (directories.has(key) || incomplete.some((skipped) => overlaps(key, skipped))) return 'indeterminate';
      // Below the root the walk skips a dot-named directory unread, yet indexes
      // a regular file of that name, so the name alone excludes nothing: only
      // the inspection keeps such a directory, or a path storage does not
      // answer for, from passing as missing.
      const excluded = isExcludedByTraversal(normalized);
      if (excluded || isSkippedDirectory(path.posix.basename(normalized))) {
        const inspected = excludedCoverage(root, normalized);
        if (excluded || inspected === 'indeterminate') return inspected;
      }
      const row = repository.findByProjectIdAndPath(projectId, normalized);
      return !row || row.is_present === 0 ? 'missing' : 'indeterminate';
    };
    return paths.map((requested) => ({ path: requested, coverage: coverageOf(requested) }));
  }

  // The walk never enters a directory its policy skips, so it observed
  // nothing at such a path. One contained inspection keeps an existing
  // directory, or a path storage does not answer for, from passing as an
  // excluded or missing file; an absent path keeps the excluded disposition.
  function excludedCoverage(root, relativePath) {
    try {
      const stats = fs.lstatSync(resolveContainedAssetPath(root, relativePath, { checkFinalSymlink: false }));
      return stats.isDirectory() ? 'indeterminate' : 'excluded';
    } catch (err) {
      return categorizeFsError(err) === 'enoent' ? 'excluded' : 'indeterminate';
    }
  }

  /**
   * List assets for a project with optional filtering.
   * @param {number} projectId
   * @param {object} [options]
   * @param {string} [options.extension]
   * @param {string} [options.search]
   * @param {string} [options.sortBy]
   * @param {string} [options.order]
   * @returns {Array}
   */
  function listProjectAssets(projectId, options = {}) {
    return repository.findByProjectId(projectId, options);
  }

  /**
   * Get asset counts for a project (present, missing, total).
   * @param {number} projectId
   * @returns {{ present: number, missing: number, total: number }}
   */
  function getAssetCounts(projectId) {
    const all = repository.findByProjectId(projectId);
    const present = all.filter((a) => a.is_present === 1).length;
    const missing = all.filter((a) => a.is_present === 0).length;
    return { present, missing, total: all.length };
  }

  /**
   * Get distinct extensions for a project's assets.
   * @param {number} projectId
   * @returns {string[]}
   */
  function getExtensionList(projectId) {
    return repository.getExtensions(projectId);
  }

  /**
   * Get total asset count across all projects.
   * @returns {number}
   */
  function getTotalAssetCount() {
    return repository.getTotalCount();
  }

  return {
    repository,
    scanProjectAssets,
    classifyType,
    listProjectAssets,
    getAssetCounts,
    getExtensionList,
    getTotalAssetCount,
  };
}
