/**
 * The settings and saved page defaults of a test's database: written as
 * records, for what a test starts from, and read through the application's own
 * services over them, for what it then finds. The application itself reads
 * them for each request through CreatorCrate Core, which alone checks and
 * writes a change; a test of a change goes through the application.
 */
import { createAppMetaRepository } from '../../src/data/app-meta-repository.js';
import { runWithRequestSettings } from '../../src/native/request-settings.js';
import { createClockFormatSettingsService } from '../../src/services/clock-format-settings-service.js';
import { createNoteRevisionSettingsService } from '../../src/services/note-revision-settings-service.js';
import { createOpenLocallySettingsService } from '../../src/services/open-locally-settings-service.js';
import { createPageDefaultsService, PAGE_DEFAULT_DEFINITIONS } from '../../src/services/page-defaults-service.js';
import { createPreviewCategorySettingsService } from '../../src/services/preview-category-settings-service.js';
import { createProjectImageSettingsService, PROJECT_IMAGE_SETTINGS } from '../../src/services/project-image-settings-service.js';
import { createProjectOptionCatalogueReader } from '../../src/services/project-option-catalogue-reader.js';
import { NSFW_FILTER_ENABLED_KEY } from '../../src/services/nsfw-filter-settings-service.js';

/** The stored settings of `db` as a request's are read (src/native/request-settings.js), as they are at each read. */
export function storedSettings(db) {
  const meta = createAppMetaRepository(db);
  return {
    getValue: (key) => meta.getValue(key),
    getPageOption: (projectId, page, option) => db.prepare(
      'SELECT value FROM project_page_defaults WHERE project_id = ? AND page_key = ? AND option_key = ?',
    ).pluck().get(projectId, page, option),
    getPageScope: (projectId, page) => db.prepare(
      'SELECT active_scope FROM project_page_default_scopes WHERE project_id = ? AND page_key = ?',
    ).pluck().get(projectId, page),
    findProjectPreference: (projectId) => db.prepare(
      'SELECT project_id, default_category_mode, default_category_id FROM project_asset_browser_preferences WHERE project_id = ?',
    ).get(projectId),
    listDefaults: () => db.prepare('SELECT * FROM asset_category_defaults ORDER BY display_order, id').all(),
    async refresh() {},
  };
}

const stored = (page, option, value) => (
  PAGE_DEFAULT_DEFINITIONS[page][option].multi && Array.isArray(value) ? JSON.stringify(value) : value
);

/** The saved page defaults of `db`: the application's reads of them, and records written as given. */
export function pageDefaultsOf(db) {
  const meta = createAppMetaRepository(db);
  const setPageDefaultScope = (page, scope, { projectId }) => db.prepare(
    `INSERT INTO project_page_default_scopes (project_id, page_key, active_scope) VALUES (?, ?, ?)
     ON CONFLICT(project_id, page_key) DO UPDATE SET active_scope = excluded.active_scope`,
  ).run(projectId, page, scope);
  const saveDefault = (page, option, value) => {
    meta.setValue(PAGE_DEFAULT_DEFINITIONS[page][option].key, stored(page, option, value));
    return value;
  };
  return {
    ...createPageDefaultsService({
      settings: storedSettings(db),
      projectOptionCatalogueService: createProjectOptionCatalogueReader({ appMetaRepository: meta }),
    }),
    saveDefault,
    saveGlobalDefault: saveDefault,
    saveProjectDefault(page, option, value, _catalogue, { projectId }) {
      db.prepare(
        `INSERT INTO project_page_defaults (project_id, page_key, option_key, value) VALUES (?, ?, ?, ?)
         ON CONFLICT(project_id, page_key, option_key) DO UPDATE SET value = excluded.value`,
      ).run(projectId, page, option, stored(page, option, value));
      return value;
    },
    setPageDefaultScope,
    /** Deletes the page's Global defaults. */
    resetGlobalPageDefaults: (page) => Object.values(PAGE_DEFAULT_DEFINITIONS[page]).map(({ key }) => key)
      .filter((key) => db.prepare('DELETE FROM app_meta WHERE key = ?').run(key).changes > 0),
    clearProjectPageDefaults: (page, { projectId }) => db.prepare(
      'DELETE FROM project_page_defaults WHERE project_id = ? AND page_key = ?',
    ).run(projectId, page).changes > 0,
  };
}

/** The page defaults projects have of their own, and which they use, as records. */
export function projectPageDefaultsOf(db) {
  const settings = storedSettings(db);
  const written = pageDefaultsOf(db);
  return {
    getPageOptions: (projectId, page) => Object.fromEntries(db.prepare(
      'SELECT option_key, value FROM project_page_defaults WHERE project_id = ? AND page_key = ? ORDER BY option_key',
    ).raw().all(projectId, page)),
    getOption: settings.getPageOption,
    getPageScope: settings.getPageScope,
    setOption: (projectId, page, option, value) => written.saveProjectDefault(page, option, value, undefined, { projectId }),
    setPageScope: (projectId, page, scope) => written.setPageDefaultScope(page, scope, { projectId }),
  };
}

/** The other settings of `db`, likewise. */
export function savedSettingsOf(db) {
  const settings = storedSettings(db);
  const meta = createAppMetaRepository(db);
  const images = createProjectImageSettingsService({ settings });
  return {
    ...createClockFormatSettingsService({ settings }),
    ...createNoteRevisionSettingsService({ settings }),
    ...createOpenLocallySettingsService({ settings }),
    ...createPreviewCategorySettingsService({ settings }),
    getImagePolicy: images.getPolicy,
    getPresentationPolicy: images.getPresentationPolicy,
    isEnabled: () => meta.getValue(NSFW_FILTER_ENABLED_KEY) === '1',
    setClockFormat: (value) => meta.setValue('display.clock_format', value),
    setRevisionRetention: (value) => meta.setValue('notes.revision_retention_count', String(value)),
    setWindowsProjectsPath: (value) => meta.setValue('open_locally.windows_projects_path', value),
    setPreviewCategory: (value) => meta.setValue('preview.default_category', value),
    setGlobalPreference: (value) => meta.setValue('asset_browser.default_category', value),
    setNsfwFilter: (enabled) => meta.setValue(NSFW_FILTER_ENABLED_KEY, enabled ? '1' : '0'),
    /** Stores the image settings named, by name. */
    setImageSettings(values) {
      for (const [name, value] of Object.entries(values)) meta.setValue(PROJECT_IMAGE_SETTINGS[name].key, String(value));
    },
  };
}

/**
 * Runs `fn` with the stored settings of `db`, and of one project, as those of
 * a request: for a test that asks a service of the composed application itself.
 */
export function withRequestSettings(db, fn, projectId = null) {
  return runWithRequestSettings(async () => {
    const stored = storedSettings(db);
    const project = projectId === null ? null : {
      id: projectId, options: new Map(), scopes: new Map(), preference: stored.findProjectPreference(projectId),
    };
    return { values: new Map(db.prepare('SELECT key, value FROM app_meta').raw().all()), categories: stored.listDefaults(), project };
  }, fn);
}

/** The asset browser preferences of `db`, the global one and each project's, as records. */
export function preferencesOf(db) {
  return {
    findProjectPreference: storedSettings(db).findProjectPreference,
    /** Stores a project's preference: `inherit`, `all`, or `category` with its id. */
    upsertProjectPreference(projectId, mode, categoryId = null) {
      db.prepare(`INSERT INTO project_asset_browser_preferences (project_id, default_category_mode, default_category_id) VALUES (?, ?, ?)
        ON CONFLICT(project_id) DO UPDATE SET default_category_mode = excluded.default_category_mode, default_category_id = excluded.default_category_id`)
        .run(projectId, mode, categoryId);
    },
    setGlobalDefault: savedSettingsOf(db).setGlobalPreference,
  };
}

/** The default asset categories of `db`, changed as records. */
export function categoryDefaultsOf(db) {
  const list = () => storedSettings(db).listDefaults();
  return {
    listDefaults: list,
    addDefault({ displayName, directorySlug, enabled = true }) {
      const order = Math.max(-1, ...list().map((category) => category.display_order)) + 1;
      return db.prepare('INSERT INTO asset_category_defaults (display_name, directory_slug, display_order, enabled) VALUES (?, ?, ?, ?) RETURNING *')
        .get(displayName, directorySlug, order, enabled ? 1 : 0);
    },
    editDefault: (id, { displayName, directorySlug }) => db.prepare(
      'UPDATE asset_category_defaults SET display_name = ?, directory_slug = ? WHERE id = ? RETURNING *',
    ).get(displayName, directorySlug, id),
    setDefaultEnabled: (id, enabled) => db.prepare('UPDATE asset_category_defaults SET enabled = ? WHERE id = ? RETURNING *').get(enabled ? 1 : 0, id),
    reorderDefaults(ids) {
      ids.forEach((id, index) => db.prepare('UPDATE asset_category_defaults SET display_order = ? WHERE id = ?').run(index, id));
      return list();
    },
    deleteDefault: (id) => db.prepare('DELETE FROM asset_category_defaults WHERE id = ?').run(id).changes > 0,
  };
}
