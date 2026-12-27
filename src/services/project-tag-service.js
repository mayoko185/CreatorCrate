import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { ProjectNotFoundError } from './project-service.js';
import { TagNotFoundError } from './tag-service.js';

export { ProjectNotFoundError, TagNotFoundError };

export class ProjectTagValidationError extends Error {
  constructor(errors) {
    super('Project tag validation failed');
    this.name = 'ProjectTagValidationError';
    this.errors = errors;
  }
}

/** The project is archived, so its tags cannot change. Nothing changed. */
export class ProjectTagsArchivedError extends Error {
  constructor(projectId) {
    super(`Project ${projectId} is archived`);
    this.name = 'ProjectTagsArchivedError';
  }
}

function assertPositiveIntegerId(value, fieldLabel) {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value <= 0) {
    throw new ProjectTagValidationError({
      [fieldLabel]: `${fieldLabel} must be a positive integer.`,
    });
  }
}

/**
 * The tags of projects as the pages use them. CreatorCrate Core reads them
 * and decides every replacement in one transaction.
 *
 * @param {object} deps
 * @param {object} deps.tags - the catalogue's tag reads (src/native/catalogue-client.js)
 * @param {object} deps.changes - src/native/catalogue-changes.js
 */
export function createProjectTagService({ tags, changes, applicationLogger = null } = {}) {
  if (!tags || !changes) {
    throw new Error('createProjectTagService requires its tags and changes dependencies.');
  }

  function logActivity(event, projectId, assignmentCount) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'tags',
        message: 'Project tag activity completed.',
        projectId,
        context: { tagId: null, assignmentCount },
      });
    } catch {
      // Activity logging must never alter a completed project-tag mutation.
    }
  }

  return {
    async listProjectTags(projectId) {
      assertPositiveIntegerId(projectId, 'projectId');
      const assigned = await tags.ofProject(projectId);
      if (!assigned) throw new ProjectNotFoundError(projectId);
      return assigned;
    },

    /** The tags of each of the projects, by project id. */
    async listTagsOfProjects(projectIds) {
      return (await tags.assigned({ projectIds })).byProjectId;
    },

    /** Gives the project exactly these tags; an empty list removes every one. */
    async replaceProjectTags(projectId, tagIds) {
      assertPositiveIntegerId(projectId, 'projectId');
      if (!Array.isArray(tagIds)) throw new ProjectTagValidationError({ tagIds: 'tagIds must be an array.' });
      tagIds.forEach((tagId) => assertPositiveIntegerId(tagId, 'tagId'));
      let applied;
      try {
        applied = await changes.replaceProjectTags(projectId, [...new Set(tagIds)]);
      } catch (error) {
        if (error instanceof CatalogueChangeRefusal) {
          if (error.code === 'project_not_found') throw new ProjectNotFoundError(projectId);
          if (error.code === 'project_archived') throw new ProjectTagsArchivedError(projectId);
          if (error.code === 'tag_not_found') throw new TagNotFoundError(tagIds.join(', '));
        }
        throw error;
      }
      if (applied.assigned > 0) logActivity('project.tags.assigned', projectId, applied.assigned);
      if (applied.removed > 0) logActivity('project.tags.removed', projectId, applied.removed);
    },
  };
}
