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

/** A reconciliation request that is not the native records' current, eligible target. */
export class NativeReconciliationRefusedError extends Error {
  constructor(reason) {
    super(`The native reconciliation request was refused: ${reason}`);
    this.name = 'NativeReconciliationRefusedError';
    this.code = 'NATIVE_RECONCILIATION_REFUSED';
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
  const operationStmt = db.prepare(`
    SELECT generation, project_id, root_label, phase, origin
    FROM native_operations WHERE operation_id = ?
  `);
  const itemStmt = db.prepare(`
    SELECT path, source_path, state, pending
    FROM native_operation_items WHERE operation_id = ? AND ordinal = ?
  `);
  // Exemptions this reader validated; nothing else can lift a protection.
  const issued = new WeakSet();

  function read(projectId) {
    return pendingStmt.all(projectId, rootLabel).map((row) => ({
      operationId: row.operation_id,
      ordinal: row.ordinal,
      path: row.path,
      sourcePath: row.source_path,
    }));
  }

  // Each pending item protects its destination and, for a copy or movement,
  // its source. An exemption lifts only the protection of the items it
  // names, never another item's on the same path.
  function protectedKeys(projectId, exempt = null) {
    const keys = [];
    for (const item of read(projectId)) {
      if (exempt?.items.has(`${item.operationId}/${item.ordinal}`)) continue;
      keys.push({ key: footprintKey(item.path), item });
      if (item.sourcePath != null) keys.push({ key: footprintKey(item.sourcePath), item });
    }
    return keys;
  }

  /**
   * Validates a native reconciliation request (Rust
   * `legacy::reconciliation_request` or `legacy::accept_current_situation`)
   * against the current records: an unsettled adopted legacy operation that
   * needs attention, in this project and root, whose requested items are
   * still pending in exactly the state and footprint requested. Which items
   * are eligible is the native recovery's decision; this only refuses a
   * request that is not current, so a stale or mistaken target lifts nothing.
   *
   * The request names the generation its record holds, never a restamped one.
   * A record of an older database generation is reconciled only for an
   * explicit acceptance ("Accept current files", or "Accept current
   * situation" with its `accepted` obligations), as native settlement decides
   * it; whether the database is still the one the native session writes is
   * that session's own requirement.
   *
   * A native operation is reconciled only when it belongs to an older
   * generation and its "Accept current situation" names every path of every
   * requested footprint as an accepted `unreconciled` obligation of its item,
   * and nothing else: its records alone never make a
   * path a scan obligation. It keeps whatever unsettled phase its generation
   * left it in.
   * @returns {{ operationId: string, acceptance: boolean, paths: string[] }}
   */
  function reconciliationExemption(projectId, request) {
    const refuse = (reason) => { throw new NativeReconciliationRefusedError(reason); };
    if (!request || typeof request.operationId !== 'string' || !Array.isArray(request.items)
      || typeof request.acceptance !== 'boolean'
      || !(request.accepted === undefined || Array.isArray(request.accepted))) {
      refuse('the request is malformed');
    }
    if (request.projectId !== projectId || request.rootLabel !== rootLabel) {
      refuse('it names another project root');
    }
    const generation = generationStmt.pluck().get();
    const operation = operationStmt.get(request.operationId);
    const native = operation?.origin === 'native';
    if (!operation || (!native && operation.origin !== 'legacy')) refuse('it names no recorded operation');
    if (request.generation !== operation.generation) {
      refuse('it names another generation than its record');
    }
    const accepted = request.accepted ?? [];
    const explicit = request.acceptance || accepted.length > 0;
    if (operation.generation !== generation && !explicit) {
      refuse('a record of another database generation is reconciled only by an explicit acceptance');
    }
    if (native && (operation.generation === generation || request.acceptance || accepted.length === 0)) {
      refuse('a native operation is reconciled only by accepting the situation of an older generation');
    }
    if (operation.project_id !== projectId || operation.root_label !== rootLabel) {
      refuse('the operation belongs to another project root');
    }
    if (native ? operation.phase === 'settled' : operation.phase !== 'attention') {
      refuse('the operation is not awaiting reconciliation');
    }
    if (!request.acceptance && request.items.length === 0) refuse('it names nothing to reconcile');

    const items = new Set();
    const paths = [];
    for (const requested of request.items) {
      const key = `${request.operationId}/${requested?.ordinal}`;
      if (!Number.isSafeInteger(requested?.ordinal) || items.has(key)) refuse('an item is malformed or repeated');
      const row = itemStmt.get(request.operationId, requested.ordinal);
      const footprint = row ? [row.path, ...(row.source_path == null ? [] : [row.source_path])] : null;
      const same = row && row.pending === 1 && row.state === requested.state
        && Array.isArray(requested.paths) && requested.paths.length === footprint.length
        && requested.paths.every((value, index) => value === footprint[index]);
      if (!same) refuse(`item ${requested.ordinal} is not pending as requested`);
      if (native && !footprint.every((protectedPath) => accepted.some((obligation) => Array.isArray(obligation)
        && obligation.length === 3 && obligation[0] === 'unreconciled'
        && obligation[1] === requested.ordinal && obligation[2] === protectedPath))) {
        refuse(`item ${requested.ordinal} is not an accepted obligation`);
      }
      items.add(key);
      paths.push(...footprint);
    }
    // Each path of each requested footprint is named, so equal counts leave
    // no other obligation.
    if (native && accepted.length !== paths.length) refuse('the accepted obligations are not the requested items');
    const exemption = Object.freeze({
      operationId: request.operationId,
      acceptance: request.acceptance,
      items,
      paths: [...new Set(paths)],
    });
    issued.add(exemption);
    return exemption;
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
     * `heldBy` or `reconciliationExemption`, stays current until its write
     * commits. Never hold it across filesystem, codec or IPC work.
     */
    atomically(write) {
      return atomicallyTx.immediate(write);
    },

    reconciliationExemption,

    /**
     * A predicate over one read of the project's pending paths, for a caller
     * that classifies many paths. It answers for the moment of that read.
     *
     * `exempt`, from {@link reconciliationExemption}, lifts for this read only
     * the protection of the items the scanner was asked to reconcile; every
     * other pending path stays held, including another item's on the same
     * path.
     * @param {number} projectId
     * @param {{ exempt?: object|null }} [options]
     * @returns {(relativePath: string) => boolean}
     */
    heldBy(projectId, { exempt = null } = {}) {
      if (exempt !== null && !issued.has(exempt)) {
        throw new TypeError('A pending-path exemption must come from reconciliationExemption.');
      }
      const keys = protectedKeys(projectId, exempt).map((entry) => entry.key);
      if (keys.length === 0) return () => false;
      return (relativePath) => {
        const key = footprintKey(relativePath);
        return keys.some((held) => intersectsKey(key, held));
      };
    },
  };
}
