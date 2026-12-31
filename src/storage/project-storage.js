import fs from 'node:fs';
import path from 'node:path';
import { StorageError } from './path-manager.js';

// ─── Safe path resolution ────────────────────────────────────────────────

/**
 * Resolve a relative project path under PROJECTS_ROOT with safety checks:
 *
 * - Rejects absolute `relPath` inputs.
 * - Enforces the flat project-root contract: `relPath` must be a single
 *   path segment (the project directory name, e.g. "000001-my-project"),
 *   so the resolved project directory is always a direct child of
 *   PROJECTS_ROOT. Old status-nested values such as "active/000001-my-project"
 *   are no longer valid.
 * - Refuses traversal outside PROJECTS_ROOT.
 * - Uses `lstat` on every existing path component and refuses any component
 *   that is a symbolic link (prevents symlink-escape attacks).
 * - Refuses the target path itself if it is a symbolic link.
 *
 * @param {string} projectsRoot - Absolute path to PROJECTS_ROOT (must exist)
 * @param {string} relPath - Relative project directory path under PROJECTS_ROOT
 * @returns {string} Resolved, verified absolute path
 * @throws {StorageError} if any safety check fails
 */
export function resolveProjectDir(projectsRoot, relPath) {
  if (!relPath) {
    throw new StorageError('Project directory path must be a non-empty relative path.');
  }
  if (path.isAbsolute(relPath)) {
    throw new StorageError('Project directory path must be relative to PROJECTS_ROOT.');
  }

  const normalizedRoot = path.resolve(projectsRoot);
  const resolved = path.resolve(normalizedRoot, relPath);

  if (resolved === normalizedRoot) {
    throw new StorageError('Project directory path must be a subdirectory of PROJECTS_ROOT.');
  }
  if (path.dirname(resolved) !== normalizedRoot) {
    throw new StorageError(
      'Project directory path must be a direct child of PROJECTS_ROOT.'
    );
  }
  if (!isContained(normalizedRoot, resolved)) {
    throw new StorageError('Project directory path escapes PROJECTS_ROOT.');
  }

  checkSymlinks(normalizedRoot, resolved);

  return resolved;
}

/**
 * Asynchronous counterpart to {@link resolveProjectDir}. It applies the same
 * lexical containment and symlink rules without blocking the event loop on
 * filesystem inspection.
 *
 * @param {string} projectsRoot
 * @param {string} relPath
 * @returns {Promise<string>}
 * @throws {StorageError} if any safety check fails
 */
export async function resolveProjectDirAsync(projectsRoot, relPath) {
  if (!relPath) {
    throw new StorageError('Project directory path must be a non-empty relative path.');
  }
  if (path.isAbsolute(relPath)) {
    throw new StorageError('Project directory path must be relative to PROJECTS_ROOT.');
  }

  const normalizedRoot = path.resolve(projectsRoot);
  const resolved = path.resolve(normalizedRoot, relPath);

  if (resolved === normalizedRoot) {
    throw new StorageError('Project directory path must be a subdirectory of PROJECTS_ROOT.');
  }
  if (path.dirname(resolved) !== normalizedRoot) {
    throw new StorageError(
      'Project directory path must be a direct child of PROJECTS_ROOT.'
    );
  }
  if (!isContained(normalizedRoot, resolved)) {
    throw new StorageError('Project directory path escapes PROJECTS_ROOT.');
  }

  await checkSymlinksAsync(normalizedRoot, resolved);

  return resolved;
}

/**
 * @param {string} root - Normalized absolute root path (with trailing separator semantics)
 * @param {string} target - Normalized absolute target path
 * @returns {boolean}
 */
function isContained(root, target) {
  const relative = path.relative(root, target);
  return relative !== '' && !relative.startsWith('..') && !path.isAbsolute(relative);
}

/**
 * Walk each existing path component from root to target; refuse any symlink.
 * Stops at the first non-existent component (ENOENT) — only existing segments
 * can be symlink-escape vectors.
 *
 * @param {string} root - Normalized absolute root path
 * @param {string} target - Normalized absolute target path
 * @throws {StorageError} if any existing component is a symbolic link
 */
function checkSymlinks(root, target) {
  const relative = path.relative(root, target);
  if (relative === '') return;

  const parts = relative.split(path.sep);
  let current = root;

  for (const part of parts) {
    current = path.join(current, part);
    try {
      const stats = fs.lstatSync(current);
      if (stats.isSymbolicLink()) {
        throw new StorageError(
          `Project directory path contains a symbolic link at "${path.basename(current)}".`,
          { code: 'PROJECT_PATH_SYMLINK' },
        );
      }
    } catch (err) {
      if (err instanceof StorageError) throw err;
      if (err.code === 'ENOENT') return; // Non-existent segment → further can't be vectors
      // Could not look: an access/I/O failure proves nothing about the path.
      throw new StorageError(
        `Cannot access path component "${path.basename(current)}".`,
        { code: 'PROJECT_PATH_UNAVAILABLE', cause: err },
      );
    }
  }
}

async function checkSymlinksAsync(root, target) {
  const relative = path.relative(root, target);
  if (relative === '') return;

  const parts = relative.split(path.sep);
  let current = root;

  for (const part of parts) {
    current = path.join(current, part);
    try {
      const stats = await fs.promises.lstat(current);
      if (stats.isSymbolicLink()) {
        throw new StorageError(
          `Project directory path contains a symbolic link at "${path.basename(current)}".`,
          { code: 'PROJECT_PATH_SYMLINK' },
        );
      }
    } catch (err) {
      if (err instanceof StorageError) throw err;
      if (err.code === 'ENOENT') return;
      // Could not look: an access/I/O failure proves nothing about the path.
      throw new StorageError(
        `Cannot access path component "${path.basename(current)}".`,
        { code: 'PROJECT_PATH_UNAVAILABLE', cause: err },
      );
    }
  }
}

// ─── Ownership verification ──────────────────────────────────────────────

/**
 * Verify that a directory name matches the expected project ID.
 *
 * The directory name must start with `<zero-padded-id>-`, where the ID is
 * zero-padded to at least 6 digits, as CreatorCrate Core names it
 * (`directory_name` in native/creatorcrate-native/src/persistence/projects.rs).
 *
 * @param {string} projectDir - Resolved absolute path to project directory
 * @param {number} expectedId - Expected project ID
 * @returns {boolean}
 */
export function verifyProjectDirOwnership(projectDir, expectedId) {
  const dirName = path.basename(projectDir);
  const expectedPrefix = String(expectedId).padStart(6, '0');
  return dirName.startsWith(expectedPrefix + '-');
}
