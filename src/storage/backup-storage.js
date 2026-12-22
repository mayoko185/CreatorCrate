// Managed Backups are created and named only by the native worker
// (native/creatorcrate-native/src/backup.rs), never by a caller:
//
//   creatorcrate-2026-07-29T192447Z.sqlite
//   creatorcrate-2026-07-29T192447Z-1.sqlite
//
// The worker re-checks every name it is given; Settings uses this shape to
// answer a foreign name or cursor without asking it.
const BACKUP_FILENAME_RE = /^creatorcrate-\d{4}-\d{2}-\d{2}T\d{6}Z(-\d+)?\.sqlite$/;

/**
 * True if `name` matches the application-generated backup filename shape.
 * Staging, rollback and unrelated files do not.
 *
 * @param {string} name
 * @returns {boolean}
 */
export function isManagedBackupFilename(name) {
  return BACKUP_FILENAME_RE.test(name);
}
