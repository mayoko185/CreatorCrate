import { isProjectOptionCatalogueV1DocumentValid } from './project-option-catalogue-v1.js';

export const PROJECT_STATUS_CATALOGUE_KEY = 'project_options.status_catalogue';
export const PROJECT_TYPE_CATALOGUE_KEY = 'project_options.project_type_catalogue';

export class ProjectOptionCatalogueIntegrityError extends Error {
  constructor(message, { code, cause } = {}) {
    super(message, { cause });
    this.name = 'ProjectOptionCatalogueIntegrityError';
    this.code = code;
  }
}

/**
 * The Project option catalogues as this process's own writes check them, read
 * through the connection that writes: a project's status and type when the
 * project is created or updated (src/services/project-service.js), and a saved
 * page default when it is saved (src/services/page-defaults-service.js). Each
 * of those must see the options as they are when it commits.
 *
 * Everything that only shows the catalogues, and every change to them, is
 * CreatorCrate Core's (src/services/project-option-catalogue-service.js).
 *
 * @param {{ appMetaRepository: { getValue: (key: string) => string|undefined } }} deps
 */
export function createProjectOptionCatalogueReader({ appMetaRepository } = {}) {
  if (!appMetaRepository || typeof appMetaRepository.getValue !== 'function') {
    throw new Error('createProjectOptionCatalogueReader requires an appMetaRepository dependency.');
  }

  function read(key) {
    const serialized = appMetaRepository.getValue(key);
    if (serialized === undefined) {
      throw new ProjectOptionCatalogueIntegrityError(
        `Stored Project option catalogue "${key}" is missing.`,
        { code: 'CATALOGUE_MISSING' },
      );
    }
    let document;
    let cause;
    try {
      document = JSON.parse(serialized);
    } catch (error) {
      cause = error;
    }
    if (cause !== undefined || !isProjectOptionCatalogueV1DocumentValid(document)) {
      throw new ProjectOptionCatalogueIntegrityError(
        `Stored Project option catalogue "${key}" is invalid.`,
        { code: 'CATALOGUE_INVALID', cause },
      );
    }
    return document.entries.map((entry) => ({ ...entry }));
  }

  return {
    getStatusCatalogue: () => read(PROJECT_STATUS_CATALOGUE_KEY),
    getProjectTypeCatalogue: () => read(PROJECT_TYPE_CATALOGUE_KEY),
  };
}
