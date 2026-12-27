export const NSFW_FILTER_ENABLED_KEY = 'nsfw_filter.enabled';
export const NSFW_TAG_NAME = 'NSFW';

const ENABLED_VALUE = '1';

/**
 * The NSFW filter's app-level state, over the stored `settings`. Turning it on
 * makes sure the global tag it is about exists, in the same transaction of
 * CreatorCrate Core. Image filtering and presentation stay outside this
 * service.
 */
export function createNsfwFilterSettingsService({ settings, changes, tagService } = {}) {
  if (typeof settings?.getValue !== 'function' || !changes || typeof tagService?.recordTagCreatedActivity !== 'function') {
    throw new Error('createNsfwFilterSettingsService requires its settings, changes and tagService dependencies.');
  }

  return {
    isEnabled() {
      return settings.getValue(NSFW_FILTER_ENABLED_KEY) === ENABLED_VALUE;
    },

    /** `{ changed }`. */
    async setEnabled(enabled) {
      if (typeof enabled !== 'boolean') {
        throw new TypeError('NSFW filter enabled state must be a boolean.');
      }
      const { changed, created_tag: createdTag } = await changes.setNsfwFilter(enabled);
      if (createdTag) tagService.recordTagCreatedActivity(createdTag);
      await settings.refresh();
      return { changed };
    },
  };
}
