import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';

export const SOCIAL_PREP_ENABLED_KEY = 'social_prep.enabled';
export const SOCIAL_PREP_PLATFORMS_KEY = 'social_prep.platforms';
export const SOCIAL_PREP_SUPPORTED_PLATFORMS = Object.freeze([
  'patreon',
  'x',
  'bluesky',
]);

const ENABLED_VALUE = '1';

export class SocialPrepSettingsValidationError extends Error {
  constructor(errors) {
    super('Social Preparation settings validation failed');
    this.name = 'SocialPrepSettingsValidationError';
    this.errors = errors;
  }
}

function invalid(errors) {
  throw new SocialPrepSettingsValidationError(errors);
}

function canonicalizePlatforms(platforms) {
  if (!Array.isArray(platforms)) {
    invalid({ platforms: 'Social Preparation platforms must be an array.' });
  }

  const selected = new Set();
  for (const platform of platforms) {
    if (!SOCIAL_PREP_SUPPORTED_PLATFORMS.includes(platform)) {
      invalid({ platforms: `Unsupported Social Preparation platform: ${platform}.` });
    }
    if (selected.has(platform)) {
      invalid({ platforms: `Duplicate Social Preparation platform: ${platform}.` });
    }
    selected.add(platform);
  }

  return SOCIAL_PREP_SUPPORTED_PLATFORMS.filter((platform) => selected.has(platform));
}

function parseStoredPlatforms(value) {
  if (typeof value !== 'string') return [];

  const platforms = value === '' ? [] : value.split(',');
  const uniquePlatforms = new Set(platforms);
  if (
    uniquePlatforms.size !== platforms.length
    || platforms.some((platform) => !SOCIAL_PREP_SUPPORTED_PLATFORMS.includes(platform))
  ) {
    return [];
  }

  const canonical = SOCIAL_PREP_SUPPORTED_PLATFORMS.filter((platform) => uniquePlatforms.has(platform));
  return canonical.join(',') === value ? canonical : [];
}

/**
 * Whether the application prepares social posts and for which platforms. The
 * settings are those the request was given; CreatorCrate Core writes them.
 * What a release has prepared is told with the release.
 *
 * @param {object} deps
 * @param {{ getValue: Function, refresh?: Function }} deps.settings - the stored settings
 * @param {object} [deps.changes] - src/native/catalogue-changes.js
 */
export function createSocialPrepSettingsService({ settings, changes = null } = {}) {
  if (typeof settings?.getValue !== 'function') {
    throw new Error('createSocialPrepSettingsService requires a settings dependency.');
  }

  const isEnabled = () => settings.getValue(SOCIAL_PREP_ENABLED_KEY) === ENABLED_VALUE;
  const getPlatforms = () => parseStoredPlatforms(settings.getValue(SOCIAL_PREP_PLATFORMS_KEY));

  return {
    isEnabled,

    getPlatforms,

    getSettings() {
      return { enabled: isEnabled(), platforms: getPlatforms() };
    },

    /** Stores both, or neither. */
    async save({ enabled, platforms }) {
      if (typeof enabled !== 'boolean') {
        throw new TypeError('Social Preparation enabled state must be a boolean.');
      }
      try {
        await changes.setSocialPreparation({ enabled, platforms: canonicalizePlatforms(platforms) });
      } catch (error) {
        if (error instanceof CatalogueChangeRefusal && error.fields) invalid(error.fields);
        throw error;
      }
      await settings.refresh();
    },
  };
}
