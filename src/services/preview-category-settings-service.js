import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';

export const PREVIEW_CATEGORY_KEY = 'preview.default_category';
// This value is deliberately not a valid directory slug, so it cannot be
// confused with a global category default.
export const PREVIEW_CATEGORY_DISABLED_VALUE = '__disabled__';

export class PreviewCategoryValidationError extends Error {
  constructor(errors) {
    super('Preview category validation failed');
    this.name = 'PreviewCategoryValidationError';
    this.errors = errors;
  }
}

/**
 * The global category a scan takes a project's preview image from. It is
 * separate from the asset-browser default, and what a scan does with it is
 * outside this service. CreatorCrate Core checks and stores a change.
 *
 * @param {object} deps
 * @param {{ getValue: Function, refresh?: Function }} deps.settings - the stored settings
 * @param {object} [deps.changes] - src/native/catalogue-changes.js
 */
export function createPreviewCategorySettingsService({ settings, changes = null } = {}) {
  if (typeof settings?.getValue !== 'function') {
    throw new Error('createPreviewCategorySettingsService requires a settings dependency.');
  }

  return {
    /**
     * Return the stored stable slug or the explicit Disabled sentinel. A
     * missing key is the default disabled state for fresh and existing installs.
     */
    getPreviewCategory() {
      return settings.getValue(PREVIEW_CATEGORY_KEY) ?? PREVIEW_CATEGORY_DISABLED_VALUE;
    },

    /** Stores Disabled or the slug of an enabled global category: `{ value, changed }`. */
    async setPreviewCategory(value) {
      let changed;
      try {
        changed = await changes.setPreviewCategory(value);
      } catch (error) {
        if (error instanceof CatalogueChangeRefusal && error.fields) throw new PreviewCategoryValidationError(error.fields);
        throw error;
      }
      await settings.refresh();
      return { value, changed };
    },
  };
}
