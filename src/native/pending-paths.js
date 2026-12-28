/**
 * Read-only enforcement of the native pending-path protection
 * (native/creatorcrate-native/src/persistence/records.rs, `read_pending`).
 *
 * Rust owns native effect state: it alone decides which items stay pending,
 * and it records them before its first public mutation. This module only
 * reads that persisted protection, through the application's own connection,
 * and lets an existing caller refuse or withhold work whose path footprint
 * intersects it. It never writes native records, never interprets physical
 * outcomes, and keeps no state between calls, so nothing here needs
 * invalidating: every check reads the current records.
 *
 * Scope. A native record names a project and a root label, and its item
 * paths are relative to that root. These callers address project assets by
 * their `relative_path` beneath the project directory, so the composition
 * names the root label its native compositions grant for the project
 * directory. Records of every database generation apply, as they do to
 * `Store::pending`.
 *
 * Matching. Paths are compared on whole path segments: a pending path
 * protects itself, everything beneath it and each directory above it. The
 * empty path is the whole root. Names compare as native admission compares
 * them by default (`Names::Folded` in durable/admission.rs, RC02-D4a), on
 * every host: a Linux process may serve storage that ignores case, where a
 * name differing only in case is the protected entry itself.
 *
 * A check is only as good as what orders it with native work. Recording a
 * pending path needs the database's write lock, so a check inside the
 * IMMEDIATE transaction that persists the caller's own catalogue write cannot
 * straddle it. The project coordination alone does not order the two: native
 * category jobs run without it. A physical step cannot join a transaction, so
 * its caller checks immediately before it, and native effects re-examine the
 * storage when they act.
 */
import { normalizeRelativePath } from '../services/asset-processing-contracts.js';

export class NativePathPendingError extends Error {
  constructor(conflicts) {
    super('A native operation has not settled the affected files yet. Try again once it has.');
    this.name = 'NativePathPendingError';
    this.code = 'NATIVE_PATH_PENDING';
    this.conflicts = conflicts;
  }
}

function footprintKey(value) {
  if (typeof value !== 'string') throw new TypeError('A pending-path footprint entry must be a string.');
  const normalized = normalizeRelativePath(value).replace(/^\/+|\/+$/g, '');
  // Per character, so that a sigma folds alike wherever it stands in a name.
  return Array.from(normalized, (character) => character.toLowerCase()).join('').replaceAll('ς', 'σ');
}

function intersectsKey(a, b) {
  if (a === '' || b === '' || a === b) return true;
  return a.startsWith(`${b}/`) || b.startsWith(`${a}/`);
}

/** Whether two root-relative paths overlap on whole path segments. */
export function pathsIntersect(a, b) {
  return intersectsKey(footprintKey(a), footprintKey(b));
}

/**
 * @param {import('better-sqlite3').Database} db - the application connection
 * @param {{ rootLabel: string }} options - the root label native compositions
 *   grant for a project's directory
 */
export function createNativePendingPaths(db, { rootLabel } = {}) {
  if (!db) throw new Error('createNativePendingPaths requires a database.');
  if (typeof rootLabel !== 'string' || rootLabel.length === 0) {
    throw new Error('createNativePendingPaths requires the project root label.');
  }
  // The same projection as `read_pending`: pending items of unsettled
  // operations in one recorded scope, of any generation.
  const pendingStmt = db.prepare(`
    SELECT item.operation_id, item.ordinal, item.path, item.source_path
    FROM native_operation_items AS item
    JOIN native_operations AS operation ON operation.operation_id = item.operation_id
    WHERE item.pending = 1 AND operation.phase <> 'settled'
      AND operation.project_id IS ? AND operation.root_label = ?
    ORDER BY operation.created_at, item.operation_id, item.ordinal
  `);

  const adoptedStmt = db.prepare(`
    SELECT 1 FROM native_operations
    WHERE origin = 'legacy' AND phase <> 'settled' AND project_id IS ? AND root_label = ? LIMIT 1
  `).pluck();
  const generationStmt = db.prepare("SELECT value FROM app_meta WHERE key = 'creation_operation_generation'");

  function read(projectId) {
    return pendingStmt.all(projectId, rootLabel).map((row) => ({
      operationId: row.operation_id,
      ordinal: row.ordinal,
      path: row.path,
      sourcePath: row.source_path,
    }));
  }

  // Each pending item protects its destination and, for a copy or movement,
  // its source.
  function protectedKeys(projectId) {
    const keys = [];
    for (const item of read(projectId)) {
      keys.push({ key: footprintKey(item.path), item });
      if (item.sourcePath != null) keys.push({ key: footprintKey(item.sourcePath), item });
    }
    return keys;
  }

  /**
   * The footprint entries that intersect a pending path of the project,
   * each with the operation item protecting it.
   * @param {number} projectId
   * @param {Iterable<string>} paths
   */
  function conflicts(projectId, paths) {
    const keys = protectedKeys(projectId);
    if (keys.length === 0) return [];
    const found = [];
    for (const value of paths) {
      const key = footprintKey(value);
      const hit = keys.find((entry) => intersectsKey(key, entry.key));
      if (hit) found.push({ path: value, operationId: hit.item.operationId, ordinal: hit.item.ordinal });
    }
    return found;
  }

  // A native operation records its pending intent in one IMMEDIATE
  // transaction before its first mutation, so a check and a write inside one
  // IMMEDIATE transaction here cannot straddle it.
  const writeIfClearTx = db.transaction((projectId, paths, write) => (
    conflicts(projectId, paths).length > 0 ? { written: false } : { written: true, value: write() }
  ));
  const atomicallyTx = db.transaction((write) => write());

  return {
    read,
    conflicts,

    /** The database generation the records are read in, as Restore rotates it. */
    generation() {
      return generationStmt.pluck().get();
    },

    /** Whether an adopted legacy operation of the project has not settled, whatever paths it names. */
    hasUnsettledAdopted(projectId) {
      return adoptedStmt.get(projectId, rootLabel) !== undefined;
    },

    /** Throws NativePathPendingError if any footprint entry is protected. */
    assertClear(projectId, paths) {
      const found = conflicts(projectId, paths);
      if (found.length > 0) throw new NativePathPendingError(found);
    },

    /**
     * Runs the synchronous SQLite `write` only if no footprint entry is
     * protected, atomically with that check, for a caller outside the
     * project lock that persists something it observed. Never hold it across
     * filesystem, codec or IPC work.
     * @returns {{ written: boolean, value?: any }}
     */
    writeIfClear(projectId, paths, write) {
      return writeIfClearTx.immediate(projectId, paths, write);
    },

    /**
     * Runs the synchronous SQLite `write` in one IMMEDIATE transaction, for a
     * caller that decides path by path: the protection it reads inside, with
     * `heldBy`, stays current until its write commits. Never hold it across
     * filesystem, codec or IPC work.
     */
    atomically(write) {
      return atomicallyTx.immediate(write);
    },

    /**
     * A predicate over one read of the project's pending paths, for a caller
     * that classifies many paths. It answers for the moment of that read.
     * @param {number} projectId
     * @returns {(relativePath: string) => boolean}
     */
    heldBy(projectId) {
      const keys = protectedKeys(projectId).map((entry) => entry.key);
      if (keys.length === 0) return () => false;
      return (relativePath) => {
        const key = footprintKey(relativePath);
        return keys.some((held) => intersectsKey(key, held));
      };
    },
  };
}
