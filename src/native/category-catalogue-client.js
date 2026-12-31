/**
 * The changes of a project's categories that concern the application database
 * alone: a category's name, its disablement, the order of all or the move of
 * one, which category the project's assets open with, and the keyed creation of
 * a disabled category. A thin client of CreatorCrate Core, which alone decides
 * and writes them (native/creatorcrate-native/src/category/management.rs);
 * there is no other implementation to fall back to. What concerns a category's
 * directory is not asked for here.
 *
 * Each is one retained operation (retained-operation.js) under the calling
 * request's own authority and CSRF evidence, asked for once. It touches no
 * file, so it takes no project coordination: it neither waits for nor holds up
 * a scan, a processing job or any other work of the project.
 */
import { createRetainedOperation } from './retained-operation.js';

/** The job kind (crate::category::management::KIND), and the label of a project's (`grant`). */
export const CATEGORY_CATALOGUE_JOB_KIND = 'category_catalogue';
export const categoryCatalogueGrant = (projectId) => `category-catalogue:${projectId}`;

/**
 * @param {object} deps
 * @param {object} [deps.connection] - the hosted worker connection
 * @param {() => object} [deps.channel] - its job channel (for tests)
 */
export function createCategoryCatalogueClient({ connection = null, channel = null, pollMs } = {}) {
  const ask = createRetainedOperation({ connection, channel, kind: CATEGORY_CATALOGUE_JOB_KIND, grant: categoryCatalogueGrant, pollMs });
  const decide = (projectId, operation, members, options) => {
    if (!Number.isSafeInteger(projectId) || projectId <= 0) throw new TypeError('A category change requires the id of its project.');
    return ask({ project: projectId, operation, ...members }, (told) => told.operation === operation && told.project_id === projectId, options);
  };
  return Object.freeze({
    /**
     * Asks for one change, `operation` with its `members` as Core names them;
     * resolves with what it decided: `{ outcome, refusal, changed, ... }`.
     *
     * @throws {import('./catalogue-changes.js').CatalogueChangeError} Core was not asked, or what it did is unknown
     */
    decide: (projectId, operation, members) => decide(projectId, operation, members),

    /**
     * Asks for the creation of a disabled category under the verified claims
     * of its ticket. The request's own authority is resolved for exactly that
     * creation (`ticket` and `intent`), and for nothing else.
     */
    createDisabled: (projectId, { claims, fingerprint, intent }, { ticket }) => decide(projectId, 'create_disabled', {
      claims: {
        operation_id: claims.operationId,
        generation: claims.generation,
        owner_key: claims.ownerKey,
        operation_type: claims.operationType,
        target_scope: claims.targetScope,
        admission_deadline: claims.admissionDeadline,
        capability: claims.capability,
      },
      fingerprint: { version: fingerprint.version, digest: fingerprint.digest },
      intent: { display_name: intent.displayName, directory_slug: intent.directorySlug },
    }, {
      creation: {
        ticket,
        operationType: claims.operationType,
        targetScope: claims.targetScope,
        displayName: intent.displayName,
        directorySlug: intent.directorySlug,
      },
    }),
  });
}
