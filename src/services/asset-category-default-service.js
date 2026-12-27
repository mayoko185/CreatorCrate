import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { AssetCategoryNotFoundError } from './asset-category-service.js';
import {
  AssetCategoryValidationError,
  assertPlainObject,
  assertPositiveIntegerId,
  assertStrictBoolean,
} from './asset-category-validation.js';

export { AssetCategoryNotFoundError, AssetCategoryValidationError };

/**
 * The category no longer holds the saved details an edit was made from
 * (another page saved newer ones first). Nothing was written. `current` is the
 * category as it is now.
 */
export class AssetCategoryStaleError extends Error {
  constructor(id, current) {
    super(`Asset category ${id} changed since its details were reviewed`);
    this.name = 'AssetCategoryStaleError';
    this.code = 'CATEGORY_DETAILS_STALE';
    this.status = 409;
    this.current = current;
  }
}

const text = (value) => (typeof value === 'string' ? value : '');

/**
 * The default asset categories, which new projects copy. CreatorCrate Core
 * decides and writes every change; this service words its refusals. What is
 * read after a change, or after a refusal, is read anew.
 *
 * @param {object} deps
 * @param {object} deps.settings - the request's settings (src/native/request-settings.js)
 * @param {object} deps.changes - src/native/catalogue-changes.js
 */
export function createAssetCategoryDefaultService({ settings, changes } = {}) {
  if (!settings || !changes) throw new Error('createAssetCategoryDefaultService requires its settings and changes dependencies.');

  async function change(id, run) {
    let done;
    try {
      done = await run();
    } catch (error) {
      if (!(error instanceof CatalogueChangeRefusal)) throw error;
      await settings.refresh();
      if (error.code === 'category_not_found') throw new AssetCategoryNotFoundError(id);
      if (error.code === 'CATEGORY_DETAILS_STALE') {
        const current = settings.listDefaults().find((category) => category.id === id);
        throw current ? new AssetCategoryStaleError(id, current) : new AssetCategoryNotFoundError(id);
      }
      throw error.fields ? new AssetCategoryValidationError(error.fields) : error;
    }
    await settings.refresh();
    return done;
  }

  return {
    listDefaults: () => settings.listDefaults(),

    /**
     * Gives a category another name and slug. `input.expected`, the saved
     * details the edit was made from, must still be the category's.
     */
    async editDefault(id, input) {
      assertPositiveIntegerId(id, 'id');
      assertPlainObject(input, 'input');
      const { expected } = input;
      if (typeof expected?.displayName !== 'string' || typeof expected?.directorySlug !== 'string') {
        throw new AssetCategoryValidationError({ expected: 'The reviewed saved details must be a display name and a directory slug.' });
      }
      const details = { displayName: text(input.displayName), directorySlug: text(input.directorySlug) };
      await change(id, () => changes.editDefaultCategory(id, details, expected));
    },

    async setDefaultEnabled(id, enabled) {
      assertPositiveIntegerId(id, 'id');
      assertStrictBoolean(enabled, 'enabled');
      await change(id, () => changes.enableDefaultCategory(id, enabled));
    },

    /** Orders the categories as `orderedIds` lists them: all of them, once each. */
    async reorderDefaults(orderedIds) {
      if (!Array.isArray(orderedIds) || orderedIds.some((id) => !Number.isSafeInteger(id) || id <= 0)) {
        throw new AssetCategoryValidationError({ orderedCategoryIds: 'Global category IDs must be safe positive integers.' });
      }
      await change(null, () => changes.reorderDefaultCategories(orderedIds));
    },

    /**
     * Deletes a category:
     * `{ category: { id, display_name, directory_slug, enabled }, browserDefault, previewCategory }`,
     * the last two telling whether the global asset browser default or the
     * preview category named it. Projects keep the categories they copied.
     */
    async deleteDefault(id) {
      assertPositiveIntegerId(id, 'id');
      const deleted = await change(id, () => changes.deleteDefaultCategory(id));
      return { category: deleted.category, browserDefault: deleted.browser_default, previewCategory: deleted.preview_category };
    },
  };
}
