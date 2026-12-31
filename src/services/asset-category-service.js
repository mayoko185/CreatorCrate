/**
 * The asset categories this process's own work reads: those of a project, for
 * processing.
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
    listProjectCategories(projectId) {
      assertPositiveIntegerId(projectId, 'projectId');
      return repository.listProjectCategories(projectId);
    },
  };
}
