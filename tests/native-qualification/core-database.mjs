// The application database of a qualification probe, created by the worker's
// own initializer: every migration, one creation generation and the native
// schema. Probes run outside the test suite, inside images or containers that
// name their worker explicitly.
import { spawnSync } from 'node:child_process';

/**
 * Runs `worker`'s initializer on `database`, which no connection may have
 * open, and returns the database's creation generation. With `existing`, the
 * file must be there and is completed; otherwise it is created.
 */
export function initializeApplicationDatabase(worker, database, { migrations = '/app/migrations', existing = false } = {}) {
  const { status, stdout, stderr, error } = spawnSync(
    worker,
    ['--initialize-database', database, migrations, existing ? 'existing' : 'create', 'install-candidate'],
    { encoding: 'utf8', timeout: 60_000 },
  );
  let report = null;
  try { report = JSON.parse(stdout); } catch { /* reported below */ }
  if (error || status !== 0 || report?.initialized !== true) {
    throw new Error(`the worker did not initialize ${database}: ${error?.message ?? report?.detail ?? (stdout || stderr)}`);
  }
  return report.generation;
}
