/**
 * Workflow query service — read-only composition for the dashboard and the
 * project workspace.
 *
 * This is the single read source for the dashboard route and the project
 * detail route. It composes data from the existing repositories so routes
 * never query the database directly and never duplicate SQL aggregation or
 * workflow state.
 *
 * Conventions:
 *   - All composed lists are bounded via the `limits` option so a busy
 *     CreatorCrate does not materialize unbounded result sets.
 *   - "Active" releases mean unpublished and archived_at IS NULL. Published
 *     and archived releases are not surfaced in attention lists. Releases whose
 *     parent project
 *     has been archived are also hidden from the dashboard attention lists
 *     because mutations reject archived parents.
 *   - Today is a single application-local date (YYYY-MM-DD) computed by
 *     `getLocalTodayIso` for date-sensitive Release queries. Tests and route
 *     callers can override the value via the relevant query option.
 *   - Methods never throw for empty databases — empty arrays and zero counts
 *     are returned so templates can render safe empty states.
 */

import { createSocialPrepSettingsService } from './social-prep-settings-service.js';
import { buildReleaseSocialPrepPresentation } from './release-social-prep-presenter.js';
import { requestSettings } from '../native/request-settings.js';
import { PRIMARY_IMAGE_PROVENANCE } from './project-primary-image-service.js';
import {
  AUTO_RENAME_UNAVAILABLE_REASONS,
  createAssetBrowserPreferenceService,
} from './asset-browser-preference-service.js';
import { classifyPreviewable } from './preview-service.js';
import { buildPrimaryImageModelForAsset } from './primary-image-presenter.js';
import {
  buildAssetLocationLabel,
  buildAssetOriginalUrl,
  buildAssetPreviewModel,
  buildAssetViewerUrl,
  buildDisplayFilename,
  buildPreviewAltText,
  formatFileSize,
} from './asset-presentation.js';
import {
  buildProjectOptionPresentation,
  presentProjectOptions,
} from './project-option-presenter.js';
import { PAGE_DEFAULT_DEFINITIONS } from './page-defaults-service.js';
import { buildAssetLibraryUrl } from '../routes/asset-library-query.js';
import { formatLocalDate, formatLocalTime, getLocalTodayIso } from '../util/date.js';
import { isProjectArchived } from './project-state.js';
import { supportsImageDimensionInspection } from './asset-workflow-metadata-service.js';
import { createProcessingConcurrencyService } from './processing-concurrency-service.js';
import { createProjectImageSettingsService } from './project-image-settings-service.js';
import { projectImagePresentationPolicy } from './project-image-policy.js';

const DEFAULT_LIMITS = Object.freeze({
  // Project workspace sections
  activeReleases: 5,
  recentReleases: 5,
});

const DASHBOARD_LIMITS = Object.freeze({
  needsDate: 10,
  laterReleases: 5,
  recentlyPublished: 4,
  projects: 50,
  openDays: 3,
});
const DASHBOARD_STRIP_DAYS = 14;
const DASHBOARD_SCHEDULE_GROUPS = Object.freeze([
  Object.freeze({ id: 'overdue', label: 'Overdue', viewAllHref: '/releases?schedule=overdue' }),
  Object.freeze({ id: 'today', label: 'Today', viewAllHref: '/releases?schedule=today' }),
  Object.freeze({ id: 'next7', label: 'Next 7 days', viewAllHref: '/releases?schedule=upcoming' }),
  Object.freeze({ id: 'later', label: 'Later', viewAllHref: '/releases?schedule=upcoming' }),
]);
const DASHBOARD_WEEK_STARTS = PAGE_DEFAULT_DEFINITIONS.calendar.weekStart.values;

const ASSET_BROWSER_DEFAULT_PAGE_SIZE = 25;
const ASSET_BROWSER_MAX_PAGE_SIZE = 200;
const ASSET_BROWSER_SEARCH_MAX_LENGTH = 128;
const ASSET_BROWSER_ORDERING = 'a.filename COLLATE NOCASE ASC, a.id ASC';
// Dimension probes perform only small positional header reads. A shared
// 16-slot I/O pool overlaps filesystem latency while keeping View All and
// concurrent requests from producing a file-descriptor spike.
const IMAGE_DIMENSION_IO_CONCURRENCY = 16;

const ASSET_LIBRARY_SORT_OPTIONS = Object.freeze([
  { value: 'filename', label: 'Filename' },
  { value: 'modified', label: 'Modified' },
  { value: 'size', label: 'Size' },
  { value: 'category', label: 'Category' },
  { value: 'project', label: 'Project' },
]);

const ASSET_LIBRARY_PRESENCE_OPTIONS = Object.freeze([
  { value: 'all', label: 'All assets' },
  { value: 'present', label: 'Present' },
  { value: 'missing', label: 'Missing' },
]);

const ASSET_LIBRARY_USAGE_OPTIONS = Object.freeze([
  { value: 'all', label: 'All assets' },
  { value: 'used', label: 'Used in releases' },
  { value: 'unused', label: 'Not used in releases' },
]);

const ASSET_LIBRARY_VIEW_OPTIONS = Object.freeze([
  { value: 'grid', label: 'Grid' },
  { value: 'list', label: 'List' },
]);

/**
 * Canonical asset-browser/viewer query context keys, including `view`
 * (list/grid presentation) so it round-trips through every generated
 * browser/viewer URL exactly like the other filter/sort/pagination fields.
 */
const ASSET_BROWSER_CONTEXT_KEYS = ['category', 'tag', 'search', 'extension', 'presence', 'usage', 'sort', 'order', 'page', 'pageSize', 'view'];

const ASSET_CATEGORY_SELECTIONS = Object.freeze({
  IMPLICIT_ALL: 'implicit-all',
  EXPLICIT_ALL: 'explicit-all',
  EXPLICIT_SPECIFIC: 'explicit-specific',
  EXPLICIT_UNCATEGORIZED: 'explicit-uncategorized',
  INVALID_AS_ALL: 'invalid-as-all',
});

function inferAssetCategorySelection(value) {
  if (value === 'all') return ASSET_CATEGORY_SELECTIONS.EXPLICIT_ALL;
  if (value === 'uncategorized') return ASSET_CATEGORY_SELECTIONS.EXPLICIT_UNCATEGORIZED;
  if (typeof value === 'number' && Number.isSafeInteger(value) && value > 0) {
    return ASSET_CATEGORY_SELECTIONS.EXPLICIT_SPECIFIC;
  }
  if (typeof value === 'string' && /^[1-9]\d*$/.test(value)) {
    return ASSET_CATEGORY_SELECTIONS.EXPLICIT_SPECIFIC;
  }
  return ASSET_CATEGORY_SELECTIONS.INVALID_AS_ALL;
}

function hasOwn(object, key) {
  return Object.prototype.hasOwnProperty.call(object, key);
}

function appendCanonicalAssetBrowserParam(query, key, value) {
  if ((key === 'tag' || key === 'extension') && Array.isArray(value)) {
    const values = value
      .filter((item) => item !== undefined && item !== null && item !== '')
      .map((item) => String(item));
    if (values.length > 0) query[key] = values;
    return;
  }

  if (value === undefined || value === null || value === '') return;
  const normalized = String(value);
  if (key === 'presence' && normalized === 'all') return;
  if (key === 'usage' && normalized === 'all') return;
  if (key === 'sort' && normalized === 'filename') return;
  if (key === 'order' && normalized === 'asc') return;
  if (key === 'page' && normalized === '1') return;
  if (key === 'pageSize' && normalized === String(ASSET_BROWSER_DEFAULT_PAGE_SIZE)) return;
  if (key === 'view' && normalized === 'grid') return;
  query[key] = normalized;
}

export const ASSET_BROWSER_SORT_VALUES = Object.freeze(['filename', 'modified', 'size', 'category']);

export function buildAssetBrowserQueryString(query = {}) {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    const values = Array.isArray(value) ? value : [value];
    for (const item of values) {
      if (item !== undefined && item !== null && item !== '') {
        params.append(key, String(item));
      }
    }
  }
  return params.toString();
}

/**
 * Build the canonical browser/viewer query from normalized context.
 *
 * `categorySelection` and `queryWasNonBare` are internal context metadata;
 * they affect whether an All category must remain explicit but are never
 * serialized as query parameters or form fields.
 */
export function buildCanonicalAssetBrowserQuery(context = {}, page, overrides = {}) {
  const effectivePage = hasOwn(overrides, 'page')
    ? overrides.page
    : (page === undefined ? context.page : page);
  const nonCategoryQuery = {};

  for (const key of ASSET_BROWSER_CONTEXT_KEYS.slice(1)) {
    const value = key === 'page'
      ? effectivePage
      : (hasOwn(overrides, key) ? overrides[key] : context[key]);
    appendCanonicalAssetBrowserParam(nonCategoryQuery, key, value);
  }

  const categoryWasOverridden = hasOwn(overrides, 'category');
  const category = categoryWasOverridden ? overrides.category : context.category;
  const categorySelection = categoryWasOverridden
    ? inferAssetCategorySelection(category)
    : (context.categorySelection || (
      context.categoryWasSupplied
        ? inferAssetCategorySelection(category)
        : ASSET_CATEGORY_SELECTIONS.IMPLICIT_ALL
    ));

  const categoryIsAll = category === undefined || category === null || category === '' || category === 'all';
  const retainExplicitAll = categoryIsAll && (
    categorySelection === ASSET_CATEGORY_SELECTIONS.EXPLICIT_ALL
    || categorySelection === ASSET_CATEGORY_SELECTIONS.INVALID_AS_ALL
    || (
      categorySelection === ASSET_CATEGORY_SELECTIONS.IMPLICIT_ALL
      && context.queryWasNonBare === true
      && Object.keys(nonCategoryQuery).length === 0
    )
  );

  const query = {};
  if (categoryIsAll) {
    if (retainExplicitAll) query.category = 'all';
  } else {
    appendCanonicalAssetBrowserParam(query, 'category', category);
  }
  Object.assign(query, nonCategoryQuery);
  return query;
}

function buildAssetBrowserFilters(context) {
  const filters = {
    search: context.search,
    extension: context.extension,
    presence: context.presence,
    usage: context.usage,
    category: context.category,
    sort: context.sort,
    order: context.order,
    view: context.view,
  };
  const selectedTags = Array.isArray(context.tag) ? context.tag : [context.tag];
  if (selectedTags.some((tag) => tag !== null && tag !== undefined)) {
    filters.tags = selectedTags;
  }
  return filters;
}

/**
 * The application-local calendar date used as the default dashboard
 * boundary. Tests and route callers can override this via the `today`
 * option on {@link getDashboardData} so date classification never depends
 * on the system clock or the OS timezone offset.
 */
function defaultToday() {
  return getLocalTodayIso();
}

function mergeLimits(options) {
  return { ...DEFAULT_LIMITS, ...(options?.limits || {}) };
}

function buildSelectedOptions(definitions, selectedValue) {
  return definitions.map(({ value, label }) => ({
    value,
    label,
    selected: value === selectedValue,
  }));
}

function compareProjectOptions(left, right) {
  const leftTitle = left.title.toLowerCase();
  const rightTitle = right.title.toLowerCase();
  if (leftTitle < rightTitle) return -1;
  if (leftTitle > rightTitle) return 1;
  return left.id - right.id;
}

function buildAssetLibraryCategoryOptions(defaults, selectedValues) {
  const enabledCategories = defaults
    .filter((category) => category.enabled === 1 || category.enabled === true)
    .slice()
    .sort((left, right) => (
      left.display_order - right.display_order || left.id - right.id
    ));

  return [
    {
      value: 'all',
      label: 'All categories',
      selected: selectedValues.length === 0,
    },
    {
      value: 'uncategorized',
      label: 'Uncategorized',
      selected: selectedValues.includes('uncategorized'),
    },
    ...enabledCategories.map((category) => ({
      value: category.directory_slug,
      label: category.display_name,
      selected: selectedValues.includes(category.directory_slug),
    })),
  ];
}

function readAssetLibrarySelection(input, pluralKey, singularKey) {
  return hasOwn(input, pluralKey) ? input[pluralKey] : input[singularKey];
}

function normalizeAssetLibraryTagSelection(value, tagCatalog) {
  const availableIds = new Set(tagCatalog.map((tag) => tag.id));
  const values = value === undefined || value === null
    ? []
    : (Array.isArray(value) ? value : [value]);
  const selected = new Set();

  for (const candidate of values) {
    const normalized = typeof candidate === 'number'
      ? candidate
      : (typeof candidate === 'string' && /^[1-9]\d*$/.test(candidate) ? Number(candidate) : null);
    if (Number.isSafeInteger(normalized) && normalized > 0 && availableIds.has(normalized)) {
      selected.add(normalized);
    }
  }

  return [...selected].sort((left, right) => left - right);
}

// Express parses a repeated query key into an array; a single key stays a
// scalar. Either form becomes a flat value list (absent → []).
function toQueryValueList(value) {
  if (value === undefined || value === null) return [];
  return Array.isArray(value) ? value : [value];
}

function readAssetLibraryProjectSelection(input) {
  if (hasOwn(input, 'projectIds') && input.projectIds !== undefined) return input.projectIds;
  return input.projectId;
}

/**
 * Normalize selected owning-Project IDs with the strict positive-integer
 * policy. IDs are deliberately not pruned against the active catalogue:
 * an unknown or archived ID stays a restriction that matches no active
 * assets, so it can never broaden results.
 */
function normalizeAssetLibraryProjectSelection(value) {
  const values = value === undefined || value === null
    ? []
    : (Array.isArray(value) ? value : [value]);
  const selected = new Set();

  for (const candidate of values) {
    const normalized = typeof candidate === 'number'
      ? candidate
      : (typeof candidate === 'string' && /^[1-9]\d*$/.test(candidate) ? Number(candidate) : null);
    if (Number.isSafeInteger(normalized) && normalized > 0) selected.add(normalized);
  }

  return [...selected].sort((left, right) => left - right);
}

function normalizeAssetLibraryStringSelection(
  value,
  availableValues,
  { allowUncategorized = false, stripLeadingDot = false } = {},
) {
  const values = value === undefined || value === null
    ? []
    : (Array.isArray(value) ? value : [value]);
  const selected = new Set();

  for (const candidate of values) {
    if (typeof candidate !== 'string') continue;
    const trimmed = candidate.trim();
    const normalized = stripLeadingDot
      ? trimmed.replace(/^\./, '').toLowerCase()
      : trimmed;
    if (normalized === '' || normalized === 'all' || normalized.startsWith('.')) continue;
    if (allowUncategorized && normalized === 'uncategorized') {
      selected.add(normalized);
    } else if (availableValues.has(normalized)) {
      selected.add(normalized);
    }
  }

  return [...selected].sort((left, right) => (
    left < right ? -1 : left > right ? 1 : 0
  ));
}

function isLeapYear(year) {
  return (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
}

// Dashboard date arithmetic works on calendar dates anchored at UTC midnight,
// so day differences never depend on elapsed hours across a DST transition.
const MILLISECONDS_PER_DAY = 24 * 60 * 60 * 1000;

function isoDateToUtcMs(isoDate) {
  const [year, month, day] = isoDate.split('-').map(Number);
  return Date.UTC(year, month - 1, day);
}

function addCalendarDays(isoDate, days) {
  return new Date(isoDateToUtcMs(isoDate) + days * MILLISECONDS_PER_DAY).toISOString().slice(0, 10);
}

function calendarDaysBetween(fromIsoDate, toIsoDate) {
  return Math.round((isoDateToUtcMs(toIsoDate) - isoDateToUtcMs(fromIsoDate)) / MILLISECONDS_PER_DAY);
}

function startOfCalendarWeek(isoDate, weekStart) {
  const weekday = new Date(isoDateToUtcMs(isoDate)).getUTCDay();
  const offset = weekStart === 'sunday' ? weekday : (weekday + 6) % 7;
  return addCalendarDays(isoDate, -offset);
}

/**
 * Application-local creation date of a SQLite `datetime('now')` UTC
 * timestamp. Near local midnight the UTC date differs from the local one, so
 * the stored date prefix cannot be used directly.
 */
function sqliteUtcTimestampToLocalDate(value) {
  if (typeof value !== 'string' || value.length === 0) return null;
  const normalized = value.includes('T') ? value : value.replace(' ', 'T');
  const date = new Date(/(?:Z|[+-]\d{2}:\d{2})$/.test(normalized) ? normalized : `${normalized}Z`);
  return Number.isNaN(date.getTime()) ? null : formatLocalDate(date);
}

// Clamped at zero: a creation timestamp ahead of the supplied today (clock
// skew or an injected past date) is treated as created today.
function ageInCalendarDays(createdAt, today) {
  const createdDate = sqliteUtcTimestampToLocalDate(createdAt);
  return createdDate ? Math.max(0, calendarDaysBetween(createdDate, today)) : null;
}

function calendarMonthHref(isoDate) {
  return `/calendar?month=${isoDate.slice(0, 7)}`;
}

/**
 * Shared static primary-image eligibility predicate for ordinary images and
 * the asset viewer. KRA eligibility is intentionally opt-in via the confirmed
 * merged quality so list queries never probe archives.
 *
 * @param {object|null|undefined} asset
 * @param {{ kritaQuality?: string }} [options]
 * @returns {boolean}
 */
export function isPrimaryImageAssetUsable(asset, { kritaQuality = null } = {}) {
  const classification = asset ? classifyPreviewable(asset) : null;
  if (!asset || !asset.is_present || classification?.supported !== true) return false;
  if (classification.kind === 'image') return true;
  return classification.kind === 'krita'
    && classification.extension === 'kra'
    && kritaQuality === 'merged';
}

/**
 * @param {object} deps
 * @param {object} [deps.projectOptionCatalogueService] — required by the
 *   cross-project Asset Viewer page model
 * @param {object} [deps.assetWorkflowMetadataService] — source image metadata
 *   reader used for post-canonicalization Asset Viewer grid enrichment
 * @param {object} [deps.pageDefaultsService] — source of the saved Calendar
 *   week start used by the Dashboard strip when a caller does not supply one
 */
export function createWorkflowQueryService({
  catalogueReads,
  projectOptionCatalogueService,
  assetWorkflowMetadataService,
  assetBrowserPreferenceService: injectedAssetBrowserPreferenceService,
  socialPrepSettingsService: injectedSocialPrepSettingsService,
  pageDefaultsService,
  imageDimensionConcurrencyService: injectedImageDimensionConcurrencyService,
  projectImageSettingsService: injectedProjectImageSettingsService,
}) {
  const imageSettings = injectedProjectImageSettingsService ?? createProjectImageSettingsService({ settings: requestSettings });
  const imageFingerprint = () => imageSettings.getPresentationPolicy?.()
    ?? projectImagePresentationPolicy(imageSettings.getPolicy());
  const presentAssetPreview = (asset, fingerprint = imageFingerprint()) =>
    buildAssetPreviewModel(asset, fingerprint);
  if (!catalogueReads) throw new TypeError('createWorkflowQueryService requires the catalogue reads of CreatorCrate Core.');
  const socialPrepSettingsService = injectedSocialPrepSettingsService
    ?? createSocialPrepSettingsService({ settings: requestSettings });
  const assetBrowserPreferenceService = injectedAssetBrowserPreferenceService
    ?? createAssetBrowserPreferenceService({
      settings: requestSettings,
      reads: catalogueReads.projects,
    });
  const imageDimensionConcurrencyService = injectedImageDimensionConcurrencyService
    ?? createProcessingConcurrencyService({ concurrency: IMAGE_DIMENSION_IO_CONCURRENCY });

  function formatAssetModified(value, clockFormat = '24h') {
    if (typeof value !== 'string' || value.length === 0) return '\u2014';
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) return '\u2014';
    return `${formatLocalDate(date)} ${formatLocalTime(date, clockFormat)}`;
  }

  async function enrichAssetLibraryImageDimensions(assets, options = {}) {
    if (!Array.isArray(assets) || assets.length === 0) return [];

    return imageDimensionConcurrencyService.mapBounded(assets, async (asset) => {
      let dimensions = null;

      if ((asset.is_present === 1 || asset.is_present === true)
        && supportsImageDimensionInspection(asset)
        && typeof assetWorkflowMetadataService?.getImageDimensions === 'function') {
        try {
          dimensions = await assetWorkflowMetadataService.getImageDimensions(asset, options.project);
        } catch {
          dimensions = null;
        }
      }

      const hasDimensions = Number.isInteger(dimensions?.width)
        && dimensions.width > 0
        && Number.isInteger(dimensions?.height)
        && dimensions.height > 0;

      return {
        ...asset,
        formattedDimensions: hasDimensions
          ? `${dimensions.width} \u00d7 ${dimensions.height}`
          : '\u2014',
      };
    });
  }

  async function buildAssetLibraryProjectOptionPresentation() {
    if (typeof projectOptionCatalogueService?.getCatalogues !== 'function') {
      throw new Error('Asset Library queries require a projectOptionCatalogueService dependency.');
    }
    return buildProjectOptionPresentation(await projectOptionCatalogueService.getCatalogues());
  }

  function attachAssetInformationPresentation(assets, projectOptionPresentation, clockFormat = '24h') {
    if (!Array.isArray(assets) || assets.length === 0) return [];

    return assets.map((asset) => {
      const projectOptions = presentProjectOptions({
        status: asset.project_status,
        project_type: asset.project_type,
      }, projectOptionPresentation);

      return {
        ...asset,
        projectStatusOption: projectOptions.projectStatusOption,
        projectTypeOption: projectOptions.projectTypeOption,
        formattedSize: formatFileSize(asset.size_bytes),
        formattedModified: formatAssetModified(asset.modified_at, clockFormat),
      };
    });
  }

  /**
   * Prepare Project Assets rows for the shared Asset Information renderer.
   * The outer `tags` property remains the directly assigned Project Assets
   * value; `effectiveTags` uses the cross-project Asset Viewer semantics.
   */
  async function enrichProjectAssetInformationAssets(project, assets, options = {}) {
    if (!Array.isArray(assets) || assets.length === 0) return [];

    const projectOptionPresentation = options.projectOptionPresentation
      ?? await buildAssetLibraryProjectOptionPresentation();
    // The rows carry their releases and effective tags from the read that
    // answered them, so the page describes one snapshot.
    const normalizedAssets = assets.map((asset) => ({
      ...asset,
      project_title: asset.project_title ?? project?.title ?? null,
      project_status: asset.project_status ?? project?.status ?? null,
      project_type: asset.project_type ?? project?.project_type ?? null,
      category_display_name: asset.category_display_name ?? asset.category?.displayName ?? null,
      category_enabled: asset.category_enabled ?? asset.category?.enabled ?? null,
      release_titles: releaseTitlesOf(asset.release_usage ?? []),
    }));
    const presentedAssets = attachAssetInformationPresentation(
      normalizedAssets,
      projectOptionPresentation,
      options.clockFormat,
    );
    const dimensionedAssets = options.includeImageDimensions === false
      ? presentedAssets
      : await enrichAssetLibraryImageDimensions(presentedAssets, { project });

    return dimensionedAssets.map((asset) => ({ ...asset, effectiveTags: asset.effectiveTags ?? [] }));
  }

  /**
   * Saved Calendar week start, used when the Dashboard caller does not supply
   * one, so the strip and the Calendar page share a single preference.
   */
  function resolveDashboardWeekStart(requested) {
    if (DASHBOARD_WEEK_STARTS.includes(requested)) return requested;
    const saved = pageDefaultsService?.resolvePageDefaults?.('calendar')?.weekStart;
    return DASHBOARD_WEEK_STARTS.includes(saved) ? saved : PAGE_DEFAULT_DEFINITIONS.calendar.weekStart.fallback;
  }

  function presentDashboardNextRelease(summary, today) {
    const undatedCount = summary?.undated_count ?? 0;
    if (summary?.next_release_id == null) {
      return {
        state: undatedCount > 0 ? 'undated' : 'none',
        releaseId: null,
        title: null,
        plannedDate: null,
        plannedTime: null,
        daysLate: null,
        undatedCount,
      };
    }
    const plannedDate = summary.next_planned_date;
    let state = 'scheduled';
    if (plannedDate < today) state = 'overdue';
    else if (plannedDate === today) state = 'today';
    return {
      state,
      releaseId: summary.next_release_id,
      title: summary.next_release_title,
      plannedDate,
      plannedTime: summary.next_planned_time || null,
      daysLate: state === 'overdue' ? calendarDaysBetween(plannedDate, today) : null,
      undatedCount,
    };
  }

  /**
   * Compose the release-first Dashboard model for one application-local
   * `today`. Everything it shows is one snapshot of the database
   * (`releases.dashboard` in src/native/catalogue-client.js), its totals
   * aggregates and never counted from the displayed rows. Read-only: no
   * filesystem probes and no Social Preparation initialization.
   *
   * @param {object} [options]
   * @param {string} [options.today] application-local YYYY-MM-DD override
   * @param {'monday'|'sunday'} [options.weekStart] strip week start; defaults
   *   to the saved Calendar preference
   * @param {number[]} [options.retainedReleaseIds] releases the client still
   *   shows after scheduling them out of Needs a date. They are returned as
   *   `retainedReleases`, presented like every other row, so their title
   *   popovers can be refreshed even when no capped list includes them.
   */
  async function getDashboardData(options = {}) {
    const today = options.today || defaultToday();
    const weekStart = resolveDashboardWeekStart(options.weekStart);
    const tomorrow = addCalendarDays(today, 1);
    const weekEnd = addCalendarDays(today, 7);
    const stripStart = startOfCalendarWeek(today, weekStart);
    const stripEndExclusive = addCalendarDays(stripStart, DASHBOARD_STRIP_DAYS);

    // Totals and rows alike exclude projects archived by either archived_at
    // or the legacy status. The retained releases are not capped by
    // `needsDate`: confirmations accumulate beyond the list they were
    // scheduled from, and every one needs current titles.
    const {
      totals: scheduleSummary, groups: listed, days: calendarCounts, openDays: openDates,
      projects: projectRows, total: projectTotal, statusCounts, missingAssetCount, summaries, next,
    } = await catalogueReads.releases.dashboard({
      today,
      weekEnd,
      tomorrow,
      stripStart,
      stripEnd: stripEndExclusive,
      limits: {
        later: DASHBOARD_LIMITS.laterReleases,
        undated: DASHBOARD_LIMITS.needsDate,
        published: DASHBOARD_LIMITS.recentlyPublished,
        openDays: DASHBOARD_LIMITS.openDays,
        projects: DASHBOARD_LIMITS.projects,
      },
      retained: Array.isArray(options.retainedReleaseIds) ? options.retainedReleaseIds : [],
    });
    const undatedRows = listed.undated ?? [];
    const publishedRows = listed.published ?? [];
    const retainedRows = listed.retained ?? [];
    // Every displayed project, table row or release parent, gets the same
    // summary so its title popover reads identically wherever it appears.
    const policyFingerprint = imageFingerprint();
    const projectEnrichmentById = new Map([...summaries].map(([id, summary]) => (
      [id, presentProjectEnrichment(id, summary, policyFingerprint)]
    )));
    const presentProjectSummary = (project) => {
      const enrichment = projectEnrichmentById.get(project.id);
      const releaseSummary = next.get(project.id);
      return {
        ...project,
        primaryImage: enrichment.primaryImage,
        tags: enrichment.tags,
        assetCount: enrichment.assetCount,
        missingAssetCount: enrichment.missingAssetCount,
        nextRelease: presentDashboardNextRelease(releaseSummary, today),
        undatedReleaseCount: releaseSummary?.undated_count ?? 0,
        lastPublishedDate: releaseSummary?.last_published_date ?? null,
      };
    };

    // A release may be in several lists; the settings are read once for them all.
    const presentedById = new Map(attachReleaseSocialPreparation(
      Object.values(listed).flat().map(({ group: _group, ...release }) => release), { allowActions: false, selectedOnly: true },
    ).map((release) => [release.id, release]));
    const presentRelease = ({ id }) => {
      const release = presentedById.get(id);
      const enrichment = projectEnrichmentById.get(release.project_id);
      return {
        ...release,
        // Date-only releases keep a null time; blank stored times are date-only.
        planned_time: release.planned_time || null,
        primaryImage: enrichment.primaryImage,
        tags: enrichment.tags,
        project: presentProjectSummary({
          id: release.project_id,
          title: release.project_title,
          status: release.project_status,
          project_type: release.project_type,
          updated_at: release.project_updated_at,
        }),
      };
    };

    const groups = DASHBOARD_SCHEDULE_GROUPS
      .map(({ id, label, viewAllHref }) => ({
        id,
        label,
        total: scheduleSummary[id],
        items: (listed[id] ?? []).map((release) => ({
          ...presentRelease(release),
          daysLate: id === 'overdue' ? calendarDaysBetween(release.planned_date, today) : null,
        })),
        viewAllHref,
      }))
      .filter((group) => group.total > 0 || group.items.length > 0);

    const needsDateItems = undatedRows.map((release) => ({
      ...presentRelease(release),
      ageDays: ageInCalendarDays(release.created_at, today),
    }));

    const countsByDate = new Map(calendarCounts.map((row) => [row.date, row]));
    const days = Array.from({ length: DASHBOARD_STRIP_DAYS }, (_, index) => {
      const date = addCalendarDays(stripStart, index);
      const row = countsByDate.get(date);
      const counts = {
        overdue: row?.overdue ?? 0,
        scheduled: row?.scheduled ?? 0,
        published: row?.published ?? 0,
      };
      return {
        date,
        isToday: date === today,
        isPast: date < today,
        isOpen: date > today && counts.overdue + counts.scheduled + counts.published === 0,
        counts,
        calendarHref: calendarMonthHref(date),
      };
    });

    const rows = projectRows.map(presentProjectSummary);

    return {
      today,
      weekStart,
      tiles: {
        overdue: {
          count: scheduleSummary.overdue,
          href: '/releases?schedule=overdue',
        },
        needsDate: {
          count: scheduleSummary.undated,
          href: '#needs-date',
        },
        dueToday: {
          count: scheduleSummary.today,
          href: '/releases?schedule=today',
        },
        next7Days: {
          count: scheduleSummary.next7,
          href: '/releases?schedule=upcoming',
        },
        missingAssets: {
          count: missingAssetCount,
          href: buildAssetLibraryUrl({}, { presence: 'missing' }),
        },
      },
      strip: {
        startDate: stripStart,
        endDateExclusive: stripEndExclusive,
        days,
        openDays: openDates.map((date) => ({
          date,
          inStrip: date < stripEndExclusive,
          calendarHref: calendarMonthHref(date),
        })),
      },
      needsDate: {
        total: scheduleSummary.undated,
        items: needsDateItems,
        viewAllHref: scheduleSummary.undated > needsDateItems.length
          ? '/releases?schedule=unscheduled'
          : null,
      },
      scheduled: { groups },
      recentlyPublished: { items: publishedRows.map(presentRelease) },
      retainedReleases: retainedRows.map(presentRelease),
      projectTable: {
        total: projectTotal,
        shown: rows.length,
        complete: rows.length === projectTotal,
        statusCounts,
        rows,
      },
    };
  }

  /**
   * Compose the project workspace view-model. Returns null when the project
   * is not found so the route can render a 404 without an extra lookup.
   *
   * Archived projects: active releases are always empty, even if the
   * underlying release rows are unpublished and non-archived. Mutations
   * (update, asset selection, publish) reject archived parent projects, so
   * surfacing active workflow for an archived project is misleading. The
   * historical `recent` list still reflects every release so publication and
   * archive metadata remains visible.
   *
   * @param {number} projectId
   * @param {object} [options]
   * @param {Partial<typeof DEFAULT_LIMITS>} [options.limits]
   * @returns {null | {
   *   project: object,
   *   ownershipNotice: 'attention'|'unavailable'|null, // of its directory, from the database alone
   *   releaseSummary: {
   *     active: Array,
   *     recent: Array<{ thumbnails: Array }>,
   *     hasAnyReleases: boolean,
   *   },
   *   assetHealth: {
   *     total: number,            // all indexed project assets, incl. missing
   *     present: number,          // total - missing
   *     missing: number,          // is_present = 0
   *     uncategorized: number,    // category_id IS NULL, incl. missing
   *     categoriesInUse: number,  // distinct non-null category_id values with >= 1 asset
   *     missingByReleases: number, // distinct missing assets in non-archived releases
   *   },
   * }}
   */
  async function getProjectWorkspace(projectId, options = {}) {
    const workspace = await catalogueReads.projects.workspace(projectId);
    if (!workspace) return null;
    const { project, ownership, navigation: assetCounts, summary } = workspace;

    const limits = mergeLimits(options);
    const isArchived = isProjectArchived(project);

    // Historical and recently updated releases of an archived project are
    // still surfaced through `recent`.
    const releases = await catalogueReads.releases.ofProject(projectId, {
      active: isArchived ? 0 : limits.activeReleases, recent: limits.recentReleases,
    });
    const socialPreparation = { allowActions: !isArchived };
    const activeReleases = attachReleaseSocialPreparation(releases.active, socialPreparation);
    const recentReleases = attachReleaseSocialPreparation(
      attachReleaseThumbnails(releases.recent, releases.assets), socialPreparation,
    );

    // The asset browser's navigation counts supply every whole-project asset
    // metric: total and uncategorized include missing assets, and categories
    // in use counts only non-null categories holding an indexed asset.

    return {
      // The same presentation the project list uses, so the detail hero
      // renders identical `available`/`unavailable`/`none` states.
      project: { ...project, primaryImage: presentProjectEnrichment(projectId, summary).primaryImage },
      ownershipNotice: ownership,
      releaseSummary: {
        active: activeReleases,
        recent: recentReleases,
        hasAnyReleases: releases.total > 0,
      },
      assetHealth: {
        total: assetCounts.total,
        present: assetCounts.total - assetCounts.missing,
        missing: assetCounts.missing,
        uncategorized: assetCounts.uncategorized,
        categoriesInUse: Object.keys(assetCounts.byCategoryId).length,
        missingByReleases: releases.missingAssets,
      },
    };
  }

  function buildPrimaryImageModel(projectId, selection, asset, policyFingerprint = imageFingerprint()) {
    const ownedAsset = asset && asset.project_id === projectId ? asset : null;
    const projectSelection = selection
      ? { ...selection, provenance: selection.provenance ?? PRIMARY_IMAGE_PROVENANCE.MANUAL }
      : selection;
    return buildPrimaryImageModelForAsset(projectSelection, ownedAsset, policyFingerprint);
  }

  // A project's summary as its cards and rows present it.
  function presentProjectEnrichment(projectId, summary, policyFingerprint = imageFingerprint()) {
    const primary = summary?.primaryImage ?? null;
    return {
      primaryImage: buildPrimaryImageModel(projectId, primary?.selection, primary?.asset ?? null, policyFingerprint),
      tags: summary?.tags ?? [],
      assetCount: summary?.assetCount ?? 0,
      missingAssetCount: summary?.missingAssetCount ?? 0,
    };
  }

  const releaseTitlesOf = (releases) => releases.map((release) => ({ id: release.release_id, title: release.title }));

  const assignedTagsOf = (asset) => asset.tags.map((tag) => ({ displayName: tag.display_name }));

  /**
   * The tags an asset has, its own and those of its project, in the order of
   * `tagCatalog`; its own origin wins. Answers the function that gives them
   * for one asset row.
   */
  function effectiveTagsFrom(tagCatalog, projectTags) {
    const orderOf = new Map(tagCatalog.map((tag, index) => [tag.id, index]));
    const inheritedByProjectId = new Map();
    for (const { projectId, tagId } of projectTags) {
      if (!inheritedByProjectId.has(projectId)) inheritedByProjectId.set(projectId, []);
      inheritedByProjectId.get(projectId).push(tagId);
    }
    return (asset) => {
      const originOf = new Map();
      for (const id of inheritedByProjectId.get(asset.project_id) ?? []) originOf.set(id, 'inherited');
      for (const id of asset.tag_ids) originOf.set(id, 'direct');
      return [...originOf]
        .sort(([left], [right]) => orderOf.get(left) - orderOf.get(right))
        .map(([id, origin]) => ({ displayName: tagCatalog[orderOf.get(id)].display_name, origin }));
    };
  }

  /**
   * Return the global tag catalog in the fields required by the Projects
   * filter. The catalogue owns deterministic ordering; display projection
   * keeps normalized names and timestamps out of the page model.
   *
   * @returns {Promise<Array<{value: string, displayName: string}>>}
   */
  async function getProjectTagFilterOptions() {
    return (await catalogueReads.tags.list()).map((tag) => ({
      value: String(tag.id),
      displayName: tag.display_name,
    }));
  }

  /**
   * Return the active-project option source for the Projects filter.
   * Options are independent of any current filter selection so the dropdown
   * stays stable even when the list is narrowed to one project.
   *
   * @returns {Promise<Array<{ id: number, title: string }>>}
   */
  async function getProjectsPageFilterOptions(selectedProjectIds = null) {
    // Each selected historical (e.g. archived) Project that still exists is
    // included so a selection never disappears just because it is outside the
    // active subset. Unknown or deleted IDs are not invented as options.
    const projectOptions = await catalogueReads.projects.options(toQueryValueList(selectedProjectIds));
    return projectOptions.sort(compareProjectOptions);
  }

  /**
   * Attach the recent releases needed only by Projects grid cards, in one
   * batch for the already-paged projects.
   *
   * @param {Array} projects
   * @returns {Promise<Array>}
   */
  async function attachRecentReleases(projects) {
    if (!Array.isArray(projects) || projects.length === 0) return [];

    const projectIds = projects.map((project) => project.id);
    const recentReleasesByProjectId = new Map();

    for (const release of await catalogueReads.releases.recentOf(projectIds)) {
      if (!recentReleasesByProjectId.has(release.project_id)) {
        recentReleasesByProjectId.set(release.project_id, []);
      }
      recentReleasesByProjectId.get(release.project_id).push(release);
    }

    return projects.map((project) => ({
      ...project,
      recentReleases: recentReleasesByProjectId.get(project.id) ?? [],
    }));
  }

  /**
   * Project-list read model foundation. Only the returned page rows receive
   * primary-image and tag data, from the read that answered them.
   * Reads retain unavailable selections and never mutate primary-image state.
   *
   * @param {object} [options] - project repository list options
   * @param {boolean} [options.includeGridInformation=false] - attach batched
   *   asset and missing-asset totals and recent releases to the already-paged rows
   * @returns {Promise<{ rows: Array, total: number }>}
   */
  async function getProjectList(options = {}) {
    const { includeGridInformation = false, ...listOptions } = options;
    const { rows: listed, total, summaries } = await catalogueReads.projects.list({ ...listOptions, summaries: true });
    const policyFingerprint = imageFingerprint();
    const rows = listed.map((project) => {
      const {
        primaryImage, tags, assetCount, missingAssetCount,
      } = presentProjectEnrichment(project.id, summaries.get(project.id), policyFingerprint);
      return { ...project, primaryImage, tags, ...(includeGridInformation ? { assetCount, missingAssetCount } : {}) };
    });
    return { rows: includeGridInformation ? await attachRecentReleases(rows) : rows, total };
  }

  /**
   * Compose the read-only cross-project Asset Viewer page model.
   *
   * The input is the route's normalized query state. This method deliberately
   * does not parse or canonicalize raw query values; it only computes the
   * page offset, loads the bounded asset page, and composes complete filter
   * option lists from their unpaged sources.
   *
   * @param {object} [input]
   * @param {number|null} [input.projectId] - legacy scalar alias
   * @param {number[]} [input.projectIds] - OR-ed owning Project IDs
   * @param {string[]} [input.projectTypes] - OR-ed owning Project Type values
   * @param {'all'|'uncategorized'|string} [input.category='all'] - legacy alias
   * @param {string[]} [input.categories]
   * @param {string|null} [input.search]
   * @param {string|null} [input.extension] - legacy alias
   * @param {string[]} [input.extensions]
   * @param {'all'|'present'|'missing'} [input.presence='all']
   * @param {'all'|'used'|'unused'} [input.usage='all']
   * @param {number|null} [input.tag] - legacy alias
   * @param {number[]} [input.tags]
   * @param {'filename'|'modified'|'size'|'category'|'project'} [input.sort='filename']
   * @param {'asc'|'desc'} [input.order='asc']
   * @param {number} [input.page=1]
   * @param {number|'all'} [input.pageSize=25]
   * @param {'grid'|'list'} [input.view='grid']
   * @param {object} [options]
   * @param {object} [options.projectOptionPresentation] request-scoped prepared
   *   Project status/type presentation; direct callers may omit it
   * @returns {{
   *   assets: Array,
   *   total: number,
   *   page: number,
   *   pageSize: number|'all',
   *   pageCount: number,
   *   hasPreviousPage: boolean,
   *   hasNextPage: boolean,
   *   hasAnyAssets: boolean,
   *   filters: object,
   *   presentation: { view: 'grid'|'list' },
   *   context: object,
   *   projectOptions: Array<{ id: number, title: string, selected: boolean }>,
   *   projectTypeOptions: Array<{ value: string, label: string, color: string, foregroundColor: string, selected: boolean }>,
   *   categoryOptions: Array<{ value: string, label: string, selected: boolean }>,
   *   tagOptions: Array<{ value: string, displayName: string, selected: boolean }>,
   *   extensionOptions: Array<{ value: string, label: string, selected: boolean }>,
   *   presenceOptions: Array<{ value: string, label: string, selected: boolean }>,
   *   usageOptions: Array<{ value: string, label: string, selected: boolean }>,
   *   sortOptions: Array<{ value: string, label: string, selected: boolean }>,
   *   viewOptions: Array<{ value: string, label: string, selected: boolean }>,
   * }}
   */
  /**
   * Return stable extension choices for the global Asset Viewer defaults.
   * Unlike getAssetLibraryPage(), this deliberately does not apply a project
   * filter or compose a page model.
   *
   * @returns {Promise<string[]>}
   */
  function getAssetLibraryExtensions() {
    return catalogueReads.library.extensions();
  }

  /**
   * Return extension choices for global Project Assets defaults. Project Assets
   * is available for archived projects too, so this source deliberately spans
   * every project rather than the active-only Asset Viewer population.
   *
   * @returns {Promise<string[]>}
   */
  function getProjectAssetsDefaultExtensions() {
    return catalogueReads.library.extensions({ includeArchived: true });
  }

  async function getAssetLibraryPage(input = {}, options = {}) {
    const projectOptionPresentation = options.projectOptionPresentation
      ?? await buildAssetLibraryProjectOptionPresentation();
    const projectIds = normalizeAssetLibraryProjectSelection(readAssetLibraryProjectSelection(input));
    // Legacy scalar alias, populated only for an exact single selection.
    const projectId = projectIds.length === 1 ? projectIds[0] : null;
    // Project Types are validated against the live, request-scoped catalogue
    // of Project Types. Stale or unknown values are dropped like
    // other catalogue-backed Asset Library selections.
    const projectTypeCatalogue = projectOptionPresentation?.projectTypeByValue instanceof Map
      ? projectOptionPresentation.projectTypeByValue
      : new Map();
    const projectTypes = normalizeAssetLibraryStringSelection(
      readAssetLibrarySelection(input, 'projectTypes', 'projectType'),
      new Set(projectTypeCatalogue.keys()),
    );
    // Extension choices span the complete Project/Type-scoped active asset
    // universe (never the current page), matching the previous project scope.
    const {
      hasAnyAssets, categoryDefaults, extensions: scopedExtensions, projects: activeProjects, tags: tagCatalog,
    } = await catalogueReads.library.context({ projectIds, projectTypes });
    const availableCategoryValues = new Set([
      'uncategorized',
      ...categoryDefaults
        .filter((categoryOption) => categoryOption.enabled === 1 || categoryOption.enabled === true)
        .map((categoryOption) => categoryOption.directory_slug),
    ]);
    const availableExtensions = new Set(scopedExtensions);
    const tags = normalizeAssetLibraryTagSelection(
      readAssetLibrarySelection(input, 'tags', 'tag'),
      tagCatalog,
    );
    const categories = normalizeAssetLibraryStringSelection(
      readAssetLibrarySelection(input, 'categories', 'category'),
      availableCategoryValues,
      { allowUncategorized: true },
    );
    const extensions = normalizeAssetLibraryStringSelection(
      readAssetLibrarySelection(input, 'extensions', 'extension'),
      availableExtensions,
      { stripLeadingDot: true },
    );
    const search = input.search ?? null;
    const presence = input.presence ?? 'all';
    const usage = input.usage ?? 'all';
    const sort = input.sort ?? 'filename';
    const order = input.order ?? 'asc';
    const requestedPage = input.page ?? 1;
    const pageSize = input.pageSize ?? ASSET_BROWSER_DEFAULT_PAGE_SIZE;
    const view = input.view ?? 'grid';

    const filters = {
      projectId,
      projectIds,
      projectTypes,
      categories,
      tags,
      search,
      extensions,
      presence,
      usage,
      sort,
      order,
      view,
    };
    const repositoryFilters = {
      projectIds,
      projectTypes,
      categories,
      tags,
      search,
      extensions,
      presence,
      usage,
      sort,
      order,
    };

    const result = await catalogueReads.library.page({ ...repositoryFilters, page: requestedPage, pageSize });
    const { total, page, pageCount } = result;
    const policyFingerprint = imageFingerprint();
    const slideshowSequence = buildSlideshowSequence(result.slideshow, policyFingerprint);
    const effectiveTagsOf = effectiveTagsFrom(result.tags, result.projectTags);
    const assets = attachAssetInformationPresentation(
      result.rows.map(({ tag_ids: tagIds, releases, ...asset }) => {
        const preview = presentAssetPreview(asset, policyFingerprint);
        return {
          ...asset,
          tags: effectiveTagsOf({ tag_ids: tagIds, project_id: asset.project_id }),
          release_usage_count: releases.length,
          release_titles: releaseTitlesOf(releases),
          preview,
          preview_state: preview.state,
          preview_revision: preview.revision,
          thumbnail_url: preview.urls.thumbnail,
          preview_url: preview.urls.preview,
          previewAltText: buildPreviewAltText(asset),
          isPreviewable: preview.previewable,
          hasThumbnail: Boolean(preview.urls.thumbnail),
        };
      }),
      projectOptionPresentation,
      options.clockFormat,
    );

    // This is intentionally an unpaged project-option query: it is the
    // filter control's complete source, not the current asset page.
    const projectOptions = activeProjects
      .map((project) => ({ id: project.id, title: project.title, selected: projectIds.includes(project.id) }))
      .sort(compareProjectOptions);
    // Complete live Project Type catalogue in catalogue order; label/color
    // are display metadata only, filtering always uses `value`.
    const projectTypeOptions = [...projectTypeCatalogue.values()].map((entry) => ({
      value: entry.value,
      label: entry.label,
      color: entry.color,
      foregroundColor: entry.foregroundColor,
      selected: projectTypes.includes(entry.value),
    }));

    const categoryOptions = buildAssetLibraryCategoryOptions(categoryDefaults, categories);
    const extensionOptions = [...availableExtensions]
      .sort((left, right) => (left < right ? -1 : left > right ? 1 : 0))
      .map((value) => ({ value, label: value, selected: extensions.includes(value) }));
    const presenceOptions = buildSelectedOptions(ASSET_LIBRARY_PRESENCE_OPTIONS, presence);
    const usageOptions = buildSelectedOptions(ASSET_LIBRARY_USAGE_OPTIONS, usage);
    const sortOptions = buildSelectedOptions(ASSET_LIBRARY_SORT_OPTIONS, sort);
    const viewOptions = buildSelectedOptions(ASSET_LIBRARY_VIEW_OPTIONS, view);
    const context = { ...filters, page, pageSize };
    const tagOptions = tagCatalog.map((candidate) => ({
      value: String(candidate.id),
      displayName: candidate.display_name,
      selected: tags.includes(candidate.id),
    }));

    return {
      assets,
      total,
      page,
      pageSize,
      pageCount,
      hasPreviousPage: page > 1,
      hasNextPage: page < pageCount,
      hasAnyAssets,
      filters,
      presentation: { view },
      context,
      projectOptions,
      projectTypeOptions,
      categoryOptions,
      tagOptions,
      extensionOptions,
      presenceOptions,
      usageOptions,
      sortOptions,
      viewOptions,
      slideshowSequence,
    };
  }

  // ─── Phase 6C: Release Planning Views ─────────────────────────────────

  /**
   * Normalize repeated Project Type (`type`) query values against the live
   * Project Type catalogue (stable `value` identity; labels/colors are
   * presentation only). Unknown or stale values are dropped; the result is
   * deduplicated and sorted for deterministic serialization. Shared by the
   * Releases list (WP11) and Calendar (WP13).
   * @param {unknown} value
   * @returns {Promise<string[]>}
   */
  async function normalizeProjectTypeSelection(value) {
    const candidates = toQueryValueList(value).filter((candidate) => typeof candidate === 'string' && candidate !== '');
    if (candidates.length === 0) return [];
    if (typeof projectOptionCatalogueService?.getCatalogues !== 'function') {
      throw new Error('Project Type filtering requires a projectOptionCatalogueService dependency.');
    }
    const { projectType } = await projectOptionCatalogueService.getCatalogues();
    const available = new Set(projectType.map((entry) => entry.value));
    return [...new Set(candidates.filter((candidate) => available.has(candidate)))]
      .sort((left, right) => (left < right ? -1 : left > right ? 1 : 0));
  }

  /**
   * Normalize and validate release list filters.
   * Uses strict positive-integer validation for numeric fields to reject
   * malformed values like "1junk", "2.5", "1e2", "+2", "-2", or "0".
   *
   * The validator operates on the ORIGINAL (untrimmed) string. URL decoding
   * converts "+2" to a leading space, and trimming would happily bring it
   * back to "2" — bypassing the strict check. Validating the raw string
   * keeps "+2", leading/trailing whitespace, and other URL-encoded garbage
   * out of the numeric pipeline.
   * @param {Object} raw
   * @returns {Promise<Object>} normalized filters
   */
  async function normalizeListFilters(raw) {
    // Strict positive-integer validation: rejects malformed strings before conversion.
    // parseStrictInt is defined in releases.js and imported at route level; here we
    // use the same regex approach inline to avoid a cross-module call in the service.
    // NOTE: do NOT trim — URL decoding makes "+2" become " 2", and trimming would
    // turn it into a valid "2". The regex below already rejects whitespace inputs.
    function parseStrictPositiveInt(value) {
      if (value == null) return null;
      const str = String(value);
      if (!/^[1-9]\d*$/.test(str)) return null;
      const num = Number(str);
      if (!Number.isInteger(num) || num < 1) return null;
      return num;
    }

    // Repeated `project` values (WP8 contract): each value is validated on its
    // own with the strict policy above; malformed values are dropped
    // individually (a lone malformed value keeps the established unrestricted
    // fallback). Valid but unknown, deleted or archived IDs are kept so they
    // remain a restriction and can never broaden results. Deduplicated and
    // sorted ascending for deterministic canonical URLs.
    // C1: only flat scalar entries are eligible. A nested query key such as
    // `project[1][]=2` parses to ['1', ['2']]; stringifying that inner array
    // would yield "2" and silently add Project 2, so arrays and objects are
    // dropped before the strict check (like any other malformed value).
    const projectIds = [...new Set(toQueryValueList(raw.project)
      .filter((candidate) => typeof candidate === 'string' || typeof candidate === 'number')
      .map(parseStrictPositiveInt)
      .filter((value) => Number.isSafeInteger(value)))]
      .sort((left, right) => left - right);
    // Legacy scalar alias, populated only for an exact single selection.
    const projectId = projectIds.length === 1 ? projectIds[0] : null;
    // Repeated `type` values are validated against the live Project Type
    // catalogue's stable `value`; stale or unknown values are dropped like the
    // Asset Library's catalogue-backed Type selection. The catalogue is read
    // only when a Type was actually supplied.
    const projectTypes = await normalizeProjectTypeSelection(raw.type);
    // Optional exact-asset scope. Unlike `project`, a supplied-but-malformed
    // asset value must not fall back to the unscoped list: it is flagged so
    // getReleaseList returns an empty result instead of silently broadening.
    // An explicit empty value counts as supplied (and invalid). Unsafe integers
    // are rejected so "9007199254740993" cannot round onto a neighbouring asset.
    const assetSupplied = raw.asset != null;
    const parsedAssetId = assetSupplied ? parseStrictPositiveInt(raw.asset) : null;
    const assetId = Number.isSafeInteger(parsedAssetId) ? parsedAssetId : null;
    const assetFilterInvalid = assetSupplied && assetId === null;
    const search = typeof raw.search === 'string' ? raw.search.trim() : '';
    const schedule = ['overdue', 'today', 'upcoming', 'unscheduled'].includes(raw.schedule)
      ? raw.schedule
      : null;
    const includeArchived = raw.includeArchived === '1';
    const sortBy = ['updated', 'created', 'planned', 'title'].includes(raw.sort) ? raw.sort : 'updated';
    const order = raw.order === 'asc' ? 'asc' : 'desc';

    const pageRaw = parseStrictPositiveInt(raw.page);
    const page = pageRaw !== null ? pageRaw : 1;

    const pageSizeRaw = parseStrictPositiveInt(raw.pageSize);
    let pageSize = pageSizeRaw !== null ? pageSizeRaw : 25;
    if (pageSize > 100) pageSize = 100;

    const filters = {
      search, projectId, projectIds, projectTypes, schedule, includeArchived, sortBy, order, page, pageSize,
    };
    if (assetSupplied) {
      filters.assetId = assetId;
      filters.assetFilterInvalid = assetFilterInvalid;
    }
    return filters;
  }

  /**
   * Paginated release list with project title and asset counts.
   * Computes one local `today` for date-sensitive schedule filters.
   * @param {Object} rawFilters - raw query parameters
   * @param {Object} [options]
   * @param {string} [options.today] - ISO date YYYY-MM-DD override
   * @returns {{ releases: Array, total: number, page: number, pageSize: number, pageCount: number, today: string }}
   */
  async function getReleaseList(rawFilters, options = {}) {
    // A caller that already normalized this exact query (the Releases route)
    // passes the result through so the catalogue-backed Type selection is
    // normalized once per request.
    const { assetFilterInvalid = false, ...filters } = options.normalizedFilters
      ?? await normalizeListFilters(rawFilters);
    const today = options.today || defaultToday();

    // List view always excludes archived-parent releases per Phase 6C:
    // "Archived parent projects make releases hidden from active workflow views"
    // — except for an asset-scoped list, which mirrors the asset viewer's
    // release usage and so must reach releases of a historical (archived)
    // parent project. Schedule filters always force active parents.
    //
    // `any` tells "no releases exist at all" from "releases exist but the
    // current filters return zero". A malformed asset scope matches nothing
    // rather than broadening to the unscoped list: only `any` is taken of
    // what is read then.
    const listed = await catalogueReads.releases.list({
      ...filters, today, activeProjects: filters.assetId == null, ...(assetFilterInvalid ? { page: 1, pageSize: 1 } : {}),
    });
    const { rows, total, page, pageCount } = assetFilterInvalid ? { rows: [], total: 0, page: 1, pageCount: 1 } : listed;

    return {
      releases: attachReleaseSocialPreparation(rows, { selectedOnly: true, allowActions: false }),
      total, page, pageSize: filters.pageSize, pageCount, today, hasAnyReleases: listed.any,
    };
  }

  // Releases with where their platforms stand (as they were read with them)
  // presented under the settings the request was given.
  function attachReleaseSocialPreparation(releases, { allowActions: allowReleaseActions = true, selectedOnly = false } = {}) {
    if (releases.length === 0) return [];
    const settings = socialPrepSettingsService.getSettings();
    return releases.map(({ platforms, ...release }) => {
      const allowActions = allowReleaseActions && release.published_date != null && release.archived_at == null
        && release.project_status !== 'archived';
      const shown = selectedOnly ? platforms.filter((row) => row.is_selected === 1) : platforms;
      return { ...release, socialPreparation: buildReleaseSocialPrepPresentation(shown, settings, { allowActions }) };
    });
  }

  /**
   * Validate and parse a YYYY-MM month string.
   * Returns { year, month } or null if invalid.
   * @param {string} month
   * @returns {{ year: number, month: number } | null}
   */
  function parseMonth(month) {
    if (typeof month !== 'string') return null;
    if (!/^\d{4}-\d{2}$/.test(month)) return null;
    const [yearStr, monthStr] = month.split('-');
    const year = parseInt(yearStr, 10);
    const monthNum = parseInt(monthStr, 10);
    if (monthNum < 1 || monthNum > 12) return null;
    if (year < 1000 || year > 9999) return null;
    return { year, month: monthNum };
  }

  /**
   * Compute the previous month string (YYYY-MM).
   * Returns null when the previous month would step outside the supported
   * year range (1000-9999) — calendar navigation must never render an
   * unsupported URL like "999-12" or "10000-01".
   * @param {string} yearMonth
   * @returns {string | null}
   */
  function prevMonth(yearMonth) {
    const parsed = parseMonth(yearMonth);
    if (!parsed) return null;
    const { year, month } = parsed;
    if (month === 1) {
      if (year - 1 < 1000) return null;
      return `${year - 1}-12`;
    }
    return `${year}-${String(month - 1).padStart(2, '0')}`;
  }

  /**
   * Compute the next month string (YYYY-MM).
   * Returns null when the next month would step outside the supported
   * year range (1000-9999) — calendar navigation must never render an
   * unsupported URL like "999-12" or "10000-01".
   * @param {string} yearMonth
   * @returns {string | null}
   */
  function nextMonth(yearMonth) {
    const parsed = parseMonth(yearMonth);
    if (!parsed) return null;
    const { year, month } = parsed;
    if (month === 12) {
      if (year + 1 > 9999) return null;
      return `${year + 1}-01`;
    }
    return `${year}-${String(month + 1).padStart(2, '0')}`;
  }

  /**
   * Release-backed calendar view data for a given month.
   *
   * Calendar entries are release records, dated by publication when published
   * and by plan otherwise. The repository supplies one row per release.
   *
   * @param {string} month - YYYY-MM month string
   * @param {Object} [options]
   * @param {string} [options.today] - ISO date YYYY-MM-DD override
   * @param {number[]} [options.projectIds] - WP13: OR-ed owning Project IDs
   *   (normalized by the caller against its option source; empty/absent = all)
   * @param {string[]} [options.projectTypes] - WP13: OR-ed owning Project Type
   *   catalogue values, AND-ed with `projectIds` (empty/absent = all)
   * @param {number|string} [options.projectId] - legacy scalar alias, used only
   *   when `projectIds` is not supplied
   * @param {'monday'|'sunday'} [options.weekStart='monday']
   * @returns {{ month: string, days: Array<{ date: string, entries: Array }>, firstDayWeekday: number, prevMonthDaysCount: number, prevMonth: string|null, nextMonth: string|null, today: string }}
   */
  // WP13: structural normalization of the Calendar Project / Project Type
  // selection handed to the range query. Valid positive IDs and non-empty
  // strings only, deduplicated and deterministically ordered; the array form
  // wins over the legacy scalar `projectId`, so both are never applied.
  function normalizeCalendarRangeSelection(options) {
    const toProjectId = (value) => {
      const id = typeof value === 'number'
        ? value
        : (typeof value === 'string' && /^[1-9]\d*$/.test(value) ? Number(value) : null);
      return Number.isSafeInteger(id) && id > 0 ? id : null;
    };
    const rawProjectIds = options.projectIds !== undefined
      ? toQueryValueList(options.projectIds)
      : toQueryValueList(options.projectId);
    const projectIds = [...new Set(rawProjectIds.map(toProjectId).filter((id) => id !== null))]
      .sort((left, right) => left - right);
    const projectTypes = [...new Set(toQueryValueList(options.projectTypes)
      .filter((value) => typeof value === 'string' && value !== ''))]
      .sort((left, right) => (left < right ? -1 : left > right ? 1 : 0));
    return { projectIds, projectTypes };
  }

  /**
   * WP13: the complete Calendar Project Type options (stable catalogue
   * values, never labels), independent of the current calendar results.
   * @param {string[]} [selectedProjectTypes]
   * @returns {Promise<Array<{ value: string, label: string, selected: boolean }>>}
   */
  async function getProjectTypeFilterOptions(selectedProjectTypes = []) {
    const catalogue = typeof projectOptionCatalogueService?.getCatalogues === 'function'
      ? (await projectOptionCatalogueService.getCatalogues()).projectType
      : [];
    const selected = new Set(toQueryValueList(selectedProjectTypes));
    return catalogue
      .filter((entry) => typeof entry?.value === 'string' && entry.value !== '')
      .map((entry) => ({ value: entry.value, label: entry.label ?? entry.value, selected: selected.has(entry.value) }));
  }

  async function getReleaseCalendar(month, options = {}) {
    const today = options.today || defaultToday();
    const validated = parseMonth(month);

    // Fall back to current month if invalid.
    const { year, month: monthNum } = validated || parseMonth(today.slice(0, 7)) || { year: 2026, month: 7 };

    const startDate = `${year}-${String(monthNum).padStart(2, '0')}-01`;
    let endYear = year;
    let endMonth = monthNum + 1;
    if (endMonth > 12) {
      if (year + 1 > 9999) {
        endMonth = 13;
      } else {
        endMonth = 1;
        endYear++;
      }
    }
    const endDate = `${endYear}-${String(endMonth).padStart(2, '0')}-01`;

    const calendar = await catalogueReads.releases.calendar({
      from: startDate, until: endDate, ...normalizeCalendarRangeSelection(options),
    });
    const policyFingerprint = imageFingerprint();
    const imagesByProjectId = new Map([...new Set(calendar.rows.map((row) => row.project_id))].map((id) => {
      const cover = calendar.covers.get(id);
      return [id, buildPrimaryImageModel(id, cover?.selection, cover?.asset ?? null, policyFingerprint)];
    }));
    const entries = attachReleaseSocialPreparation(calendar.rows, { selectedOnly: true, allowActions: false }).map((row) => ({
      id: row.id,
      project_id: row.project_id,
      project_title: row.project_title,
      title: row.title,
      notes: row.notes,
      status: row.published_date ? 'published' : 'planned',
      calendar_date: row.published_date || row.planned_date,
      planned_date: row.planned_date,
      planned_time: row.planned_time,
      published_date: row.published_date,
      canEdit: row.published_date == null && row.archived_at == null
        && !isProjectArchived({ status: row.project_status, archived_at: row.project_archived_at }),
      platforms: row.socialPreparation.targets.map((target) => target.platformName),
      primaryImage: imagesByProjectId.get(row.project_id),
    }));
    const byDate = new Map();

    for (const entry of entries) {
      if (!byDate.has(entry.calendar_date)) byDate.set(entry.calendar_date, []);
      byDate.get(entry.calendar_date).push(entry);
    }

    const daysInMonth = [31, isLeapYear(year) ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][monthNum - 1];
    const days = [];
    for (let d = 1; d <= daysInMonth; d++) {
      const date = `${year}-${String(monthNum).padStart(2, '0')}-${String(d).padStart(2, '0')}`;
      days.push({ date, entries: byDate.get(date) || [] });
    }

    const firstDay = new Date(year, monthNum - 1, 1);
    const firstDayWeekday = options.weekStart === 'sunday'
      ? firstDay.getDay()
      : (firstDay.getDay() + 6) % 7;
    const prevMonthNum = monthNum === 1 ? 12 : monthNum - 1;
    const prevMonthYear = monthNum === 1 ? year - 1 : year;
    const prevMonthDaysCount = [31, isLeapYear(prevMonthYear) ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][prevMonthNum - 1];

    const monthStr = `${year}-${String(monthNum).padStart(2, '0')}`;
    return {
      month: monthStr,
      days,
      firstDayWeekday,
      prevMonthDaysCount,
      prevMonth: prevMonth(monthStr),
      nextMonth: nextMonth(monthStr),
      today,
    };
  }

  // ─── Phase 6D: Asset Browser ───────────────────────────────────────────

  /**
   * Strict positive-integer validator for pagination parameters.
   * Rejects malformed strings like "1junk", "2.5", "1e2", "+2", "-2", or "0".
   * @param {unknown} value
   * @returns {number|null}
   */
  function parseStrictPositiveInt(value) {
    if (value == null) return null;
    const str = String(value);
    if (!/^[1-9]\d*$/.test(str)) return null;
    const num = Number(str);
    if (!Number.isInteger(num) || num < 1) return null;
    return num;
  }

  const ASSET_BROWSER_ORDER_VALUES = ['asc', 'desc'];

  const ASSET_BROWSER_VIEW_VALUES = ['list', 'grid'];

  /**
   * Normalize the `view` query parameter: missing/invalid values fall back
   * to the Grid-first browser default.
   * @param {unknown} value
   * @returns {'list'|'grid'}
   */
  function normalizeAssetBrowserView(value) {
    return ASSET_BROWSER_VIEW_VALUES.includes(value) ? value : 'grid';
  }

  /**
   * Normalize and validate asset browser query parameters. This is the
   * canonical filter/sort/pagination/presentation contract shared by the
   * browser and viewer.
   *
   * @param {Object} raw
   * @param {string[]} extensionChoices - normalized extensions available in the project scope
   * @param {Array<{id: number}>} projectCategories - the requesting project's own category rows
   * @param {Array<{id: number}>} tagCatalog - the global reusable tag rows
   * @returns {{ search: string|null, tag: number[], extension: string|string[]|null, presence: 'all'|'present'|'missing', usage: 'all'|'used'|'unused', category: 'all'|'uncategorized'|number, categorySelection: string, categoryWasSupplied: boolean, sort: 'filename'|'modified'|'size'|'category', order: 'asc'|'desc', page: number, pageSize: number|'all', view: 'list'|'grid', queryWasNonBare: boolean }}
   */
function normalizeAssetBrowserQuery(
    raw = {},
    extensionChoices = [],
    projectCategories = [],
    tagCatalog = [],
    { allowMultipleExtensions = false } = {},
  ) {
    const safeRaw = raw && typeof raw === 'object' ? raw : {};
    const presenceValues = ['all', 'present', 'missing'];
    const usageValues = ['all', 'used', 'unused'];

    const presence = presenceValues.includes(safeRaw.presence) ? safeRaw.presence : 'all';
    const usage = usageValues.includes(safeRaw.usage) ? safeRaw.usage : 'all';

    const search = normalizeAssetBrowserSearch(safeRaw.search);
    const tag = normalizeAssetBrowserTags(safeRaw.tag, tagCatalog, hasOwn(safeRaw, 'tag'));
    const extension = normalizeAssetBrowserExtension(
      safeRaw.extension,
      extensionChoices,
      { allowMultiple: allowMultipleExtensions },
    );
    const category = normalizeAssetBrowserCategory(
      safeRaw.category,
      projectCategories,
      hasOwn(safeRaw, 'category'),
    );

    const sort = ASSET_BROWSER_SORT_VALUES.includes(safeRaw.sort) ? safeRaw.sort : 'filename';
    const order = ASSET_BROWSER_ORDER_VALUES.includes(safeRaw.order) ? safeRaw.order : 'asc';

    const pageRaw = parseStrictPositiveInt(safeRaw.page);
    const page = pageRaw !== null ? pageRaw : 1;

    const pageSizeRaw = parseStrictPositiveInt(safeRaw.pageSize);
    let pageSize = safeRaw.pageSize === 'all'
      ? 'all'
      : (pageSizeRaw !== null ? pageSizeRaw : ASSET_BROWSER_DEFAULT_PAGE_SIZE);
    if (pageSize !== 'all' && pageSize > ASSET_BROWSER_MAX_PAGE_SIZE) {
      pageSize = ASSET_BROWSER_MAX_PAGE_SIZE;
    }

    const view = normalizeAssetBrowserView(safeRaw.view);

    return {
      search,
      tag,
      extension,
      presence,
      usage,
      ...category,
      sort,
      order,
      page,
      pageSize,
      view,
      queryWasNonBare: Object.keys(safeRaw).length > 0,
    };
  }

  function normalizeAssetBrowserTags(raw, tagCatalog, tagWasSupplied) {
    if (!tagWasSupplied) return [];

    const values = Array.isArray(raw) ? raw : [raw];
    const selected = new Set();
    for (const value of values) {
      if (value === '' || (typeof value !== 'string' && typeof value !== 'number')) continue;

      const id = parseStrictPositiveInt(value);
      if (id !== null && tagCatalog.some((tag) => tag.id === id)) selected.add(id);
    }

    return [...selected].sort((left, right) => left - right);
  }

  /**
   * Normalize the `category` query parameter against the contract:
   *   - omitted or 'all' -> 'all' (no restriction)
   *   - 'uncategorized' -> 'uncategorized'
   *   - a canonical positive category ID owned by this project -> that ID
   *   - malformed, missing, or cross-project category ID -> 'all'
   *
   * Ownership is validated here, against the caller-supplied project-owned
   * category rows, before any value reaches SQL.
   *
   * @param {unknown} raw
   * @param {Array<{id: number}>} projectCategories
   * @param {boolean} categoryWasSupplied
   * @returns {{ category: 'all'|'uncategorized'|number, categorySelection: string, categoryWasSupplied: boolean }}
   */
  function normalizeAssetBrowserCategory(raw, projectCategories, categoryWasSupplied) {
    if (!categoryWasSupplied) {
      return {
        category: 'all',
        categorySelection: ASSET_CATEGORY_SELECTIONS.IMPLICIT_ALL,
        categoryWasSupplied: false,
      };
    }
    if (raw === 'all') {
      return {
        category: 'all',
        categorySelection: ASSET_CATEGORY_SELECTIONS.EXPLICIT_ALL,
        categoryWasSupplied: true,
      };
    }
    if (raw === 'uncategorized') {
      return {
        category: 'uncategorized',
        categorySelection: ASSET_CATEGORY_SELECTIONS.EXPLICIT_UNCATEGORIZED,
        categoryWasSupplied: true,
      };
    }

    const id = parseStrictPositiveInt(raw);
    if (id === null) {
      return {
        category: 'all',
        categorySelection: ASSET_CATEGORY_SELECTIONS.INVALID_AS_ALL,
        categoryWasSupplied: true,
      };
    }

    const owned = projectCategories.some((c) => c.id === id);
    return {
      category: owned ? id : 'all',
      categorySelection: owned
        ? ASSET_CATEGORY_SELECTIONS.EXPLICIT_SPECIFIC
        : ASSET_CATEGORY_SELECTIONS.INVALID_AS_ALL,
      categoryWasSupplied: true,
    };
  }

  function normalizeAssetBrowserSearch(value) {
    if (typeof value !== 'string') return null;
    const trimmed = value.trim();
    if (trimmed === '') return null;
    return trimmed.slice(0, ASSET_BROWSER_SEARCH_MAX_LENGTH);
  }

  function normalizeAssetBrowserExtension(value, extensionChoices, { allowMultiple = false } = {}) {
    if (!allowMultiple && typeof value !== 'string') return null;

    const values = Array.isArray(value) ? value : [value];
    const selected = new Set();
    for (const candidate of values) {
      if (typeof candidate !== 'string') continue;
      const normalized = candidate.trim().replace(/^\./, '').toLowerCase();
      if (normalized !== '' && extensionChoices.includes(normalized)) selected.add(normalized);
    }

    const normalized = [...selected].sort();
    return allowMultiple ? normalized : (normalized[0] || null);
  }

  // A project's own extensions, with those asked for that only the assets of
  // other projects have (a global default may name one).
  function assetBrowserExtensionChoices({ extensions, otherExtensions }) {
    return otherExtensions.length > 0 ? [...extensions, ...otherExtensions].sort() : extensions;
  }

  function readProjectAssetContext(projectId, rawQuery) {
    return catalogueReads.assets.context(projectId, { extensions: rawQuery?.extension });
  }

  /**
   * Attach every selected asset that can produce a revisioned thumbnail, or
   * that the canonical preview model presents as a playable video, to each
   * release, in the release's own order.
   *
   * @param {Array} releases
   * @param {Map<number, Array>} assetsByReleaseId
   * @returns {Array}
   */
  function attachReleaseThumbnails(releases, assetsByReleaseId) {
    const thumbnailsByReleaseId = new Map(
      releases.map((release) => [release.id, []])
    );
    const policyFingerprint = imageFingerprint();

    for (const row of [...assetsByReleaseId.values()].flat()) {
      const previewModel = presentAssetPreview({
        id: row.asset_id,
        project_id: row.project_id,
        relative_path: row.relative_path,
        extension: row.extension,
        mime_type: row.mime_type,
        size_bytes: row.size_bytes,
        modified_at: row.modified_at,
        source_animated: row.source_animated,
        source_generation: row.source_generation,
        is_present: row.is_present,
      }, policyFingerprint);

      const hasThumbnail = previewModel.previewable
        && previewModel.sourceMetadataValid
        && Boolean(previewModel.urls.thumbnail);
      const isPlayableVideo = previewModel.state === 'video' && Boolean(previewModel.playbackUrl);
      if (!hasThumbnail && !isPlayableVideo) continue;

      const filename = typeof row.filename === 'string' && row.filename.trim() !== ''
        ? row.filename
        : row.relative_path || `Asset ${row.asset_id}`;

      thumbnailsByReleaseId.get(row.release_id).push({
        assetId: row.asset_id,
        filename,
        extension: row.extension,
        thumbnailUrl: previewModel.urls.thumbnail,
        viewerUrl: buildProjectAssetViewerUrl(row.project_id, row.asset_id),
        preview: previewModel,
        // Unified viewer descriptor (Milestone B, B7c): the server-built
        // preview URL, opaque revision and, only when inline-eligible, the
        // original URL of an image thumbnail. Null for videos.
        projectId: row.project_id,
        previewUrl: hasThumbnail ? previewModel.urls.preview : null,
        originalUrl: hasThumbnail ? buildAssetOriginalUrl({
          id: row.asset_id,
          project_id: row.project_id,
          extension: row.extension,
          mime_type: row.mime_type,
          is_present: row.is_present,
        }) : null,
        revision: hasThumbnail ? previewModel.revision : null,
        ...(previewModel.imageSources ? { imageSources: previewModel.imageSources } : {}),
      });
    }

    return releases.map((release) => ({
      ...release,
      thumbnails: thumbnailsByReleaseId.get(release.id) || [],
    }));
  }

  /**
   * Render-ready presentation for the Assets the Project Detail Related Notes
   * section shows. `assetIds` come from the Notes read model; full rows are
   * re-read here only because preview classification and revision tokens need
   * the scan metadata that read model does not carry. Rows owned by any other
   * Project are dropped, so another Project's asset never reaches the page.
   * The result is keyed by asset id and keeps the shared preview model and
   * list-row fields the asset-presentation list card already renders.
   *
   * @param {number} projectId
   * @param {number[]} assetIds
   * @returns {Promise<Map<number, object>>}
   */
  async function presentProjectRelatedNoteAssets(projectId, assetIds) {
    const uniqueIds = [...new Set(Array.isArray(assetIds) ? assetIds : [])]
      .filter((assetId) => Number.isSafeInteger(assetId) && assetId > 0);
    if (uniqueIds.length === 0) return new Map();

    const rows = (await catalogueReads.assets.named(uniqueIds))
      .filter((asset) => asset.project_id === projectId);
    if (rows.length === 0) return new Map();

    const { byAssetId } = await catalogueReads.tags.assigned({ assetIds: rows.map((asset) => asset.id) });
    const tagsOf = (assetId) => (byAssetId.get(assetId) ?? [])
      .map((tag) => ({ displayName: tag.display_name, normalizedName: tag.normalized_name }));
    const policyFingerprint = imageFingerprint();

    return new Map(rows.map((asset) => {
      const preview = presentAssetPreview(asset, policyFingerprint);
      return [asset.id, {
        id: asset.id,
        project_id: asset.project_id,
        filename: asset.filename,
        relative_path: asset.relative_path,
        extension: asset.extension,
        is_present: asset.is_present,
        preview,
        preview_state: preview.state,
        preview_revision: preview.revision,
        thumbnail_url: preview.urls.thumbnail,
        preview_url: preview.urls.preview,
        // WP7.4: the unified viewer's Original, when inline-eligible.
        original_url: buildAssetOriginalUrl(asset),
        tags: tagsOf(asset.id),
        ...buildAssetRowPresentation({ ...asset, category: null, release_usage: [] }),
        // Note cards identify an asset by filename only.
        locationLabel: '',
      }];
    }));
  }

  function appendQuery(basePath, query) {
    const search = buildAssetBrowserQueryString(query);
    return search ? `${basePath}?${search}` : basePath;
  }

  function buildProjectAssetsUrl(projectId, context, page) {
    return appendQuery(
      `/projects/${projectId}/assets`,
      buildCanonicalAssetBrowserQuery(context, page)
    );
  }

  function buildProjectAssetViewerUrl(projectId, assetId, context, page) {
    const viewerContext = { ...(context || {}) };
    delete viewerContext.tag;
    return appendQuery(
      `/projects/${projectId}/assets/${assetId}`,
      buildCanonicalAssetBrowserQuery(viewerContext, page)
    );
  }

  function pageForPosition(position, pageSize) {
    if (!Number.isInteger(position) || position < 1) return null;
    if (pageSize === 'all') return 1;
    return Math.ceil(position / pageSize);
  }

  function buildAdjacentAssetLink(projectId, assetId, context, position) {
    if (!assetId || !position) return null;
    const page = pageForPosition(position, context.pageSize);
    return {
      assetId,
      href: buildProjectAssetViewerUrl(projectId, assetId, context, page),
      page,
    };
  }

  /**
   * Build the category presentation fields attached to an asset row/viewer
   * model from the category-joined repository columns. Uncategorized assets
   * (category_id IS NULL, or a join that could not resolve — e.g. a
   * cross-project category_id) return null.
   * @param {object} asset - repository row with category_* joined columns
   * @returns {null | { id: number, displayName: string, directorySlug: string|null, enabled: boolean, displayOrder: number }}
   */
  function buildAssetCategoryModel(asset) {
    if (asset.category_id === null || asset.category_id === undefined || asset.category_display_name == null) {
      return null;
    }
    return {
      id: asset.category_id,
      displayName: asset.category_display_name,
      directorySlug: asset.category_directory_slug ?? null,
      enabled: Boolean(asset.category_enabled),
      displayOrder: asset.category_display_order,
    };
  }

  /**
   * Compose the whole-project category navigation model: every project
   * category (including zero-count ones), split into enabled/disabled and
   * ordered by display_order, each annotated with its whole-project asset
   * count. Counts are independent of the active browser filters.
   *
   * Each navigation destination is a specific canonical (category, presence)
   * pair — All Assets is (category=all, presence=all), a category link is
   * (that category id, presence=all), Missing Assets is (category=all,
   * presence=missing). `isActive`/`allActive`/`uncategorizedActive`/
   * `missingActive` below are computed by exact match against the
   * *normalized* filters, so a composed filter like category=2&presence=missing
   * matches none of the simplified destinations and nothing claims active
   * state — at most one destination can ever be active.
   *
   * @param {Array} projectCategories - all of the project's own category rows
   * @param {{ total: number, uncategorized: number, missing: number, byCategoryId: Object<number, number> }} navCounts
   * @param {{ category: 'all'|'uncategorized'|number, presence: 'all'|'present'|'missing' }} filters - normalized browser filters
   */
  function buildCategoryNavigationModel(projectCategories, navCounts, filters) {
    const items = projectCategories.map((category) => ({
      id: category.id,
      displayName: category.display_name,
      directorySlug: category.directory_slug,
      enabled: Boolean(category.enabled),
      displayOrder: category.display_order,
      assetCount: navCounts.byCategoryId[category.id] || 0,
      isActive: filters.category === category.id && filters.presence === 'all',
    }));

    return {
      enabled: items.filter((c) => c.enabled),
      disabled: items.filter((c) => !c.enabled),
      uncategorizedCount: navCounts.uncategorized,
      totalCount: navCounts.total,
      missingCount: navCounts.missing,
      allActive: filters.category === 'all' && filters.presence === 'all',
      uncategorizedActive: filters.category === 'uncategorized' && filters.presence === 'all',
      missingActive: filters.category === 'all' && filters.presence === 'missing',
    };
  }

  /**
   * Compact, render-ready release-usage summary. `mode` tells the template
   * which of the three required presentations to use without branching on
   * counts itself: 'none' (no releases), 'single' (one release + role),
   * 'multiple' (N releases, rendered inside a <details>).
   * @param {Array} releaseUsage - rows from findReleaseUsageForAssetIds (has role, sort_order)
   */
  function buildReleaseUsageSummary(releaseUsage) {
    const count = releaseUsage.length;
    if (count === 0) return { count: 0, mode: 'none', releases: [] };
    if (count === 1) return { count: 1, mode: 'single', releases: releaseUsage };
    return { count, mode: 'multiple', releases: releaseUsage };
  }

  /**
   * Release navigation destination for the asset viewer, derived from the
   * already-fetched release usage rows (archived releases and historical
   * projects included) — no additional query. Returns null when the asset
   * belongs to no release so the viewer omits the Release action; one
   * release links straight to it; several link to the asset-scoped list.
   * @param {number} projectId
   * @param {number} assetId
   * @param {Array} releaseUsage - rows from findReleaseUsageForAssetIds
   */
  function buildAssetReleaseNavigation(projectId, assetId, releaseUsage) {
    const releaseIds = [...new Set(releaseUsage.map((row) => row.release_id))];
    if (releaseIds.length === 0) return null;
    if (releaseIds.length === 1) {
      return { mode: 'single', releaseCount: 1, href: `/releases/${releaseIds[0]}` };
    }
    return {
      mode: 'multiple',
      releaseCount: releaseIds.length,
      href: `/releases?asset=${assetId}&project=${projectId}&includeArchived=1`,
    };
  }

  /**
   * Attach the render-ready presentation fields shared by the browser table
   * rows and the viewer asset model, so neither template branches on raw
   * category/nested_path/release_usage data itself.
   * @param {object} asset - a row already carrying `category`/`nested_path`/`release_usage`
   */
  function buildAssetRowPresentation(asset) {
    const category = asset.category !== undefined ? asset.category : buildAssetCategoryModel(asset);
    const isPresent = Boolean(asset.is_present);
    return {
      categoryLabel: category ? category.displayName : 'Uncategorized',
      categoryDisabled: category ? !category.enabled : false,
      locationLabel: buildAssetLocationLabel(asset),
      displayFilename: buildDisplayFilename(asset.filename),
      typeLabel: asset.extension ? asset.extension.toUpperCase() : 'File',
      presenceLabel: isPresent ? 'Present' : 'Missing at last scan',
      releaseSummary: buildReleaseUsageSummary(asset.release_usage || []),
      viewerUrl: `/projects/${asset.project_id}/assets/${asset.id}`,
    };
  }

  /**
   * Safe, distinct empty-state context for the browser table. Never implies
   * a scan or deletion happened unless it did. Computed entirely from
   * already-fetched data (the bounded whole-project `navCounts` query) — no
   * additional query.
   * @param {object} filters - normalized canonical filters
   * @param {number} total - filtered result count
   * @param {{ total: number }} navCounts - whole-project navigation counts
   * @param {boolean} projectArchived
   */
  function buildAssetBrowserEmptyState(filters, total, navCounts, projectArchived) {
    if (total > 0) return null;

    if (navCounts.total === 0) {
      return projectArchived
        ? {
          kind: 'no-assets-archived',
          heading: 'No assets found',
          description: 'This archived project has no assets on record.',
          showScanAction: false,
        }
        : {
          kind: 'no-assets',
          heading: 'No assets found',
          description: 'Scan the project directory to discover asset files.',
          showScanAction: true,
        };
    }

    if (filters.presence === 'missing') {
      return {
        kind: 'missing-empty',
        heading: 'No missing assets',
        description: 'Every indexed asset was present at the last completed scan. CreatorCrate does not delete files — this reflects scan results only.',
        showScanAction: false,
      };
    }

    if (filters.category !== 'all') {
      return {
        kind: 'category-empty',
        heading: 'No assets in this category',
        description: 'This category currently has no matching assets. Try All Assets or adjust the other filters.',
        showScanAction: false,
      };
    }

    return {
      kind: 'filtered',
      heading: 'No assets match the current filters',
      description: 'Adjust or clear the filters to see all assets.',
      showScanAction: false,
    };
  }

  function summarizeProject(project) {
    return {
      id: project.id,
      title: project.title,
      slug: project.slug,
      status: project.status,
      archived_at: project.archived_at,
      project_dir: project.project_dir,
    };
  }

  function buildViewerAssetModel(asset, releaseUsage) {
    const preview = presentAssetPreview(asset);
    return {
      id: asset.id,
      project_id: asset.project_id,
      relative_path: asset.relative_path,
      nested_path: asset.nested_path,
      category_id: asset.category_id,
      category: buildAssetCategoryModel(asset),
      filename: asset.filename,
      previewAltText: buildPreviewAltText(asset),
      extension: asset.extension,
      mime_type: asset.mime_type,
      size_bytes: asset.size_bytes,
      modified_at: asset.modified_at,
      is_present: asset.is_present,
      presence_state: asset.is_present ? 'present' : 'missing',
      missing: !asset.is_present,
      last_seen_at: asset.last_seen_at,
      missing_since: asset.missing_since,
      release_usage_count: asset.release_usage_count,
      release_usage: releaseUsage,
      release_usage_summary: {
        count: asset.release_usage_count,
        releases: releaseUsage,
      },
      preview,
      preview_capability: preview.state,
      preview_state: preview.state,
      revision_token: preview.revision,
      preview_revision: preview.revision,
      thumbnail_url: preview.urls.thumbnail,
      preview_url: preview.urls.preview,
      original_url: buildAssetOriginalUrl(asset),
      ...buildAssetRowPresentation({ ...asset, release_usage: releaseUsage }),
      // The source-instance counter the Asset detail forms' reviewed-state
      // token names (asset-delete-review.js): without it the page renders the
      // token of generation 0, which a replaced source can never match.
      source_generation: asset.source_generation ?? 0,
    };
  }

  /**
   * Asset browser view-model for a project.
   * Returns paginated assets with release usage details attached.
   * Read-only — does not trigger scanning or any mutation.
   *
   * @param {number} projectId
   * @param {Object} [rawQuery] - raw query parameters
   * @param {string} [rawQuery.search] - filename/relative-path search term
   * @param {string} [rawQuery.extension] - extension filter, with or without leading dot
   * @param {string} [rawQuery.presence] - 'all'|'present'|'missing'
   * @param {string} [rawQuery.usage] - 'all'|'used'|'unused'
   * @param {string} [rawQuery.category] - 'all'|'uncategorized'|<project-owned category id>
   * @param {string} [rawQuery.sort] - 'filename'|'modified'|'size'|'category'
   * @param {string} [rawQuery.order] - 'asc'|'desc'
   * @param {string|number} [rawQuery.page]
   * @param {string|number} [rawQuery.pageSize]
   * @returns {null | {
   *   assets: Array,
   *   total: number,
   *   page: number,
   *   pageSize: number|'all',
   *   pageCount: number,
   *   filters: object,
   *   extensionChoices: Array<{ value: string, label: string, selected: boolean }>,
   *   tagOptions: Array<{ value: number, displayName: string, selected: boolean }>,
   *   categoryNavigation: object,
   *   emptyState: object|null,
   *   ordering: string,
   *   searchMaxLength: number,
   *   slideshowSequence: Array<{id: number, projectId: number, filename: string, previewUrl: string, viewerUrl: string, originalUrl?: string, revision: string|null}>,
   * }}
   */
  function buildSlideshowSequence(rows, policyFingerprint = imageFingerprint()) {
    const result = [];
    for (const asset of rows) {
      const preview = presentAssetPreview(asset, policyFingerprint);
      if (!preview.urls.preview) continue;
      const originalUrl = buildAssetOriginalUrl(asset);
      result.push({
        id: asset.id,
        projectId: asset.project_id,
        filename: asset.filename,
        previewUrl: preview.urls.preview,
        viewerUrl: buildAssetViewerUrl(asset.project_id, asset.id),
        ...(originalUrl ? { originalUrl } : {}),
        revision: preview.revision,
        imageSources: preview.imageSources,
      });
    }
    return result;
  }

  async function getProjectAssetBrowser(projectId, rawQuery = {}, { renderAllMatches = false } = {}) {
    const browsed = await readProjectAssetContext(projectId, rawQuery);
    if (!browsed) return null;
    const {
      project, categories: projectCategories, navigation: navCounts, tags: tagCatalog,
    } = browsed;
    const extensions = assetBrowserExtensionChoices(browsed);

    // Archived projects are read-only — bulk release-association targets are
    // never rendered there, so skip the (otherwise bounded) query entirely.
    const isArchived = isProjectArchived(project);
    const releaseTargets = isArchived ? [] : await catalogueReads.releases.targets(projectId);

    const filters = normalizeAssetBrowserQuery(
      rawQuery,
      extensions,
      projectCategories,
      tagCatalog,
      { allowMultipleExtensions: true },
    );
    const tagOptions = tagCatalog.map((tag) => ({
      value: tag.id,
      displayName: tag.display_name,
      selected: filters.tag.includes(tag.id),
    }));

    // When the browser is filtered to one concrete category, expose that
    // category's on-disk folder name so "Open locally" can target the
    // category subfolder directly. 'all'/'uncategorized' have no folder.
    const activeCategory = typeof filters.category === 'number'
      ? projectCategories.find((category) => category.id === filters.category) || null
      : null;
    const activeCategoryDirectorySlug = activeCategory ? activeCategory.directory_slug : null;

    // renderAllMatches renders every match on one page while keeping the
    // requested pageSize in the context, so links keep the user's page size.
    const result = await catalogueReads.assets.page(project, {
      ...filters,
      pageSize: renderAllMatches ? 'all' : filters.pageSize,
    });
    const { total, page, pageCount } = result;
    const policyFingerprint = imageFingerprint();
    const slideshowSequence = buildSlideshowSequence(result.slideshow, policyFingerprint);
    const effectiveTagsOf = effectiveTagsFrom(result.tags, result.projectTags);

    const assets = result.rows.map((asset) => ({
      id: asset.id,
      project_id: asset.project_id,
      relative_path: asset.relative_path,
      nested_path: asset.nested_path,
      category_id: asset.category_id,
      category: buildAssetCategoryModel(asset),
      filename: asset.filename,
      extension: asset.extension,
      mime_type: asset.mime_type,
      size_bytes: asset.size_bytes,
      modified_at: asset.modified_at,
      is_present: asset.is_present,
      presence_state: asset.is_present ? 'present' : 'missing',
      last_seen_at: asset.last_seen_at,
      missing_since: asset.missing_since,
      release_usage_count: asset.release_usage_count,
      release_usage: asset.release_usage,
      tags: assignedTagsOf(asset),
      effectiveTags: effectiveTagsOf(asset),
      preview: presentAssetPreview(asset, policyFingerprint),
    })).map((asset) => ({
      ...asset,
      preview_state: asset.preview.state,
      preview_revision: asset.preview.revision,
      thumbnail_url: asset.preview.urls.thumbnail,
      preview_url: asset.preview.urls.preview,
    })).map((asset, index) => ({
      ...asset,
      formattedSize: formatFileSize(asset.size_bytes),
      previewAltText: buildPreviewAltText(asset),
      isPreviewable: asset.preview.previewable,
      hasThumbnail: Boolean(asset.thumbnail_url),
      originalEligible: asset.preview.kind === 'image',
      ...buildAssetRowPresentation(asset),
      // Override buildAssetRowPresentation's bare default with the canonical
      // viewer URL for the browser's own normalized+clamped context — the
      // page a user actually clicked from, not an out-of-range raw page —
      // so Back/Previous/Next in the viewer resume the same filtered,
      // sorted, paginated context instead of silently reverting to defaults.
      viewerUrl: buildProjectAssetViewerUrl(
        projectId,
        asset.id,
        filters,
        renderAllMatches ? pageForPosition(index + 1, filters.pageSize) : page,
      ),
    }));

    return {
      assets,
      total,
      page,
      pageSize: filters.pageSize,
      pageCount,
      filters: buildAssetBrowserFilters(filters),
      activeCategoryDirectorySlug,
      context: { ...filters, page, pageSize: filters.pageSize },
      extensionChoices: extensions.map((extension) => ({
        value: extension,
        label: extension,
        selected: Array.isArray(filters.extension)
          ? filters.extension.includes(extension)
          : extension === filters.extension,
      })),
      tagOptions,
      categoryNavigation: buildCategoryNavigationModel(projectCategories, navCounts, filters),
      emptyState: buildAssetBrowserEmptyState(filters, total, navCounts, isArchived),
      isArchived,
      releaseTargets,
      ordering: ASSET_BROWSER_ORDERING,
      searchMaxLength: ASSET_BROWSER_SEARCH_MAX_LENGTH,
      slideshowSequence,
    };
  }

  function buildAutoRenameAssetCategoryModel(asset) {
    if (
      asset.category_id === null
      || asset.category_id === undefined
      || asset.category_record_id === null
      || asset.category_record_id === undefined
      || asset.category_display_name == null
    ) return null;

    return {
      id: asset.category_id,
      displayName: asset.category_display_name,
      directorySlug: asset.category_directory_slug ?? null,
      enabled: Boolean(asset.category_enabled),
      displayOrder: asset.category_display_order ?? null,
    };
  }

  function buildAutoRenameCategoryAssetModel(projectId, categoryId, view, asset, effectiveTags, policyFingerprint) {
    const releaseUsage = asset.release_usage;
    const category = buildAutoRenameAssetCategoryModel(asset);
    const preview = presentAssetPreview(asset, policyFingerprint);
    const base = {
      id: asset.id,
      project_id: asset.project_id,
      relative_path: asset.relative_path,
      nested_path: asset.nested_path,
      category_id: asset.category_id,
      category,
      category_record_id: asset.category_record_id,
      category_project_id: asset.category_project_id,
      category_display_name: asset.category_display_name,
      category_directory_slug: asset.category_directory_slug,
      category_enabled: asset.category_enabled,
      filename: asset.filename,
      extension: asset.extension,
      mime_type: asset.mime_type,
      size_bytes: asset.size_bytes,
      modified_at: asset.modified_at,
      is_present: asset.is_present,
      presence_state: asset.is_present ? 'present' : 'missing',
      last_seen_at: asset.last_seen_at,
      missing_since: asset.missing_since,
      created_at: asset.created_at,
      updated_at: asset.updated_at,
      release_usage_count: asset.release_usage_count ?? releaseUsage.length,
      release_usage: releaseUsage,
      tags: assignedTagsOf(asset),
      effectiveTags,
      preview,
    };

    return {
      ...base,
      preview_state: preview.state,
      preview_revision: preview.revision,
      thumbnail_url: preview.urls.thumbnail,
      preview_url: preview.urls.preview,
      formattedSize: formatFileSize(asset.size_bytes),
      previewAltText: buildPreviewAltText(asset),
      isPreviewable: preview.previewable,
      hasThumbnail: Boolean(preview.urls.thumbnail),
      originalEligible: preview.kind === 'image',
      ...buildAssetRowPresentation(base),
      viewerUrl: buildProjectAssetViewerUrl(projectId, asset.id, { category: categoryId, view }),
    };
  }

  function buildUnavailableAutoRenameCategoryModel(view, resolution) {
    return {
      effectiveCategory: null,
      assets: [],
      orderedAssetIds: [],
      total: 0,
      view,
      autoRenameAvailable: false,
      autoRenameUnavailableReason: resolution.autoRenameUnavailableReason,
    };
  }

  /**
   * Complete, unpaged Assets-browser surface for exactly one effective
   * concrete category. Ordinary search, extension, presence, usage, sorting,
   * and pagination inputs in `rawQuery` are intentionally ignored; only
   * `view` remains as presentation state. A caller rendering a filtered or
   * sorted browser page passes its normalized sort/direction through
   * `ordering` so the complete membership order matches that page.
   *
   * @param {number} projectId
   * @param {Object} [rawQuery]
   * @param {{ sort?: string, order?: string }} [ordering] - active browser sort/direction (default filename asc)
   * @returns {null | {
   *   effectiveCategory: { id: number, displayName: string, directorySlug: string, enabled: boolean }|null,
   *   assets: Array,
   *   orderedAssetIds: number[],
   *   total: number,
   *   view: 'list'|'grid',
   *   autoRenameAvailable: boolean,
   *   autoRenameUnavailableReason?: string,
   * }}
   */
  async function getProjectAutoRenameCategory(projectId, rawQuery = {}, ordering = {}) {
    const project = await catalogueReads.projects.find(projectId);
    if (!project) return null;
    const safeOrdering = ordering && typeof ordering === 'object' ? ordering : {};
    const sort = ASSET_BROWSER_SORT_VALUES.includes(safeOrdering.sort) ? safeOrdering.sort : 'filename';
    const order = ASSET_BROWSER_ORDER_VALUES.includes(safeOrdering.order) ? safeOrdering.order : 'asc';

    const safeRawQuery = rawQuery && typeof rawQuery === 'object' ? rawQuery : {};
    const view = normalizeAssetBrowserView(safeRawQuery.view);
    const resolution = Object.prototype.hasOwnProperty.call(safeRawQuery, 'category')
      ? await assetBrowserPreferenceService.resolveEffectiveCategory(projectId, {
        explicitCategory: safeRawQuery.category,
      })
      : await assetBrowserPreferenceService.resolveEffectiveCategory(projectId);

    if (
      resolution?.autoRenameAvailable === false
      || resolution.effective?.kind !== 'category'
      || !resolution.effective.category
    ) {
      return buildUnavailableAutoRenameCategoryModel(view, resolution || {
        autoRenameUnavailableReason: 'no-concrete-default',
      });
    }

    const category = resolution.effective.category;
    const effectiveCategory = {
      id: category.id,
      displayName: category.display_name,
      directorySlug: category.directory_slug,
      enabled: Boolean(category.enabled),
    };
    const complete = await catalogueReads.assets.category(project, category.id, { sort, order });
    const { rows } = complete;
    if (rows.length === 0) {
      return {
        effectiveCategory,
        assets: [],
        orderedAssetIds: [],
        total: 0,
        view,
        autoRenameAvailable: false,
        autoRenameUnavailableReason: AUTO_RENAME_UNAVAILABLE_REASONS.EMPTY,
      };
    }
    const policyFingerprint = imageFingerprint();
    const effectiveTagsOf = effectiveTagsFrom(complete.tags, complete.projectTags);
    const assets = rows.map((asset) => buildAutoRenameCategoryAssetModel(
      projectId,
      category.id,
      view,
      asset,
      effectiveTagsOf(asset),
      policyFingerprint,
    ));

    return {
      effectiveCategory,
      assets,
      orderedAssetIds: assets.map((asset) => asset.id),
      total: assets.length,
      view,
      autoRenameAvailable: true,
    };
  }

  /**
   * Lightweight canonical-context normalizer for the asset browser. Used by
   * routes that need to rebuild a normalized `/projects/:id/assets` URL
   * (manual-scan redirects, the bulk release-association PRG redirect)
   * without paying for the asset page that `getProjectAssetBrowser` reads.
   *
   * @param {number} projectId
   * @param {Object} [rawQuery] - raw query/body fields (same shape as getProjectAssetBrowser)
   * @returns {null | { filters: object }}
   */
  async function getProjectAssetBrowserContext(projectId, rawQuery = {}) {
    const browsed = await readProjectAssetContext(projectId, rawQuery);
    if (!browsed) return null;

    const context = normalizeAssetBrowserQuery(
      rawQuery,
      assetBrowserExtensionChoices(browsed),
      browsed.categories,
      browsed.tags,
      { allowMultipleExtensions: true },
    );

    return {
      filters: {
        ...buildAssetBrowserFilters(context),
        page: context.page,
        pageSize: context.pageSize,
      },
      context,
    };
  }

  /**
   * Asset viewer view-model for a single project-owned asset.
   *
   * The asset identity check is project-scoped so unknown and cross-project
   * asset IDs both return null. Adjacent navigation is calculated from the
   * complete normalized browser filter context, not from the supplied page.
   * If the current asset is excluded by the active filters, the asset is still
   * returned but filtered previous/next links are omitted.
   *
   * @param {number} projectId
   * @param {number} assetId
   * @param {Object} [rawQuery]
   * @returns {null | {
   *   project: object,
   *   asset: object,
   *   context: object,
   *   filters: object,
   *   filteredOut: boolean,
   *   filteredPosition: number|null,
   *   filteredTotal: number,
   *   currentPage: number|null,
   *   previousAssetLink: { assetId: number, href: string, page: number }|null,
   *   nextAssetLink: { assetId: number, href: string, page: number }|null,
   *   backToAssetsLink: { href: string, page: number|null },
   *   releaseNavigation: { mode: 'single'|'multiple', releaseCount: number, href: string }|null,
   * }}
   */
  async function getProjectAssetViewer(projectId, assetId, rawQuery = {}) {
    const normalizedAssetId = parseStrictPositiveInt(assetId);
    if (normalizedAssetId === null) return null;

    // The query is normalized against what the project has, so its context
    // comes first; the asset, its place and the page around it are one read.
    const browsed = await catalogueReads.assets.context(projectId);
    if (!browsed) return null;
    const context = normalizeAssetBrowserQuery(rawQuery, browsed.extensions, browsed.categories);
    const viewed = await catalogueReads.assets.asset(projectId, normalizedAssetId, { ...context, tag: null });
    if (!viewed?.asset) return null;
    const {
      project, categories: projectCategories, extensions, asset,
    } = viewed;

    const filteredPosition = asset.filtered_position ?? null;
    const filteredTotal = asset.filtered_total ?? 0;
    const filteredOut = filteredPosition === null;
    const currentPage = pageForPosition(filteredPosition, context.pageSize);

    const releaseUsage = asset.release_usage;
    const previousAssetLink = filteredOut
      ? null
      : buildAdjacentAssetLink(projectId, asset.previous_asset_id, context, filteredPosition - 1);
    const nextAssetLink = filteredOut
      ? null
      : buildAdjacentAssetLink(projectId, asset.next_asset_id, context, filteredPosition + 1);
    const backToAssetsLink = {
      href: buildProjectAssetsUrl(projectId, context, currentPage),
      page: currentPage,
    };

    // Phase: asset actions chunk 4 — rename/move form projections. Only
    // enabled categories are ever valid move destinations; canMutate governs
    // whether the viewer shows the rename/move forms at all (archived
    // project or a missing-at-last-scan asset are both read-only).
    const enabledCategories = projectCategories
      .filter((c) => c.enabled === 1 || c.enabled === true)
      .map((c) => ({ id: c.id, displayName: c.display_name }));
    const canMutate = !isProjectArchived(project) && asset.is_present === 1;

    return {
      project: summarizeProject(project),
      asset: buildViewerAssetModel(asset, releaseUsage),
      context,
      filters: buildAssetBrowserFilters(context),
      extensionChoices: extensions.map((extension) => ({
        value: extension,
        label: extension,
        selected: Array.isArray(context.extension)
          ? context.extension.includes(extension)
          : extension === context.extension,
      })),
      ordering: ASSET_BROWSER_ORDERING,
      searchMaxLength: ASSET_BROWSER_SEARCH_MAX_LENGTH,
      filteredOut,
      filteredPosition,
      filteredTotal,
      currentPage,
      previousAssetLink,
      nextAssetLink,
      backToAssetsLink,
      releaseNavigation: buildAssetReleaseNavigation(project.id, asset.id, releaseUsage),
      enabledCategories,
      canMutate,
    };
  }

  return {
    getDashboardData,
    getProjectWorkspace,
    presentProjectRelatedNoteAssets,
    getProjectList,
    getProjectTagFilterOptions,
    getProjectsPageFilterOptions,
    getAssetLibraryExtensions,
    getProjectAssetsDefaultExtensions,
    buildAssetLibraryProjectOptionPresentation,
    getAssetLibraryPage,
    enrichAssetLibraryImageDimensions,
    enrichProjectAssetInformationAssets,
    getReleaseList,
    getReleaseCalendar,
    normalizeProjectTypeSelection,
    getProjectTypeFilterOptions,
    getProjectAssetBrowser,
    getProjectAutoRenameCategory,
    /** Whether the project has the asset, present or missing. */
    hasProjectAsset(projectId, assetId) {
      return catalogueReads.assets.has(projectId, assetId);
    },
    /** One asset of whatever project, with its `project_title`, or null. */
    async findAsset(assetId) {
      return (await catalogueReads.assets.named([assetId]))[0] ?? null;
    },
    getProjectAssetIds(projectId) {
      return catalogueReads.assets.ids(projectId);
    },
    getProjectAssetBrowserContext,
    getProjectAssetViewer,
    normalizeListFilters,
    // Exposed for tests
    parseMonth,
    prevMonth,
    nextMonth,
    // Exposed for tests and advanced callers that want a single source of
    // truth for the active-set definition. Not intended for route use.
    constants: {
      DEFAULT_LIMITS,
    },
  };
}
