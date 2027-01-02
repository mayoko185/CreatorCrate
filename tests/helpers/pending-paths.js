/**
 * What CreatorCrate Core protects for the native work it has not settled, as its
 * own projection tells it (native/creatorcrate-native/src/persistence/records.rs,
 * `read_pending`): for tests that stand in for Core or compare with it.
 */
const ROOT_LABEL = 'projects';

// Per character, so that a sigma folds alike wherever it stands in a name.
const keyOf = (path) => Array.from(path.replaceAll('\\', '/').replace(/^\/+|\/+$/g, ''), (character) => character.toLowerCase())
  .join('').replaceAll('ς', 'σ');

/** Whether two paths are one, or one is beneath the other, on whole segments. */
export function pathsIntersect(one, other) {
  const [a, b] = [keyOf(one), keyOf(other)];
  return a === '' || b === '' || a === b || a.startsWith(`${b}/`) || b.startsWith(`${a}/`);
}

/** Those of `paths` that a pending item of an unsettled operation of the project protects. */
export function pendingConflicts(db, projectId, paths, rootLabel = ROOT_LABEL) {
  const pending = db.prepare(`SELECT item.path, item.source_path FROM native_operation_items AS item
    JOIN native_operations AS operation ON operation.operation_id = item.operation_id
    WHERE item.pending = 1 AND operation.phase <> 'settled' AND operation.project_id IS ? AND operation.root_label = ?`)
    .all(projectId, rootLabel).flatMap((item) => [item.path, item.source_path]).filter((path) => path != null);
  return paths.filter((path) => pending.some((held) => pathsIntersect(path, held)));
}
