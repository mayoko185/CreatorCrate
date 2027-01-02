/**
 * What one application graph asks of CreatorCrate Core over the host's own
 * session (`creatorcrate-native-worker --serve`) that belongs to its database:
 * recovery, and every processing job.
 *
 * The connection belongs to the process and outlives every graph; everything
 * built here belongs to one graph and its database. A Restore or an
 * authentication change builds a new graph, and with it new clients, bound to
 * the generation of the database that graph was given. Building them sends the
 * worker nothing, so a candidate graph that is never published has asked
 * nothing of Core.
 */
import { databaseGeneration } from '../db.js';
import { createProjectDirectoryOwnershipVerifier } from '../services/project-directory-ownership.js';
import { createNativeProcessingClient } from './processing-client.js';
import { createNativeRecovery } from './recovery.js';

/**
 * @param {object} deps
 * @param {object} deps.connection - the hosted worker connection
 * @param {import('better-sqlite3').Database} deps.db - the graph's database
 */
export function createConnectedRecovery({ connection, db }) {
  const verifier = ({ projectsRoot, projectDirectoryOwnershipRepository }) => createProjectDirectoryOwnershipVerifier({
    ownershipRepository: projectDirectoryOwnershipRepository, projectsRoot,
  });
  return Object.freeze({
    connection,
    createRecovery({ scanClient, projects, ...ownership }) {
      return createNativeRecovery({
        worker: connection,
        generation: databaseGeneration(db),
        currentGeneration: () => databaseGeneration(db),
        projects,
        ownershipVerifier: verifier(ownership),
        scanClient,
      });
    },
    createProcessing({ applicationLogger, jobs, projects, ...ownership }) {
      return createNativeProcessingClient({
        worker: connection, projects, ownershipVerifier: verifier(ownership), applicationLogger, jobs,
      });
    },
  });
}
