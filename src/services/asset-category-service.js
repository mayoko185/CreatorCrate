/**
 * The asset categories this process's own processing reads while it runs:
 * those of a project, which CreatorCrate Core alone reads and changes.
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

/**
 * @param {ReturnType<import('../native/catalogue-client.js').createCatalogueReads>['projects']} reads
 */
export function createAssetCategoryService(reads) {
  return {
    /** The project's categories in their order, disabled ones included; none without the project. */
    async listProjectCategories(projectId) {
      assertPositiveIntegerId(projectId, 'projectId');
      return (await reads.categories(projectId))?.categories ?? [];
    },
  };
}
