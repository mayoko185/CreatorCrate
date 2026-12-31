import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';

export class ProjectOptionCatalogueIntegrityError extends Error {
  constructor(message, { code, cause } = {}) {
    super(message, { cause });
    this.name = 'ProjectOptionCatalogueIntegrityError';
    this.code = code;
  }
}

const NEW_PROJECTS = Object.freeze({
  href: '/settings/defaults#defaults-new-projects',
  label: 'Settings Defaults — New Projects',
});
const PROJECTS_PAGE = Object.freeze({ href: '/projects?defaults=1', label: 'Projects defaults' });

// How the saved defaults that name an option are shown, by catalogue.
const BLOCKERS = Object.freeze({
  status: Object.freeze({
    option: 'status',
    newProjects: Object.freeze({ code: 'NEW_PROJECT_STATUS_DEFAULT', label: 'New Project Status default' }),
    projectsPage: Object.freeze({ code: 'PROJECTS_GLOBAL_STATUS_DEFAULT', label: 'Global Projects Status filter default' }),
    projects: Object.freeze({ code: 'PROJECTS_PROJECT_STATUS_DEFAULT', label: 'Project-scoped Projects Status filter default' }),
  }),
  projectType: Object.freeze({
    option: 'projectType',
    newProjects: Object.freeze({ code: 'NEW_PROJECT_TYPE_DEFAULT', label: 'New Project Type default' }),
    projectsPage: Object.freeze({ code: 'PROJECTS_GLOBAL_PROJECT_TYPE_DEFAULT', label: 'Global Projects Type filter default' }),
    projects: Object.freeze({ code: 'PROJECTS_PROJECT_TYPE_DEFAULT', label: 'Project-scoped Projects Type filter default' }),
  }),
});

const CONFLICTS = Object.freeze({
  OPTION_DEFAULT_REFERENCED: (value) => `Project option "${value}" is selected by a saved default.`,
  OPTION_REPLACEMENT_UNEXPECTED: () => 'A replacement is no longer applicable because no Projects use this option.',
  OPTION_REPLACEMENT_REQUIRED: (value) => `Project option "${value}" is assigned to a Project and requires a replacement.`,
  OPTION_REPLACEMENT_INVALID: () => 'The selected replacement is invalid or no longer available.',
});

export class ProjectOptionCatalogueValidationError extends Error {
  constructor(errors) {
    super('Project option catalogue validation failed');
    this.name = 'ProjectOptionCatalogueValidationError';
    this.errors = errors;
    this.status = 422;
  }
}

export class ProjectOptionCatalogueConflictError extends Error {
  constructor(message, code) {
    super(message);
    this.name = 'ProjectOptionCatalogueConflictError';
    this.code = code;
    this.status = 409;
  }
}

function assertKind(kind) {
  if (!Object.hasOwn(BLOCKERS, kind)) {
    throw new ProjectOptionCatalogueValidationError({ kind: `Project option catalogue "${kind}" is not supported.` });
  }
}

const entryOf = ({ value, label, color }) => ({ value, label, color });

/**
 * The Project Status and Project Type option catalogues as the pages use
 * them. CreatorCrate Core reads them and decides every change, with the
 * projects and saved defaults that refer to an option, in one transaction;
 * this service words its refusals.
 *
 * @param {object} deps
 * @param {object} deps.options - the catalogue's option reads (src/native/catalogue-client.js)
 * @param {object} deps.changes - src/native/catalogue-changes.js
 */
export function createProjectOptionCatalogueService({ options, changes } = {}) {
  if (!options || !changes) {
    throw new Error('createProjectOptionCatalogueService requires its options and changes dependencies.');
  }

  async function change(value, run) {
    try {
      return await run();
    } catch (error) {
      if (!(error instanceof CatalogueChangeRefusal)) throw error;
      if (error.fields) throw new ProjectOptionCatalogueValidationError(error.fields);
      if (error.code === 'CATALOGUE_MISSING' || error.code === 'CATALOGUE_INVALID') {
        throw new ProjectOptionCatalogueIntegrityError('The stored Project option catalogue cannot be used.', { code: error.code, cause: error });
      }
      const conflict = CONFLICTS[error.code];
      throw conflict ? new ProjectOptionCatalogueConflictError(conflict(value), error.code) : error;
    }
  }

  function blockersOf(kind, option) {
    const { option: named, newProjects, projectsPage, projects } = BLOCKERS[kind];
    const blockers = [];
    if (option.newProjectsDefault) {
      blockers.push({
        ...newProjects, scope: 'global', page: 'new_project', option: named, remediation: NEW_PROJECTS, referenceCount: 1,
      });
    }
    if (option.projectsPageDefault) {
      blockers.push({
        ...projectsPage, scope: 'global', page: 'projects', option: named, remediation: PROJECTS_PAGE, referenceCount: 1,
      });
    }
    if (option.projectDefaultCount > 0) {
      blockers.push({ ...projects, scope: 'project', page: 'projects', option: named, referenceCount: option.projectDefaultCount });
    }
    return blockers;
  }

  return {
    /** Both catalogues, one snapshot: `{ status, projectType }`, each `[{ value, label, color }]` in its order. */
    async getCatalogues() {
      const { status, projectType } = await options.catalogues();
      return { status: status.map(entryOf), projectType: projectType.map(entryOf) };
    },

    /** The entries of one catalogue with what decides whether and how each may be deleted. */
    async getDeletionMetadata(kind) {
      assertKind(kind);
      const entries = (await options.catalogues(kind))[kind];
      return entries.map((option) => ({
        ...entryOf(option),
        deletion: {
          projectReferenceCount: option.projectCount,
          savedDefaultBlockers: blockersOf(kind, option),
          eligibleReplacements: entries
            .filter(({ value }) => value !== option.value && !(kind === 'status' && value === 'archived'))
            .map(({ value, label }) => ({ value, label })),
        },
      }));
    },

    async updateOptionColor(kind, { value, color }) {
      assertKind(kind);
      return change(value, () => changes.recolorOption(kind, value, typeof color === 'string' ? color : ''));
    },

    async reorderOptions(kind, orderedValues) {
      assertKind(kind);
      if (!Array.isArray(orderedValues) || orderedValues.some((value) => typeof value !== 'string')) {
        throw new ProjectOptionCatalogueValidationError({ orderedValues: 'Order must be an array of option values.' });
      }
      await change(null, () => changes.reorderOptions(kind, orderedValues));
    },

    /** Deletes an option; `replacement` is required exactly when projects use it, and takes them over. */
    async deleteOption(kind, value, replacement) {
      assertKind(kind);
      if (replacement !== undefined && typeof replacement !== 'string') {
        throw new ProjectOptionCatalogueConflictError(CONFLICTS.OPTION_REPLACEMENT_INVALID(), 'OPTION_REPLACEMENT_INVALID');
      }
      return change(value, () => changes.deleteOption(kind, value, replacement));
    },
  };
}
