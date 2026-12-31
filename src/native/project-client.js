/**
 * The creation, change and deletion of a project, in the application's terms.
 * CreatorCrate Core alone decides them, makes, renames and removes the
 * project's directory and writes the database
 * (native/creatorcrate-native/src/projects.rs); nothing here touches a file or
 * the database, and there is no other implementation to fall back to.
 *
 * Each is one retained operation (retained-operation.js), of which a failure
 * tells what Core established and nothing more. Nothing here asks for anything
 * again, but for a change whose directory has to be renamed, which Core refused
 * without having done anything (`update`).
 */
import {
  ProjectConflictError, ProjectDeletionError, ProjectNotFoundError, ProjectValidationError,
} from '../services/project-service.js';
import { PROJECT_OWNERSHIP_ERROR_CODES, ProjectOwnershipError } from '../services/project-directory-ownership.js';
import { CatalogueChangeError, wellFormed } from './catalogue-changes.js';
import { createRetainedOperation } from './retained-operation.js';

/** The job kind, and the key of its result (crate::projects::KIND). */
export const PROJECT_JOB_KIND = 'project_lifecycle';
export const PROJECT_JOB_GRANT = 'project-lifecycle';

const TAGS_INVALID = 'Tag selections must contain safe positive integer IDs.';
const text = (value) => (typeof value === 'string' ? wellFormed(value) : '');

// A submitted choice: a form that has none sends nothing or an empty text.
// What is no text at all is none of the choices there are.
const chosen = (value) => {
  if (value === undefined || value === null || value === '') return undefined;
  return typeof value === 'string' ? wellFormed(value) : '\u0000';
};

function idsOf(tagIds) {
  if (!Array.isArray(tagIds) || tagIds.some((id) => typeof id !== 'number' || !Number.isSafeInteger(id) || id <= 0)) {
    throw new ProjectValidationError({ tagIds: TAGS_INVALID });
  }
  return [...new Set(tagIds)];
}

const fieldsOf = (input, tags) => ({
  title: text(input.title),
  description: text(input.description),
  notes: text(input.notes),
  status: chosen(input.status),
  project_type: chosen(input.projectType),
  link: chosen(input.patreonUrl || undefined),
  tags,
});

/**
 * @param {object} deps
 * @param {object} [deps.connection] - the hosted worker connection
 * @param {() => object} [deps.channel] - its job channel (for tests)
 * @param {ReturnType<import('../services/project-operation-coordinator.js').createProjectOperationCoordinator>} deps.projectOperationCoordinator
 *   The application's one coordinator, which the operations this process still carries out itself hold.
 */
export function createProjectClient({
  connection = null, channel = null, projectOperationCoordinator, pollMs,
} = {}) {
  const ask = createRetainedOperation({ connection, channel, kind: PROJECT_JOB_KIND, grant: PROJECT_JOB_GRANT, pollMs });
  if (!projectOperationCoordinator) throw new TypeError('createProjectClient requires the projectOperationCoordinator.');
  const moving = new Set();

  // Another operation's outcome, or another project's, would tell nothing of this one.
  const askCore = (specification) => ask(
    specification,
    (told) => told.operation === specification.operation && (specification.project === undefined || told.id === specification.project),
  );

  // What a refusal says in the application's own errors.
  function refusalOf({ code, fields }, projectId) {
    if (code === 'PROJECT_INVALID') return new ProjectValidationError(fields ?? {});
    if (code === 'project_not_found') return new ProjectNotFoundError(projectId);
    if (code === 'PROJECT_WITHOUT_DIRECTORY') return new ProjectOwnershipError('PROJECT_DIRECTORY_INVALID', 'Project has no stored directory path.');
    if (code === 'PROJECT_DIRECTORY_UNSAFE') return new ProjectOwnershipError('PROJECT_DIRECTORY_INVALID', 'Project directory is not a safe directory.');
    if (PROJECT_OWNERSHIP_ERROR_CODES.includes(code)) return new ProjectOwnershipError(code);
    if (Object.hasOwn(ProjectConflictError.MESSAGES, code)) return new ProjectConflictError(code);
    return new CatalogueChangeError('uncertain', { cause: new Error(`refused as ${code}`) });
  }

  // Everything but a completed operation, as an error.
  function established(told, projectId) {
    switch (told.outcome) {
      case 'done': return told;
      case 'refused': throw refusalOf(told, projectId);
      case 'failed': throw new CatalogueChangeError('not_performed', { failed: true, cause: new Error(told.code ?? 'failed') });
      default: throw new CatalogueChangeError('uncertain', { cause: new Error(told.outcome) });
    }
  }

  // A processing or asset operation this process still carries out itself has
  // the project's files, so moving their directory beside one is refused at
  // once, and none is begun meanwhile. `isActive` is asked first because
  // `runAsync` alone would queue it. Core's own work takes no part in this: it
  // has claims of its own.
  //
  // Transitional (MR-D13): it goes with the last operation of this process that
  // holds the coordinator, as in asset-action-client.js.
  function exclusively(projectId, action) {
    if (projectOperationCoordinator.isActive(projectId)) return Promise.reject(new ProjectConflictError('PROJECT_BUSY'));
    return projectOperationCoordinator.runAsync(projectId, async () => {
      moving.add(projectId);
      try {
        return await action();
      } finally {
        moving.delete(projectId);
      }
    });
  }

  // The project as it is stored now: Core tells everything but the two texts
  // that are stored as they were submitted.
  const stored = ({ project }, { description, notes }) => ({ ...project, description, notes });

  return {
    /** Whether the project's directory is being moved or deleted for a request of this process now. */
    isMoving: (projectId) => moving.has(projectId),

    /**
     * Creates a project with its directory; resolves with its record. A
     * status or type that is not given is the saved New Project default.
     *
     * @throws {ProjectValidationError} with messages by field
     * @throws {CatalogueChangeError} nothing was created, or what was is unknown
     */
    async create(input, { tagIds = [] } = {}) {
      const fields = fieldsOf(input, idsOf(tagIds));
      return stored(established(await askCore({ operation: 'create', fields }), null), fields);
    },

    /**
     * Changes a project; resolves with its record. Without `tagIds` it keeps
     * its tags. Only a change that gives the project's directory another name
     * concerns its files: Core refuses that at first, having done nothing, and
     * it is asked for again as one that may move them.
     *
     * @throws {ProjectValidationError|ProjectNotFoundError|ProjectOwnershipError}
     * @throws {ProjectConflictError} other work has the project's files
     * @throws {CatalogueChangeError} nothing was changed, or what was is unknown
     */
    async update(projectId, input, { tagIds } = {}) {
      const fields = fieldsOf(input, tagIds === undefined ? undefined : idsOf(tagIds));
      const change = { operation: 'update', project: projectId, fields };
      let told = await askCore({ ...change, moves: false });
      if (told.outcome === 'refused' && told.code === 'PROJECT_RELOCATES') {
        told = await exclusively(projectId, () => askCore({ ...change, moves: true }));
      }
      return stored(established(told, projectId), fields);
    },

    /**
     * Deletes a project, its releases and its directory; resolves with
     * `{ id, title }` once nothing of it is left.
     *
     * @throws {ProjectNotFoundError|ProjectOwnershipError|ProjectConflictError} nothing was deleted
     * @throws {ProjectDeletionError} what Core established otherwise
     * @throws {CatalogueChangeError} Core was not asked, or what it did is unknown
     */
    async deleteProject(projectId) {
      const told = await exclusively(projectId, () => askCore({ operation: 'delete', project: projectId }));
      if (told.outcome === 'failed') throw new ProjectDeletionError('Project deletion failed. Please try again.', 'not_changed');
      if (told.outcome === 'recovery_required') {
        throw new ProjectDeletionError('Project deletion failed and filesystem recovery is required.', 'recovery_required');
      }
      const { id, title, cleanup } = established(told, projectId);
      if (typeof title !== 'string') throw new CatalogueChangeError('uncertain');
      if (cleanup !== 'complete') {
        throw new ProjectDeletionError('Project was deleted, but filesystem cleanup requires recovery.', 'cleanup_incomplete', { id, title });
      }
      return { id, title };
    },
  };
}
