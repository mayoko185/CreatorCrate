import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import {
  AssetCategoryValidationError,
  assertPositiveIntegerId,
  validateDirectorySlug,
} from './asset-category-validation.js';
import { ProjectArchivedError } from './project-asset-category-service.js';
import { ProjectNotFoundError } from './project-service.js';

export { AssetCategoryValidationError, ProjectNotFoundError };

export const PROJECT_PREFERENCE_MODES = Object.freeze(['inherit', 'all', 'category']);
export const GLOBAL_DEFAULT_KEY = 'asset_browser.default_category';

export const PREFERENCE_FALLBACK_REASONS = Object.freeze({
  PROJECT_PREFERENCE_MALFORMED: 'project-preference-malformed',
  PROJECT_CATEGORY_DISABLED: 'project-category-disabled',
  PROJECT_CATEGORY_MISSING: 'project-category-missing',
  GLOBAL_PREFERENCE_MALFORMED: 'global-preference-malformed',
  GLOBAL_CATEGORY_MISSING: 'global-category-missing',
  GLOBAL_CATEGORY_DISABLED: 'global-category-disabled',
  GLOBAL_CATEGORY_NOT_IN_PROJECT: 'global-category-not-in-project',
  GLOBAL_PROJECT_CATEGORY_DISABLED: 'global-project-category-disabled',
});

export const AUTO_RENAME_UNAVAILABLE_REASONS = Object.freeze({
  ALL: 'all',
  UNCATEGORIZED: 'uncategorized',
  MISSING: 'missing',
  DISABLED: 'disabled',
  CROSS_PROJECT: 'cross-project',
  INVALID: 'invalid',
  NO_CONCRETE_DEFAULT: 'no-concrete-default',
  EMPTY: 'empty',
});

function isEnabled(row) {
  return row?.enabled === 1 || row?.enabled === true;
}

function normalizeProjectPreference(row) {
  const mode = row?.default_category_mode ?? 'inherit';
  const categoryId = mode === 'category' ? (row?.default_category_id ?? null) : null;
  return { mode, categoryId };
}

function isMalformedGlobalValue(value) {
  return typeof value !== 'string' || value.length === 0 || validateDirectorySlug(value) !== null;
}

function defaultAutoRenameUnavailableReason(fallbackReason) {
  if (!fallbackReason) return AUTO_RENAME_UNAVAILABLE_REASONS.ALL;
  if (
    fallbackReason === PREFERENCE_FALLBACK_REASONS.PROJECT_CATEGORY_DISABLED
    || fallbackReason === PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_DISABLED
    || fallbackReason === PREFERENCE_FALLBACK_REASONS.GLOBAL_PROJECT_CATEGORY_DISABLED
  ) return AUTO_RENAME_UNAVAILABLE_REASONS.DISABLED;
  if (
    fallbackReason === PREFERENCE_FALLBACK_REASONS.PROJECT_CATEGORY_MISSING
    || fallbackReason === PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_MISSING
    || fallbackReason === PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_NOT_IN_PROJECT
  ) return AUTO_RENAME_UNAVAILABLE_REASONS.MISSING;
  if (
    fallbackReason === PREFERENCE_FALLBACK_REASONS.PROJECT_PREFERENCE_MALFORMED
    || fallbackReason === PREFERENCE_FALLBACK_REASONS.GLOBAL_PREFERENCE_MALFORMED
  ) return AUTO_RENAME_UNAVAILABLE_REASONS.INVALID;
  return AUTO_RENAME_UNAVAILABLE_REASONS.NO_CONCRETE_DEFAULT;
}

function makeResolution(
  projectId,
  preference,
  effectiveCategory,
  fallback,
  fallbackReason,
  autoRenameUnavailableReason = null,
) {
  const autoRenameAvailable = Boolean(effectiveCategory);
  return {
    projectId,
    storedMode: preference.mode,
    storedCategoryId: preference.categoryId,
    effective: effectiveCategory
      ? { kind: 'category', category: effectiveCategory }
      : { kind: 'all', category: null },
    fallback,
    fallbackReason,
    autoRenameAvailable,
    autoRenameUnavailableReason: autoRenameAvailable
      ? null
      : (autoRenameUnavailableReason || defaultAutoRenameUnavailableReason(fallbackReason)),
  };
}

function parseExplicitCategoryId(value) {
  if (Number.isSafeInteger(value) && value > 0) return value;
  if (typeof value !== 'string' || !/^[1-9]\d*$/.test(value)) return null;
  const parsed = Number(value);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null;
}

function extractExplicitCategory(value) {
  if (value && typeof value === 'object' && !Array.isArray(value)) {
    for (const key of ['explicitCategory', 'explicitCategoryId', 'categoryId', 'category']) {
      if (Object.prototype.hasOwnProperty.call(value, key)) return value[key];
    }
  }
  return value;
}

/**
 * The asset-browser category defaults, the global one and each project's, and
 * which category they have a project open with.
 *
 * Ownership and enabled state of a named category are no foreign key: a
 * preference may keep naming a category that was disabled, and one that was
 * deleted, which reading it resolves with an explicit fallback reason.
 * CreatorCrate Core checks and stores a change.
 *
 * @param {object} deps
 * @param {object} deps.settings - the request's settings (src/native/request-settings.js)
 * @param {object} [deps.changes] - src/native/catalogue-changes.js
 * @param {object} deps.reads - Core's project reads (src/native/catalogue-client.js)
 */
export function createAssetBrowserPreferenceService({ settings, changes = null, reads } = {}) {
  if (typeof settings?.findProjectPreference !== 'function') {
    throw new Error('createAssetBrowserPreferenceService requires a settings dependency.');
  }
  if (typeof reads?.categories !== 'function') {
    throw new Error('createAssetBrowserPreferenceService requires the Core project reads.');
  }

  const getGlobalPreference = () => settings.getValue(GLOBAL_DEFAULT_KEY) ?? 'all';

  // A change's refusal in this service's terms. What is read afterwards is
  // read anew either way.
  async function changed(run, projectId) {
    try {
      const done = await run();
      await settings.refresh();
      return done;
    } catch (error) {
      if (!(error instanceof CatalogueChangeRefusal)) throw error;
      await settings.refresh();
      if (error.code === 'project_not_found') throw new ProjectNotFoundError(projectId);
      if (error.code === 'project_archived') throw new ProjectArchivedError(projectId);
      throw error.fields ? new AssetCategoryValidationError(error.fields) : error;
    }
  }

  // A project's stored preference and its categories, as one read tells them;
  // `foreign` whether the category asked for is another project's.
  async function readProject(projectId, asked = {}) {
    assertPositiveIntegerId(projectId, 'projectId');
    const found = await reads.categories(projectId, asked);
    if (!found) throw new ProjectNotFoundError(projectId);
    return {
      preference: normalizeProjectPreference(settings.findProjectPreference(projectId)),
      categories: found.categories,
      foreign: found.foreign,
    };
  }

  function findGlobalCategory(slug) {
    return settings.listDefaults().find((category) => category.directory_slug === slug);
  }

  return {
    /**
     * Read a project's stored preference without creating a row for a missing
     * preference. Existing and newly-created projects both safely read as
     * inherit until an explicit value is stored.
     */
    async getProjectPreference(projectId) {
      return (await readProject(projectId)).preference;
    },

    /** Stores `inherit`, `all`, or `category:<id>` of an enabled category of the project. */
    async setProjectPreference(projectId, value) {
      assertPositiveIntegerId(projectId, 'projectId');
      const { mode, category_id: categoryId } = await changed(() => changes.setProjectBrowserDefault(projectId, value), projectId);
      return { mode, categoryId };
    },

    /**
     * Return the raw global metadata value. Validation is deferred to
     * effective resolution so malformed/stale rows remain observable and are
     * never silently rewritten.
     */
    getGlobalPreference,

    /** Stores `all` or the slug of an enabled global category: `{ value, changed }`. */
    async setGlobalPreference(value) {
      return { value, changed: await changed(() => changes.setBrowserDefault(value)) };
    },

    /**
     * Resolve a project's effective browser category without mutating either
     * preference store. All results carry the stored state and an explicit
     * fallback reason when a requested category cannot be used.
     */
    async resolveEffectiveCategory(projectId, ...explicitCategoryInput) {
      if (explicitCategoryInput.length === 0) return resolveProjectEffectiveCategory(projectId, await readProject(projectId));
      return resolveExplicitCategory(projectId, extractExplicitCategory(explicitCategoryInput[0]));
    },

    /**
     * Read the stored project preference and its effective result for page
     * presentation without routing through the bare-visit resolver method.
     * This keeps non-bare browser requests from being mistaken for default
     * activation while retaining one domain implementation of resolution.
     */
    async getProjectPreferenceState(projectId) {
      const read = await readProject(projectId);
      return { preference: read.preference, resolution: resolveProjectEffectiveCategory(projectId, read) };
    },
  };

  async function resolveExplicitCategory(projectId, rawCategory) {
    const categoryId = parseExplicitCategoryId(rawCategory);
    const { preference, categories, foreign } = await readProject(projectId, { category: categoryId });

    if (rawCategory === 'all') {
      return makeResolution(
        projectId,
        preference,
        null,
        true,
        null,
        AUTO_RENAME_UNAVAILABLE_REASONS.ALL,
      );
    }
    if (rawCategory === 'uncategorized') {
      return makeResolution(
        projectId,
        preference,
        null,
        true,
        null,
        AUTO_RENAME_UNAVAILABLE_REASONS.UNCATEGORIZED,
      );
    }

    if (categoryId === null) {
      return makeResolution(
        projectId,
        preference,
        null,
        true,
        null,
        AUTO_RENAME_UNAVAILABLE_REASONS.INVALID,
      );
    }

    const category = categories.find(({ id }) => id === categoryId);
    if (!category) {
      return makeResolution(
        projectId,
        preference,
        null,
        true,
        null,
        foreign
          ? AUTO_RENAME_UNAVAILABLE_REASONS.CROSS_PROJECT
          : AUTO_RENAME_UNAVAILABLE_REASONS.MISSING,
      );
    }
    if (!isEnabled(category)) {
      return makeResolution(
        projectId,
        preference,
        null,
        true,
        null,
        AUTO_RENAME_UNAVAILABLE_REASONS.DISABLED,
      );
    }

    return makeResolution(projectId, preference, category, false, null);
  }

  function resolveProjectEffectiveCategory(projectId, { preference, categories }) {
      if (!PROJECT_PREFERENCE_MODES.includes(preference.mode)) {
        return makeResolution(
          projectId,
          preference,
          null,
          true,
          PREFERENCE_FALLBACK_REASONS.PROJECT_PREFERENCE_MALFORMED,
        );
      }

      if (preference.mode === 'all') {
        return makeResolution(projectId, preference, null, false, null);
      }

      if (preference.mode === 'category') {
        if (!Number.isSafeInteger(preference.categoryId) || preference.categoryId <= 0) {
          return makeResolution(
            projectId,
            preference,
            null,
            true,
            PREFERENCE_FALLBACK_REASONS.PROJECT_PREFERENCE_MALFORMED,
          );
        }

        const category = categories.find(({ id }) => id === preference.categoryId);
        if (!category) {
          return makeResolution(
            projectId,
            preference,
            null,
            true,
            PREFERENCE_FALLBACK_REASONS.PROJECT_CATEGORY_MISSING,
          );
        }
        if (!isEnabled(category)) {
          return makeResolution(
            projectId,
            preference,
            null,
            true,
            PREFERENCE_FALLBACK_REASONS.PROJECT_CATEGORY_DISABLED,
          );
        }
        return makeResolution(projectId, preference, category, false, null);
      }

      const globalValue = getGlobalPreference();
      if (globalValue === 'all') {
        return makeResolution(projectId, preference, null, false, null);
      }
      if (isMalformedGlobalValue(globalValue)) {
        return makeResolution(
          projectId,
          preference,
          null,
          true,
          PREFERENCE_FALLBACK_REASONS.GLOBAL_PREFERENCE_MALFORMED,
        );
      }

      const globalCategory = findGlobalCategory(globalValue);
      if (!globalCategory) {
        return makeResolution(
          projectId,
          preference,
          null,
          true,
          PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_MISSING,
        );
      }
      if (!isEnabled(globalCategory)) {
        return makeResolution(
          projectId,
          preference,
          null,
          true,
          PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_DISABLED,
        );
      }

      const projectCategory = categories.find((category) => category.directory_slug === globalValue);
      if (!projectCategory) {
        return makeResolution(
          projectId,
          preference,
          null,
          true,
          PREFERENCE_FALLBACK_REASONS.GLOBAL_CATEGORY_NOT_IN_PROJECT,
        );
      }
      if (!isEnabled(projectCategory)) {
        return makeResolution(
          projectId,
          preference,
          null,
          true,
          PREFERENCE_FALLBACK_REASONS.GLOBAL_PROJECT_CATEGORY_DISABLED,
        );
      }

      return makeResolution(projectId, preference, projectCategory, false, null);
  }
}
