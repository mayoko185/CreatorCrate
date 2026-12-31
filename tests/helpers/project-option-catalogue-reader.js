import { isProjectOptionCatalogueV1DocumentValid } from '../../src/services/project-option-catalogue-v1.js';
import { ProjectOptionCatalogueIntegrityError } from '../../src/services/project-option-catalogue-service.js';

export { ProjectOptionCatalogueIntegrityError };

export const PROJECT_STATUS_CATALOGUE_KEY = 'project_options.status_catalogue';
export const PROJECT_TYPE_CATALOGUE_KEY = 'project_options.project_type_catalogue';

/**
 * The Project option catalogues as they are stored, read in the test's own
 * process: what a test finds there, and the options its fixtures may use.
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
