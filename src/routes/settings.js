import express from 'express';
import { BackupError } from '../services/backup-service.js';
import { NativeBackupError } from '../native/backup-client.js';
import { isManagedBackupFilename } from '../storage/backup-storage.js';
import { invalidateAllSessionsForDb } from '../services/auth-service.js';
import { clearSessionCookie, getSessionToken } from '../middleware/auth.js';
import { NativeAuthorityUnavailableError, credentialProblems } from '../auth/native-authority.js';
import { formatLocalDate, formatLocalTime, formatRelativeTime } from '../util/date.js';
import { describeReleaseVersions } from '../release-versions.js';
import { effectiveTimeZone } from '../services/release-notification-service.js';
import {
  AssetCategoryValidationError,
  AssetCategoryNotFoundError,
  AssetCategoryStaleError,
} from '../services/asset-category-service.js';
import { AssetCategoryValidationError as PreferenceValidationError } from '../services/asset-browser-preference-service.js';
import { buildGlobalAssetBrowserPreferenceModel } from '../services/asset-browser-preference-presenter.js';
import { parseEnabledField } from '../services/asset-category-validation.js';
import {
  LOGS_PAGE_SIZE_VALUES,
  LOGS_TIMEZONE_VALUES,
  PageDefaultValidationError,
  PAGE_DEFAULT_DEFINITIONS,
} from '../services/page-defaults-service.js';
import { TAG_NAME_MAX, TagNotFoundError, TagValidationError } from '../services/tag-service.js';
import { OpenLocallySettingsValidationError } from '../services/open-locally-settings-service.js';
import { SocialPrepSettingsValidationError } from '../services/social-prep-settings-service.js';
import { NoteRevisionSettingsValidationError } from '../services/note-revision-settings-service.js';
import { ClockFormatSettingsValidationError, validateClockFormat } from '../services/clock-format-settings-service.js';
import { PROJECT_IMAGE_FIELDS, PROJECT_IMAGE_SETTINGS } from '../services/project-image-settings-service.js';
import { presentGeneratedImageRebuild } from '../static/client/generated-image-rebuild-presenter.js';
import {
  ProjectOptionCatalogueConflictError,
  ProjectOptionCatalogueIntegrityError,
  ProjectOptionCatalogueValidationError,
} from '../services/project-option-catalogue-service.js';
import { presentProjectOptionCatalogue } from '../services/project-option-presenter.js';
import { ReleaseSignatureValidationError } from '../services/release-signature-settings-service.js';
import {
  RELEASE_SIGNATURE_CREATE_OPERATION,
  RELEASE_SIGNATURE_CREATION_SCOPE,
} from '../services/release-signature-creation-operations.js';
import {
  ASSET_CATEGORY_DEFAULT_CREATE_OPERATION,
  ASSET_CATEGORY_DEFAULT_CREATION_SCOPE,
  TAG_CREATE_OPERATION,
  TAG_CREATION_SCOPE,
} from '../services/settings-creation-operations.js';
import {
  PROJECT_OPTION_CREATE_OPERATION,
  projectOptionCreationScope,
} from '../services/project-option-creation-operations.js';
import { extractCreationTicket, separateCreationTransport } from '../middleware/creation-operation-transport.js';
import { runCreationDelivery, sendCreationDisposition } from './creation-operations.js';
import {
  PreviewCategoryValidationError,
  PREVIEW_CATEGORY_DISABLED_VALUE,
} from '../services/preview-category-settings-service.js';
import {
  AUTO_SCAN_LAST_COMPLETED_AT_KEY,
  AUTO_SCAN_NEXT_SCHEDULED_AT_KEY,
} from '../services/automatic-project-scan-scheduler.js';
import { APPLICATION_LOG_LEVELS } from '../services/application-logger.js';
import {
  LOG_TIME_OPTIONS,
  LOG_TIME_PRESETS,
  formatLogRecord,
  resolveLogSinceMs,
  safeLogViewerText,
} from '../services/application-log-presentation.js';
import { ApplicationLogExportError, buildApplicationLogExport } from '../services/application-log-export.js';
import { ApplicationLogRepositoryError } from '../data/application-log-repository.js';
import {
  buildPageDefaultsDialogModel,
  handlePageDefaultsPost,
} from './page-defaults.js';

function createNotFound() {
  const err = new Error('Not found');
  err.status = 404;
  return err;
}

// Native Restore installation refusals that changed nothing and may succeed
// once other work or the web application's own database access has ended.
const RESTORE_RETRYABLE_REFUSALS = new Set(['conflict', 'frontend_open', 'frontend_unconfirmed', 'closure_unconfirmed']);
// Attempts to settle a hosted Restore's adoption whose reply is lost; a
// repeated settlement is answered as the first one ended.
const RESTORE_SETTLE_ATTEMPTS = 3;

// Controlled, curated notice text keyed by a fixed code — never the raw
// exception message, so an internal failure detail can never reach a
// rendered page (see BackupError's own message-safety contract).
const NOTICES = {
  backup_created: { variant: 'success', text: 'Backup created successfully.' },
  backup_failed: { variant: 'error', text: 'Backup creation failed. The previous backups are unaffected.' },
  restore_success: { variant: 'success', text: 'Database restored from the selected backup.' },
  restore_failed: { variant: 'error', text: 'Restore failed. The database was left unchanged.' },
  restore_conflict: { variant: 'warning', text: 'Restore cannot start while conflicting work is active. Please wait for it to finish.' },
  backup_deleted: { variant: 'success', text: 'Backup deleted.' },
  delete_failed: { variant: 'error', text: 'Could not delete the backup. It may have already been removed.' },
  password_rotated: { variant: 'success', text: 'Password changed. Sign in again with the new password.' },
  backup_created_prune_warning: {
    variant: 'warning',
    text: 'Backup created successfully, but one or more older backups could not be automatically pruned. Check the backup directory permissions.',
  },
  backup_created_cleanup_warning: {
    variant: 'warning',
    text: 'Backup created successfully, but its final cleanup did not complete. Check the backup directory.',
  },
  backup_uncertain: {
    variant: 'warning',
    text: 'The backup could not be confirmed. Check the list below before creating another backup.',
  },
  delete_uncertain: {
    variant: 'warning',
    text: 'The deletion could not be confirmed. Check the list below.',
  },
  authentication_disabled: {
    variant: 'warning',
    text: 'Authentication has been disabled. Anyone who can reach this server can access CreatorCrate.',
  },
  auth_already_enabled: { variant: 'error', text: 'Authentication is already enabled.' },
  auth_already_disabled: { variant: 'error', text: 'Authentication is already disabled.' },
  auth_transition_conflict: {
    variant: 'error',
    text: 'Another authentication change is already in progress. Please try again in a moment.',
  },
  auth_transition_failed: {
    variant: 'error',
    text: 'Could not change the authentication setting. The previous configuration is still active.',
  },
  auth_transition_unresolved: {
    variant: 'warning',
    text: 'The authentication change could not be confirmed. The setting currently reads unchanged, but the change may still take effect. Check this page again before trying again.',
  },
  auth_transition_busy: {
    variant: 'error',
    text: 'Authentication is busy, so nothing was changed. Try again in a moment.',
  },
  auth_transition_observed_disabled: {
    variant: 'warning',
    text: 'The change could not be confirmed, but authentication now reads as disabled, and CreatorCrate is using that setting. Anyone who can reach this server can access CreatorCrate.',
  },
  password_uncertain: {
    variant: 'warning',
    text: 'The password change could not be confirmed. If you are signed out, sign in with the new password; otherwise try again.',
  },
  restore_unavailable: {
    variant: 'error',
    text: 'Restore is not available right now. The database was left unchanged.',
  },
  restore_cleanup_warning: {
    variant: 'warning',
    text: 'Database restored from the selected backup, but the replaced database could not be removed afterwards. CreatorCrate refuses to start until that is resolved; see the deployment guide.',
  },
  category_added: { variant: 'success', text: 'Asset category default added.' },
  category_updated: { variant: 'success', text: 'Asset category default updated.' },
  category_enabled: { variant: 'success', text: 'Asset category default enabled.' },
  category_disabled: { variant: 'success', text: 'Asset category default disabled.' },
  category_deleted: { variant: 'success', text: 'Asset category default deleted.' },
  category_reordered: { variant: 'success', text: 'Asset category order updated.' },
  category_reorder_invalid: {
    variant: 'error',
    text: 'The submitted category order is invalid. Submit every global category exactly once.',
  },
  category_reorder_failed: {
    variant: 'error',
    text: 'Could not update the order. No changes were made.',
  },
  category_mutation_failed: {
    variant: 'error',
    text: 'Could not save the asset category default. Please try again.',
  },
  global_default_saved: { variant: 'success', text: 'Global asset-browser default saved.' },
  preview_category_saved: { variant: 'success', text: 'Preview category saved.' },
  defaults_saved: { variant: 'success', text: 'Defaults saved successfully.' },
  generated_images_rebuild_queued: { variant: 'success', text: 'Generated-image rebuild queued.' },
  tag_created: { variant: 'success', text: 'Tag created successfully.' },
  tag_renamed: { variant: 'success', text: 'Tag renamed successfully.' },
  tag_deleted: { variant: 'success', text: 'Tag deleted successfully.' },
  nsfw_filter_enabled: { variant: 'success', text: 'NSFW Filter enabled.' },
  nsfw_filter_disabled: { variant: 'success', text: 'NSFW Filter disabled.' },
  social_prep_saved: { variant: 'success', text: 'Social Preparation settings saved.' },
  open_locally_saved: { variant: 'success', text: 'Open locally mapping saved.' },
  open_locally_cleared: { variant: 'success', text: 'Open locally mapping removed.' },
  logging_cleared: { variant: 'success', text: 'Application logs cleared.' },
};

const NSFW_FILTER_NOTICES = new Set(['nsfw_filter_enabled', 'nsfw_filter_disabled']);
const NSFW_FILTER_ANCHOR = 'defaults-nsfw-filter';

function resolveNotice(code) {
  return Object.prototype.hasOwnProperty.call(NOTICES, code) ? NOTICES[code] : null;
}

// The native Backup owner (src/native/backup-client.js) reports what each
// operation established; the outgoing service either succeeds or throws.
function backupCreatedNotice(result) {
  if (result.pruneWarnings && result.pruneWarnings.length > 0) return 'backup_created_prune_warning';
  if (result.warnings && result.warnings.length > 0) return 'backup_created_cleanup_warning';
  return 'backup_created';
}

function backupUncertain(error) {
  return error instanceof NativeBackupError && error.disposition === 'uncertain';
}

// The Settings overview's Backup counts. A service that aggregates them
// page by page (the native owner, L4-WP3-D04) never lists its inventory
// whole; the outgoing service still lists it. Null when they could not be
// established, so the overview shows them as unavailable, never as partial.
async function backupOverview(backupService) {
  try {
    if (typeof backupService.summarizeBackups === 'function') return await backupService.summarizeBackups();
    const backups = await backupService.listBackups();
    return {
      count: backups.length,
      invalidCount: backups.filter((b) => !b.valid).length,
      latest: backups[0] ?? null,
    };
  } catch {
    return null;
  }
}

// A Backup table cursor from `?after=<filename>&after_ms=<ms>` (older page)
// or `?before=<filename>&before_ms=<ms>` (newer page). Anything else,
// including a malformed or conflicting cursor, is the newest page.
function backupTableCursor(query) {
  const key = (name, ms) => {
    const filename = typeof query?.[name] === 'string' ? query[name] : null;
    const modifiedMs = typeof query?.[ms] === 'string' && /^-?\d{1,16}$/.test(query[ms]) ? Number(query[ms]) : null;
    return filename !== null && isManagedBackupFilename(filename) && Number.isSafeInteger(modifiedMs)
      ? { filename, modifiedMs }
      : null;
  };
  const after = key('after', 'after_ms');
  const before = key('before', 'before_ms');
  if (after && !before) return { after };
  if (before && !after) return { before };
  return {};
}

function backupTableUrl(direction, cursor) {
  if (!cursor) return null;
  const params = new URLSearchParams({ [direction]: cursor.filename, [`${direction}_ms`]: String(cursor.modifiedMs) });
  return `/settings/backups?${params}`;
}

// One page of the Settings Backup table under a paging service (the native
// owner, L4-WP3-D04), or the outgoing service's complete listing. Null when
// it could not be read, so the page shows it as unavailable.
async function backupTable(backupService, query) {
  try {
    if (typeof backupService.listBackupPage !== 'function') {
      return { backups: await backupService.listBackups(), page: null };
    }
    const listed = await backupService.listBackupPage(backupTableCursor(query));
    return {
      backups: listed.backups,
      page: {
        total: listed.total,
        first: listed.newer + 1,
        last: listed.total - listed.older,
        previousUrl: backupTableUrl('before', listed.previous),
        nextUrl: backupTableUrl('after', listed.next),
      },
    };
  } catch {
    return null;
  }
}

async function findManagedBackup(backupService, filename) {
  if (typeof backupService.findBackup === 'function') return backupService.findBackup(filename);
  return (await backupService.listBackups()).find((entry) => entry.filename === filename) ?? null;
}

const DEFAULTS_PAGE_SECTIONS = Object.freeze([
  Object.freeze({ page: 'new_project', title: 'New Projects', anchor: 'defaults-new-projects' }),
]);

const DEFAULTS_POST_SECTIONS = Object.freeze([
  ...DEFAULTS_PAGE_SECTIONS,
  Object.freeze({ page: 'releases' }),
  Object.freeze({ page: 'calendar' }),
]);

// WP14a: legacy-posted pages whose explicit Save / Reset defaults transport is
// generation-fenced. Their legacy writes advance that generation.
// C2: Releases joins Calendar, so a legacy Releases Sort/Order write fences an
// older explicit Releases Save / Reset defaults.
const LEGACY_FENCED_DEFAULTS_PAGES = new Set(['releases', 'calendar']);

const NOTE_REVISION_RETENTION_FIELD = 'noteRevisionRetention';
const CLOCK_FORMAT_FIELD = 'clockFormat';

const PROJECT_OPTION_CATALOGUES = Object.freeze({
  status: Object.freeze({
    routeId: 'status',
    kind: 'status',
    title: 'Project Status',
    anchor: 'defaults-project-status',
    getter: 'getStatusCatalogue',
  }),
  'project-type': Object.freeze({
    routeId: 'project-type',
    kind: 'projectType',
    title: 'Project Type',
    anchor: 'defaults-project-type',
    getter: 'getProjectTypeCatalogue',
  }),
});

const PROJECT_OPTION_SUCCESS_NOTICES = Object.freeze({
  project_option_added: 'Option added.',
  project_option_color_updated: 'Option color updated.',
  project_options_reordered: 'Option order updated.',
  project_option_deleted: 'Option deleted.',
});

const DEFAULT_OPTION_LABELS = Object.freeze({
  view: 'Default view',
  sort: 'Default sort',
  order: 'Default order',
  pageSize: 'Assets per page',
  assetViewer: Object.freeze({
    view: 'Default view',
    sort: 'Default sort',
    order: 'Default order',
    pageSize: 'Default page size',
  }),
  calendar: Object.freeze({ view: 'Desktop view' }),
  new_project: Object.freeze({
    status: 'Status',
    projectType: 'Project Type',
  }),
});

const DEFAULT_VALUE_LABELS = Object.freeze({
  calendar: Object.freeze({ view: Object.freeze({ grid: 'Calendar', list: 'List' }) }),
  new_project: Object.freeze({
    status: Object.freeze({
      tbd: 'TBD',
      planned: 'Planned',
      'in-progress': 'In progress',
      ready: 'Ready',
      completed: 'Completed',
    }),
  }),
  projects: Object.freeze({
    view: Object.freeze({ grid: 'Grid', list: 'List' }),
    sort: Object.freeze({ updated: 'Recently updated', created: 'Recently created', title: 'Title' }),
    order: Object.freeze({ asc: 'Ascending', desc: 'Descending' }),
  }),
  projectAssets: Object.freeze({
    view: Object.freeze({ grid: 'Grid', list: 'List' }),
    sort: Object.freeze({
      filename: 'Filename',
      modified: 'Modified date',
      size: 'File size',
      category: 'Category & location',
    }),
    order: Object.freeze({ asc: 'Ascending', desc: 'Descending' }),
    pageSize: Object.freeze({
      10: '10',
      25: '25',
      50: '50',
      100: '100',
      150: '150',
      200: '200',
      all: 'View All',
    }),
  }),
  assetViewer: Object.freeze({
    view: Object.freeze({ grid: 'Grid', list: 'List' }),
    sort: Object.freeze({
      filename: 'Filename',
      modified: 'Modified',
      size: 'Size',
      category: 'Category',
      project: 'Project',
    }),
    order: Object.freeze({ asc: 'Ascending', desc: 'Descending' }),
    pageSize: Object.freeze({ 10: '10', 25: '25', 50: '50', 100: '100' }),
  }),
});

function pageDefaultFieldName(page, option) {
  return `${page}${option.charAt(0).toUpperCase()}${option.slice(1)}`;
}

function defaultValueLabel(page, option, value) {
  return DEFAULT_VALUE_LABELS[page]?.[option]?.[value] || value;
}

function optionValueLabel(page, option, value, optionCatalogue) {
  return optionCatalogue.find((candidate) => candidate.value === value)?.label
    || defaultValueLabel(page, option, value);
}

function readSubmittedPageDefaults(body, service) {
  const rawBody = body && typeof body === 'object' ? body : {};
  const values = Object.fromEntries(
    DEFAULTS_POST_SECTIONS.map(({ page }) => [
      page,
      Object.fromEntries(
        Object.keys(PAGE_DEFAULT_DEFINITIONS[page]).map((option) => {
          const fieldName = pageDefaultFieldName(page, option);
          return [
            option,
            Object.hasOwn(rawBody, fieldName)
              ? rawBody[fieldName]
              : service.resolve(page, option),
          ];
        })
      ),
    ])
  );
  return values;
}

function defaultsPageWasSubmitted(body, page) {
  if (DEFAULTS_PAGE_SECTIONS.some((section) => section.page === page)) return true;
  const rawBody = body && typeof body === 'object' ? body : {};
  return Object.keys(PAGE_DEFAULT_DEFINITIONS[page])
    .some((option) => Object.hasOwn(rawBody, pageDefaultFieldName(page, option)));
}

function getPageDefaultsService(req) {
  const service = req.app?.locals?.pageDefaultsService;
  if (!service) {
    throw new Error('Settings Defaults requires app.locals.pageDefaultsService.');
  }
  return service;
}

function getClockFormatSettingsService(req) {
  const service = req.app?.locals?.clockFormatSettingsService;
  if (!service) {
    throw new Error('Settings Defaults requires app.locals.clockFormatSettingsService.');
  }
  return service;
}

function getProjectImageSettingsService(req) {
  const service = req.app?.locals?.projectImageSettingsService;
  if (!service) throw new Error('Settings Defaults requires app.locals.projectImageSettingsService.');
  return service;
}

function getTagService(req) {
  const service = req.app?.locals?.tagService;
  if (!service) {
    throw new Error('Settings Tags requires app.locals.tagService.');
  }
  return service;
}

function getOpenLocallySettingsService(req) {
  const service = req.app?.locals?.openLocallySettingsService;
  if (!service) {
    throw new Error('Settings Open locally requires app.locals.openLocallySettingsService.');
  }
  return service;
}

function getNsfwFilterSettingsService(req) {
  const service = req.app?.locals?.nsfwFilterSettingsService;
  if (!service) {
    throw new Error('Settings NSFW Filter requires app.locals.nsfwFilterSettingsService.');
  }
  return service;
}

function getSocialPrepSettingsService(req) {
  const service = req.app?.locals?.socialPrepSettingsService;
  if (!service) {
    throw new Error('Settings Social Preparation requires app.locals.socialPrepSettingsService.');
  }
  return service;
}

function formatScanTimestamp(value, clockFormat) {
  if (typeof value !== 'string' || value.length === 0) return null;
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return null;
  return `${formatLocalDate(date)} ${formatLocalTime(date, clockFormat)}`;
}

function buildAutomaticScanTiming(appMetaRepository, intervalMinutes, clockFormat) {
  if (!Number.isSafeInteger(intervalMinutes) || intervalMinutes <= 0) return null;

  return {
    lastScan: formatScanTimestamp(appMetaRepository.getValue(AUTO_SCAN_LAST_COMPLETED_AT_KEY), clockFormat),
    nextScan: formatScanTimestamp(appMetaRepository.getValue(AUTO_SCAN_NEXT_SCHEDULED_AT_KEY), clockFormat),
  };
}

function logSettingsActivity(applicationLogger, event, context = {}, message = 'Settings activity completed.') {
  try {
    applicationLogger?.info?.({
      event,
      kind: 'activity',
      subsystem: 'settings',
      message,
      context,
    });
  } catch {
    // Activity logging must never alter a completed Settings mutation.
  }
}

const LOG_TIMEZONE_LABELS = Object.freeze({
  local: 'Local / Browser timezone',
  UTC: 'UTC',
  'America/New_York': 'Eastern',
  'America/Chicago': 'Central',
  'America/Denver': 'Mountain',
  'America/Los_Angeles': 'Pacific',
});
const LOG_TIMEZONE_OPTIONS = Object.freeze(
  LOGS_TIMEZONE_VALUES.map((value) => Object.freeze({ value, label: LOG_TIMEZONE_LABELS[value] }))
);
const LOGS_PAGE_DEFAULTS = 'logs';
const LOGS_DEFAULT_LABELS = Object.freeze({
  fields: Object.freeze({
    level: 'Level',
    kind: 'Kind',
    subsystem: 'Subsystem',
    time: 'Time range',
    pageSize: 'Items per page',
    timezone: 'Timezone',
    autoRefresh: 'Auto-refresh',
  }),
  options: Object.freeze({
    level: Object.freeze({ '': 'Any level' }),
    kind: Object.freeze({ '': 'Any kind', activity: 'Activity', diagnostic: 'Diagnostic' }),
    subsystem: Object.freeze({ '': 'Any subsystem' }),
    time: Object.freeze({
      '': 'Any time', hour: 'Last hour', day: 'Last 24 hours', '7d': 'Last 7 days', '30d': 'Last 30 days',
    }),
    pageSize: Object.freeze({ '25': '25', '50': '50', '75': '75', '100': '100' }),
    timezone: LOG_TIMEZONE_LABELS,
    autoRefresh: Object.freeze({ enabled: 'Enabled', disabled: 'Disabled' }),
  }),
});
const LOGS_DEFAULTS_NOTICE = 'Logs defaults saved successfully.';

function parseLogPage(value) {
  if (typeof value !== 'string' || !/^[1-9]\d*$/.test(value)) return 1;
  const page = Number(value);
  return Number.isSafeInteger(page) ? page : 1;
}

function getLogsDefaultsQuery(query) {
  const values = query && typeof query === 'object' ? { ...query } : {};
  if (!LOGS_PAGE_SIZE_VALUES.includes(values.pageSize)) delete values.pageSize;
  return values;
}

function buildLogFilters(query, options) {
  const allowed = {
    level: new Set([...APPLICATION_LOG_LEVELS, ...options.levels]),
    kind: new Set(['activity', 'diagnostic', ...options.kinds]),
    subsystem: new Set(options.subsystems),
  };
  const filters = Object.fromEntries(
    ['level', 'kind', 'subsystem']
      .filter((field) => typeof query?.[field] === 'string' && allowed[field].has(query[field]))
      .map((field) => [field, query[field]])
  );
  if (typeof query?.time === 'string' && Object.hasOwn(LOG_TIME_PRESETS, query.time)) {
    filters.time = query.time;
  }
  return filters;
}

function buildLogsUrl(filters, page = 1) {
  const params = new URLSearchParams();
  for (const field of ['level', 'kind', 'subsystem', 'time', 'pageSize']) {
    if (filters[field]) params.set(field, filters[field]);
  }
  if (page > 1) params.set('page', String(page));
  const query = params.toString();
  return query ? '/settings/logs?' + query : '/settings/logs';
}

function isSafeLogFilterValue(value) {
  return typeof value === 'string' && safeLogViewerText(value, '') === value;
}

function getLogFilterOptions(applicationLogRepository) {
  const repositoryFilterOptions = applicationLogRepository.listFilterOptions();
  return {
    levels: [...APPLICATION_LOG_LEVELS].sort(),
    kinds: ['activity', 'diagnostic'],
    subsystems: repositoryFilterOptions.subsystems.filter(isSafeLogFilterValue),
  };
}

function buildLogsDefaultOptionCatalogues(filterOptions) {
  return {
    pageSize: LOGS_PAGE_SIZE_VALUES.map((value) => ({ value, label: value })),
    subsystem: [
      { value: '', label: 'Any subsystem' },
      ...filterOptions.subsystems.map((value) => ({ value, label: value })),
    ],
    timezone: LOG_TIMEZONE_OPTIONS,
  };
}

function renderLogsPage(req, res, {
  appName,
  applicationLogRepository,
  applicationLogDefaultPageSize,
  status = 200,
  logsDefaultsDialogOpen = req.query?.defaults === '1',
  logsDefaultsSubmittedValues = null,
  logsDefaultsErrors = {},
} = {}) {
  const filterOptions = getLogFilterOptions(applicationLogRepository);
  const optionCatalogues = buildLogsDefaultOptionCatalogues(filterOptions);
  const logFilterDropdowns = {
    level: filterOptions.levels.map((value) => ({ value, label: value })),
    kind: filterOptions.kinds.map((value) => ({ value, label: value })),
    subsystem: filterOptions.subsystems.map((value) => ({ value, label: value })),
    time: LOG_TIME_OPTIONS.slice(1),
    pageSize: LOGS_PAGE_SIZE_VALUES.map((value) => ({ value, label: value })),
  };
  const pageDefaultsService = getPageDefaultsService(req);
  const resolvedDefaults = pageDefaultsService.resolvePageDefaults(
    LOGS_PAGE_DEFAULTS,
    getLogsDefaultsQuery(req.query),
    optionCatalogues,
  );
  const filters = {
    ...buildLogFilters(resolvedDefaults, filterOptions),
    pageSize: resolvedDefaults.pageSize,
  };
  const pageSize = Number(resolvedDefaults.pageSize) || applicationLogDefaultPageSize;
  const sinceMs = resolveLogSinceMs(filters.time, Date.now());
  const repositoryFilters = sinceMs === undefined ? filters : { ...filters, sinceMs };
  const totalLogs = applicationLogRepository.count(repositoryFilters);
  const totalPages = Math.max(1, Math.ceil(totalLogs / pageSize));
  const page = Math.min(parseLogPage(req.query?.page), totalPages);
  const logs = applicationLogRepository.findPage({
    ...repositoryFilters,
    page,
    pageSize,
  }).map((record) => formatLogRecord(record, resolvedDefaults.timezone, res.locals.clockFormat));
  const logsDefaults = buildPageDefaultsDialogModel({
    pageDefaultsService,
    page: LOGS_PAGE_DEFAULTS,
    labels: LOGS_DEFAULT_LABELS,
    submittedValues: logsDefaultsSubmittedValues,
    errors: logsDefaultsErrors,
    optionCatalogues,
  });

  res.status(status).render('settings/logs.njk', {
    appName,
    notice: resolveNotice(req.query.notice),
    logs,
    filters,
    filterOptions,
    logFilterDropdowns,
    logsDefaults,
    logsDefaultsDialogOpen,
    timezone: resolvedDefaults.timezone,
    clockFormat: res.locals.clockFormat,
    autoRefreshEnabled: resolvedDefaults.autoRefresh === 'enabled' && page === 1,
    autoRefreshPreferenceEnabled: resolvedDefaults.autoRefresh === 'enabled',
    page,
    totalPages,
    totalLogs,
    refreshUrl: buildLogsUrl(filters, page),
    clearFiltersUrl: buildLogsUrl({ pageSize: filters.pageSize }),
    clearUrl: buildLogsUrl(filters).replace('/settings/logs', '/settings/logs/clear'),
    previousUrl: page > 1 ? buildLogsUrl(filters, page - 1) : null,
    nextUrl: page < totalPages ? buildLogsUrl(filters, page + 1) : null,
  });
}

const LOG_EXPORT_FILTER_FIELDS = Object.freeze(['level', 'kind', 'subsystem', 'time']);
// Viewer-only parameters a client may carry over from the Logs URL. The export
// is never paginated, so they are accepted and ignored.
const LOG_EXPORT_IGNORED_PARAMS = Object.freeze(['page', 'pageSize']);

class LogExportRequestError extends Error {
  constructor(status, code, message) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

function invalidLogExportFilter(message) {
  return new LogExportRequestError(400, 'INVALID_EXPORT_FILTER', message);
}

/**
 * Strictly validate explicit export filters, then resolve them through the same
 * saved-defaults pipeline as the viewer. Unlike the viewer, which falls back to
 * "any" for unrecognized input, an unsupported value is rejected so a typo can
 * never silently broaden the export. An explicitly empty value clears that
 * filter; an absent one uses the saved Logs default.
 */
function resolveLogExportFilters(req, applicationLogRepository) {
  const query = req.query && typeof req.query === 'object' ? req.query : {};
  for (const key of Object.keys(query)) {
    if (!LOG_EXPORT_FILTER_FIELDS.includes(key) && !LOG_EXPORT_IGNORED_PARAMS.includes(key)) {
      throw invalidLogExportFilter('The export request contains an unsupported parameter.');
    }
  }

  const filterOptions = getLogFilterOptions(applicationLogRepository);
  const allowed = {
    level: new Set(filterOptions.levels),
    kind: new Set(filterOptions.kinds),
    subsystem: new Set(filterOptions.subsystems),
    time: new Set(Object.keys(LOG_TIME_PRESETS)),
  };
  const explicit = {};
  for (const field of LOG_EXPORT_FILTER_FIELDS) {
    if (!Object.hasOwn(query, field)) continue;
    const value = query[field];
    if (typeof value !== 'string') {
      throw invalidLogExportFilter(`The ${field} filter must be a single value.`);
    }
    if (value !== '' && !allowed[field].has(value)) {
      throw invalidLogExportFilter(`The selected ${field} filter is not supported.`);
    }
    explicit[field] = value;
  }

  const resolvedDefaults = getPageDefaultsService(req).resolvePageDefaults(
    LOGS_PAGE_DEFAULTS,
    explicit,
    buildLogsDefaultOptionCatalogues(filterOptions),
  );
  return buildLogFilters(resolvedDefaults, filterOptions);
}

function buildLogExportFilename(generatedAt) {
  // 2026-10-08T12:34:56.789Z -> 20261008T123456Z: ASCII only, no separators.
  const stamp = generatedAt.replace(/\.\d+Z$/, 'Z').replace(/[-:]/g, '');
  return `creatorcrate-logs-${stamp}.txt`;
}

function classifyLogExportError(err) {
  if (err instanceof LogExportRequestError) return err;
  if (err instanceof ApplicationLogRepositoryError && err.code === 'EXPORT_LIMIT_EXCEEDED') {
    return new LogExportRequestError(422, 'EXPORT_LIMIT_EXCEEDED',
      'More than 50,000 log entries match the selected filters. Narrow the filters and try again.');
  }
  if (err instanceof ApplicationLogExportError && err.code === 'EXPORT_TOO_LARGE') {
    return new LogExportRequestError(422, 'EXPORT_TOO_LARGE',
      'The logs export would be larger than 20 MiB. Narrow the filters and try again.');
  }
  return null;
}

function sendLogExportError(req, res, { status, code, message }) {
  res.setHeader('Cache-Control', 'private, no-store');
  res.status(status);
  if (req.get('accept')?.includes('application/json')) {
    return res.json({ status: 'error', code, message });
  }
  return res.render('error.njk', { status, message });
}

function renderTagsPage(req, res, {
  appName,
  status = 200,
  notice = null,
  submittedName = '',
  errors = {},
} = {}) {
  const tags = getTagService(req).listTags();
  res.status(status).render('settings/tags.njk', {
    appName,
    tags,
    notice,
    submittedName,
    errors,
    errorMessages: Object.values(errors),
    tagNameMax: TAG_NAME_MAX,
  });
}

function renderTagEditPage(res, {
  appName,
  tag,
  status = 200,
  notice = null,
  submittedName,
  errors = {},
} = {}) {
  res.status(status).render('settings/tag-edit.njk', {
    appName,
    tag,
    notice,
    submittedName: submittedName === undefined ? tag.display_name : submittedName,
    errors,
    errorMessages: Object.values(errors),
    tagNameMax: TAG_NAME_MAX,
  });
}

function renderOpenLocallyPage(req, res, {
  appName,
  projectsRoot,
  status = 200,
  notice = null,
  submittedValue = null,
  errors = {},
} = {}) {
  const service = getOpenLocallySettingsService(req);
  const configuredPath = service.getWindowsProjectsPath();
  res.status(status).render('settings/open-locally.njk', {
    appName,
    projectsRoot,
    notice,
    configuredPath,
    submittedValue,
    errors,
    errorMessages: Object.values(errors),
  });
}

function renderSocialPrepPage(req, res, {
  appName,
  status = 200,
  notice = null,
  errors = {},
} = {}) {
  res.status(status).render('settings/social-prep.njk', {
    appName,
    settings: getSocialPrepSettingsService(req).getSettings(),
    notice,
    errors,
    errorMessages: Object.values(errors),
  });
}

function getNoteRevisionSettingsService(req) {
  const service = req.app?.locals?.noteRevisionSettingsService;
  if (!service) {
    throw new Error('Settings Defaults requires app.locals.noteRevisionSettingsService.');
  }
  return service;
}

function getProjectOptionCatalogueService(req) {
  const service = req.app?.locals?.projectOptionCatalogueService;
  if (!service) {
    throw new Error('Settings Defaults requires app.locals.projectOptionCatalogueService.');
  }
  return service;
}

function requireProjectOptionCatalogue(routeId) {
  const definition = PROJECT_OPTION_CATALOGUES[routeId];
  if (!definition) throw createNotFound();
  return definition;
}

function projectOptionSuccessFeedback(req, definition) {
  if (req.query?.catalogue !== definition.routeId) return null;
  const text = PROJECT_OPTION_SUCCESS_NOTICES[req.query?.notice];
  return text ? { code: 'SUCCESS', variant: 'success', text } : null;
}

function buildProjectOptionEditor(req, definition, {
  feedback = projectOptionSuccessFeedback(req, definition),
  addDraft = null,
  entries,
  unavailable = false,
} = {}) {
  const service = getProjectOptionCatalogueService(req);
  const catalogueEntries = entries || service.getDeletionMetadata(definition.kind);
  return {
    ...definition,
    entries: presentProjectOptionCatalogue(catalogueEntries, definition.kind),
    feedback,
    addDraft: {
      name: addDraft?.name || '',
      color: '#22D3EE',
    },
    unavailable,
  };
}

function buildProjectOptionEditors(req) {
  return Object.values(PROJECT_OPTION_CATALOGUES)
    .map((definition) => buildProjectOptionEditor(req, definition));
}

function projectOptionFailure(error) {
  if (error instanceof ProjectOptionCatalogueValidationError) {
    return {
      status: 422,
      feedback: {
        code: 'VALIDATION_ERROR',
        variant: 'error',
        text: Object.values(error.errors || {})[0] || 'The submitted option is invalid.',
        errors: { ...(error.errors || {}) },
      },
    };
  }
  if (error instanceof ProjectOptionCatalogueConflictError) {
    return {
      status: 409,
      feedback: { code: error.code, variant: 'error', text: error.message },
    };
  }
  if (error instanceof ProjectOptionCatalogueIntegrityError) {
    const storedCatalogueUnavailable = error.code === 'CATALOGUE_MISSING'
      || error.code === 'CATALOGUE_INVALID';
    return {
      status: 500,
      unavailable: storedCatalogueUnavailable,
      feedback: {
        code: error.code || 'CATALOGUE_INVALID',
        variant: 'error',
        text: error.code === 'CATALOGUE_MISSING'
          ? 'This Project option catalogue is unavailable because its saved data is missing.'
          : (error.code === 'CATALOGUE_REFERENCE_INTEGRITY'
              ? 'Project references changed unexpectedly. No changes were made.'
              : 'This Project option catalogue is unavailable because its saved data is invalid.'),
      },
    };
  }
  return {
    status: 500,
    feedback: {
      code: 'UNEXPECTED_ERROR',
      variant: 'error',
      text: 'The Project option could not be saved. No changes were made.',
    },
  };
}

function renderProjectOptionEditorFailure(req, res, definition, error, { addDraft } = {}) {
  const failure = projectOptionFailure(error);
  let entries = [];
  let unavailable = failure.unavailable || false;
  if (!unavailable) {
    try {
      entries = getProjectOptionCatalogueService(req).getDeletionMetadata(definition.kind);
    } catch {
      unavailable = true;
    }
  }
  res.status(failure.status).render('settings/project-option-catalogue.njk', {
    editor: buildProjectOptionEditor(req, definition, {
      feedback: failure.feedback,
      addDraft,
      entries,
      unavailable,
    }),
  });
}

function readProjectOptionDeleteReplacement(body) {
  const rawBody = body && typeof body === 'object' && !Array.isArray(body) ? body : {};
  const unexpected = Object.keys(rawBody)
    .filter((key) => key !== '_csrf' && key !== 'replacement');
  if (unexpected.length > 0) {
    throw new ProjectOptionCatalogueValidationError({
      replacement: `Unexpected fields are not allowed: ${unexpected.join(', ')}.`,
    });
  }
  if (!Object.hasOwn(rawBody, 'replacement')) return undefined;
  if (typeof rawBody.replacement !== 'string') {
    throw new ProjectOptionCatalogueValidationError({
      replacement: 'Replacement must be one Project option value.',
    });
  }
  return rawBody.replacement;
}

function projectOptionRedirect(res, definition, notice) {
  const query = new URLSearchParams({ catalogue: definition.routeId, notice });
  res.redirect(`/settings/defaults?${query}`);
}

function buildDefaultsPageModel(service, {
  submittedValues = null,
  errors = {},
} = {}) {
  const hasSubmittedValues = submittedValues !== null;
  const sections = DEFAULTS_PAGE_SECTIONS.map(({ page, title, anchor }) => ({
    page,
    title,
    anchor,
    fields: Object.keys(PAGE_DEFAULT_DEFINITIONS[page]).map((option) => {
      const definition = PAGE_DEFAULT_DEFINITIONS[page][option];
      const optionCatalogue = service.getOptionCatalogue(page, option);
      const name = pageDefaultFieldName(page, option);
      const savedValue = service.getSavedDefault(page, option);
      const fallbackValue = service.getFallback(page, option);
      const effectiveValue = service.resolve(page, option);
      const submittedValue = hasSubmittedValues
        ? submittedValues[page]?.[option]
        : effectiveValue;
      const error = errors[name] || null;
      const showSubmittedValue = hasSubmittedValues
        && Boolean(error)
        && typeof submittedValue === 'string'
        && !optionCatalogue.some(({ value }) => value === submittedValue);

      return {
        id: name,
        name,
        label: DEFAULT_OPTION_LABELS[page]?.[option] ?? DEFAULT_OPTION_LABELS[option],
        options: optionCatalogue.map(({ value, label }) => ({
          value,
          label: label || defaultValueLabel(page, option, value),
        })),
        selectedValue: submittedValue,
        savedLabel: savedValue === undefined
          ? null
          : optionValueLabel(page, option, savedValue, optionCatalogue),
        fallbackLabel: optionValueLabel(page, option, fallbackValue, optionCatalogue),
        usesFallback: savedValue === undefined,
        error,
        showSubmittedValue,
        submittedOptionValue: showSubmittedValue ? submittedValue : null,
        submittedDisplayValue: Array.isArray(submittedValue)
          ? submittedValue.join(', ')
          : submittedValue,
      };
    }),
  }));

  const errorMessages = [...Object.values(errors)];

  return {
    sections,
    hasErrors: errorMessages.length > 0,
    errorMessages,
  };
}

function noteRevisionRetentionDisplayValue(value) {
  if (typeof value === 'string' || typeof value === 'number') return String(value);
  if (Array.isArray(value)) return value.map((item) => String(item)).join(', ');
  return '';
}

function buildNoteRevisionRetentionModel(service, {
  submittedValue,
  submitted = false,
  error = null,
} = {}) {
  const setting = service.getRevisionRetentionSetting();
  return {
    id: NOTE_REVISION_RETENTION_FIELD,
    name: NOTE_REVISION_RETENTION_FIELD,
    value: submitted
      ? noteRevisionRetentionDisplayValue(submittedValue)
      : String(setting.value),
    usesFallback: setting.isDefault,
    effectiveValue: String(setting.value),
    error,
  };
}

function previewCategoryIsEnabled(category) {
  return category?.enabled === 1 || category?.enabled === true;
}

function previewCategorySlug(category) {
  return category?.directory_slug ?? category?.directorySlug;
}

function previewCategoryDisplayName(category) {
  return category?.display_name ?? category?.displayName ?? `Category ${category?.id}`;
}

function previewCategoryErrorMessage(error) {
  if (typeof error?.errors?.value === 'string') return error.errors.value;
  if (error?.errors && typeof error.errors === 'object') {
    const first = Object.values(error.errors).find((value) => typeof value === 'string');
    if (first) return first;
  }
  return typeof error?.message === 'string' ? error.message : null;
}

function buildPreviewCategoryModel({
  previewCategorySettingsService,
  categories,
  submittedValue,
  error,
} = {}) {
  const allCategories = Array.isArray(categories) ? categories : [];
  const enabledCategories = allCategories
    .filter(previewCategoryIsEnabled)
    .map((category) => ({
      displayName: previewCategoryDisplayName(category),
      directorySlug: previewCategorySlug(category),
    }))
    .filter((category) => typeof category.directorySlug === 'string' && category.directorySlug.length > 0);
  const storedValue = previewCategorySettingsService.getPreviewCategory();
  const validValues = new Set([
    PREVIEW_CATEGORY_DISABLED_VALUE,
    ...enabledCategories.map((category) => category.directorySlug),
  ]);
  const storedCategory = allCategories.find((category) => previewCategorySlug(category) === storedValue);
  const storedAvailable = validValues.has(storedValue);
  const submittedValueProvided = typeof submittedValue === 'string';
  const selectedValue = submittedValueProvided
    ? submittedValue
    : (storedAvailable ? storedValue : '');
  const submittedOption = submittedValueProvided
    && submittedValue.length > 0
    && !validValues.has(submittedValue)
    ? {
        value: submittedValue,
        label: 'Submitted value is unavailable; choose a valid replacement.',
      }
    : null;
  let selectionPlaceholder = null;
  if (selectedValue === '') {
    const unavailableLabel = !submittedValueProvided && !storedAvailable
      ? storedCategory
        ? `${previewCategoryDisplayName(storedCategory)} (disabled)`
        : (typeof storedValue === 'string' && storedValue.length > 0
          ? `Category "${storedValue}" (unavailable)`
          : 'Invalid saved preview category')
      : null;
    selectionPlaceholder = {
      value: '',
      label: unavailableLabel
        ? `Saved setting unavailable — ${unavailableLabel}.`
        : 'Choose a valid replacement…',
      disabled: true,
    };
  }

  let storedLabel = 'Invalid saved preview category';
  if (storedValue === PREVIEW_CATEGORY_DISABLED_VALUE) {
    storedLabel = 'Disabled';
  } else if (storedCategory) {
    storedLabel = `${previewCategoryDisplayName(storedCategory)}${previewCategoryIsEnabled(storedCategory) ? '' : ' (disabled)'}`;
  } else if (typeof storedValue === 'string' && storedValue.length > 0) {
    storedLabel = `Category "${storedValue}" (unavailable)`;
  }

  return {
    disabledValue: PREVIEW_CATEGORY_DISABLED_VALUE,
    enabledCategories,
    storedValue,
    storedLabel,
    options: [
      { value: PREVIEW_CATEGORY_DISABLED_VALUE, label: 'Disabled' },
      ...enabledCategories.map((category) => ({
        value: category.directorySlug,
        label: category.displayName,
      })),
    ],
    selectedValue,
    submittedOption,
    selectionPlaceholder,
    errorMessage: previewCategoryErrorMessage(error),
  };
}

function validateSubmittedPageDefaults(service, submittedValues, body) {
  const errors = {};
  const validatedValues = {};

  for (const { page } of DEFAULTS_POST_SECTIONS) {
    if (!defaultsPageWasSubmitted(body, page)) continue;
    try {
      validatedValues[page] = service.validatePageDefaults(page, submittedValues[page]);
    } catch (err) {
      if (!(err instanceof PageDefaultValidationError)) throw err;
      for (const [option, message] of Object.entries(err.errors || {})) {
        errors[pageDefaultFieldName(page, option)] = message;
      }
    }
  }

  return { errors, validatedValues };
}

function renderDefaultsPage(req, res, {
  appName,
  status = 200,
  notice = null,
  submittedValues = null,
  submittedNoteRevisionRetention,
  noteRevisionRetentionSubmitted = false,
  submittedClockFormat,
  clockFormatSubmitted = false,
  submittedImageValues = null,
  errors = {},
  nsfwFilterErrors = [],
} = {}) {
  const service = getPageDefaultsService(req);
  const noteRevisionSettingsService = getNoteRevisionSettingsService(req);
  const clockFormatSetting = getClockFormatSettingsService(req).getClockFormatSetting();
  const imageSettingsService = getProjectImageSettingsService(req);
  const imageSettings = Object.fromEntries(Object.keys(PROJECT_IMAGE_SETTINGS).map((name) => {
    const field = PROJECT_IMAGE_FIELDS[name];
    const setting = imageSettingsService.getSetting(name);
    const value = submittedImageValues && Object.hasOwn(submittedImageValues, field)
      ? submittedImageValues[field]
      : setting.value;
    return [name, {
      id: field,
      value: typeof value === 'string' || typeof value === 'number' ? String(value) : '',
      effectiveValue: setting.value,
      isDefault: setting.isDefault,
      error: errors[field] || null,
    }];
  }));
  res.status(status).render('settings/defaults.njk', {
    appName,
    notice,
    projectOptionEditors: buildProjectOptionEditors(req),
    ...buildDefaultsPageModel(service, {
      submittedValues,
      errors,
    }),
    noteRevisionRetention: buildNoteRevisionRetentionModel(noteRevisionSettingsService, {
      submittedValue: submittedNoteRevisionRetention,
      submitted: noteRevisionRetentionSubmitted,
      error: errors[NOTE_REVISION_RETENTION_FIELD] || null,
    }),
    clockFormat: {
      value: clockFormatSubmitted && !errors[CLOCK_FORMAT_FIELD]
        ? submittedClockFormat
        : clockFormatSetting.value,
      savedValue: clockFormatSetting.value,
      usesFallback: clockFormatSetting.isDefault,
      error: errors[CLOCK_FORMAT_FIELD] || null,
    },
    imageSettings,
    imageRebuild: presentGeneratedImageRebuild(req.app.locals.generatedImageRebuildService?.readStatus()),
    // The NSFW Filter section keeps its own form, region, and errors.
    nsfwFilter: {
      enabled: getNsfwFilterSettingsService(req).isEnabled(),
      errors: nsfwFilterErrors,
    },
  });
}

/**
 * Phase 11.2 — server-rendered backup management and guarded restore.
 *
 * @param {object} opts
 * @param {string} opts.appName
 * @param {import('better-sqlite3').Database} opts.db - the app's live connection
 * @param {ReturnType<import('../services/backup-service.js').createBackupService>} opts.backupService
 * @param {{active: boolean}} opts.maintenanceState - shared, mutated in place
 * @param {(newDb: import('better-sqlite3').Database) => void} [opts.onDatabaseReplaced]
 *   Called after a restore (success or a rolled-back failure) leaves the
 *   caller with a new live connection. The caller is responsible for
 *   re-pointing every other service/route at it — this module never touches
 *   any connection but the one it was given.
 */
function transitionFailureNotice(result) {
  if (result.alreadyEnabled) return 'auth_already_enabled';
  if (result.alreadyDisabled) return 'auth_already_disabled';
  if (result.conflict) return 'auth_transition_conflict';
  return 'auth_transition_failed';
}

// The notice of a native transition that was refused, or whose own outcome
// is unresolved while the standing still reads the previous mode.
function nativeTransitionNotice(result) {
  if (result.outcome === 'conflict') return 'auth_transition_conflict';
  if (result.outcome === 'busy') return 'auth_transition_busy';
  if (result.outcome === 'unresolved') return 'auth_transition_unresolved';
  const code = result.refusal?.code;
  if (code === 'already_enabled') return 'auth_already_enabled';
  if (code === 'already_disabled' || code === 'authentication_disabled') return 'auth_already_disabled';
  if (code === 'superseded') return 'auth_transition_conflict';
  return 'auth_transition_failed';
}

// A transition after which the running application refuses new requests
// until it is restarted: confirmed but not adopted, observed in the
// standing but not adopted, or unresolved with the standing unreadable.
function renderAdoptionFailed(res, result = { outcome: 'adoption_failed' }) {
  res.status(503);
  res.set('Cache-Control', 'no-store');
  let message;
  if (result.outcome === 'observed_adoption_failed') {
    message = `The change could not be confirmed, but authentication now reads as ${result.enabled ? 'enabled' : 'disabled'}. `
      + 'CreatorCrate could not apply that setting while running. Restart CreatorCrate to apply it. Work already in progress continues.';
  } else if (result.outcome === 'unresolved_blocked') {
    message = 'The authentication change could not be confirmed, and CreatorCrate could not read the current setting. '
      + 'Restart CreatorCrate, then check Settings > Security. Work already in progress continues.';
  } else {
    message = 'The authentication change was saved, but CreatorCrate could not apply it while running. '
      + 'Restart CreatorCrate to finish applying it. Work already in progress continues.';
  }
  return res.render('error.njk', { status: 503, message });
}

const BLOCKING_TRANSITION_OUTCOMES = new Set(['adoption_failed', 'observed_adoption_failed', 'unresolved_blocked']);

/**
 * Settings > Security over the native authentication owner: the
 * same pages, fields, notices and redirects as the outgoing workflows; the
 * owner validates, verifies and commits every change
 * (auth/native-security-transitions.js).
 */
function mountNativeSecurityRoutes(router, { appName, nativeSecurity, cookieOptions, applicationLogger }) {
  const { transitions, enabled, unavailable } = nativeSecurity;

  if (enabled) {
    router.get('/security', (req, res) => {
      res.render('settings/security.njk', {
        appName, notice: resolveNotice(req.query.notice), errors: [], currentPasswordError: null,
      });
    });

    router.post('/security/password', async (req, res, next) => {
      try {
        const result = await transitions.changePassword(getSessionToken(req, cookieOptions), {
          current: req.body?.currentPassword, next: req.body?.newPassword, confirmation: req.body?.confirmPassword,
        });
        if (result.outcome === 'committed') {
          logSettingsActivity(applicationLogger, 'security.password_changed');
          clearSessionCookie(res, cookieOptions);
          return res.redirect('/login?notice=password_rotated');
        }
        if (result.outcome === 'no_session' || result.refusal?.code === 'initiating_session_invalid') {
          clearSessionCookie(res, cookieOptions);
          return res.redirect('/login');
        }
        if (result.outcome === 'uncertain') return res.redirect('/settings/security?notice=password_uncertain');
        const code = result.refusal?.code;
        if (code === 'current_password_incorrect' || code === 'invalid_new_credentials') {
          res.status(400);
          return res.render('settings/security.njk', {
            appName,
            notice: null,
            errors: code === 'invalid_new_credentials' ? credentialProblems(result.refusal) : [],
            currentPasswordError: code === 'current_password_incorrect' ? 'Current password is incorrect.' : null,
          });
        }
        return res.redirect(`/settings/security?notice=${nativeTransitionNotice(result)}`);
      } catch (error) {
        if (error instanceof NativeAuthorityUnavailableError) return unavailable(req, res);
        return next(error);
      }
    });

    router.get('/security/disable', (_req, res) => {
      res.render('settings/disable-confirm.njk', { appName, currentPasswordError: null });
    });

    router.post('/security/disable', async (req, res, next) => {
      try {
        const result = await transitions.disable(getSessionToken(req, cookieOptions), {
          username: res.locals.auth?.username, current: req.body?.currentPassword,
        });
        if (result.outcome === 'committed') {
          logSettingsActivity(applicationLogger, 'security.disabled');
          clearSessionCookie(res, cookieOptions);
          return res.redirect('/settings/security?notice=authentication_disabled');
        }
        // The standing reads disabled and is in use; whether this request
        // made the change is not established, so it is not reported as done.
        if (result.outcome === 'observed_adopted') {
          clearSessionCookie(res, cookieOptions);
          return res.redirect('/settings/security?notice=auth_transition_observed_disabled');
        }
        if (BLOCKING_TRANSITION_OUTCOMES.has(result.outcome)) return renderAdoptionFailed(res, result);
        if (result.outcome === 'no_session' || result.refusal?.code === 'initiating_session_invalid') {
          clearSessionCookie(res, cookieOptions);
          return res.redirect('/login');
        }
        if (result.refusal?.code === 'current_password_incorrect') {
          res.status(400);
          return res.render('settings/disable-confirm.njk', { appName, currentPasswordError: 'Current password is incorrect.' });
        }
        return res.redirect(`/settings/security?notice=${nativeTransitionNotice(result)}`);
      } catch (error) {
        if (error instanceof NativeAuthorityUnavailableError) return unavailable(req, res);
        return next(error);
      }
    });
    return;
  }

  router.get('/security', (req, res) => {
    res.render('settings/security-disabled.njk', {
      appName, notice: resolveNotice(req.query.notice), errors: [], retainedUsername: '',
    });
  });

  router.post('/security/enable', async (req, res, next) => {
    const username = typeof req.body?.username === 'string' ? req.body.username.trim().toLowerCase() : '';
    try {
      const result = await transitions.enable({
        username, password: req.body?.password, confirmation: req.body?.confirmPassword,
      });
      if (result.outcome === 'committed') {
        logSettingsActivity(applicationLogger, 'security.enabled');
        return res.redirect('/login?notice=authentication_enabled');
      }
      // The standing reads enabled and is in use; whether this request made
      // the change (and with these credentials) is not established.
      if (result.outcome === 'observed_adopted') return res.redirect('/login?notice=authentication_observed_enabled');
      if (BLOCKING_TRANSITION_OUTCOMES.has(result.outcome)) return renderAdoptionFailed(res, result);
      if (result.refusal?.code === 'invalid_new_credentials') {
        res.status(400);
        return res.render('settings/security-disabled.njk', {
          appName, notice: null, errors: credentialProblems(result.refusal), retainedUsername: username,
        });
      }
      return res.redirect(`/settings/security?notice=${nativeTransitionNotice(result)}`);
    } catch (error) {
      if (error instanceof NativeAuthorityUnavailableError) return unavailable(req, res);
      return next(error);
    }
  });
}

function parseCategoryId(value) {
  const id = Number.parseInt(value, 10);
  if (!Number.isInteger(id) || id < 1 || String(id) !== String(value)) {
    return null;
  }
  return id;
}

function parseTagId(value) {
  const id = Number.parseInt(value, 10);
  if (!Number.isInteger(id) || id < 1 || String(id) !== String(value)) {
    return null;
  }
  return id;
}

// Directory-slug uniqueness is enforced by a case-insensitive unique index,
// not by the service's own validation — a conflicting insert/update throws
// straight from better-sqlite3 rather than an AssetCategoryValidationError.
function isDuplicateSlugError(err) {
  return (
    err != null &&
    err.code === 'SQLITE_CONSTRAINT_UNIQUE' &&
    typeof err.message === 'string' &&
    err.message.includes('asset_category_defaults')
  );
}

/**
 * Parse the batch reorder form contract: one `orderedCategoryIds` field whose
 * value is a comma-separated list of canonical positive integer IDs. An empty
 * string represents the complete empty set; a missing field is invalid.
 */
function parseOrderedCategoryIds(raw) {
  if (raw === undefined || raw === null) {
    throw new AssetCategoryValidationError({
      orderedCategoryIds: 'Submit the complete ordered category ID list.',
    });
  }
  if (Array.isArray(raw) || typeof raw !== 'string') {
    throw new AssetCategoryValidationError({
      orderedCategoryIds: 'Category IDs must be submitted as one comma-separated value.',
    });
  }
  if (raw === '') return [];
  if (!/^[1-9]\d*(?:,[1-9]\d*)*$/.test(raw)) {
    throw new AssetCategoryValidationError({
      orderedCategoryIds: 'Category IDs must be canonical positive integers separated by commas.',
    });
  }

  const ids = raw.split(',').map((value) => Number(value));
  if (ids.some((id) => !Number.isSafeInteger(id) || id <= 0)) {
    throw new AssetCategoryValidationError({
      orderedCategoryIds: 'Category IDs must be safe positive integers.',
    });
  }
  return ids;
}

const CATEGORY_DEFAULTS_DESTINATION = '/settings/asset-categories';
const CATEGORY_DEFAULT_DELETE_FAILED_MESSAGE = 'The asset category default could not be deleted. Nothing was deleted. Please try again.';

function sendCategoryDefaultDeleteError(res, status, code, message, extra = {}) {
  return res.status(status).json({ status: 'error', code, message, ...extra });
}

function readSettingValue(read) {
  try {
    const value = read();
    return typeof value === 'string' ? value : null;
  } catch {
    return null;
  }
}

/**
 * WP11C: the enhanced Delete of a global asset category default (Settings →
 * Asset Categories). The service and its rules are unchanged: any existing
 * default may be deleted (there are no built-in, required or in-use
 * restrictions), by its stable AUTOINCREMENT id, which is never reused. The
 * delete is one database statement: only the default row goes. Categories
 * already copied into projects are independent rows and are untouched, as are
 * their assets, files and release selections; surviving defaults keep their
 * saved display_order. The global asset browser default and the preview
 * category store a slug and are not rewritten: a slug naming the deleted
 * default reads as unavailable afterward (the affects flags say so).
 * This only says what happened:
 * - 200 outcome 'deleted': this request deleted the default.
 * - 404 ASSET_CATEGORY_DEFAULT_NOT_FOUND, outcome 'refused': no such default
 *   (never existed, or already deleted); this request deleted nothing.
 * - 500 ASSET_CATEGORY_DEFAULT_DELETE_FAILED, outcome 'failed': the delete
 *   failed and the default, read again in the same synchronous request, still
 *   exists, so nothing was deleted.
 * - 500 ASSET_CATEGORY_DEFAULT_DELETE_UNKNOWN, outcome 'unknown': the delete
 *   failed and the default could not be shown to still exist.
 * Messages never carry backend detail.
 */
function handleCategoryDefaultDeleteJson(res, services, id) {
  const { assetCategoryService, assetBrowserPreferenceService, previewCategorySettingsService } = services;
  res.set('Cache-Control', 'no-store');
  res.vary('Accept');
  const notFound = (categoryId = id) => sendCategoryDefaultDeleteError(res, 404, 'ASSET_CATEGORY_DEFAULT_NOT_FOUND',
    'This asset category default no longer exists. Nothing was deleted.', {
      outcome: 'refused', ...(categoryId === null ? {} : { categoryId }),
    });
  const failed = (categoryId) => sendCategoryDefaultDeleteError(res, 500, 'ASSET_CATEGORY_DEFAULT_DELETE_FAILED',
    CATEGORY_DEFAULT_DELETE_FAILED_MESSAGE, { outcome: 'failed', categoryId });
  const findCurrent = () => assetCategoryService.listDefaults().find((row) => row.id === id) || null;
  if (id === null) return notFound(null);

  let existing;
  try {
    existing = findCurrent();
  } catch {
    // Nothing has been attempted yet.
    return failed(id);
  }
  if (!existing) return notFound();
  const slug = existing.directory_slug;
  const browserDefault = readSettingValue(() => assetBrowserPreferenceService.getGlobalPreference()) === slug;
  const previewCategory = readSettingValue(() => previewCategorySettingsService.getPreviewCategory()) === slug;

  let deleted;
  try {
    deleted = assetCategoryService.deleteDefault(id);
  } catch (err) {
    if (err instanceof AssetCategoryNotFoundError) return notFound();
    // The service and its database are synchronous, so no other request ran
    // between its failure and this read: a default that still exists proves
    // nothing was deleted. Anything else is not proof either way.
    let current = null;
    let readable = true;
    try { current = findCurrent(); } catch { readable = false; }
    if (readable && current) return failed(id);
    return sendCategoryDefaultDeleteError(res, 500, 'ASSET_CATEGORY_DEFAULT_DELETE_UNKNOWN',
      'Could not confirm whether the asset category default was deleted.', { outcome: 'unknown', categoryId: id });
  }
  if (deleted !== true) {
    // No row removed: this request deleted nothing. Said as a refusal only
    // when the default is shown to be gone (it went before the statement ran).
    let current = null;
    let readable = true;
    try { current = findCurrent(); } catch { readable = false; }
    if (readable && !current) return notFound();
    return failed(id);
  }
  return res.json({
    status: 'success',
    outcome: 'deleted',
    message: `Asset category default “${existing.display_name}” deleted.`,
    categoryId: existing.id,
    category: {
      id: existing.id,
      displayName: existing.display_name,
      directorySlug: slug,
      deleted: true,
    },
    // Saved settings that named this default by its slug; they keep that
    // value, which now reads as unavailable.
    affects: { browserDefault, previewCategory },
    refresh: true,
    redirect: CATEGORY_DEFAULTS_DESTINATION,
  });
}

// Full order array with the given id swapped one position toward `direction`.
// Returns null if the id isn't present; returns the unchanged order if
// already at the boundary (a no-op move).
function buildMovedOrder(categories, id, direction) {
  const ids = categories.map((c) => c.id);
  const index = ids.indexOf(id);
  if (index === -1) return null;
  const swapWith = direction === 'up' ? index - 1 : index + 1;
  if (swapWith < 0 || swapWith >= ids.length) return ids;
  const reordered = [...ids];
  [reordered[index], reordered[swapWith]] = [reordered[swapWith], reordered[index]];
  return reordered;
}

// ID-07.2b — keyed Settings creation (settings-creation-operations.js): the
// JSON answer of a scripted Create tag / Add category default. A committed
// delivery (first or replayed) names the page the existing native success
// redirects to, so the page refreshes exactly as before; a refusal carries
// the existing field `errors` map, so a genuine naming conflict is shown on
// its field with the draft kept. Every other outcome is the shared typed
// contract only (the client keeps the draft on its recovery panel).
function settingsCreationPresentation(successLocation) {
  return (disposition) => {
    if (disposition.disposition === 'committed') {
      return disposition.result?.state === 'available'
        ? { redirect: successLocation, created: disposition.result.result }
        : null;
    }
    if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
      return { errors: { ...disposition.fields } };
    }
    return null;
  };
}

export function createSettingsRouter({
  appName,
  releaseVersions = null,
  runningCoreVersion = () => null,
  db,
  assetCategoryService,
  backupService,
  maintenanceState,
  processingJobService,
  generatedImageRebuildService,
  beginReplacement,
  beginReplacementAfterRebuild,
  authService,
  cookieOptions,
  onDatabaseReplaced,
  authTransitionService,
  projectsRoot,
  databasePath,
  appDataRoot,
  backupRetentionCount,
  autoScanIntervalMinutes,
  appMetaRepository,
  releaseSignatureSettingsService,
  authSettings,
  assetBrowserPreferenceService,
  previewCategorySettingsService,
  applicationLogRepository,
  applicationLogDefaultPageSize,
  applicationLogger,
  creationOperationOrchestrator = null,
  nativeSecurity = null,
  hostedDatabase = null,
  blockApplication = null,
  invalidateRestoredSessions = () => nativeSecurity?.invalidateSessions?.(),
} = {}) {
  if (!assetBrowserPreferenceService) {
    throw new Error('createSettingsRouter requires an assetBrowserPreferenceService dependency.');
  }
  if (!previewCategorySettingsService) {
    throw new Error('createSettingsRouter requires a previewCategorySettingsService dependency.');
  }
  if (!appMetaRepository || typeof appMetaRepository.getValue !== 'function') {
    throw new Error('createSettingsRouter requires an appMetaRepository dependency.');
  }
  if (!releaseSignatureSettingsService || typeof releaseSignatureSettingsService.getConfiguration !== 'function') {
    throw new Error('createSettingsRouter requires a releaseSignatureSettingsService dependency.');
  }
  if (!applicationLogRepository || typeof applicationLogRepository.findPage !== 'function') {
    throw new Error('createSettingsRouter requires an applicationLogRepository dependency.');
  }
  if (!applicationLogger || typeof applicationLogger.info !== 'function') {
    throw new Error('createSettingsRouter requires an applicationLogger dependency.');
  }

  const router = express.Router();
  function signatureMutation(action) {
    return (req, res, next) => {
      try {
        res.json(action(req));
      } catch (error) {
        if (error instanceof ReleaseSignatureValidationError) {
          return res.status(422).json({ status: 'error', errors: error.errors });
        }
        return next(error);
      }
    };
  }

  router.get('/release-signatures', (_req, res, next) => {
    try {
      res.json(releaseSignatureSettingsService.getConfiguration());
    } catch (error) {
      next(error);
    }
  });
  // ID-07.2a — keyed signature addition (releases.signature.create,
  // release-signature-creation-operations.js). The catalogue document, the
  // identity row and the receipt commit together; a same-ticket retry
  // replays the original signature. Every keyed JSON answer also carries the
  // current catalogue (`version`, `entries`, `defaultId`), as the unkeyed
  // answer always did, so Manage Signatures reconciles the same way; a
  // refusal carries the existing `errors` map. Unkeyed requests run the
  // existing code unchanged.
  const addSignature = signatureMutation((req) => releaseSignatureSettingsService.add(req.body));
  const signatureCreationPresentation = (disposition) => {
    if (disposition.disposition === 'committed') {
      const signature = disposition.result?.state === 'available' ? disposition.result.result : null;
      return { ...releaseSignatureSettingsService.getConfiguration(), ...(signature ? { signature } : {}) };
    }
    if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
      return { errors: { ...disposition.fields } };
    }
    return null;
  };
  router.post('/release-signatures', (req, res, next) => {
    if (!extractCreationTicket(req).present) return addSignature(req, res, next);
    if (!creationOperationOrchestrator) return sendCreationDisposition(req, res, { disposition: 'unavailable' });
    try {
      return runCreationDelivery({
        orchestrator: creationOperationOrchestrator,
        req,
        res,
        operationType: RELEASE_SIGNATURE_CREATE_OPERATION,
        scope: RELEASE_SIGNATURE_CREATION_SCOPE,
        input: separateCreationTransport(req.body),
        presentation: signatureCreationPresentation,
        legacy: () => addSignature(req, res, next),
      });
    } catch (error) {
      return next(error);
    }
  });
  router.patch('/release-signatures/:id', signatureMutation((req) =>
    releaseSignatureSettingsService.edit(req.params.id, req.body)));
  router.delete('/release-signatures/:id', signatureMutation((req) =>
    releaseSignatureSettingsService.delete(req.params.id)));
  router.put('/release-signatures/order', signatureMutation((req) => {
    if (!req.body || Object.keys(req.body).length !== 1 || !Object.hasOwn(req.body, 'orderedIds')) {
      throw new ReleaseSignatureValidationError({ orderedIds: 'Order must be provided.' });
    }
    return releaseSignatureSettingsService.reorder(req.body.orderedIds);
  }));
  router.put('/release-signatures/default', signatureMutation((req) => {
    if (!req.body || Object.keys(req.body).length !== 1 || !Object.hasOwn(req.body, 'id')) {
      throw new ReleaseSignatureValidationError({ id: 'Default signature ID is required; use null to clear.' });
    }
    return releaseSignatureSettingsService.setDefault(req.body.id);
  }));
  const replaceDatabase = typeof onDatabaseReplaced === 'function' ? onDatabaseReplaced : () => {
    throw new Error('Database adoption is unavailable.');
  };

  // GET never mutates — the overview only reads backup listings and
  // deployment-controlled configuration values, never edits them.
  router.get('/', (req, res, next) => backupOverview(backupService).then((overview) => {
    res.render('settings/index.njk', {
      appName,
      authEnabled: nativeSecurity ? nativeSecurity.enabled : Boolean(authService),
      username: res.locals.auth?.username || null,
      backupsUnavailable: overview === null,
      latestBackup: overview?.latest ?? null,
      latestBackupRelative: overview?.latest ? formatRelativeTime(overview.latest.createdAt) : null,
      backupCount: overview?.count ?? 0,
      invalidBackupCount: overview?.invalidCount ?? 0,
      retentionCount: backupRetentionCount,
      autoScanIntervalMinutes,
      automaticScanTiming: buildAutomaticScanTiming(appMetaRepository, autoScanIntervalMinutes, res.locals.clockFormat),
      paths: { projectsRoot, databasePath, appDataRoot },
      versions: describeReleaseVersions(releaseVersions, runningCoreVersion()),
      session: authSettings
        ? {
            ttlHours: authSettings.sessionTtlHours,
            cookieSecure: authSettings.cookieSecure,
            trustProxy: authSettings.trustProxy,
            hstsEnabled: authSettings.hstsEnabled,
          }
        : null,
    });
  }).catch(next));

  // GET never mutates — listing only reads the managed backup directory.
  router.get('/backups', (req, res, next) => backupTable(backupService, req.query).then((table) => {
    res.render('settings/backups.njk', {
      appName,
      backups: table?.backups ?? [],
      backupPage: table?.page ?? null,
      backupsUnavailable: table === null,
      notice: resolveNotice(req.query.notice),
    });
  }).catch(next));

  router.get('/logs', (req, res, next) => {
    try {
      renderLogsPage(req, res, { appName, applicationLogRepository, applicationLogDefaultPageSize });
    } catch (err) {
      next(err);
    }
  });

  router.post('/logs/defaults', (req, res, next) => {
    const optionCatalogues = buildLogsDefaultOptionCatalogues(getLogFilterOptions(applicationLogRepository));
    let changedOptionCount = 0;

    handlePageDefaultsPost(req, res, next, {
      db,
      pageDefaultsService: getPageDefaultsService(req),
      page: LOGS_PAGE_DEFAULTS,
      successMessage: LOGS_DEFAULTS_NOTICE,
      saveErrorMessage: 'Logs defaults could not be saved. No changes were made.',
      optionCatalogues,
      onValidationError: ({ submittedValues, errors }) => {
        renderLogsPage(req, res, {
          appName,
          applicationLogRepository,
          applicationLogDefaultPageSize,
          status: 422,
          logsDefaultsDialogOpen: true,
          logsDefaultsSubmittedValues: submittedValues,
          logsDefaultsErrors: errors,
        });
      },
      saveValidatedValues: ({ validatedValues }) => {
        const service = getPageDefaultsService(req);
        for (const option of Object.keys(PAGE_DEFAULT_DEFINITIONS[LOGS_PAGE_DEFAULTS])) {
          const outcome = service.saveDefaultWithOutcome(
            LOGS_PAGE_DEFAULTS,
            option,
            validatedValues[option],
            optionCatalogues[option],
          );
          if (outcome.changed) changedOptionCount += 1;
        }
        if (changedOptionCount > 0) {
          logSettingsActivity(applicationLogger, 'settings.logs_defaults.updated', { changedOptionCount });
        }
      },
      onSuccess: ({ validatedValues }) => {
        res.redirect(buildLogsUrl(validatedValues));
      },
    });
  });

  // GET never mutates — downloads the complete filtered logs as a TXT file.
  // The export is built synchronously and fully in memory before any success
  // header is written: the maintenance gate admitted this request against the
  // live connection, nothing can close it mid-build, and an aborted request
  // leaves no temporary file, open transaction, or export state behind.
  router.get('/logs/export', (req, res) => {
    let result;
    try {
      const filters = resolveLogExportFilters(req, applicationLogRepository);
      result = buildApplicationLogExport({ applicationLogRepository, filters });
    } catch (err) {
      const known = classifyLogExportError(err);
      if (known) return sendLogExportError(req, res, known);
      try {
        applicationLogger.error({
          kind: 'diagnostic',
          subsystem: 'settings',
          event: 'logging.export_failed',
          message: 'The logs export failed unexpectedly.',
          error: err,
        });
      } catch {
        // Diagnostic logging must never replace the controlled response.
      }
      return sendLogExportError(req, res, {
        status: 500,
        code: 'EXPORT_FAILED',
        message: 'The logs export could not be generated. Try again later.',
      });
    }

    res.status(200);
    res.setHeader('Content-Type', 'text/plain; charset=utf-8');
    res.setHeader('Content-Disposition', `attachment; filename="${buildLogExportFilename(result.generatedAt)}"`);
    res.setHeader('Cache-Control', 'private, no-store');
    res.setHeader('X-Content-Type-Options', 'nosniff');
    res.setHeader('Content-Length', String(result.byteLength));
    // res.end, not res.send: no ETag/304 negotiation for a no-store download.
    return res.end(result.content);
  });

  // GET never mutates — this is the no-JavaScript confirmation fallback for
  // the destructive clear action.
  router.get('/logs/clear', (req, res) => {
    res.render('settings/logs-clear-confirm.njk', {
      appName,
      returnUrl: buildLogsUrl(buildLogFilters(req.query, getLogFilterOptions(applicationLogRepository))),
    });
  });

  router.post('/logs/clear', (req, res, next) => {
    try {
      const deletedCount = applicationLogRepository.clear();
      logSettingsActivity(applicationLogger, 'logging.cleared', { deletedCount }, 'Application logs cleared.');

      if (req.get('accept')?.includes('application/json')) return res.json({ status: 'success', deletedCount });
      res.redirect('/settings/logs?notice=logging_cleared');
    } catch (err) {
      return next(err);
    }
  });

  router.get('/defaults', (req, res) => {
    renderDefaultsPage(req, res, {
      appName,
      notice: resolveNotice(req.query.notice),
    });
  });

  router.get('/defaults/generated-images/rebuild-status', (_req, res) => {
    res.json(generatedImageRebuildService?.readStatus() ?? { version: 1, phase: 'idle' });
  });

  router.post('/defaults/generated-images/rebuild', (_req, res, next) => {
    if (!generatedImageRebuildService) return res.sendStatus(503);
    try {
      db.transaction(() => generatedImageRebuildService.queueManual())();
      generatedImageRebuildService.signal();
      res.redirect('/settings/defaults?notice=generated_images_rebuild_queued');
    } catch (error) { next(error); }
  });

  // ID-07.2d — keyed Project option addition (settings.project-option.create,
  // project-option-creation-operations.js). JSON only: the scripted Add row
  // is the one keyed caller. The catalogue document, the identity row and
  // the receipt commit together; a same-ticket retry replays the original
  // option instead of reporting the name as taken. Every keyed answer is the
  // shared typed contract plus, where it applies, the editor region the
  // unkeyed enhanced answer always swapped in (`html`): a committed delivery
  // (first or replayed) carries the region with the "Option added." notice
  // (what the native redirect renders); a refusal with field messages
  // carries `errors` and the region rendered with the draft name and those
  // errors (the existing validation feedback). Every other outcome carries
  // no region, so the client keeps the draft on its recovery panel. The
  // activity is recorded once, after the delivery that itself committed.
  // The type requires a key, so an unkeyed request is answered 428
  // CREATION_KEY_REQUIRED before any domain work.
  function withProjectOptionEditorRegion(req, res, definition, body, send) {
    const kind = body?.creation?.disposition;
    let options = null;
    if (kind === 'committed' && body.created) {
      options = { feedback: { code: 'SUCCESS', variant: 'success', text: PROJECT_OPTION_SUCCESS_NOTICES.project_option_added } };
    } else if ((kind === 'rejected' || kind === 'input-invalid') && body.errors) {
      options = {
        feedback: {
          code: 'VALIDATION_ERROR',
          variant: 'error',
          text: Object.values(body.errors)[0] || 'The submitted option is invalid.',
          errors: { ...body.errors },
        },
        addDraft: { name: typeof req.body?.name === 'string' ? req.body.name : '' },
      };
    }
    if (!options) return send(body);
    let editor;
    try {
      editor = buildProjectOptionEditor(req, definition, options);
    } catch {
      return send(body);
    }
    return res.render('settings/project-option-catalogue.njk', { editor }, (renderError, html) => (
      send(renderError || typeof html !== 'string' ? body : { ...body, html })
    ));
  }

  function deliverProjectOptionCreation(req, res, next, definition) {
    if (!creationOperationOrchestrator) return sendCreationDisposition(req, res, { disposition: 'unavailable' });
    const sendJson = res.json.bind(res);
    res.json = (body) => {
      res.json = sendJson;
      try {
        withProjectOptionEditorRegion(req, res, definition, body, sendJson);
      } catch {
        if (!res.headersSent) sendJson(body);
      }
      return res;
    };
    try {
      return runCreationDelivery({
        orchestrator: creationOperationOrchestrator,
        req,
        res,
        operationType: PROJECT_OPTION_CREATE_OPERATION,
        scope: projectOptionCreationScope(definition.routeId),
        input: separateCreationTransport(req.body || {}),
        presentation: (disposition) => {
          if (disposition.disposition === 'committed') {
            return disposition.result?.state === 'available' ? { created: disposition.result.result } : null;
          }
          if ((disposition.disposition === 'rejected' || disposition.disposition === 'input-invalid') && disposition.fields) {
            return { errors: { ...disposition.fields } };
          }
          return null;
        },
        afterDelivery: (disposition) => {
          if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
          if (disposition.result?.state !== 'available') return;
          logSettingsActivity(applicationLogger, 'settings.project_option.added', {
            catalogue: definition.routeId,
            value: disposition.result.result.value,
          });
        },
        // The adapter requires a key, so an unkeyed request runs no code of its own.
        legacy: () => sendCreationDisposition(req, res, { disposition: 'key-required' }),
      });
    } catch (error) {
      res.json = sendJson;
      return next(error);
    }
  }

  router.post('/defaults/project-options/:catalogue/add', (req, res, next) => {
    const definition = requireProjectOptionCatalogue(req.params.catalogue);
    return deliverProjectOptionCreation(req, res, next, definition);
  });

  router.post('/defaults/project-options/:catalogue/reorder', (req, res) => {
    const definition = requireProjectOptionCatalogue(req.params.catalogue);
    try {
      getProjectOptionCatalogueService(req)
        .reorderOptions(definition.kind, req.body?.orderedValues);
      logSettingsActivity(applicationLogger, 'settings.project_options.reordered', {
        catalogue: definition.routeId,
      });
      projectOptionRedirect(res, definition, 'project_options_reordered');
    } catch (error) {
      renderProjectOptionEditorFailure(req, res, definition, error);
    }
  });

  router.post('/defaults/project-options/:catalogue/:value/color', (req, res) => {
    const definition = requireProjectOptionCatalogue(req.params.catalogue);
    try {
      const option = getProjectOptionCatalogueService(req).updateOptionColor(definition.kind, {
        value: req.params.value,
        color: req.body?.color,
      });
      logSettingsActivity(applicationLogger, 'settings.project_option.color_updated', {
        catalogue: definition.routeId,
        value: option.value,
      });
      projectOptionRedirect(res, definition, 'project_option_color_updated');
    } catch (error) {
      renderProjectOptionEditorFailure(req, res, definition, error);
    }
  });

  router.post('/defaults/project-options/:catalogue/:value/delete', (req, res) => {
    const definition = requireProjectOptionCatalogue(req.params.catalogue);
    try {
      const replacement = readProjectOptionDeleteReplacement(req.body);
      getProjectOptionCatalogueService(req)
        .deleteOption(definition.kind, req.params.value, replacement);
      logSettingsActivity(applicationLogger, 'settings.project_option.deleted', {
        catalogue: definition.routeId,
        value: req.params.value,
      });
      projectOptionRedirect(res, definition, 'project_option_deleted');
    } catch (error) {
      renderProjectOptionEditorFailure(req, res, definition, error);
    }
  });

  router.post('/defaults', (req, res, next) => {
    const service = getPageDefaultsService(req);
    const noteRevisionSettingsService = getNoteRevisionSettingsService(req);
    const clockFormatSettingsService = getClockFormatSettingsService(req);
    const imageSettingsService = getProjectImageSettingsService(req);
    const rawBody = req.body && typeof req.body === 'object' ? req.body : {};
    const imageSettingsSubmitted = Object.values(PROJECT_IMAGE_FIELDS)
      .some((field) => Object.hasOwn(rawBody, field));
    const submittedImageValues = imageSettingsSubmitted ? rawBody : null;
    const clockFormatSubmitted = Object.hasOwn(
      req.body && typeof req.body === 'object' ? req.body : {},
      CLOCK_FORMAT_FIELD,
    );
    const submittedClockFormat = clockFormatSubmitted ? req.body[CLOCK_FORMAT_FIELD] : undefined;
    const noteRevisionRetentionSubmitted = Object.hasOwn(
      req.body && typeof req.body === 'object' ? req.body : {},
      NOTE_REVISION_RETENTION_FIELD,
    );
    const submittedNoteRevisionRetention = noteRevisionRetentionSubmitted
      ? req.body[NOTE_REVISION_RETENTION_FIELD]
      : undefined;
    const submittedValues = readSubmittedPageDefaults(req.body, service);
    let validation;
    try {
      validation = validateSubmittedPageDefaults(service, submittedValues, req.body);
      if (imageSettingsSubmitted) {
        const imageValidation = imageSettingsService.validateSubmitted(rawBody);
        validation.imageValues = imageValidation.values;
        Object.assign(validation.errors, imageValidation.errors);
      }
      if (clockFormatSubmitted) {
        try {
          validateClockFormat(submittedClockFormat);
        } catch (err) {
          if (!(err instanceof ClockFormatSettingsValidationError)) throw err;
          validation.errors[CLOCK_FORMAT_FIELD] = err.message;
        }
      }
    } catch (err) {
      return next(err);
    }

    if (Object.keys(validation.errors).length > 0) {
      renderDefaultsPage(req, res, {
        appName,
        status: 422,
        submittedValues,
        submittedClockFormat,
        clockFormatSubmitted,
        submittedImageValues,
        errors: validation.errors,
      });
      return;
    }

    const changedOptionsByPage = new Map();
    let imageRebuildQueued = false;
    try {
      db.transaction(() => {
        if (noteRevisionRetentionSubmitted) {
          const previousRetention = noteRevisionSettingsService.getRevisionRetention();
          const savedRetention = noteRevisionSettingsService.setRevisionRetention(
            submittedNoteRevisionRetention,
          );
          if (savedRetention !== previousRetention) changedOptionsByPage.set('notes', 1);
        }

        if (clockFormatSubmitted) {
          const previousClockFormat = clockFormatSettingsService.getClockFormat();
          clockFormatSettingsService.setClockFormat(submittedClockFormat);
          if (submittedClockFormat !== previousClockFormat) changedOptionsByPage.set('display', 1);
        }

        if (imageSettingsSubmitted) {
          const previousImagePolicy = imageSettingsService.getPolicy();
          const changed = imageSettingsService.saveValidated(validation.imageValues);
          if (changed) changedOptionsByPage.set('images', changed);
          if (changed && generatedImageRebuildService) {
            imageRebuildQueued = generatedImageRebuildService.queueAutomatic(
              previousImagePolicy, imageSettingsService.getPolicy(),
            );
          }
        }

        for (const { page } of DEFAULTS_POST_SECTIONS) {
          // WP14a / C2: a legacy write of Releases or Calendar defaults
          // advances that page's defaults generation in this same
          // transaction, so an explicit Save / Reset defaults prepared before
          // it is rejected as stale (409) instead of overwriting it.
          if (LEGACY_FENCED_DEFAULTS_PAGES.has(page) && defaultsPageWasSubmitted(req.body, page)) {
            service.recordUnfencedMutation(page);
          }
          for (const option of Object.keys(PAGE_DEFAULT_DEFINITIONS[page])) {
            if (!defaultsPageWasSubmitted(req.body, page)) continue;

            const outcome = service.saveDefaultWithOutcome(
              page,
              option,
              validation.validatedValues[page][option],
            );
            if (outcome.changed) {
              changedOptionsByPage.set(page, (changedOptionsByPage.get(page) || 0) + 1);
            }
          }
        }
      })();
    } catch (err) {
      if (err instanceof NoteRevisionSettingsValidationError) {
        renderDefaultsPage(req, res, {
          appName,
          status: 422,
          submittedValues,
          submittedNoteRevisionRetention,
          noteRevisionRetentionSubmitted: true,
          submittedClockFormat,
          clockFormatSubmitted,
          submittedImageValues,
          errors: {
            [NOTE_REVISION_RETENTION_FIELD]: err.errors?.revisionRetention || err.message,
          },
        });
        return;
      }
      return next(err);
    }

    if (imageRebuildQueued) generatedImageRebuildService.signal();

    const changedPages = [...DEFAULTS_POST_SECTIONS.map(({ page }) => page), 'notes', 'display', 'images']
      .filter((page) => changedOptionsByPage.has(page));
    if (changedPages.length > 0) {
      logSettingsActivity(applicationLogger, 'settings.defaults.updated', {
        changedPages,
        changedOptionCount: [...changedOptionsByPage.values()].reduce((count, value) => count + value, 0),
      });
    }
    res.redirect('/settings/defaults?notice=defaults_saved');
  });

  // NSFW Filter lives in Settings > Defaults; the legacy page URL redirects
  // there, keeping only its own recognized notices.
  router.get('/nsfw-filter', (req, res) => {
    const notice = NSFW_FILTER_NOTICES.has(req.query.notice) ? `?notice=${req.query.notice}` : '';
    res.redirect(`/settings/defaults${notice}#${NSFW_FILTER_ANCHOR}`);
  });

  router.post('/nsfw-filter', (req, res, next) => {
    let enabled;
    try {
      enabled = parseEnabledField(req.body?.enabled, { defaultValue: false });
    } catch (err) {
      if (err instanceof AssetCategoryValidationError) {
        renderDefaultsPage(req, res, {
          appName,
          status: 422,
          nsfwFilterErrors: Object.values(err.errors),
        });
        return;
      }
      return next(err);
    }

    const service = getNsfwFilterSettingsService(req);
    try {
      const outcome = service.setEnabledWithOutcome(enabled);
      if (outcome.changed) {
        logSettingsActivity(applicationLogger, 'settings.nsfw_filter.updated', { enabled });
      }
      res.redirect(`/settings/defaults?notice=${enabled ? 'nsfw_filter_enabled' : 'nsfw_filter_disabled'}#${NSFW_FILTER_ANCHOR}`);
    } catch (err) {
      return next(err);
    }
  });

  router.get('/social-prep', (req, res) => {
    renderSocialPrepPage(req, res, {
      appName,
      notice: resolveNotice(req.query.notice),
    });
  });

  router.post('/social-prep', (req, res, next) => {
    let enabled;
    try {
      enabled = parseEnabledField(req.body?.enabled, { defaultValue: false });
    } catch (err) {
      if (err instanceof AssetCategoryValidationError) {
        renderSocialPrepPage(req, res, {
          appName,
          status: 422,
          errors: err.errors,
        });
        return;
      }
      return next(err);
    }

    const platforms = req.body?.platforms === undefined
      ? []
      : (Array.isArray(req.body.platforms) ? req.body.platforms : [req.body.platforms]);
    const service = getSocialPrepSettingsService(req);
    try {
      service.setPlatforms(platforms);
      service.setEnabled(enabled);
      res.redirect('/settings/social-prep?notice=social_prep_saved');
    } catch (err) {
      if (err instanceof SocialPrepSettingsValidationError) {
        renderSocialPrepPage(req, res, {
          appName,
          status: 422,
          errors: err.errors,
        });
        return;
      }
      return next(err);
    }
  });

  // Keyed Settings creation (settings.tag.create,
  // settings.asset-category-default.create): JSON only, the scripted forms
  // being the one caller. Both types require a key, so an unkeyed request is
  // answered 428 CREATION_KEY_REQUIRED before any domain work. The entity,
  // its identity row and the receipt commit together; a same-ticket retry
  // replays the original.
  function deliverSettingsCreation(req, res, next, { operationType, scope, successLocation, afterDelivery = null }) {
    if (!creationOperationOrchestrator) return sendCreationDisposition(req, res, { disposition: 'unavailable' });
    try {
      return runCreationDelivery({
        orchestrator: creationOperationOrchestrator,
        req,
        res,
        operationType,
        scope,
        input: separateCreationTransport(req.body || {}),
        presentation: settingsCreationPresentation(successLocation),
        afterDelivery,
        // The adapters require a key, so an unkeyed request runs no code of its own.
        legacy: () => sendCreationDisposition(req, res, { disposition: 'key-required' }),
      });
    } catch (error) {
      return next(error);
    }
  }

  router.get('/tags', (req, res) => {
    renderTagsPage(req, res, {
      appName,
      notice: resolveNotice(req.query.notice),
    });
  });

  router.post('/tags', (req, res, next) => deliverSettingsCreation(req, res, next, {
    operationType: TAG_CREATE_OPERATION,
    scope: TAG_CREATION_SCOPE,
    successLocation: '/settings/tags?notice=tag_created',
    // The activity is recorded once, after the delivery that itself
    // committed (never on a replay, status read, recovery or Close).
    afterDelivery: (disposition) => {
      if (disposition.disposition !== 'committed' || disposition.replayed !== false) return;
      if (disposition.result?.state !== 'available') return;
      getTagService(req).recordTagCreatedActivity(disposition.result.result);
    },
  }));

  router.get('/tags/:tagId/edit', (req, res, next) => {
    const tagId = parseTagId(req.params.tagId);
    if (tagId === null) return next(createNotFound());

    try {
      const tag = getTagService(req).getTag(tagId);
      renderTagEditPage(res, { appName, tag });
    } catch (err) {
      if (err instanceof TagNotFoundError) return next(createNotFound());
      return next(err);
    }
  });

  router.post('/tags/:tagId/edit', (req, res, next) => {
    const tagId = parseTagId(req.params.tagId);
    if (tagId === null) return next(createNotFound());

    const submittedName = typeof req.body?.name === 'string' ? req.body.name : '';
    const service = getTagService(req);
    let tag;

    try {
      tag = service.getTag(tagId);
      service.renameTag(tagId, { name: submittedName });
      res.redirect('/settings/tags?notice=tag_renamed');
    } catch (err) {
      if (err instanceof TagNotFoundError) return next(createNotFound());
      if (err instanceof TagValidationError) {
        renderTagEditPage(res, {
          appName,
          tag,
          status: 422,
          submittedName,
          errors: err.errors || { name: err.message },
        });
        return;
      }
      return next(err);
    }
  });

  router.get('/tags/:tagId/delete', (req, res, next) => {
    const tagId = parseTagId(req.params.tagId);
    if (tagId === null) return next(createNotFound());

    try {
      const tag = getTagService(req).getTag(tagId);
      res.render('settings/tag-delete-confirm.njk', { appName, tag });
    } catch (err) {
      if (err instanceof TagNotFoundError) return next(createNotFound());
      return next(err);
    }
  });

  router.post('/tags/:tagId/delete', (req, res, next) => {
    const tagId = parseTagId(req.params.tagId);
    if (tagId === null) return next(createNotFound());

    try {
      getTagService(req).deleteTag(tagId);
      res.redirect('/settings/tags?notice=tag_deleted');
    } catch (err) {
      if (err instanceof TagNotFoundError) return next(createNotFound());
      return next(err);
    }
  });

  // ─── Open locally (v2) ─────────────────────────────────────────────────
  //
  // Configures the Windows projects root used to build v2 "Open locally"
  // URIs. The value is validated for shape only — the app runs in
  // Docker/Linux, so the service can never verify the Windows path exists.

  router.get('/open-locally', (req, res) => {
    renderOpenLocallyPage(req, res, {
      appName,
      projectsRoot,
      notice: resolveNotice(req.query.notice),
    });
  });

  router.post('/open-locally', (req, res, next) => {
    const submittedValue = typeof req.body?.windowsProjectsPath === 'string'
      ? req.body.windowsProjectsPath
      : '';

    const service = getOpenLocallySettingsService(req);
    try {
      const outcome = service.setWindowsProjectsPathWithOutcome(submittedValue);
      if (outcome.changed) {
        logSettingsActivity(applicationLogger, 'settings.open_locally.updated', { configured: true });
      }
      res.redirect('/settings/open-locally?notice=open_locally_saved');
    } catch (err) {
      if (err instanceof OpenLocallySettingsValidationError) {
        renderOpenLocallyPage(req, res, {
          appName,
          projectsRoot,
          status: 422,
          submittedValue,
          errors: err.errors || { windowsProjectsPath: err.message },
        });
        return;
      }
      return next(err);
    }
  });

  router.post('/open-locally/clear', (req, res, next) => {
    try {
      const outcome = getOpenLocallySettingsService(req).clearWindowsProjectsPathWithOutcome();
      if (outcome.changed) logSettingsActivity(applicationLogger, 'settings.open_locally.cleared', { configured: false });
      res.redirect('/settings/open-locally?notice=open_locally_cleared');
    } catch (err) {
      return next(err);
    }
  });

  if (nativeSecurity) {
    mountNativeSecurityRoutes(router, { appName, nativeSecurity, cookieOptions, applicationLogger });
  } else if (authService) {
    router.get('/security', (req, res) => {
      res.render('settings/security.njk', {
        appName,
        notice: resolveNotice(req.query.notice),
        errors: [],
        currentPasswordError: null,
      });
    });

    router.post('/security/password', (req, res) => {
      const result = authService.rotatePassword({
        currentPassword: req.body?.currentPassword,
        newPassword: req.body?.newPassword,
        confirmation: req.body?.confirmPassword,
      });
      if (!result.ok) {
        res.status(400);
        res.render('settings/security.njk', {
          appName,
          notice: null,
          errors: result.errors || [],
          currentPasswordError: result.currentPasswordError || null,
        });
        return;
      }
      logSettingsActivity(applicationLogger, 'security.password_changed');
      clearSessionCookie(res, cookieOptions);
      res.redirect('/login?notice=password_rotated');
    });

    // Phase 13 — guarded disable-authentication workflow. Only reachable
    // while authentication is enabled (requireAuth already protects it like
    // any other route; authTransitionService.disable() also independently
    // refuses if it somehow finds auth already disabled).
    router.get('/security/disable', (_req, res) => {
      res.render('settings/disable-confirm.njk', {
        appName,
        currentPasswordError: null,
      });
    });

    router.post('/security/disable', async (req, res, next) => {
      try {
        const result = await authTransitionService.disable({
        username: res.locals.auth?.username,
        currentPassword: req.body?.currentPassword,
        });
        if (!result.ok) {
          if (result.currentPasswordError) {
            res.status(400);
            res.render('settings/disable-confirm.njk', {
              appName,
              currentPasswordError: result.currentPasswordError,
            });
            return;
          }
          res.redirect(`/settings/security?notice=${transitionFailureNotice(result)}`);
          return;
        }
        logSettingsActivity(applicationLogger, 'security.disabled');
        clearSessionCookie(res, cookieOptions);
        res.redirect('/settings/security?notice=authentication_disabled');
      } catch (error) { next(error); }
    });
  } else {
    // Phase 13 — browser-based enable-authentication workflow. Available
    // only while authentication is disabled; the app has no session/auth
    // wall at all in this mode, so CSRF here is the disabled-mode anonymous
    // pepper-derived token (see middleware/csrf.js), not session-bound.
    router.get('/security', (req, res) => {
      res.render('settings/security-disabled.njk', {
        appName,
        notice: resolveNotice(req.query.notice),
        errors: [],
        retainedUsername: '',
      });
    });

    router.post('/security/enable', async (req, res, next) => {
      try {
        const username = typeof req.body?.username === 'string' ? req.body.username.trim().toLowerCase() : '';
        const result = await authTransitionService.enable({
          username,
          password: req.body?.password,
          confirmation: req.body?.confirmPassword,
        });
        if (!result.ok) {
          if (result.errors) {
            res.status(400);
            res.render('settings/security-disabled.njk', {
              appName,
              notice: null,
              errors: result.errors,
              retainedUsername: username,
            });
            return;
          }
          res.redirect(`/settings/security?notice=${transitionFailureNotice(result)}`);
          return;
        }
        logSettingsActivity(applicationLogger, 'security.enabled');
        res.redirect('/login?notice=authentication_enabled');
      } catch (error) { next(error); }
    });
  }

  router.post('/backups', async (req, res) => {
    try {
      const result = await backupService.createBackup(db);
      logSettingsActivity(applicationLogger, 'backup.created');
      res.redirect(`/settings/backups?notice=${backupCreatedNotice(result)}`);
    } catch (error) {
      // Never surface the internal exception text. A Backup that was never
      // published left nothing behind (its staging is discarded first); one
      // whose publication could not be confirmed is reported as such.
      res.redirect(`/settings/backups?notice=${backupUncertain(error) ? 'backup_uncertain' : 'backup_failed'}`);
    }
  });

  // GET never mutates — this is purely the confirmation view.
  router.get('/backups/:filename/restore', (req, res, next) => findManagedBackup(backupService, req.params.filename)
    .then((backup) => {
      if (!backup) return next(createNotFound());
      return res.render('settings/restore-confirm.njk', { appName, backup });
    })
    .catch(next));

  // Under the native host the worker owns Restore and adoption:
  // this request drives its preparation, installation, settlement and, when
  // needed, discard, each one Backup job under the request's own authority,
  // and adopts what the worker reports. The worker's preparation is private,
  // so the application keeps serving meanwhile. Only then is maintenance
  // taken and this graph's connection closed, which the worker confirms
  // before replacing anything; afterwards a database is attached only for
  // the generation the worker reports serving, through the same checks as
  // startup's. The worker admits no other work until this graph has adopted
  // that database and settled it, so maintenance ends only after the
  // settlement. An outcome that cannot be confirmed blocks the application
  // instead of serving a graph without a usable, settled database.
  //
  // One hosted Restore runs at a time in this process. A preparation's token
  // is held only by the request that prepared it, so a reversible
  // preparation found held when a Restore begins, or after a preparation
  // whose reply was lost, is one nobody can install: the worker is asked
  // which preparation it holds and that one is discarded by the recovery
  // reference it reports, never whatever happens to be held. A discard whose
  // reply is lost is asked again for the same preparation, never retargeted.
  let hostedRestoreRunning = false;

  async function restoreHosted(req, res) {
    const notice = (code) => res.redirect(`/settings/backups?notice=${code}`);
    if (typeof backupService?.prepareRestore !== 'function' || !hostedDatabase) return notice('restore_unavailable');
    if (hostedRestoreRunning) return notice('restore_conflict');
    hostedRestoreRunning = true;
    try {
      return await restoreHostedOnce(req, res, notice);
    } finally {
      hostedRestoreRunning = false;
    }
  }

  async function restoreHostedOnce(req, res, notice) {
    // Discards the one preparation `target` names ({ token } or
    // { reference }); a reply that is lost is asked again for that same
    // preparation, which the worker answers as the first discard ended.
    const discardTarget = async (target) => {
      for (let attempt = 0; attempt < RESTORE_SETTLE_ATTEMPTS; attempt += 1) {
        try {
          return await backupService.discardRestore(target);
        } catch { /* asked again, for the same preparation */ }
      }
      return null;
    };
    // The reversible preparation the worker holds, observed, then discarded
    // by its recovery reference: a later preparation is never discarded by
    // this request, whatever arrives late.
    const discardObserved = async () => {
      for (let attempt = 0; attempt < RESTORE_SETTLE_ATTEMPTS; attempt += 1) {
        let observed;
        try {
          observed = await backupService.observeRestore();
        } catch { continue; }
        if (observed?.outcome !== 'observed' || observed.held !== 'prepared' || typeof observed.reference !== 'string') return null;
        return discardTarget({ reference: observed.reference });
      }
      return null;
    };
    const prepare = () => backupService.prepareRestore(req.params.filename, { timeZone: effectiveTimeZone() });
    let prepared;
    try {
      prepared = await prepare();
      if (prepared.outcome === 'refused' && prepared.refusal === 'preparation_held') {
        await discardObserved();
        prepared = await prepare();
      }
    } catch (error) {
      // A preparation never changes the live database; one whose outcome is
      // unknown may still be held, so the one held is observed and discarded.
      if (error?.disposition === 'not_performed') return notice('restore_unavailable');
      await discardObserved();
      return notice('restore_failed');
    }
    if (prepared.outcome !== 'prepared') {
      if (prepared.refusal === 'busy' || prepared.refusal === 'preparation_held') return notice('restore_conflict');
      if (prepared.refusal === 'unsupported') return notice('restore_unavailable');
      return notice('restore_failed');
    }
    const { token } = prepared;
    const discard = () => discardTarget({ token });
    let owner = null;
    try {
      owner = await (beginReplacementAfterRebuild || beginReplacement)();
      if (processingJobService?.hasActiveJobs?.()) {
        owner.release();
        owner = null;
      }
    } catch {
      owner?.release();
      owner = null;
    }
    if (!owner) {
      await discard();
      return notice('restore_conflict');
    }
    const unconfirmed = (what) => {
      // Maintenance is kept: no graph with a usable, settled database can
      // serve, and the worker keeps excluding other work.
      blockApplication?.(`Restore could not be confirmed: ${what}`);
      res.status(503).type('text/plain').set('Cache-Control', 'no-store')
        .send('The Restore could not be confirmed. Restart CreatorCrate; if it refuses to start, follow the deployment guide for an unsettled Restore.\n');
    };
    const attach = async (generation) => {
      let attached;
      try {
        attached = hostedDatabase.open(generation);
      } catch {
        return false;
      }
      try {
        await replaceDatabase(attached, owner);
        return true;
      } catch {
        return false;
      }
    };
    // Settles the adoption of `generation`. A reply that is lost is asked
    // again: the worker answers a repeated settlement as the first one ended.
    const settle = async (generation) => {
      for (let attempt = 0; attempt < RESTORE_SETTLE_ATTEMPTS; attempt += 1) {
        try {
          return await backupService.settleRestore(token, generation);
        } catch { /* asked again */ }
      }
      return null;
    };
    try { hostedDatabase.close(db); } catch { /* the worker confirms the closure itself */ }
    let installed;
    try {
      installed = await backupService.installRestore(token);
    } catch (error) {
      if (error?.disposition !== 'not_performed') return unconfirmed('the installation outcome is unknown');
      // The installation never ran: the database is the one prepared beside.
      installed = { outcome: 'not_performed', generation: prepared.generation };
    }
    if (['installed', 'recovered', 'refused'].includes(installed.outcome)) {
      // The worker serves the restored database, or the original, for the
      // generation it reports; this graph adopts it, then settles it.
      const generation = installed.generation ?? null;
      const restored = installed.outcome === 'installed';
      if (generation === null || !(await attach(generation))) {
        return unconfirmed(restored ? 'the restored database could not be attached' : 'the original database could not be attached');
      }
      const settled = await settle(generation);
      const finished = settled?.outcome === 'settled' || settled?.outcome === 'incomplete'
        // A refusal before any service closed left nothing to settle.
        || (installed.outcome === 'refused' && settled?.outcome === 'refused' && settled.refusal === 'not_held');
      if (!finished) return unconfirmed('the adoption could not be settled');
      if (installed.outcome !== 'refused') {
        // Sessions issued before a restored or recovered database was
        // adopted are revoked, best-effort (NAA-D14); the authentication
        // database itself is never part of a Restore. The settlement above
        // ran under this request's own session first.
        try { await invalidateRestoredSessions(); } catch { /* best-effort */ }
      }
      if (restored) logSettingsActivity(applicationLogger, 'backup.restored');
      owner.release();
      if (restored) return notice(settled.outcome === 'settled' ? 'restore_success' : 'restore_cleanup_warning');
      return notice(installed.outcome === 'refused' && RESTORE_RETRYABLE_REFUSALS.has(installed.refusal) ? 'restore_conflict' : 'restore_failed');
    }
    if (['stopped', 'not_performed'].includes(installed.outcome)) {
      // Nothing was retired: the original serves as prepared beside, and the
      // unused preparation is discarded.
      const serving = installed.generation ?? prepared.generation ?? null;
      if (serving === null || !(await attach(serving))) return unconfirmed('the original database could not be attached');
      await discard();
      owner.release();
      return notice('restore_failed');
    }
    return unconfirmed('the installation outcome is unknown');
  }

  router.post('/backups/:filename/restore', async (req, res, next) => {
    if (backupService?.native) return restoreHosted(req, res).catch(next);
    if (backupService.hasActiveBackups?.()) {
      return res.redirect('/settings/backups?notice=restore_conflict');
    }
    let owner;
    try {
      owner = await (beginReplacementAfterRebuild || beginReplacement)();
      if (
        backupService.isRestoreInProgress()
        || backupService.hasActiveBackups?.()
        || processingJobService?.hasActiveJobs?.()
      ) {
        owner.release();
        return res.redirect('/settings/backups?notice=restore_conflict');
      }
    } catch {
      owner?.release();
      return res.redirect('/settings/backups?notice=restore_conflict');
    }
    let adopted = false;
    try {
      // restoreBackup re-resolves and re-validates the filename itself —
      // traversal, symlink, missing, staging/rollback, and invalid-schema
      // backups are all rejected there, never trusted from the URL alone.
      const result = await backupService.restoreBackup(req.params.filename, db, owner);
      // Phase 12.1: a restored database may carry session rows from whenever
      // the backup was taken — potentially long-lived, no longer trustworthy
      // sessions. Wipe them on the connection being adopted, before any
      // request can resolve against it, rather than relying on whichever
      // authService happens to be rebuilt around it. Best-effort: a real
      // restored connection always supports this, but must never block
      // adopting the connection if it somehow doesn't.
      try { invalidateAllSessionsForDb(result.db); } catch { /* best-effort */ }
      await replaceDatabase(result.db, owner);
      adopted = true;
      // replaceDatabase rebuilds the app graph and rebinds the shared logger
      // to the restored database before publishing it. Log only after that
      // authoritative handoff so the activity record cannot land in the old DB.
      logSettingsActivity(applicationLogger, 'backup.restored');
      res.redirect('/settings/backups?notice=restore_success');
    } catch (err) {
      // A BackupError carrying `.db` means the live database was already
      // closed and a recovered connection was reopened before this handler
      // sees the error — the caller must adopt it even though the restore
      // itself failed, or every other route is left holding a closed handle.
      if (err instanceof BackupError && err.db) {
        try { invalidateAllSessionsForDb(err.db); } catch { /* best-effort */ }
        try {
          await replaceDatabase(err.db, owner);
        } catch (adoptionError) {
          return next(adoptionError);
        }
        adopted = true;
      }
      if (!adopted && !db.open) return next(err);
      res.redirect('/settings/backups?notice=restore_failed');
    } finally {
      // A closed old DB is safe only after successful graph adoption. Otherwise
      // retain ownership: the existing unavailable boundary must stay closed.
      if (adopted || db.open) owner.release();
    }
  });

  // GET never mutates — this is purely the confirmation view.
  router.get('/backups/:filename/delete', (req, res, next) => findManagedBackup(backupService, req.params.filename)
    .then((backup) => {
      if (!backup) return next(createNotFound());
      return res.render('settings/delete-confirm.njk', { appName, backup });
    })
    .catch(next));

  router.post('/backups/:filename/delete', async (req, res) => {
    try {
      // deleteBackup re-resolves and re-checks the filename itself —
      // traversal, symlink, staging/rollback and unmanaged names (and, under
      // the native owner, the live database) are all rejected there, never
      // trusted from the URL alone.
      await backupService.deleteBackup(req.params.filename);
      logSettingsActivity(applicationLogger, 'backup.deleted');
      res.redirect('/settings/backups?notice=backup_deleted');
    } catch (error) {
      res.redirect(`/settings/backups?notice=${backupUncertain(error) ? 'delete_uncertain' : 'delete_failed'}`);
    }
  });

  // ─── Asset category defaults (Phase 1) ────────────────────────────────
  //
  // Database-only: every handler below talks exclusively to
  // assetCategoryService (already-constructed, injected explicitly — see
  // app.js). None of these routes touch project-storage, manifests, or the
  // filesystem. These are global *defaults* copied into new projects at
  // creation time; editing/disabling/deleting a default never reaches back
  // into project-owned categories already copied from it.

  function renderCategoriesPage(res, {
    status = 200,
    notice = null,
    editingId = null,
    editValues = null,
    editErrors = {},
    editConflict = null,
    addValues = { enabled: true },
    addErrors = {},
    preferenceSubmittedValue,
    preferenceError = null,
    previewCategorySubmittedValue,
    previewCategoryError = null,
    enabledControl = null,
  } = {}) {
    const categories = assetCategoryService.listDefaults();
    const assetBrowserPreference = buildGlobalAssetBrowserPreferenceModel({
      preferenceService: assetBrowserPreferenceService,
      categories,
      submittedValue: preferenceSubmittedValue,
      error: preferenceError,
    });
    const previewCategory = buildPreviewCategoryModel({
      previewCategorySettingsService,
      categories,
      submittedValue: previewCategorySubmittedValue,
      error: previewCategoryError,
    });
    res.status(status).render('settings/asset-categories.njk', {
      appName,
      categories,
      assetBrowserPreference,
      previewCategory,
      notice,
      editingId,
      editValues,
      editErrors,
      editConflict,
      addValues,
      addErrors,
      enabledControl,
    });
  }

  router.get('/asset-categories', (req, res) => {
    const editingId = parseCategoryId(req.query.edit);
    let editValues = null;
    if (editingId !== null) {
      const found = assetCategoryService.listDefaults().find((c) => c.id === editingId);
      if (found) {
        editValues = { displayName: found.display_name, directorySlug: found.directory_slug };
      }
    }
    renderCategoriesPage(res, {
      notice: resolveNotice(req.query.notice),
      editingId: editValues ? editingId : null,
      editValues,
    });
  });

  router.post('/asset-categories/browser-default', (req, res) => {
    const submittedValue = typeof req.body?.defaultCategory === 'string' ? req.body.defaultCategory : '';
    try {
      const outcome = assetBrowserPreferenceService.setGlobalPreferenceWithOutcome(submittedValue);
      if (outcome.changed) {
        logSettingsActivity(applicationLogger, 'settings.asset_browser_default.updated', {
          mode: outcome.value === 'all' ? 'all' : 'category',
        });
      }
      res.redirect('/settings/asset-categories?notice=global_default_saved');
    } catch (err) {
      if (err instanceof PreferenceValidationError) {
        renderCategoriesPage(res, {
          status: 422,
          preferenceSubmittedValue: submittedValue,
          preferenceError: err,
        });
        return;
      }
      renderCategoriesPage(res, { status: 500 });
    }
  });

  router.post('/asset-categories/preview-category', (req, res) => {
    const submittedValue = typeof req.body?.previewCategory === 'string' ? req.body.previewCategory : '';
    try {
      const outcome = previewCategorySettingsService.setPreviewCategoryWithOutcome(submittedValue);
      if (outcome.changed) {
        logSettingsActivity(applicationLogger, 'settings.preview_category.updated', {
          enabled: outcome.value !== PREVIEW_CATEGORY_DISABLED_VALUE,
        });
      }
      res.redirect('/settings/asset-categories?notice=preview_category_saved');
    } catch (err) {
      if (err instanceof PreviewCategoryValidationError) {
        renderCategoriesPage(res, {
          status: 422,
          previewCategorySubmittedValue: submittedValue,
          previewCategoryError: err,
        });
        return;
      }
      renderCategoriesPage(res, { status: 500 });
    }
  });

  router.post('/asset-categories', (req, res, next) => deliverSettingsCreation(req, res, next, {
    operationType: ASSET_CATEGORY_DEFAULT_CREATE_OPERATION,
    scope: ASSET_CATEGORY_DEFAULT_CREATION_SCOPE,
    successLocation: '/settings/asset-categories?notice=category_added',
  }));

  // Complete-set reorder mutation. Registered before the generic
  // '/asset-categories/:id' route below so the literal "reorder" segment is
  // never captured as an :id param. The existing Move Up/Move Down routes
  // below use the same service operation after building their full order.
  router.post('/asset-categories/reorder', (req, res) => {
    try {
      const orderedIds = parseOrderedCategoryIds(req.body?.orderedCategoryIds);
      assetCategoryService.reorderDefaults(orderedIds);
      res.redirect('/settings/asset-categories?notice=category_reordered');
    } catch (err) {
      if (err instanceof AssetCategoryValidationError) {
        return renderCategoriesPage(res, {
          status: 422,
          notice: resolveNotice('category_reorder_invalid'),
        });
      }
      res.redirect('/settings/asset-categories?notice=category_reorder_failed');
    }
  });

  router.post('/asset-categories/:id', (req, res, next) => {
    const id = parseCategoryId(req.params.id);
    if (id === null) return next(createNotFound());

    const editValues = { displayName: req.body?.displayName, directorySlug: req.body?.directorySlug };
    // WP11C-F7: the saved details this form showed (hidden fields rendered
    // from the database row). Every details save is conditional on them; a
    // request without exactly one of each is refused, never written blindly.
    const reviewedDisplayName = req.body?.reviewedDisplayName;
    const reviewedDirectorySlug = req.body?.reviewedDirectorySlug;
    if (typeof reviewedDisplayName !== 'string' || typeof reviewedDirectorySlug !== 'string') {
      if (!assetCategoryService.listDefaults().some((category) => category.id === id)) return next(createNotFound());
      renderCategoriesPage(res, { status: 400, editingId: id, editValues, editConflict: { kind: 'review_invalid' } });
      return;
    }
    try {
      assetCategoryService.editDefault(id, {
        ...editValues,
        expected: { displayName: reviewedDisplayName, directorySlug: reviewedDirectorySlug },
      });
      res.redirect('/settings/asset-categories?notice=category_updated');
    } catch (err) {
      if (err instanceof AssetCategoryNotFoundError) {
        return next(createNotFound());
      }
      if (err instanceof AssetCategoryStaleError) {
        renderCategoriesPage(res, {
          status: 409,
          editingId: id,
          editValues,
          editConflict: {
            kind: 'stale',
            current: { displayName: err.current.display_name, directorySlug: err.current.directory_slug },
          },
        });
        return;
      }
      if (err instanceof AssetCategoryValidationError) {
        renderCategoriesPage(res, { status: 422, editingId: id, editValues, editErrors: err.errors });
        return;
      }
      if (isDuplicateSlugError(err)) {
        renderCategoriesPage(res, {
          status: 422,
          editingId: id,
          editValues,
          editErrors: { directorySlug: 'A category with this directory slug already exists.' },
        });
        return;
      }
      renderCategoriesPage(res, { status: 500, editingId: id, editValues, notice: resolveNotice('category_mutation_failed') });
    }
  });

  router.post('/asset-categories/:id/enabled', (req, res, next) => {
    const id = parseCategoryId(req.params.id);
    if (id === null) return next(createNotFound());

    let enabled;
    try {
      enabled = parseEnabledField(req.body?.enabled);
    } catch (err) {
      if (err instanceof AssetCategoryValidationError) {
        return renderCategoriesPage(res, {
          status: 422,
          enabledControl: {
            categoryId: id,
            submitted: null,
            errorMessage: err.errors.enabled || err.message,
          },
        });
      }
      return next(err);
    }

    try {
      assetCategoryService.setDefaultEnabled(id, enabled);
      const notice = enabled ? 'category_enabled' : 'category_disabled';
      res.redirect(`/settings/asset-categories?notice=${notice}`);
    } catch (err) {
      if (err instanceof AssetCategoryNotFoundError) return next(createNotFound());
      next(err);
    }
  });

  router.post('/asset-categories/:id/delete', (req, res, next) => {
    const id = parseCategoryId(req.params.id);
    // Settings deletes in place (Accept: application/json); any other request
    // keeps the native redirect and error pages below.
    if (req.accepts(['html', 'json']) === 'json') {
      return handleCategoryDefaultDeleteJson(res, {
        assetCategoryService,
        assetBrowserPreferenceService,
        previewCategorySettingsService,
      }, id);
    }
    if (id === null) return next(createNotFound());
    try {
      assetCategoryService.deleteDefault(id);
      res.redirect('/settings/asset-categories?notice=category_deleted');
    } catch (err) {
      if (err instanceof AssetCategoryNotFoundError) return next(createNotFound());
      next(err);
    }
  });

  router.post('/asset-categories/:id/move-up', (req, res, next) => {
    const id = parseCategoryId(req.params.id);
    if (id === null) return next(createNotFound());
    const categories = assetCategoryService.listDefaults();
    const orderedIds = buildMovedOrder(categories, id, 'up');
    if (!orderedIds) return next(createNotFound());
    try {
      assetCategoryService.reorderDefaults(orderedIds);
      res.redirect('/settings/asset-categories?notice=category_reordered');
    } catch {
      res.redirect('/settings/asset-categories?notice=category_reorder_failed');
    }
  });

  router.post('/asset-categories/:id/move-down', (req, res, next) => {
    const id = parseCategoryId(req.params.id);
    if (id === null) return next(createNotFound());
    const categories = assetCategoryService.listDefaults();
    const orderedIds = buildMovedOrder(categories, id, 'down');
    if (!orderedIds) return next(createNotFound());
    try {
      assetCategoryService.reorderDefaults(orderedIds);
      res.redirect('/settings/asset-categories?notice=category_reordered');
    } catch {
      res.redirect('/settings/asset-categories?notice=category_reorder_failed');
    }
  });

  return router;
}
