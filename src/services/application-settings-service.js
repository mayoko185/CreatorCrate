import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { NoteRevisionSettingsValidationError } from './note-revision-settings-service.js';
import { unsupportedValues } from './page-defaults-service.js';
import { PROJECT_IMAGE_FIELDS } from './project-image-settings-service.js';

/** Submitted settings that cannot be saved; nothing was. */
export class ApplicationSettingsValidationError extends Error {
  /**
   * @param {{ pages: object, fields: object }} errors - the messages of the
   *   refused page defaults, by page and option, and of the other fields
   */
  constructor({ pages, fields }) {
    super('Settings validation failed');
    this.name = 'ApplicationSettingsValidationError';
    this.pages = pages;
    this.fields = fields;
  }
}

/**
 * The complete Settings save and the manual rebuild of generated images, each
 * one decision and one transaction of CreatorCrate Core.
 *
 * @param {object} deps
 * @param {object} deps.settings - the request's settings (src/native/request-settings.js)
 * @param {object} deps.changes - src/native/catalogue-changes.js
 */
export function createApplicationSettingsService({ settings, changes } = {}) {
  if (!settings || !changes) throw new Error('createApplicationSettingsService requires its settings and changes dependencies.');

  function presented(error, { pages }) {
    if (!(error instanceof CatalogueChangeRefusal)) return error;
    if (error.code === 'INVALID_REVISION_RETENTION') return new NoteRevisionSettingsValidationError(error.fields);
    if (error.code !== 'SETTINGS_INVALID') return error;
    const fields = {};
    for (const [name, message] of Object.entries(error.fields)) {
      if (name === 'clockFormat') fields[name] = message;
      else if (Object.hasOwn(PROJECT_IMAGE_FIELDS, name)) fields[PROJECT_IMAGE_FIELDS[name]] = message;
    }
    return new ApplicationSettingsValidationError({
      pages: Object.fromEntries(Object.entries(pages).map(([page, values]) => [page, unsupportedValues(page, error.fields, values)])),
      fields,
    });
  }

  return {
    /**
     * Saves what was submitted: `pages`, the submitted defaults by page and
     * option; `images`, the submitted image settings by name, or undefined;
     * `clockFormat` and `noteRevisions`, or undefined. Core completes a
     * submitted page, and the image policy, from what is in effect. With
     * `rebuilds` a changed image policy also records the rebuild it needs.
     * Resolves with how many values changed, by part, and whether a rebuild
     * was queued.
     */
    async save({ pages, images, clockFormat, noteRevisions, rebuilds }) {
      let saved;
      try {
        saved = await changes.saveSettings({ pages, images, clockFormat, noteRevisions, rebuilds });
      } catch (error) {
        throw presented(error, { pages });
      }
      await settings.refresh();
      return { changed: saved.changed, rebuildQueued: saved.rebuild_queued };
    },

    /** Records a rebuild of every generated image under the saved policy. */
    queueImageRebuild: () => changes.queueImageRebuild(),
  };
}
