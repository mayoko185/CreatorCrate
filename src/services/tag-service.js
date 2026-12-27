import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';

export const TAG_NAME_MAX = 100;

export class TagValidationError extends Error {
  constructor(errors) {
    super('Tag validation failed');
    this.name = 'TagValidationError';
    this.errors = errors;
  }
}

export class TagNotFoundError extends Error {
  constructor(id) {
    super(`Tag ${id} not found`);
    this.name = 'TagNotFoundError';
    this.status = 404;
  }
}

function assertPositiveIntegerId(value) {
  if (!Number.isSafeInteger(value) || value <= 0) {
    throw new TagValidationError({ id: 'id must be a positive integer.' });
  }
}

/**
 * The tag catalogue as the pages use it. Names, their uniqueness and every
 * change are decided by CreatorCrate Core; this service words its refusals
 * and records the activity of a confirmed change.
 *
 * @param {object} deps
 * @param {object} deps.tags - the catalogue's tag reads (src/native/catalogue-client.js)
 * @param {object} deps.changes - src/native/catalogue-changes.js
 */
export function createTagService({ tags, changes, applicationLogger = null } = {}) {
  if (!tags || !changes) {
    throw new Error('createTagService requires its tags and changes dependencies.');
  }

  function logActivity(event, tagId) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'tags',
        message: 'Tag activity completed.',
        context: { tagId },
      });
    } catch {
      // Activity logging must never alter a completed tag mutation.
    }
  }

  // A refusal in this service's terms.
  function presented(error, id) {
    if (!(error instanceof CatalogueChangeRefusal)) return error;
    if (error.code === 'tag_not_found') return new TagNotFoundError(id);
    return error.fields ? new TagValidationError(error.fields) : error;
  }

  return {
    listTags() {
      return tags.list();
    },

    async getTag(id) {
      assertPositiveIntegerId(id);
      const tag = await tags.find(id);
      if (!tag) throw new TagNotFoundError(id);
      return tag;
    },

    // A keyed creation is delivered by its route, which records the activity
    // here once, after the delivery that itself committed (never on a replay).
    recordTagCreatedActivity(tag) {
      if (Number.isSafeInteger(tag?.id)) logActivity('tag.created', tag.id);
    },

    /** The tag of that name (any case), created if there is none. */
    async ensureTag(name) {
      try {
        const { tag, created } = await changes.ensureTag(name);
        if (created) logActivity('tag.created', tag.id);
        return tag;
      } catch (error) {
        throw presented(error);
      }
    },

    async renameTag(id, input) {
      assertPositiveIntegerId(id);
      try {
        const { tag, changed } = await changes.renameTag(id, typeof input?.name === 'string' ? input.name : '');
        if (changed) logActivity('tag.renamed', id);
        return tag;
      } catch (error) {
        throw presented(error, id);
      }
    },

    async deleteTag(id) {
      assertPositiveIntegerId(id);
      try {
        await changes.deleteTag(id);
      } catch (error) {
        throw presented(error, id);
      }
      logActivity('tag.deleted', id);
    },
  };
}
