/**
 * Project scans of a test's database, each carried out by CreatorCrate Core
 * itself (catalogue-changes-core.js), for tests of services that no
 * application graph composes: what a scan refuses, and what it makes of the
 * files and rows those services left.
 */
import crypto from 'node:crypto';
import { databaseGeneration } from '../../src/db.js';
import { createScheduledScanClient } from '../../src/native/scan-client.js';
import { createStage4ScanFence } from '../../src/native/stage4-scan-fence.js';
import { installationAuthentication } from './native-authentication-double.js';

/** The application's own scans (src/native/scan-client.js) of the projects of `db` in `projectsRoot`. */
export function coreScansOf(db, projectsRoot) {
  const { nativeConnection } = installationAuthentication(crypto.randomUUID()).composition({ database: () => db, projectsRoot });
  return createScheduledScanClient({
    connection: nativeConnection, generation: databaseGeneration(db), fence: createStage4ScanFence(),
  });
}
