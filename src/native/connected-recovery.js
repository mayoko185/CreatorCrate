/**
 * The permanent native recovery composition of one application graph, over the
 * host's own session (`creatorcrate-native-worker --serve`).
 *
 * The connection belongs to the process and outlives every graph; everything
 * built here belongs to one graph and its database. A Restore or an
 * authentication change builds a new graph, and with it a new reader, client
 * and handoff, bound to the generation of the database that graph was given.
 * Building them sends the worker nothing, so a candidate graph that is never
 * published has asked nothing of recovery.
 *
 * It offers recovery only. Native processing stays with a composition that
 * supplies `createProcessing` (src/app.js), which no deployment does. The
 * categories of a project, their directories included, need neither
 * (category-catalogue-client.js, category-directory-client.js).
 */
import { createProjectDirectoryOwnershipVerifier } from '../services/project-directory-ownership.js';
import { createNativePendingPaths } from './pending-paths.js';
import { createNativeRecovery } from './recovery.js';

// The root label the host's composition records project directories under
// (`Composition::open_production`).
const PROJECT_ROOT_LABEL = 'projects';

/**
 * @param {object} deps
 * @param {object} deps.connection - the hosted worker connection
 * @param {import('better-sqlite3').Database} deps.db - the graph's database
 */
export function createConnectedRecovery({ connection, db }) {
  const pendingPaths = createNativePendingPaths(db, { rootLabel: PROJECT_ROOT_LABEL });
  return Object.freeze({
    connection,
    pendingPaths,
    // The host's composition takes over what this graph's outgoing
    // processing writers leave (`LegacyAdoption::Active`).
    adoptsLegacyRecords: true,
    createRecovery({ projects, projectsRoot, projectDirectoryOwnershipRepository, scanClient }) {
      return createNativeRecovery({
        worker: connection,
        generation: pendingPaths.generation(),
        projects,
        ownershipVerifier: createProjectDirectoryOwnershipVerifier({
          ownershipRepository: projectDirectoryOwnershipRepository, projectsRoot,
        }),
        scanClient,
        pendingPaths,
      });
    },
  });
}
