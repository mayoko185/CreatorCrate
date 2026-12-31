import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';

/**
 * Projects as the application's pages ask for them: what is read of them, and
 * archiving. Their creation, change and deletion are src/native/project-client.js.
 */

export class ProjectValidationError extends Error {
  constructor(errors) {
    super('Project validation failed');
    this.name = 'ProjectValidationError';
    this.errors = errors;
  }
}

export class ProjectNotFoundError extends Error {
  constructor(id) {
    super(`Project ${id} not found`);
    this.name = 'ProjectNotFoundError';
    this.status = 404;
  }
}

/** Archiving found the project archived already. Nothing changed. */
export class ProjectAlreadyArchivedError extends Error {
  constructor(id) {
    super(`Project ${id} is already archived.`);
    this.name = 'ProjectAlreadyArchivedError';
  }
}

/** Other work has the project's files, or still has to put some of them back. Nothing changed. */
export class ProjectConflictError extends Error {
  static MESSAGES = Object.freeze({
    PROJECT_BUSY: 'Another project operation is already in progress. Try again.',
    PROJECT_RECOVERY_PENDING: 'An earlier operation on this project is not finished. '
      + 'Check Processing recovery for this project, then try again.',
  });

  constructor(code) {
    super(ProjectConflictError.MESSAGES[code]);
    this.name = 'ProjectConflictError';
    this.code = code;
    this.status = 409;
    this.expose = true;
  }
}

/**
 * A Project Delete that did not end with nothing left of the project, as
 * CreatorCrate Core established it:
 * - 'not_changed': nothing was deleted, and the folder is where it was.
 * - 'recovery_required': the project was not deleted, but its folder could not
 *   be put back; it needs recovery.
 * - 'cleanup_incomplete': the project is gone (`project`, its id and title), but
 *   its folder could not be removed; it needs recovery.
 */
export class ProjectDeletionError extends Error {
  constructor(message, outcome, project = null) {
    super(message);
    this.name = 'ProjectDeletionError';
    this.outcome = outcome;
    this.databaseDeleted = outcome === 'cleanup_incomplete';
    this.project = project;
  }
}

/**
 * @param {object} deps
 * @param {ReturnType<import('../native/catalogue-client.js').createCatalogueReads>} deps.catalogueReads
 * @param {ReturnType<import('../native/catalogue-changes.js').createCatalogueChanges>} deps.catalogueChanges
 * @param {object} [deps.applicationLogger]
 * @param {ReturnType<import('./project-operation-coordinator.js').createProjectOperationCoordinator>} [deps.projectOperationCoordinator]
 *   When given, archiving holds the project's operation coordination and
 *   refuses while another coordinated operation of it, such as a native
 *   recovery job, is active, so that the archived status stays true while it
 *   runs. The native recovery composition supplies it.
 */
export function createProjectService({
  catalogueReads, catalogueChanges, applicationLogger = null, projectOperationCoordinator = null,
} = {}) {
  if (!catalogueReads) throw new Error('createProjectService requires a catalogueReads dependency.');
  if (!catalogueChanges) throw new Error('createProjectService requires a catalogueChanges dependency.');

  function logActivity(event, project, context = {}) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'projects',
        message: 'Project activity completed.',
        projectId: project.id,
        context,
      });
    } catch {
      // Activity logging must never alter the completed project operation.
    }
  }

  async function archive(id) {
    let archived;
    try {
      archived = await catalogueChanges.archiveProject(id);
    } catch (error) {
      if (error instanceof CatalogueChangeRefusal) {
        if (error.code === 'project_not_found') throw new ProjectNotFoundError(id);
        if (error.code === 'project_archived') throw new ProjectAlreadyArchivedError(id);
      }
      throw error;
    }
    logActivity('project.archived', archived, {
      status: archived.status,
      projectType: archived.project_type,
    });
    return archived;
  }

  return {
    /**
     * Archives a project: a change of its record alone, decided and written by
     * CreatorCrate Core. The project's directory is never inspected, moved or
     * renamed, and may be missing. Resolves with what changed of the record.
     */
    async archive(id) {
      if (!projectOperationCoordinator) return archive(id);
      // It refuses an active project instead of waiting for it.
      if (projectOperationCoordinator.isActive(id)) return projectOperationCoordinator.run(id, () => null);
      return projectOperationCoordinator.runAsync(id, () => archive(id));
    },

    /** One project's record, or null (`projects.find` in src/native/catalogue-client.js). */
    find: (id) => catalogueReads.projects.find(id),

    /** Those of `ids` that exist, by id. */
    named: (ids) => catalogueReads.projects.named(ids),

    /** One page of the project list (`projects.list` in src/native/catalogue-client.js). */
    list: (options = {}) => catalogueReads.projects.list(options),

    listCalendarFilterOptions: () => catalogueReads.projects.calendarOptions(),
  };
}
