/**
 * The asset categories this process's own work reads or copies: those of a
 * project, for processing, and the defaults a new project's are copied from.
 * Settings reads and changes the defaults through CreatorCrate Core
 * (asset-category-default-service.js).
 */

import { AssetCategoryValidationError, assertPositiveIntegerId } from './asset-category-validation.js';

export { AssetCategoryValidationError };

export class AssetCategoryNotFoundError extends Error {
  constructor(id) {
    super(`Asset category ${id} not found`);
    this.name = 'AssetCategoryNotFoundError';
    this.status = 404;
  }
}

export function createAssetCategoryService(repository) {
  return {
    listDefaults() {
      return repository.listDefaults();
    },

    listProjectCategories(projectId) {
      assertPositiveIntegerId(projectId, 'projectId');
      return repository.listProjectCategories(projectId);
    },

    copyDefaultsForProject(projectId) {
      assertPositiveIntegerId(projectId, 'projectId');
      return repository.copyEnabledDefaultsForProject(projectId);
    },
  };
}
