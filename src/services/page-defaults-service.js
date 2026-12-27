import {
  ARCHIVED_PROJECT_STATUS,
  DEFAULT_PROJECT_STATUS,
  DEFAULT_PROJECT_TYPE,
} from '../data/project-repository.js';
import {
  ASSET_LIBRARY_DEFAULTS,
  ASSET_LIBRARY_PAGE_SIZE_VALUES,
} from '../routes/asset-library-query.js';
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { APPLICATION_LOG_LEVELS } from './application-logger.js';

const PROJECTS = 'projects';
const RELEASES = 'releases';
const CALENDAR = 'calendar';
const PROJECT_ASSETS = 'projectAssets';
const ASSET_VIEWER = 'assetViewer';
const NEW_PROJECT = 'new_project';
const LOGS = 'logs';
const BOOK_DETAIL = 'bookDetail';
const PAGE_DEFAULT_SCOPES = Object.freeze(['global', 'project']);

const SYSTEM_ARCHIVED_PROJECT_FILTER_OPTION = Object.freeze({
  value: ARCHIVED_PROJECT_STATUS,
  label: 'Archived',
});

export const LOGS_PAGE_SIZE_VALUES = Object.freeze(['25', '50', '75', '100']);
export const LOGS_TIMEZONE_VALUES = Object.freeze([
  'local',
  'UTC',
  'America/New_York',
  'America/Chicago',
  'America/Denver',
  'America/Los_Angeles',
]);

function definition(key, values, fallback, { multi = false } = {}) {
  return Object.freeze({
    key,
    values: Object.freeze([...values]),
    fallback,
    ...(multi ? { multi: true } : {}),
  });
}

export const PAGE_DEFAULT_DEFINITIONS = Object.freeze({
  [PROJECTS]: Object.freeze({
    view: definition('page_defaults.projects.view', ['grid', 'list'], 'grid'),
    gridStyle: definition('page_defaults.projects.grid_style', ['uncropped', 'cropped'], 'uncropped'),
    sort: definition('page_defaults.projects.sort', ['updated', 'created', 'title'], 'created'),
    order: definition('page_defaults.projects.order', ['asc', 'desc'], 'desc'),
    // Status, Project Type and Tag store complete selections. A stored scalar
    // resolves as the equivalent one-value selection; nothing is rewritten on
    // read.
    status: definition('page_defaults.projects.status', ['all'], 'all', { multi: true }),
    projectType: definition('page_defaults.projects.project_type', ['all'], 'all', { multi: true }),
    tag: definition('page_defaults.projects.tag', ['all'], 'all', { multi: true }),
  }),
  [RELEASES]: Object.freeze({
    sort: definition('page_defaults.releases.sort', ['planned', 'updated', 'created', 'title'], 'planned'),
    order: definition('page_defaults.releases.order', ['asc', 'desc'], 'asc'),
  }),
  [CALENDAR]: Object.freeze({
    view: definition('page_defaults.calendar.view', ['grid', 'list'], 'grid'),
    status: definition('page_defaults.calendar.status', ['all', 'planned', 'published'], 'all'),
    weekStart: definition('page_defaults.calendar.week_start', ['monday', 'sunday'], 'monday'),
  }),
  [PROJECT_ASSETS]: Object.freeze({
    view: definition('page_defaults.project_assets.view', ['grid', 'list'], 'grid'),
    gridStyle: definition('page_defaults.project_assets.grid_style', ['uncropped', 'cropped'], 'uncropped'),
    gridSize: definition('page_defaults.project_assets.grid_size', ['compact', 'default', 'large'], 'default'),
    listSize: definition('page_defaults.project_assets.list_size', ['compact', 'large'], 'large'),
    sort: definition('page_defaults.project_assets.sort', ['filename', 'modified', 'size', 'category'], 'filename'),
    order: definition('page_defaults.project_assets.order', ['asc', 'desc'], 'asc'),
    pageSize: definition(
      'page_defaults.project_assets.page_size',
      ['10', '25', '50', '100', '150', '200', 'all'],
      '25',
    ),
    extension: definition('page_defaults.project_assets.extension', ['all'], 'all', { multi: true }),
    tag: definition('page_defaults.project_assets.tag', ['all'], 'all', { multi: true }),
  }),
  [ASSET_VIEWER]: Object.freeze({
    view: definition('page_defaults.asset_viewer.view', ['grid', 'list'], ASSET_LIBRARY_DEFAULTS.view),
    gridStyle: definition('page_defaults.asset_viewer.grid_style', ['uncropped', 'cropped'], 'uncropped'),
    sort: definition(
      'page_defaults.asset_viewer.sort',
      ['filename', 'modified', 'size', 'category', 'project'],
      ASSET_LIBRARY_DEFAULTS.sort,
    ),
    order: definition('page_defaults.asset_viewer.order', ['asc', 'desc'], ASSET_LIBRARY_DEFAULTS.order),
    pageSize: definition(
      'page_defaults.asset_viewer.page_size',
      ASSET_LIBRARY_PAGE_SIZE_VALUES.map(String),
      String(ASSET_LIBRARY_DEFAULTS.pageSize),
    ),
    extension: definition('page_defaults.asset_viewer.extension', ['all'], 'all', { multi: true }),
    category: definition('page_defaults.asset_viewer.category', ['all'], 'all', { multi: true }),
    presence: definition('page_defaults.asset_viewer.presence', ['all', 'present', 'missing'], 'all'),
    tag: definition('page_defaults.asset_viewer.tag', ['all'], 'all', { multi: true }),
  }),
  [NEW_PROJECT]: Object.freeze({
    status: definition('page_defaults.new_project.status', [DEFAULT_PROJECT_STATUS], DEFAULT_PROJECT_STATUS),
    projectType: definition(
      'page_defaults.new_project.project_type',
      [DEFAULT_PROJECT_TYPE],
      DEFAULT_PROJECT_TYPE,
    ),
  }),
  [LOGS]: Object.freeze({
    level: definition('page_defaults.logs.level', ['', ...APPLICATION_LOG_LEVELS], ''),
    kind: definition('page_defaults.logs.kind', ['', 'activity', 'diagnostic'], ''),
    subsystem: definition('page_defaults.logs.subsystem', [''], ''),
    time: definition('page_defaults.logs.time', ['', 'hour', 'day', '7d', '30d'], ''),
    pageSize: definition('page_defaults.logs.page_size', LOGS_PAGE_SIZE_VALUES, '50'),
    timezone: definition('page_defaults.logs.timezone', LOGS_TIMEZONE_VALUES, 'local'),
    autoRefresh: definition('page_defaults.logs.auto_refresh', ['enabled', 'disabled'], 'enabled'),
  }),
  [BOOK_DETAIL]: Object.freeze({
    navigation: definition(
      'page_defaults.book_detail.navigation',
      ['expanded', 'collapsed'],
      'collapsed',
    ),
  }),
});

export class PageDefaultValidationError extends Error {
  constructor(errors) {
    super('Page default validation failed');
    this.name = 'PageDefaultValidationError';
    this.errors = errors;
  }
}

// The stored generation that fences the writes of each page's defaults
// (native/creatorcrate-native/src/persistence/defaults.rs).
const PAGE_DEFAULTS_GENERATION_KEYS = Object.freeze({
  [ASSET_VIEWER]: 'page_defaults_generation.asset_viewer',
  [PROJECTS]: 'page_defaults_generation.projects',
  [RELEASES]: 'page_defaults_generation.releases',
  [CALENDAR]: 'page_defaults_generation.calendar',
});

export class PageDefaultsGenerationConflictError extends Error {
  constructor({ page, expectedGeneration, currentGeneration }) {
    super('Page defaults changed since the request was prepared.');
    this.name = 'PageDefaultsGenerationConflictError';
    this.page = page;
    this.expectedGeneration = expectedGeneration;
    this.currentGeneration = currentGeneration;
  }
}

function invalid(errors) {
  throw new PageDefaultValidationError(errors);
}

function requirePageDefinition(page) {
  const pageDefinition = typeof page === 'string' && Object.hasOwn(PAGE_DEFAULT_DEFINITIONS, page)
    ? PAGE_DEFAULT_DEFINITIONS[page]
    : null;
  if (!pageDefinition) {
    invalid({ page: `Page "${page}" is not supported.` });
  }
  return pageDefinition;
}

function requireDefinition(page, option) {
  const pageDefinition = requirePageDefinition(page);
  if (typeof option !== 'string' || !Object.hasOwn(pageDefinition, option)) {
    invalid({ option: `Option "${option}" is not supported for page "${page}".` });
  }
  return pageDefinition[option];
}

/** The message of each submitted value of `page` that Core refused, by option, in the page's order. */
export function unsupportedValues(page, refused, values) {
  return Object.fromEntries(Object.keys(requirePageDefinition(page))
    .filter((option) => Object.hasOwn(refused ?? {}, `${page}.${option}`))
    .map((option) => [option, `Value "${values?.[option]}" is not supported for ${page}.${option}.`]));
}

/**
 * Submitted values in the form a saved default is told in: a selection as the
 * list of its distinct values, or `all`. Whether they are supported is Core's
 * to decide.
 */
export function presentSubmittedPageDefaults(page, values) {
  return Object.fromEntries(Object.entries(requirePageDefinition(page)).map(([option, definition]) => {
    const value = values?.[option];
    if (definition.multi !== true) return [option, value];
    const selected = [...new Set(Array.isArray(value) ? value : [value])];
    return [option, selected.length === 1 && selected[0] === 'all' ? 'all' : selected];
  }));
}

export function getPageDefaultOptionCatalogue(pageDefinition, optionCatalogue) {
  const source = Array.isArray(optionCatalogue) ? optionCatalogue : pageDefinition.values;
  const seen = new Set();

  return source.flatMap((candidate) => {
    const value = typeof candidate === 'string' ? candidate : candidate?.value;
    if (typeof value !== 'string' || seen.has(value)) return [];
    seen.add(value);
    return [{
      ...(candidate && typeof candidate === 'object' ? candidate : {}),
      value,
      label: typeof candidate === 'object' && typeof candidate?.label === 'string'
        ? candidate.label
        : null,
    }];
  });
}

function isValidValue(pageDefinition, value, optionCatalogue) {
  return typeof value === 'string'
    && getPageDefaultOptionCatalogue(pageDefinition, optionCatalogue)
      .some((candidate) => candidate.value === value);
}

function normalizeMultiValue(value, pageDefinition, optionCatalogue) {
  const values = Array.isArray(value) ? value : [value];
  const catalogue = getPageDefaultOptionCatalogue(pageDefinition, optionCatalogue);
  const allowedValues = new Set(catalogue.map((candidate) => candidate.value));
  const normalized = [...new Set(values)];

  if (normalized.length === 1 && normalized[0] === 'all') return 'all';
  if (normalized.length === 0
    || normalized.includes('all')
    || normalized.some((candidate) => typeof candidate !== 'string' || !allowedValues.has(candidate))) {
    return undefined;
  }

  return normalized;
}

function deserializeMultiValue(value) {
  if (typeof value !== 'string') return undefined;
  if (value === 'all') return 'all';

  try {
    const parsed = JSON.parse(value);
    return Array.isArray(parsed) ? parsed : value;
  } catch {
    return value;
  }
}

function normalizeValue(pageDefinition, value, optionCatalogue) {
  if (pageDefinition.multi === true) {
    return normalizeMultiValue(value, pageDefinition, optionCatalogue);
  }
  return isValidValue(pageDefinition, value, optionCatalogue) ? value : undefined;
}

function readStoredValue(pageDefinition, value) {
  return pageDefinition.multi === true
    ? deserializeMultiValue(value)
    : value;
}

function requireProjectId(context) {
  const projectId = context?.projectId;
  if (!Number.isInteger(projectId) || projectId <= 0) {
    invalid({ projectId: 'A valid project ID is required for project page defaults.' });
  }
  return projectId;
}

function getProjectId(context) {
  if (context === undefined) return undefined;
  return requireProjectId(context);
}

/**
 * The page defaults of one web request, over the Project option catalogues
 * CreatorCrate Core read for it: what pages show and resolve.
 */
export async function readRequestPageDefaults(req) {
  const { pageDefaultsService, projectOptionCatalogueService } = req.app.locals;
  return pageDefaultsService.withOptionCatalogues(await projectOptionCatalogueService.getCatalogues());
}

function parseGeneration(value, key) {
  if (value === undefined || value === null) return 0;
  const parsed = /^(0|[1-9]\d*)$/.test(value) ? Number(value) : Number.NaN;
  if (!Number.isSafeInteger(parsed)) throw new Error(`The defaults generation "${key}" is not a non-negative integer.`);
  return parsed;
}

/**
 * The saved defaults of the pages: what is stored, which of it is valid and
 * what is in effect, over `settings`; and their changes, which CreatorCrate
 * Core alone checks, decides and writes.
 *
 * @param {object} deps
 * @param {{ getValue: Function, getPageOption?: Function, getPageScope?: Function, refresh?: Function }} deps.settings
 *   the stored settings (src/native/request-settings.js); a project's own are
 *   read only through the optional ones
 * @param {object} [deps.changes] - src/native/catalogue-changes.js
 * @param {object} [deps.projectOptionCatalogueService] - the option
 *   catalogues, read synchronously
 */
export function createPageDefaultsService({ settings, changes = null, projectOptionCatalogueService } = {}) {
  if (typeof settings?.getValue !== 'function') {
    throw new Error('createPageDefaultsService requires a settings dependency.');
  }
  if (projectOptionCatalogueService
    && (typeof projectOptionCatalogueService.getStatusCatalogue !== 'function'
      || typeof projectOptionCatalogueService.getProjectTypeCatalogue !== 'function')) {
    throw new Error('createPageDefaultsService received an invalid projectOptionCatalogueService dependency.');
  }

  function getLiveOptionCatalogue(page, option) {
    if (!projectOptionCatalogueService) return undefined;

    if (page === NEW_PROJECT && option === 'status') {
      return projectOptionCatalogueService.getStatusCatalogue();
    }
    if (page === NEW_PROJECT && option === 'projectType') {
      return projectOptionCatalogueService.getProjectTypeCatalogue();
    }
    if (page === PROJECTS && option === 'status') {
      return [
        { value: 'all', label: 'All active' },
        ...projectOptionCatalogueService.getStatusCatalogue()
          .filter(({ value }) => value !== ARCHIVED_PROJECT_STATUS),
        SYSTEM_ARCHIVED_PROJECT_FILTER_OPTION,
      ];
    }
    if (page === PROJECTS && option === 'projectType') {
      return [{ value: 'all', label: 'All types' }, ...projectOptionCatalogueService.getProjectTypeCatalogue()];
    }
    return undefined;
  }

  function resolveOptionCatalogue(page, option, optionCatalogue) {
    return optionCatalogue ?? getLiveOptionCatalogue(page, option);
  }

  function getOptionCatalogue(page, option, optionCatalogue) {
    return getPageDefaultOptionCatalogue(
      requireDefinition(page, option),
      resolveOptionCatalogue(page, option, optionCatalogue),
    );
  }

  function requireProjectSettings() {
    if (typeof settings.getPageOption !== 'function' || typeof settings.getPageScope !== 'function') {
      throw new Error('createPageDefaultsService requires settings with the page defaults of projects.');
    }
    return settings;
  }

  function getSavedDefault(page, option, optionCatalogue) {
    const pageDefinition = requireDefinition(page, option);
    const storedValue = readStoredValue(pageDefinition, settings.getValue(pageDefinition.key));
    const value = normalizeValue(
      pageDefinition, storedValue, resolveOptionCatalogue(page, option, optionCatalogue),
    );
    return value;
  }

  function getFallback(page, option) {
    return requireDefinition(page, option).fallback;
  }

  function resolveGlobalDefault(page, option, optionCatalogue) {
    const pageDefinition = requireDefinition(page, option);
    const savedValue = readStoredValue(pageDefinition, settings.getValue(pageDefinition.key));
    return normalizeValue(
      pageDefinition, savedValue, resolveOptionCatalogue(page, option, optionCatalogue),
    )
      ?? pageDefinition.fallback;
  }

  function resolveProjectDefault(page, option, optionCatalogue, context) {
    const pageDefinition = requireDefinition(page, option);
    const projectId = requireProjectId(context);
    const projectValue = readStoredValue(
      pageDefinition,
      requireProjectSettings().getPageOption(projectId, page, option),
    );

    const resolvedCatalogue = resolveOptionCatalogue(page, option, optionCatalogue);
    return normalizeValue(pageDefinition, projectValue, resolvedCatalogue)
      ?? resolveGlobalDefault(page, option, resolvedCatalogue);
  }

  function resolve(page, option, explicitValue, optionCatalogue, context) {
    const pageDefinition = requireDefinition(page, option);
    const projectId = getProjectId(context);

    const normalizedExplicitValue = normalizeValue(
      pageDefinition,
      explicitValue,
      resolveOptionCatalogue(page, option, optionCatalogue),
    );
    if (normalizedExplicitValue !== undefined) {
      return normalizedExplicitValue;
    }

    if (explicitValue !== undefined) {
      return pageDefinition.fallback;
    }

    if (projectId === undefined || getPageDefaultScope(page, context) === 'global') {
      return resolveGlobalDefault(page, option, optionCatalogue);
    }

    return resolveProjectDefault(page, option, optionCatalogue, context);
  }

  function resolvePageDefaults(page, query = {}, optionCatalogues = {}, context) {
    const pageDefinition = requirePageDefinition(page);
    const rawQuery = query && typeof query === 'object' ? query : {};

    return Object.fromEntries(
      Object.keys(pageDefinition).map((option) => [
        option,
        resolve(page, option, rawQuery[option], optionCatalogues?.[option], context),
      ])
    );
  }

  function resolveGlobalPageDefaults(page, optionCatalogues = {}) {
    const pageDefinition = requirePageDefinition(page);
    return Object.fromEntries(
      Object.keys(pageDefinition).map((option) => [
        option,
        resolveGlobalDefault(page, option, optionCatalogues?.[option]),
      ])
    );
  }

  function resolveProjectPageDefaults(page, optionCatalogues = {}, context) {
    const pageDefinition = requirePageDefinition(page);
    requireProjectId(context);

    return Object.fromEntries(
      Object.keys(pageDefinition).map((option) => [
        option,
        resolveProjectDefault(page, option, optionCatalogues?.[option], context),
      ])
    );
  }

  function getPageDefaultScope(page, context) {
    requirePageDefinition(page);
    const projectId = requireProjectId(context);
    const storedScope = requireProjectSettings().getPageScope(projectId, page);
    return PAGE_DEFAULT_SCOPES.includes(storedScope) ? storedScope : 'global';
  }

  function describeStoredOption(pageDefinition, storedValue, optionCatalogue) {
    // Presence is key/row existence, never a comparison with the fallback:
    // a stored '' or a stored fallback-equal value is still a saved default,
    // and a retained invalid value is reported as stored but not valid.
    const stored = storedValue !== undefined && storedValue !== null;
    return {
      stored,
      valid: stored && normalizeValue(
        pageDefinition, readStoredValue(pageDefinition, storedValue), optionCatalogue,
      ) !== undefined,
    };
  }

  /**
   * Read-only saved-state metadata for one page. With a project context it
   * also reports that project's persisted scope, its stored overrides, and
   * where each option's effective default comes from, mirroring resolve().
   */
  function describeSavedDefaults(page, optionCatalogues = {}, context) {
    const pageDefinition = requirePageDefinition(page);
    const projectId = getProjectId(context);
    const own = projectId === undefined ? null : requireProjectSettings();
    const storedScope = own ? own.getPageScope(projectId, page) : undefined;
    const activeScope = PAGE_DEFAULT_SCOPES.includes(storedScope) ? storedScope : 'global';
    const projectActive = own !== null && activeScope === 'project';
    const options = {};

    for (const option of Object.keys(pageDefinition)) {
      const definition = pageDefinition[option];
      const optionCatalogue = resolveOptionCatalogue(page, option, optionCatalogues?.[option]);
      const globalState = describeStoredOption(
        definition, settings.getValue(definition.key), optionCatalogue,
      );
      const projectState = own
        ? describeStoredOption(definition, own.getPageOption(projectId, page, option), optionCatalogue)
        : null;
      let source = globalState.valid ? 'global' : 'fallback';
      if (projectActive && projectState.valid) source = 'project';

      options[option] = {
        global: globalState,
        ...(projectState ? { project: projectState } : {}),
        source,
      };
    }

    const states = Object.values(options);
    const globalSummary = {
      saved: states.some((state) => state.global.stored),
      invalid: states.some((state) => state.global.stored && !state.global.valid),
      active: !projectActive,
    };
    let projectSummary = null;
    if (own) {
      const overridden = states.filter((state) => state.source === 'project').length;
      projectSummary = {
        projectId,
        storedScope: storedScope ?? null,
        active: projectActive,
        saved: states.some((state) => state.project.stored),
        invalid: states.some((state) => state.project.stored && !state.project.valid),
        // Which options the active defaults take from Global (or the
        // fallback): all of them while Global is active.
        inheritance: !projectActive || overridden === 0
          ? 'full'
          : (overridden === states.length ? 'none' : 'partial'),
      };
    }

    return {
      page,
      activeScope,
      hasSavedDefaults: globalSummary.saved || Boolean(projectSummary?.saved),
      global: globalSummary,
      ...(projectSummary ? { project: projectSummary } : {}),
      options,
    };
  }

  /** The page's current defaults generation (0 before any write). */
  function getMutationGeneration(page) {
    requirePageDefinition(page);
    const key = PAGE_DEFAULTS_GENERATION_KEYS[page];
    if (!key) throw new Error(`Page "${page}" has no defaults mutation generation.`);
    return parseGeneration(settings.getValue(key), key);
  }

  // Core's refusal of a change to `page`, in this service's terms. What was
  // read before the change was asked for is outdated by what refused it.
  async function presented(error, page, values, expectedGeneration) {
    if (!(error instanceof CatalogueChangeRefusal)) return error;
    if (error.code === 'PAGE_DEFAULTS_INVALID') return new PageDefaultValidationError(unsupportedValues(page, error.fields, values));
    if (error.code === 'DEFAULTS_GENERATION_CONFLICT') {
      await settings.refresh();
      return new PageDefaultsGenerationConflictError({
        page,
        expectedGeneration: Number.isSafeInteger(expectedGeneration) ? expectedGeneration : null,
        currentGeneration: Number(error.fields.generation),
      });
    }
    return error;
  }

  /**
   * Saves every option of a page's defaults, one transaction. A page with a
   * generation is saved only from `expectedGeneration`, else this throws
   * PageDefaultsGenerationConflictError. With a project context the values are
   * those of `scope`, whose use by that project begins with the save. Resolves
   * with `{ generation, changed }` once committed; what is read of the
   * defaults afterwards is read anew.
   */
  async function savePageDefaults(page, values, { expectedGeneration, scope, projectId } = {}) {
    requirePageDefinition(page);
    let saved;
    try {
      saved = await changes.savePageDefaults(page, values, { expected: expectedGeneration, project: projectId, scope });
    } catch (error) {
      throw await presented(error, page, values, expectedGeneration);
    }
    await settings.refresh();
    return saved;
  }

  /**
   * Deletes the page's saved Global defaults, only its own recognized keys,
   * fenced as a save is: `{ generation, reset }`. Project overrides, scopes and
   * every other setting stay.
   */
  async function resetGlobalPageDefaults(page, { expectedGeneration } = {}) {
    requirePageDefinition(page);
    let done;
    try {
      done = await changes.resetPageDefaults(page, { expected: expectedGeneration });
    } catch (error) {
      throw await presented(error, page, {}, expectedGeneration);
    }
    await settings.refresh();
    return {
      generation: done.generation,
      reset: { page, scope: 'global', changed: done.changed, deletedOptions: done.deleted },
    };
  }

  /**
   * Deletes one project's overrides for the page and restores Global as its
   * active scope. Global defaults and other projects are untouched. This is a
   * reset, not a scope switch.
   */
  async function resetProjectPageDefaults(page, context) {
    requirePageDefinition(page);
    const projectId = requireProjectId(context);
    const done = await changes.resetPageDefaults(page, { project: projectId });
    await settings.refresh();
    return {
      page,
      scope: 'project',
      projectId,
      changed: done.changed,
      deletedOptions: done.deleted,
      previousScope: done.previous_scope,
      activeScope: 'global',
      scopeChanged: done.previous_scope !== 'global',
    };
  }

  /**
   * Makes one project's stored Global or Project-only defaults active without
   * saving any option value; a repeat writes nothing.
   */
  async function activatePageDefaultScope(page, targetScope, context) {
    requirePageDefinition(page);
    const projectId = requireProjectId(context);
    const { previous_scope: previousScope, active_scope: activeScope } = await changes.activatePageScope(page, projectId, targetScope);
    await settings.refresh();
    return { page, projectId, previousScope, activeScope, changed: previousScope !== activeScope };
  }

  return {
    /** The same defaults over catalogues already read: `{ status, projectType }`. */
    withOptionCatalogues(catalogues) {
      return createPageDefaultsService({
        settings,
        changes,
        projectOptionCatalogueService: {
          getStatusCatalogue: () => catalogues.status,
          getProjectTypeCatalogue: () => catalogues.projectType,
        },
      });
    },
    getOptionCatalogue,
    getSavedDefault,
    getFallback,
    resolve,
    resolvePageDefaults,
    resolveGlobalPageDefaults,
    resolveProjectPageDefaults,
    getPageDefaultScope,
    describeSavedDefaults,
    getMutationGeneration,
    savePageDefaults,
    resetGlobalPageDefaults,
    resetProjectPageDefaults,
    activatePageDefaultScope,
  };
}
