import { managedUploadTracker, beginReplacementMaintenance } from './services/managed-upload-tracker.js';
import path from 'node:path';
import { loadReleaseVersions } from './release-versions.js';
import { admitBookUpload, isBookMultipartRequest, withBookUploadLifetime, BOOK_CREATE_MULTIPART_PATH, BOOK_EDIT_MULTIPART_PATH } from './middleware/book-upload-lifetime.js';
import { parseBookCreateMultipart } from './middleware/book-create-multipart.js';
import { BOOK_IMPORT_MULTIPART_PATH, parseBookImportUpload } from './middleware/book-import-multipart.js';
import { createManagedAssetRepository } from './data/managed-asset-repository.js';
import { createManagedImageService } from './services/managed-image-service.js';
import express from 'express';
import nunjucks from 'nunjucks';
import { fileURLToPath } from 'node:url';
import { createIndexRouter } from './routes/index.js';
import { createHealthRouter } from './routes/health.js';
import { createProjectsRouter } from './routes/projects.js';
import { createAssetsRouter } from './routes/assets.js';
import { createProjectAssetCategoryManagementRouter } from './routes/project-asset-category-management.js';
import { createProcessingRouter } from './routes/processing.js';
import { createProcessingRecoveryRouter } from './routes/processing-recovery.js';
import { createAssetLibraryRouter } from './routes/asset-library.js';
import { createAssetLibraryCompatibilityRouter } from './routes/asset-library-compatibility.js';
import { createProjectAssetCategoriesRouter } from './routes/project-asset-categories.js';
import { createProjectTagsRouter } from './routes/project-tags.js';
import { createProjectOwnershipRecoveryRouter } from './routes/project-ownership-recovery.js';
import { createAssetTagsRouter } from './routes/asset-tags.js';
import { createReleasesRouter, retainReleaseAssetSaveRawBody } from './routes/releases.js';
import { createReleaseManagementRouter } from './routes/release-management.js';
import { createCalendarRouter } from './routes/calendar.js';
import { createNotesRouter } from './routes/notes.js';
import { createManagedMediaRouter } from './routes/managed-media.js';
import { createMediaRouter } from './routes/media.js';
import { createSettingsRouter } from './routes/settings.js';
import {
  createReleaseNotificationSettingsRouter,
  RELEASE_NOTIFICATION_SETTINGS_PATH,
} from './routes/release-notification-settings.js';
import { createReleaseNotificationRuntime } from './services/release-notification-runtime.js';
import { createDownloadsRouter } from './routes/downloads.js';
import { createProjectService } from './services/project-service.js';
import { createProjectDirectoryOwnershipRepository } from './data/project-directory-ownership-repository.js';
import { createProjectOwnershipAdoptionRepository } from './data/project-ownership-adoption-repository.js';
import { createLegacyManifestCleanupRepository } from './data/legacy-manifest-cleanup-repository.js';
import { createAssetCategoryRepository } from './data/asset-category-repository.js';
import { createGeneratedArtifactRepository } from './data/generated-artifact-repository.js';
import { createGeneratedImagePublicationRepository } from './data/generated-image-publication-repository.js';
import { createGeneratedImagePublicationLifecycleRepository } from './data/generated-image-publication-lifecycle-repository.js';
import { createWatermarkRepository } from './data/watermark-repository.js';
import { createBookRepository } from './data/book-repository.js';
import { createBookPrimaryImageRepository } from './data/book-primary-image-repository.js';
import { createApplicationSettingsService } from './services/application-settings-service.js';
import { createAssetCategoryDefaultService } from './services/asset-category-default-service.js';
import { createAssetCategoryService } from './services/asset-category-service.js';
import { requestSettings, runWithRequestSettings } from './native/request-settings.js';
import { asyncRoute } from './routes/async-route.js';
import { createAssetBrowserPreferenceRepository } from './data/asset-browser-preference-repository.js';
import { createProcessingRecoveryGateRepository } from './data/processing-recovery-gate-repository.js';
import { createProcessingRecoveryEvidenceRepository } from './data/processing-recovery-evidence-repository.js';
import { createAppMetaRepository } from './data/app-meta-repository.js';
import { createProjectRepository } from './data/project-repository.js';
import { createProjectPrimaryImageRepository } from './data/project-primary-image-repository.js';
import { createAssetBrowserPreferenceService } from './services/asset-browser-preference-service.js';
import { createNoteService } from './services/note-service.js';
import { createNoteCreationAdapters } from './services/note-creation-operations.js';
import { createReleaseCreationAdapters } from './services/release-creation-operations.js';
import { createBookCreationAdapters } from './services/book-creation-operations.js';
import { createChapterCreationAdapters } from './services/chapter-creation-operations.js';
import { createReleaseSignatureCreationAdapters } from './services/release-signature-creation-operations.js';
import { createSettingsCreationAdapters } from './services/settings-creation-operations.js';
import { createProjectAssetCategoryCreationAdapters } from './services/project-asset-category-creation-operations.js';
import { createNativeCategoryManagement } from './services/native-category-management.js';
import { createProjectOptionCreationAdapters } from './services/project-option-creation-operations.js';
import { createProcessingPresetCreationAdapters } from './services/processing-preset-creation-operations.js';
import { createSocialPrepCreationAdapters } from './services/social-prep-creation-operations.js';
import { createCreationOperationRepository } from './data/creation-operation-repository.js';
import { createNativeRequestCreationService } from './services/creation-operation-service.js';
import { createNativeCreationOperations } from './services/native-creation-operations.js';
import { createConnectedRecovery } from './native/connected-recovery.js';
import { nativeJobChannel } from './native/job-delivery.js';
import { createNativeBackupService } from './native/backup-client.js';
import { createCatalogueChanges } from './native/catalogue-changes.js';
import { createHelperClient } from './native/helper-client.js';
import { CatalogueReadError, createCatalogueReads } from './native/catalogue-client.js';
import { openDatabase, assertMigrationsApplied, closeDatabase, databaseGeneration } from './db.js';
import { createHealthProbe } from './native/health-client.js';
import { createLoggingClient } from './native/logging-client.js';
import { requestAuthorizer, runWithRequestAuthority } from './native/request-authority.js';
import { createCreationOperationOrchestrator } from './services/creation-operation-orchestrator.js';
import { createCreationOperationsRouter } from './routes/creation-operations.js';
import { createBookService } from './services/book-service.js';
import { createChapterService } from './services/chapter-service.js';
import { createMarkdownRenderer } from './services/markdown-renderer.js';
import { createPageDefaultsService } from './services/page-defaults-service.js';
import { createProjectOptionCatalogueReader } from './services/project-option-catalogue-reader.js';
import { createProjectOptionCatalogueService } from './services/project-option-catalogue-service.js';
import { createReleaseSignatureSettingsService } from './services/release-signature-settings-service.js';
import { createOpenLocallySettingsService } from './services/open-locally-settings-service.js';
import { createSocialPrepSettingsService } from './services/social-prep-settings-service.js';
import { createNoteRevisionSettingsService } from './services/note-revision-settings-service.js';
import { createClockFormatSettingsService } from './services/clock-format-settings-service.js';
import { createProjectImageSettingsService } from './services/project-image-settings-service.js';
import { createGeneratedImageRebuildRepository } from './data/generated-image-rebuild-repository.js';
import { createGeneratedImageRebuildService } from './services/generated-image-rebuild-service.js';
import { createGeneratedImagePublicationLifecycleService } from './services/generated-image-publication-lifecycle-service.js';
import { createProjectOwnershipAdoptionService } from './services/project-ownership-adoption-service.js';
import { createProjectOwnershipRecoveryService } from './services/project-ownership-recovery-service.js';
import { createLegacyManifestCleanupService } from './services/legacy-manifest-cleanup-service.js';
import { createSourceAnimationService } from './services/source-animation-service.js';
import { createAssetRepository } from './data/asset-repository.js';
import { effectiveTimeZone, formatIsoTimestamp, formatSqliteTimestamp, formatStoredTime } from './util/date.js';
import { createSocialPrepService } from './services/social-prep-service.js';
import { createPreviewCategorySettingsService } from './services/preview-category-settings-service.js';
import { createNsfwFilterSettingsService } from './services/nsfw-filter-settings-service.js';
import {
  createProjectAssetCategoryService,
} from './services/project-asset-category-service.js';
import { createScanClient, createScheduledScanClient } from './native/scan-client.js';
import { createStage4ScanFence } from './native/stage4-scan-fence.js';
import { createAssetActionService } from './services/asset-action-service.js';
import { createAssetProcessingService } from './services/asset-processing-service.js';
import { createProcessingRecoveryEvidenceRecorder } from './services/processing-recovery-evidence-recorder.js';
import { createAssetProcessingScopeService } from './services/asset-processing-scope-service.js';
import { createAssetProcessingPlanner } from './services/asset-processing-planner.js';
import { createWatermarkService } from './services/watermark-service.js';
import { createWatermarkDefaultService } from './services/watermark-default-service.js';
import { createWatermarkScaleMapService } from './services/watermark-scale-map-service.js';
import { createProcessingPresetService } from './services/processing-preset-service.js';
import { createAutoRenameService } from './services/auto-rename-service.js';
import { createProjectPrimaryImageService } from './services/project-primary-image-service.js';
import { createBookPrimaryImageService } from './services/book-primary-image-service.js';
import { createBookPagePreviewSettingsService } from './services/book-page-preview-settings-service.js';
import { createProjectOperationCoordinator } from './services/project-operation-coordinator.js';
import { createProcessingJobService } from './services/processing-job-service.js';
import { createProcessingConcurrencyService } from './services/processing-concurrency-service.js';
import { createApplicationLogger } from './services/application-logger.js';
import { sharpRuntime as defaultSharpRuntime } from './services/sharp-runtime.js';
import { createReleaseService } from './services/release-service.js';
import { createWorkflowQueryService } from './services/workflow-query-service.js';
import { createAssetWorkflowMetadataService } from './services/asset-workflow-metadata-service.js';
import { createPreviewService } from './services/preview-service.js';
import { createComicMediaService } from './services/comic-media-service.js';
import { createManagedMediaService } from './services/managed-media-service.js';
import { createMediaService } from './services/media-service.js';
import { createBookExportService } from './services/book-export-service.js';
import { createBookImportOrchestrationService } from './services/book-import-orchestration-service.js';
import { createTagService } from './services/tag-service.js';
import { createProjectTagService } from './services/project-tag-service.js';
import { createAssetTagService } from './services/asset-tag-service.js';
import { createNativeAuthMiddleware, nativeRequestEvidence, sendAuthenticationUnavailable } from './middleware/native-auth.js';
import { createNativeAuthRouter } from './routes/native-auth.js';
import { createSecurityHeadersMiddleware, createCachePolicyMiddleware } from './middleware/security-headers.js';
import { createSocialPrepActivationRouter, createSocialPrepCapabilityRouter } from './routes/social-prep.js';
import { requireCoreAuthentication } from './auth/native-authority.js';
import { buildShellModel } from './shell/navigation.js';
import {
  createUnavailableAssetManifest,
  VITE_DEV_ASSETS,
  VITE_DIST_ROOT,
  VITE_PUBLIC_PATH,
} from './asset-manifest.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));

const SESSION_COOKIE_NAME = 'cc_session';

export const ASSET_MODES = Object.freeze({
  PRODUCTION: 'production',
  DEVELOPMENT: 'development',
  TEST: 'test',
});

const ASSET_MODE_VALUES = new Set(Object.values(ASSET_MODES));

export function resolveAssetMode(nodeEnv) {
  if (nodeEnv === 'production') return ASSET_MODES.PRODUCTION;
  if (nodeEnv === 'development') return ASSET_MODES.DEVELOPMENT;
  return ASSET_MODES.TEST;
}

// The project whose own settings the pages under `path` may show, or null.
function projectOfPath(path) {
  const id = Number(/^\/projects\/([1-9]\d*)(?:\/|$)/.exec(path)?.[1]);
  return Number.isSafeInteger(id) ? id : null;
}

function resolveAppAssetMode(opts) {
  if (opts.useViteAssets !== undefined && typeof opts.useViteAssets !== 'boolean') {
    throw new TypeError('createApp requires useViteAssets to be a boolean when provided.');
  }

  const assetMode = opts.assetMode ?? (
    opts.useViteAssets === true ? ASSET_MODES.PRODUCTION : ASSET_MODES.TEST
  );
  if (!ASSET_MODE_VALUES.has(assetMode)) {
    throw new TypeError(
      `createApp requires assetMode to be one of: ${Object.values(ASSET_MODES).join(', ')}.`
    );
  }
  return assetMode;
}

export function createApp({ appName, db, projectsRoot, previewRoot }, opts = {}) {
  const sharpRuntime = opts.sharpRuntime || defaultSharpRuntime;
  if (!sharpRuntime || typeof sharpRuntime.initialize !== 'function') {
    throw new TypeError('createApp requires sharpRuntime.initialize() when sharpRuntime is provided.');
  }
  // Configure Sharp before constructing any service graph that can start an
  // image pipeline. The default runtime is process-wide and idempotent.
  sharpRuntime.initialize();

  const app = express();
  const databasePath = opts.databasePath || db.name;
  const appDataRoot = opts.appDataRoot || path.dirname(databasePath);
  const managedAssetRoot = opts.managedAssetRoot || path.join(appDataRoot, 'assets');
  const managedAssetRepository = createManagedAssetRepository(db);
  app.locals.managedUploadTracker = managedUploadTracker;
  app.locals.managedImageService = createManagedImageService({ managedAssetRoot, managedAssetRepository });
  app.locals.managedAssetRepository = managedAssetRepository;
  app.locals.managedMediaService = opts.managedMediaService || createManagedMediaService({
    managedAssetRoot, managedAssetRepository, previewRoot: previewRoot || path.join(appDataRoot, 'previews'),
  });
  // Core owns authentication in both modes. This graph holds its authority,
  // the host connection and the standing it was built for; `authConfig` is
  // only the browser settings (cookies, proxy, HSTS) of the enabled mode.
  // Forwarded via `opts` so app-context.js's rebuilds carry them.
  const { nativeAuthority, nativeConnection, nativeAuthEnabled } = requireCoreAuthentication(opts, 'createApp');
  const { authConfig } = opts;
  if (authConfig && authConfig.trustProxy) {
    app.set('trust proxy', true);
  }

  const assetMode = resolveAppAssetMode(opts);
  const env = nunjucks.configure(path.join(__dirname, 'views'), {
    autoescape: true,
    express: app,
    noCache: assetMode !== ASSET_MODES.PRODUCTION,
  });
  const useViteAssets = assetMode === ASSET_MODES.PRODUCTION;
  const assetManifest = opts.assetManifest || createUnavailableAssetManifest();
  if (typeof assetManifest.entry !== 'function') {
    throw new TypeError('createApp requires an assetManifest resolver with an entry() method.');
  }
  env.addGlobal('viteAssets', assetManifest);
  env.addGlobal('viteDevAssets', VITE_DEV_ASSETS);
  env.addGlobal('assetMode', assetMode);
  env.addGlobal('useViteAssets', useViteAssets);
  env.addFilter('formatStoredTime', formatStoredTime);
  env.addFilter('formatSqliteTimestamp', formatSqliteTimestamp);
  env.addFilter('formatIsoTimestamp', formatIsoTimestamp);
  app.locals.assetManifest = assetManifest;
  app.locals.viteAssets = assetManifest;
  app.locals.viteDevAssets = VITE_DEV_ASSETS;
  app.locals.assetMode = assetMode;
  app.locals.useViteAssets = useViteAssets;
  app.set('view engine', 'njk');

  // Shared maintenance boundary. While maintenance closes admission, ordinary
  // requests must not reach a route that could touch a
  // closing/reopening database connection. Health reporting and static
  // assets remain reachable; this is the very first middleware so no other
  // work (body parsing, static lookup, routing) happens for a blocked
  // request. The object is shared (by reference) with the settings router
  // and, in production, across app rebuilds triggered by a live restore —
  // it is never reassigned, only mutated.
  const maintenanceState = opts.maintenanceState || { active: false };
  managedUploadTracker.bindMaintenanceState(maintenanceState);
  app.locals.maintenanceState = maintenanceState;
  const sendMaintenanceResponse = (req, res) => {
    res.status(503);
    if (req.accepts('html')) {
      res
        .type('html')
        .send(
          '<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Maintenance</title></head>' +
          '<body><main><h1>Service temporarily unavailable</h1>' +
          '<p>CreatorCrate is restoring the database from a backup. Please try again in a moment.</p>' +
          '</main></body></html>'
        );
      return;
    }
    res.json({ status: 'error', message: 'Service temporarily unavailable for maintenance.' });
  };
  app.use((req, res, next) => {
    if (!maintenanceState.active) {
      if (!isBookMultipartRequest(req)) return next();
      const lifetime = admitBookUpload(req, res, managedUploadTracker);
      if (lifetime) {
        const release = lifetime.hold();
        try { return next(); } finally { release(); }
      }
    }
    if (req.path === '/health') return next();
    // Static assets have a file extension; application routes never do.
    if ((req.method === 'GET' || req.method === 'HEAD') && /\.[A-Za-z0-9]+$/.test(req.path)) return next();

    sendMaintenanceResponse(req, res);
  });

  app.use(createSecurityHeadersMiddleware({
    assetMode,
    hstsEnabled: authConfig ? authConfig.hstsEnabled : false,
  }));

  app.use(express.json());
  // Parsing is unchanged for every form. The verify hook only retains the
  // already-read raw body of a Manage Assets Save, whose indexed role/order
  // fields the parsed body compacts (see retainReleaseAssetSaveRawBody).
  app.use(express.urlencoded({ extended: true, verify: retainReleaseAssetSaveRawBody }));
  const staticAssets = express.static(path.join(__dirname, 'static'), {
    index: false,
  });
  // Recovery Details is SQLite-only, including middleware before its protected route.
  app.use((req, res, next) => /^\/projects\/[^/]+\/assets\/processing\/recovery\/?$/i.test(req.path)
    ? next() : staticAssets(req, res, next));
  app.use(VITE_PUBLIC_PATH, express.static(opts.viteDistRoot || VITE_DIST_ROOT, {
    index: false,
    dotfiles: 'ignore',
    maxAge: '1y',
    immutable: true,
  }));

  // The application context's refusal standing (app-context.js `blocked`).
  const applicationUnavailable = typeof opts.applicationUnavailable === 'function'
    ? opts.applicationUnavailable
    : () => null;
  const healthRouter = createHealthRouter({
    probe: createHealthProbe(nativeConnection), maintenanceState, unavailable: applicationUnavailable, superseded: opts.superseded,
  });
  // During maintenance, health reporting must terminate on its existing route
  // before session resolution can touch the retiring database; so must an
  // application refusing requests, whose graph is not the authoritative one.
  // Otherwise it continues through the unchanged authentication chain and
  // reaches the ordinary mount below.
  app.use('/health', (req, res, next) => {
    if (!maintenanceState.active && applicationUnavailable() === null) return next();
    return healthRouter(req, res, next);
  });

  // A static-looking request is admitted above so the existing static
  // middleware can serve a real file. If neither static root handles it, stop
  // the miss here while maintenance is active, before any database-bound
  // capability or session middleware.
  app.use((req, res, next) => {
    if (!maintenanceState.active) return next();
    sendMaintenanceResponse(req, res);
  });

  // Phase 1 (asset categories): dependencies are constructed once here and
  // threaded explicitly — the repository receives the database, the service
  // receives the repository, and projectService receives the already-built
  // service. Nothing downstream constructs its own repository. The same
  // instance is passed to the Settings router too.
  const appMetaRepository = opts.appMetaRepository || createAppMetaRepository(db);
  app.locals.appMetaRepository = appMetaRepository;
  // The application context's logger outlives this graph, and that context
  // alone says which database it serves. A standalone app has one of its own.
  let { applicationLogger } = opts;
  if (!applicationLogger) {
    applicationLogger = createApplicationLogger({
      client: createLoggingClient({ connection: nativeConnection }),
      persistDebug: opts.persistDebugLogs,
      console: opts.applicationLogConsole,
    });
    applicationLogger.bind(databaseGeneration(db));
    applicationLogger.prune();
  }
  app.locals.applicationLogger = applicationLogger;

  // Release notifications: what the Settings page shows of the channels and
  // the test it sends are the application context's, whose runtime (lanes,
  // scheduled cycles) outlives graph rebuilds. The application's own
  // notification work is that context's alone and no part of any graph; a
  // standalone app has the channels without it.
  const releaseNotificationChannels = opts.releaseNotificationChannels
    || createReleaseNotificationRuntime({ transportConfig: opts.releaseNotifications, applicationLogger }).settings;
  const assetCategoryRepository = opts.assetCategoryRepository || createAssetCategoryRepository(db);
  const assetCategoryService = opts.assetCategoryService || createAssetCategoryService(assetCategoryRepository);
  const assetBrowserPreferenceRepository =
    opts.assetBrowserPreferenceRepository || createAssetBrowserPreferenceRepository(db);
  const projectRepository = opts.projectRepository || createProjectRepository(db);
  // The application catalogue its pages show, read by CreatorCrate Core, and
  // the changes of its records that Core decides.
  const catalogueReads = createCatalogueReads({ connection: nativeConnection });
  const catalogueChanges = opts.catalogueChanges || createCatalogueChanges({ connection: nativeConnection });
  const projectOptionCatalogueService = opts.projectOptionCatalogueService
    || createProjectOptionCatalogueService({ options: catalogueReads.options, changes: catalogueChanges });
  app.locals.projectOptionCatalogueService = projectOptionCatalogueService;
  // The settings pages read and change them through Core: `requestSettings` is
  // what it read for the web request at hand. Work of this process that has no
  // request, or that needs a value inside a transaction of its own, still
  // reads the stored values through this graph's connection. Those readers are
  // composed over `appMetaRepository` below, each beside the work that needs
  // it; none of them serves a page.
  const settingsChange = { settings: requestSettings, changes: catalogueChanges };
  const previewCategorySettingsService = opts.previewCategorySettingsService
    || createPreviewCategorySettingsService(settingsChange);
  app.locals.previewCategorySettingsService = previewCategorySettingsService;
  // What this process's own project writes check options by.
  const projectOptionCatalogueReader = createProjectOptionCatalogueReader({ appMetaRepository });
  const releaseSignatureSettingsService = opts.releaseSignatureSettingsService
    || createReleaseSignatureSettingsService(settingsChange);
  app.locals.releaseSignatureSettingsService = releaseSignatureSettingsService;

  const pageDefaultsService = opts.pageDefaultsService || createPageDefaultsService(settingsChange);
  app.locals.pageDefaultsService = pageDefaultsService;

  // The configured Windows projects root used to build v2 "Open locally" URIs.
  const openLocallySettingsService =
    opts.openLocallySettingsService || createOpenLocallySettingsService(settingsChange);
  app.locals.openLocallySettingsService = openLocallySettingsService;

  const socialPrepSettingsService =
    opts.socialPrepSettingsService || createSocialPrepSettingsService(settingsChange);
  app.locals.socialPrepSettingsService = socialPrepSettingsService;

  const noteRevisionSettingsService = opts.noteRevisionSettingsService
    || createNoteRevisionSettingsService({ settings: requestSettings });
  app.locals.noteRevisionSettingsService = noteRevisionSettingsService;
  const clockFormatSettingsService = opts.clockFormatSettingsService
    || createClockFormatSettingsService({ settings: requestSettings });
  app.locals.clockFormatSettingsService = clockFormatSettingsService;
  app.locals.applicationSettingsService = opts.applicationSettingsService || createApplicationSettingsService(settingsChange);
  // PM-1B: one project-directory ownership repository per application graph,
  // shared by every service that performs ownership-sensitive project-root
  // work: filesystem mutations (project rename/delete, category folders,
  // asset actions, processing, Auto Rename) and source-derived SQLite
  // authority (scans, source reconciliation, KRA selection eligibility).
  const projectDirectoryOwnershipRepository = createProjectDirectoryOwnershipRepository(db);
  // PM-1C1: automatic ownership adoption of pre-PM-1B projects and recovery of
  // interrupted marker publication. Constructed here but never started by
  // createApp: the application context prepares and signals it after
  // migrations, before background scanning (see app-context.js).
  const projectOwnershipAdoptionRepository = projectsRoot
    ? createProjectOwnershipAdoptionRepository(db, { appMetaRepository }) : null;
  app.locals.projectOwnershipAdoption = opts.projectOwnershipAdoption || (projectsRoot
    ? createProjectOwnershipAdoptionService({
      repository: projectOwnershipAdoptionRepository,
      ownershipRepository: projectDirectoryOwnershipRepository,
      projectsRoot, maintenanceState, managedUploadTracker, applicationLogger,
    }) : null);
  // Native recovery of this graph's database over the host's session, built
  // with every graph so that no client outlives its database. Only the
  // isolated acceptance composition
  // (tests/native-qualification/recovery-acceptance.mjs) supplies another
  // one; when that also offers `createProcessing`, its native processing
  // client is the graph's one processing job authority (see the processing
  // router). The application's own never does.
  const nativeRecoveryComposition = opts.nativeRecoveryComposition
    || (projectsRoot ? createConnectedRecovery({ connection: nativeConnection, db }) : null);
  const nativeProcessing = typeof nativeRecoveryComposition?.createProcessing === 'function';
  // The callers that could invalidate a path native recovery still has to
  // settle take its protection. Null only where no projects root exists.
  const nativePendingPaths = nativeRecoveryComposition?.pendingPaths ?? null;
  const assetRepository = createAssetRepository(db);
  const sourceAnimationService = createSourceAnimationService({
    assetRepository, projectRepository, projectsRoot,
    projectDirectoryOwnershipRepository, nativePendingPaths,
  });
  app.locals.projectImageSettingsService = opts.projectImageSettingsService
    || createProjectImageSettingsService({ settings: requestSettings, sourceAnimationService });
  // Generated images are made, and made again, also with no request behind it.
  const generationImageSettings = opts.projectImageSettingsService
    || createProjectImageSettingsService({ settings: appMetaRepository, sourceAnimationService });

  // A project scan is Core's. The file actions this process still carries out
  // record no operation Core could protect their files by, so each is counted
  // by the fence of this graph, which the scan client heeds; neither ever
  // refuses the other. The scans go over the session recovery uses: a scan
  // carries out a request a recovery job of that session retained.
  const stage4ScanFence = createStage4ScanFence();
  app.locals.stage4ScanFence = stage4ScanFence;
  const scanClient = opts.scanClient || createScanClient({
    connection: nativeRecoveryComposition?.connection ?? nativeConnection, fence: stage4ScanFence,
  });
  app.locals.scanClient = scanClient;
  // The application's own scans, of this graph's database alone: for the scan
  // scheduler (server.js), and given to no router.
  app.locals.scheduledScans = opts.scheduledScans || createScheduledScanClient({
    connection: nativeRecoveryComposition?.connection ?? nativeConnection, generation: databaseGeneration(db), fence: stage4ScanFence,
  });

  // One process-local coordinator shared by the asset action service, Auto
  // Rename and processing, so two of them never interleave for the same
  // project. app-context.js supplies this via opts on every rebuild
  // (including live-restore) so the SAME instance survives reconstruction;
  // this fallback only matters for callers (tests, ad-hoc scripts) that
  // construct createApp directly without app-context.
  const projectOperationCoordinator = opts.projectOperationCoordinator || createProjectOperationCoordinator();

  const projectService = stage4ScanFence.counting(createProjectService(db, projectsRoot, {
    catalogueReads,
    catalogueChanges,
    assetCategoryService,
    assetBrowserPreferenceRepository,
    applicationLogger,
    // A project created without a status or type gets the saved default, which
    // its own transaction reads.
    pageDefaultsService: createPageDefaultsService({
      settings: appMetaRepository, projectOptionCatalogueService: projectOptionCatalogueReader,
    }),
    projectOptionCatalogueService: projectOptionCatalogueReader,
    projectRepository,
    projectDirectoryOwnershipRepository,
    // Native processing jobs run inside the project's coordination, so with
    // them the project lifecycle takes it too. Recovery takes none: a project
    // changed meanwhile is refused when its job is authorized.
    ...(nativeProcessing ? { projectOperationCoordinator } : {}),
  }), ['update', 'deleteProject']);
  app.locals.projectService = projectService;

  const assetBrowserPreferenceService =
    opts.assetBrowserPreferenceService ||
    createAssetBrowserPreferenceService({
      ...settingsChange,
      reads: catalogueReads.projects,
    });
  app.locals.assetBrowserPreferenceService = assetBrowserPreferenceService;

  const processingJobService = opts.processingJobService
    || createProcessingJobService({ projectOperationCoordinator, applicationLogger });
  // Durable per-project processing gate after an unresolved rollback; set by
  // the processing routes' job hook until native recovery takes it over.
  const processingRecoveryGate = createProcessingRecoveryGateRepository(db, { appMetaRepository });

  // PM-1C2A: explicit operator ownership recovery. Only the HTTP route below
  // invokes it; no scan, mutation, lifecycle, or startup path does. It shares
  // the operation coordinator so it never interleaves with an asset/processing
  // mutation of the same project.
  app.locals.projectOwnershipRecoveryService = projectsRoot
    ? createProjectOwnershipRecoveryService({
      ownershipRepository: projectDirectoryOwnershipRepository,
      adoptionRepository: projectOwnershipAdoptionRepository,
      projectsRoot, projectOperationCoordinator, maintenanceState, applicationLogger,
    }) : null;

  // PM-2: conservative removal of legacy project.json files proven to be
  // exact duplicates of SQLite state, for bound projects only. Constructed
  // here but never started by createApp: the application context prepares
  // and signals it after ownership adoption (see app-context.js).
  app.locals.legacyManifestCleanup = opts.legacyManifestCleanup || (projectsRoot
    ? createLegacyManifestCleanupService({
      repository: createLegacyManifestCleanupRepository(db, { appMetaRepository }),
      ownershipRepository: projectDirectoryOwnershipRepository,
      adoptionRepository: projectOwnershipAdoptionRepository,
      projectsRoot, projectOperationCoordinator, maintenanceState, managedUploadTracker, applicationLogger,
    }) : null);

  const projectPrimaryImageRepository = createProjectPrimaryImageRepository(db);

  const bookRepository = opts.bookRepository || createBookRepository(db);
  const bookPrimaryImageRepository = opts.bookPrimaryImageRepository
    || createBookPrimaryImageRepository(db);
  const bookPagePreviewSettingsService = opts.bookPagePreviewSettingsService
    || createBookPagePreviewSettingsService({ reads: catalogueReads.books, ...settingsChange });
  const noteService = opts.noteService || createNoteService({
    reads: catalogueReads.notes, changes: catalogueChanges, applicationLogger,
  });
  const notesHierarchy = { reads: catalogueReads.books, changes: catalogueChanges, applicationLogger };
  const chapterService = opts.chapterService || createChapterService(notesHierarchy);
  const markdownRenderer = opts.markdownRenderer || createMarkdownRenderer();
  app.locals.noteService = noteService;
  app.locals.bookPagePreviewSettingsService = bookPagePreviewSettingsService;
  app.locals.chapterService = chapterService;
  app.locals.markdownRenderer = markdownRenderer;
  // ID-01: the creation-operation identity foundation for this graph's
  // database. Its repository reads the generation from this connection on
  // every use, so a graph rebuilt around a restored database uses that
  // database's rotated generation.
  const creationOperationRepository = createCreationOperationRepository(db);
  // No key exists here: each request's orchestrator is bound to its natively
  // established values (services/native-creation-operations.js), and this
  // graph-level service answers only the unkeyed ledger reads.
  app.locals.creationOperationService = opts.creationOperationService || createNativeRequestCreationService({
    repository: creationOperationRepository,
    ...(opts.creationOperationNow ? { now: opts.creationOperationNow } : {}),
  });
  // Transactional orchestration over the same connection, with every
  // production creation adapter (ARCHITECTURE.md, "Creation enforcement
  // inventory"). Every registered type requires a key except Release
  // signature creation, whose documented API accepts unkeyed requests. Book
  // creation (POST /notes/books) requires one only without a cover, and
  // Project category creation (POST /projects/:projectId/asset-categories)
  // only for a disabled category: a cover upload and an enabled category
  // stay unkeyed because their filesystem work cannot commit in the
  // completion transaction. Every other creation path is unkeyed.
  // `opts.creationOperationAdapters` adds isolated test adapters only.
  app.locals.creationOperationOrchestrator = createCreationOperationOrchestrator({
    db,
    repository: creationOperationRepository,
    service: app.locals.creationOperationService,
    adapters: [
      ...createNoteCreationAdapters({ reads: catalogueReads }),
      ...createReleaseCreationAdapters({ reads: catalogueReads }),
      ...createBookCreationAdapters(),
      ...createChapterCreationAdapters({ reads: catalogueReads.books }),
      ...createReleaseSignatureCreationAdapters(),
      ...createSettingsCreationAdapters(),
      ...createProjectOptionCreationAdapters(),
      ...createProcessingPresetCreationAdapters({ reads: catalogueReads.processing }),
      ...createSocialPrepCreationAdapters({ reads: catalogueReads.releases }),
      // ID-07.2c: disabled Project categories (database-only), registered
      // with the Project category routes they serve. In the native
      // composition the worker admits and completes the type (L3-D2).
      ...(projectsRoot ? createProjectAssetCategoryCreationAdapters({
        projectsRoot, completion: nativeProcessing ? 'native' : 'node',
      }) : []),
      ...(opts.creationOperationAdapters || []),
    ],
    applicationLogger,
  });
  // Ownership, ticket verification, fingerprints, issuance and recovery
  // tickets come from the native owner.
  app.locals.nativeCreationOperations = createNativeCreationOperations({
    authority: nativeAuthority,
    orchestrator: app.locals.creationOperationOrchestrator,
    repository: creationOperationRepository,
    channel: () => nativeJobChannel(nativeConnection),
    evidenceOf: (req) => nativeRequestEvidence(req, cookieOptions),
    ...(opts.creationOperationNow ? { now: opts.creationOperationNow } : {}),
  });

  const tagging = { tags: catalogueReads.tags, changes: catalogueChanges, applicationLogger };
  const tagService = opts.tagService || createTagService(tagging);
  const projectTagService = opts.projectTagService || createProjectTagService(tagging);
  const assetTagService = opts.assetTagService || createAssetTagService(tagging);
  app.locals.tagService = tagService;
  app.locals.projectTagService = projectTagService;
  app.locals.assetTagService = assetTagService;
  const nsfwFilterSettingsService = opts.nsfwFilterSettingsService || createNsfwFilterSettingsService({
    ...settingsChange,
    tagService,
  });
  app.locals.nsfwFilterSettingsService = nsfwFilterSettingsService;

  // Project-specific category mutations, over the graph's own project and
  // asset repositories. The router mounted below receives this service
  // explicitly.
  const projectAssetCategoryService = opts.projectAssetCategoryService || (projectsRoot
    ? stage4ScanFence.counting(createProjectAssetCategoryService({
      db,
      projectRepository: projectService.repository,
      assetCategoryRepository,
      assetRepository,
      assetBrowserPreferenceRepository,
      projectDirectoryOwnershipRepository,
      projectsRoot,
      applicationLogger,
      nativePendingPaths,
      catalogueReads,
      // With native processing a category's directory is deleted natively
      // (WP3-D5); the client is constructed below with the other native clients.
      ...(nativeProcessing ? {
        nativeCategoryDeletion: { deleteCategory: (deletion) => nativeProcessingClient.deleteCategory(deletion) },
      } : {}),
    }), nativeProcessing ? [] : ['add', 'setEnabled', 'delete'])
    : null);
  app.locals.projectAssetCategoryService = projectAssetCategoryService;
  // In the native composition every other existing-project category
  // mutation is the worker's too (L3): the routes deliver it through this,
  // never through the service above. The client is constructed below.
  const nativeCategoryManagement = nativeProcessing && projectAssetCategoryService
    ? createNativeCategoryManagement({
      processing: {
        manageCategoryCatalogue: (request) => nativeProcessingClient.manageCategoryCatalogue(request),
        createCategoryDirectory: (request) => nativeProcessingClient.createCategoryDirectory(request),
      },
      projects: projectService.repository,
      categories: assetCategoryRepository,
      applicationLogger,
    })
    : null;



  const processingJobExecutionCapability = Object.freeze({});

  // The rename, move, copy and delete of a project's files. Wired into the
  // asset browser/viewer routes below.
  const assetActionService = opts.assetActionService || (projectsRoot
    ? stage4ScanFence.counting(createAssetActionService({
      projectRepository: projectService.repository,
      assetRepository,
      assetCategoryRepository,
      projectsRoot,
      projectOperationCoordinator,
      alreadyCoordinatedCapability: processingJobExecutionCapability,
      projectDirectoryOwnershipRepository,
      applicationLogger,
      nativePendingPaths,
    }), ['renameAsset', 'renameAssetBasename', 'moveAsset', 'moveAssets', 'copyAssets', 'deleteAssets'])
    : null);
  app.locals.assetActionService = assetActionService;
  const assetActionProcessingPlanner = assetActionService
    ?.createProcessingPlanner?.(processingJobExecutionCapability);
  const alreadyCoordinatedAssetActionExecutor = stage4ScanFence.counting(
    assetActionService?.createAlreadyCoordinatedExecutor?.(processingJobExecutionCapability), ['renameAssets'],
  );

  // Shared read-only scope resolution is available before operation planning
  // consumes it. It uses indexed assets only and does not require a filesystem
  // root.
  const assetProcessingScopeService = opts.assetProcessingScopeService
    || createAssetProcessingScopeService({
      projectRepository: projectService.repository,
      assetRepository,
    });
  app.locals.assetProcessingScopeService = assetProcessingScopeService;
  const generatedArtifactRepository = opts.generatedArtifactRepository || createGeneratedArtifactRepository(db);
  app.locals.generatedArtifactRepository = generatedArtifactRepository;
  // The processing configuration is read and changed through Core; only what
  // goes with a Watermark's file is read and written over this connection.
  const processingConfiguration = { reads: catalogueReads.processing, changes: catalogueChanges };
  const watermarkRepository = opts.watermarkRepository || createWatermarkRepository(db);
  const watermarkStorageRoot = projectsRoot
    ? path.join(projectsRoot, 'watermarks')
    : (opts.watermarkStorageRoot || path.join(appDataRoot, 'watermarks'));
  const watermarkService = opts.watermarkService || createWatermarkService({
    repository: watermarkRepository,
    projectsRoot,
    storageRoot: watermarkStorageRoot,
    ...processingConfiguration,
    sharpImplementation: opts.sharpImplementation,
  });
  if (projectsRoot && typeof watermarkService.ensureRoot === 'function') watermarkService.ensureRoot();
  app.locals.watermarkRepository = watermarkRepository;
  app.locals.watermarkService = watermarkService;
  app.locals.watermarkSourceRoot = watermarkStorageRoot;
  const watermarkDefaultService = opts.watermarkDefaultService || createWatermarkDefaultService({ ...processingConfiguration, watermarkService });
  app.locals.watermarkDefaultService = watermarkDefaultService;
  const watermarkScaleMapService = opts.watermarkScaleMapService || createWatermarkScaleMapService(processingConfiguration);
  app.locals.watermarkScaleMapService = watermarkScaleMapService;
  const processingPresetService = opts.processingPresetService || createProcessingPresetService(processingConfiguration);
  app.locals.processingPresetService = processingPresetService;

  // Preview is advisory and intentionally does not use the project-operation
  // coordinator. Apply must always rerun authoritative preflight under its
  // project lock; a plan is only a read-only snapshot of current state.
  const assetProcessingPlanner = opts.assetProcessingPlanner || (projectsRoot
    ? createAssetProcessingPlanner({
      scopeService: assetProcessingScopeService,
      projectRepository: projectService.repository,
      assetRepository,
      generatedArtifactRepository,
      assetCategoryService,
      projectsRoot,
      sharpImplementation: opts.sharpImplementation,
      watermarkService,
      scaleMapService: watermarkScaleMapService,
      watermarkScaleMap: opts.watermarkScaleMap,
      renamePlanner: assetActionProcessingPlanner,
      projectDirectoryOwnershipRepository,
      // Preview and Apply admission plan Archive and Watermark for the executor that runs them.
      nativeArchiveReplacement: nativeProcessing,
      nativeWatermark: nativeProcessing,
    })
    : null);
  app.locals.assetProcessingPlanner = assetProcessingPlanner;

  // Native asset processing is constructed alongside the existing filesystem
  // action service and exposed through the processing router below. The shared
  // coordinator keeps conversion, archive generation, and other asset actions
  // mutually exclusive for one project across application rebuilds.
  // The application context supplies this process-wide instance across app
  // rebuilds; direct createApp callers still receive one app-owned pool.
  const processingConcurrencyService = opts.processingConcurrencyService
    || createProcessingConcurrencyService({ concurrency: opts.processingConcurrency });
  // Recovery evidence shares the application connection, so its finalization can
  // commit in the same transaction as the asset/index writes of a processing run.
  const processingRecoveryEvidenceRepository = createProcessingRecoveryEvidenceRepository(db);
  const processingRecoveryEvidenceRecorder = createProcessingRecoveryEvidenceRecorder({
    db, repository: processingRecoveryEvidenceRepository,
  });
  app.locals.processingRecoveryEvidenceRepository = processingRecoveryEvidenceRepository;
  app.locals.processingRecoveryEvidenceRecorder = processingRecoveryEvidenceRecorder;
  const assetProcessingService = opts.assetProcessingService || (projectsRoot
    ? createAssetProcessingService({
      projectRepository: projectService.repository,
      assetRepository,
      generatedArtifactRepository,
      assetCategoryService,
      projectsRoot,
      projectOperationCoordinator,
      processingConcurrencyService,
      watermarkService,
      watermarkScaleMap: opts.watermarkScaleMap,
      alreadyCoordinatedCapability: processingJobExecutionCapability,
      projectDirectoryOwnershipRepository,
      processingRecoveryEvidenceRecorder,
      processingRecoveryEvidenceRepository,
      applicationLogger,
      nativePendingPaths,
    })
    : null);
  // The graph's one native recovery client and, where the composition offers
  // it, its one native processing client, over this graph's scan client,
  // coordination and ownership. The worker registers native Archive,
  // Watermark and category deletion rounds itself and presents none, so no
  // domain registration is given to either client.
  const nativeCollaborators = nativeRecoveryComposition ? {
    db,
    projectsRoot,
    projects: projectRepository,
    projectOperationCoordinator,
    projectDirectoryOwnershipRepository,
    applicationLogger,
  } : null;
  const nativeRecovery = nativeRecoveryComposition
    ? nativeRecoveryComposition.createRecovery({ ...nativeCollaborators, scanClient })
    : null;
  // Hands the evidence a finished outgoing processing writer left to native
  // recovery, under the authority of the request that started the writer. It
  // belongs to this graph: once a Restore closed its database it only fails.
  // Whatever is not taken over keeps its owner and its gate.
  const handingOver = new Set();
  const legacyEvidenceHandoff = nativeRecovery && nativeRecoveryComposition.adoptsLegacyRecords
    ? async (projectId, { hold }) => {
      const { groups } = processingRecoveryEvidenceRepository.countUnresolvedRecords(projectId);
      if (groups === 0 && !processingRecoveryGate.isRecoveryRequired(projectId)) return;
      handingOver.add(projectId);
      try {
        const outcome = await nativeRecovery.adoptLegacyRecords(projectId, { hold });
        if (outcome.state !== 'succeeded') {
          throw Object.assign(new Error('Native recovery did not take the processing evidence over.'), {
            code: outcome.refused ? 'handoff_refused' : 'handoff_unsettled',
          });
        }
      } finally {
        handingOver.delete(projectId);
      }
    }
    : null;
  const nativeProcessingClient = nativeProcessing
    ? nativeRecoveryComposition.createProcessing(nativeCollaborators)
    : null;
  const alreadyCoordinatedProcessingExecutor = opts.alreadyCoordinatedProcessingExecutor
    || Object.freeze({
      ...assetProcessingService?.createAlreadyCoordinatedExecutor?.(processingJobExecutionCapability),
      ...alreadyCoordinatedAssetActionExecutor,
    });
  app.locals.assetProcessingService = assetProcessingService;
  app.locals.processingConcurrencyService = processingConcurrencyService;

  // Phase H3: Auto Rename is one application-scoped service per rooted app
  // build. It reuses the already-constructed project repository, asset
  // repository, and operation coordinator; no database connection or lock is
  // created here. app-context.js supplies one signing key across rebuilds so
  // a live database replacement does not invalidate an otherwise active
  // application context. Direct createApp callers may inject either the
  // service or a deterministic signing key for tests.
  const autoRenameService = projectsRoot
    ? (opts.autoRenameService || stage4ScanFence.counting(createAutoRenameService({
      projectRepository: projectService.repository,
      assetRepository,
      assetCategoryRepository,
      projectsRoot,
      projectOperationCoordinator,
      signingKey: opts.autoRenameSigningKey,
      applicationLogger,
      projectImageSettingsService: generationImageSettings,
      sourceAnimationService,
      projectDirectoryOwnershipRepository,
      nativePendingPaths,
    }), ['applyPlan', 'applyCategoryPlan']))
    : null;
  app.locals.autoRenameService = autoRenameService;

  // Phase 10.1C: construct one app-scoped preview service before primary-image
  // dependencies so KRA eligibility probes share its descriptor safety and
  // per-asset lock state. Rootless applications keep the probe unavailable.
  // Rootless applications have no generated-image cache and no publications.
  const generatedImagePublicationRepository = previewRoot
    ? opts.generatedImagePublicationRepository || createGeneratedImagePublicationRepository(db) : null;
  const generatedImagePublicationLifecycleRepository = previewRoot
    ? createGeneratedImagePublicationLifecycleRepository(db) : null;
  const previewService =
    opts.previewService ||
    (previewRoot
      ? createPreviewService({ db, projectsRoot, previewRoot,
        projectImageSettingsService: generationImageSettings,
        processingConcurrencyService,
        comicSourceProvider: () => app.locals.comicMediaService,
        comicAdmissionLimits: () => opts.comicRuntime?.admission?.limits,
        projectDirectoryOwnershipRepository,
        // Carries the native protection of the catalogue rows generation may
        // reconcile. The service's own `nativePendingPaths` is not given: it
        // publishes under the project coordination, so any other work of the
        // project would refuse a preview, while a derivative neither touches a
        // protected path nor outlives a change of the row it was made from.
        sourceAnimationService,
        // Runtime publication authority for every reader; also journals each publication.
        generatedImagePublicationRepository,
        publicationIndexReady: generatedImagePublicationLifecycleRepository.isPublicationIndexReady,
        // Background only: the failing request never performs recovery.
        onPublicationUnresolved: () => app.locals.generatedImagePublicationLifecycle?.signal() })
      : null);

  app.locals.previewRoot = previewRoot;
  app.locals.previewService = previewService;
  const generatedImageRebuildService = opts.generatedImageRebuildService || (previewService && projectsRoot
    ? createGeneratedImageRebuildService({
      repository: createGeneratedImageRebuildRepository(db, appMetaRepository),
      imageSettings: generationImageSettings,
      previewService, maintenanceState, managedUploadTracker,
      applicationLogger,
      // Capacity only: Preview Service alone acquires the pool's permits.
      processingConcurrency: processingConcurrencyService.concurrency,
      // A repair deferred to a started manual run is re-admitted when it ends.
      onRunTerminal: () => app.locals.generatedImagePublicationLifecycle?.signal(),
    }) : null);
  app.locals.generatedImageRebuildService = generatedImageRebuildService;
  // Backfill, intent recovery, and repair admission for the normalized
  // publication index. It never serves requests; readers resolve SQLite only.
  const generatedImagePublicationLifecycle = opts.generatedImagePublicationLifecycle
    || (generatedImagePublicationLifecycleRepository && typeof previewService?.withPublicationLock === 'function'
      ? createGeneratedImagePublicationLifecycleService({
        repository: generatedImagePublicationLifecycleRepository,
        publications: generatedImagePublicationRepository,
        previewService, rebuildService: generatedImageRebuildService,
        maintenanceState, managedUploadTracker, applicationLogger,
      }) : null);
  app.locals.generatedImagePublicationLifecycle = generatedImagePublicationLifecycle;

  const projectPrimaryImageService = createProjectPrimaryImageService({
    reads: catalogueReads.projects,
    changes: catalogueChanges,
    db,
    projectRepository: projectService.repository,
    assetRepository,
    projectPrimaryImageRepository,
    previewProbe: previewService?.inspectKritaPreviewSource,
    applicationLogger,
  });
  app.locals.projectPrimaryImageRepository = projectPrimaryImageRepository;
  app.locals.projectPrimaryImageService = projectPrimaryImageService;

  const bookPrimaryImageService = opts.bookPrimaryImageService || createBookPrimaryImageService({
    db,
    reads: catalogueReads.books,
    changes: catalogueChanges,
    bookRepository,
    assetRepository,
    bookPrimaryImageRepository,
    managedAssetRepository,
    previewProbe: previewService?.inspectKritaPreviewSource,
    projectImageSettingsService: app.locals.projectImageSettingsService,
    applicationLogger,
  });
  app.locals.bookPrimaryImageRepository = bookPrimaryImageRepository;
  app.locals.bookPrimaryImageService = bookPrimaryImageService;

  const bookService = opts.bookService || createBookService({ ...notesHierarchy, bookRepository, bookPrimaryImageService });
  app.locals.bookRepository = bookRepository;
  app.locals.bookService = bookService;

  const releaseService = opts.releaseService || createReleaseService({
    catalogueReads,
    changes: catalogueChanges,
    applicationLogger,
    projectImageSettingsService: app.locals.projectImageSettingsService,
  });
  const socialPrepService = opts.socialPrepService || createSocialPrepService({
    helper: createHelperClient({ authority: nativeAuthority, connection: nativeConnection }),
  });
  const assetWorkflowMetadataService = opts.assetWorkflowMetadataService || (projectsRoot
    ? createAssetWorkflowMetadataService({ db, projectsRoot })
    : null);
  app.locals.assetWorkflowMetadataService = assetWorkflowMetadataService;
  const workflowQueryService = opts.workflowQueryService || createWorkflowQueryService({
    catalogueReads,
    projectImageSettingsService: app.locals.projectImageSettingsService,
    projectOptionCatalogueService,
    assetWorkflowMetadataService,
    assetBrowserPreferenceService,
    pageDefaultsService,
  });

  // Phase 10.1C: media service reuses the exact preview service instance
  // above, including its locks and cache state.
  const mediaService =
    opts.mediaService ||
    (previewService && previewRoot && projectsRoot
      ? createMediaService({ previewService, projectsRoot, previewRoot })
      : null);

  app.locals.mediaService = mediaService;

  // A3.3c-1: comic reads (CBZ/CBR/CB7) use this graph's preview authority with the
  // application's one comic admission, rendition process supervisor and its recovered
  // preparation cache (comic-runtime.js).
  // The application context supplies the same runtime to every rebuild; the cache is passed
  // only once recovered (null before, or when degraded: on-demand reads only). Direct
  // createApp callers without a runtime get the service's own default admission and no cache.
  // A graph whose (injected) preview service has no original-descriptor authority has no
  // comic service, exactly as a rootless graph.
  const comicRuntime = opts.comicRuntime || null;
  let comicMediaService =
    opts.comicMediaService ||
    (typeof previewService?.getOriginalDescriptor === 'function' && projectsRoot
      ? createComicMediaService({
        previewService,
        projectsRoot,
        ...(comicRuntime ? { admission: comicRuntime.admission, renditions: comicRuntime.renditions } : {}),
        ...(comicRuntime?.preparationCache ? { preparationCache: comicRuntime.preparationCache } : {}),
      })
      : null);
  if (comicMediaService && !opts.comicMediaService && previewService?.pauseComicGeneration) {
    const source = comicMediaService;
    // One source service; graph retirement also drains its normal derivative lock
    // across source-scope boundaries and publication cleanup.
    comicMediaService = Object.freeze({
      ...source,
      isIdle: () => source.isIdle() && previewService.comicGenerationIsIdle(),
      pauseForMaintenance() {
        const generation = previewService.pauseComicGeneration();
        const input = source.pauseForMaintenance();
        return {
          waitForIdle: () => Promise.all([generation.waitForIdle(), input.waitForIdle()]),
          release() { input.release(); generation.release(); },
        };
      },
      stop() { previewService.stopComicGeneration(); source.stop(); },
    });
  }
  app.locals.comicRuntime = comicRuntime;
  app.locals.comicMediaService = comicMediaService;
  if (opts.startGeneratedImageRebuild !== false) {
    generatedImageRebuildService?.recover();
    generatedImagePublicationLifecycle?.prepare();
    generatedImageRebuildService?.signal();
    generatedImagePublicationLifecycle?.signal();
  }


  const bookExportService = opts.bookExportService || createBookExportService({
    reads: catalogueReads.books,
    managedMediaService: app.locals.managedMediaService,
    mediaService,
    tempRoot: opts.bookExportTempRoot,
  });
  app.locals.bookExportService = bookExportService;
  const bookImportOrchestrationService = opts.bookImportOrchestrationService
    || createBookImportOrchestrationService({
      db,
      changes: catalogueChanges,
      managedImageService: app.locals.managedImageService,
      applicationLogger,
    });
  app.locals.bookImportOrchestrationService = bookImportOrchestrationService;

  // `databasePath`/`appDataRoot` default to the live connection's own file
  // path (better-sqlite3 exposes it as `db.name`), so callers that already
  // have an open `db` never need to repeat the path. migrationsDir defaults to
  // the application's real migrations directory.
  // The native worker is the only authority over managed Backups and Restore,
  // and this graph holds its client. While the worker cannot answer, Settings
  // reports Backups as unavailable, and nothing in Node.js stands in.
  const migrationsDir = opts.migrationsDir || path.join(__dirname, '..', 'migrations');
  const backupService = opts.backupService || createNativeBackupService({ connection: nativeConnection });
  // A Restore closes this graph's connection before the
  // worker replaces the database, and attaches only the database of the
  // generation the worker then reports serving, as startup attaches it
  // (server.js): never created, generation confirmed, migrations confirmed.
  const hostedDatabase = opts.hostedDatabase || {
    close: closeDatabase,
    open(generation) {
      const opened = openDatabase(databasePath, { generation });
      try {
        assertMigrationsApplied(opened, migrationsDir);
        return opened;
      } catch (err) {
        closeDatabase(opened);
        throw err;
      }
    },
  };

  // The native authentication owner is the only authority: no credential,
  // session, throttle, secret or transition writer exists in this process.
  const cookieOptions = {
    name: SESSION_COOKIE_NAME,
    path: '/',
    secure: authConfig ? authConfig.cookieSecure : false,
    maxAgeMs: authConfig ? authConfig.sessionTtlHours * 60 * 60 * 1000 : undefined,
  };

  const {
    resolveSession, requireAuth, exposeCsrfToken, requireCsrf,
  } = createNativeAuthMiddleware({
    authority: nativeAuthority, cookieOptions, enabled: nativeAuthEnabled,
    cookieSecure: authConfig ? authConfig.cookieSecure : false,
  });

  const beginReplacement = opts.beginReplacement || (() => beginReplacementMaintenance(
    db,
    () => db.open,
    opts.assertNoActiveProcessingJobs || (() => {
      if (processingJobService.hasActiveJobs()) throw new Error('Processing jobs are active.');
    }),
  ));
  const nativeSecurity = {
    enabled: nativeAuthEnabled,
    transitions: opts.nativeSecurityTransitions,
    unavailable: sendAuthenticationUnavailable,
    invalidateSessions: () => nativeAuthority.invalidateSessions(),
  };

  // Native-helper redemption uses its short-lived capability instead of browser cookies/CSRF.
  // Keep this after maintenance, security headers, and body parsing, but before browser auth.
  app.use(createSocialPrepCapabilityRouter({
    projectsRoot,
    socialPrepService,
    applicationLogger,
  }));

  // Every native request this web request causes is authorized from
  // this request's own evidence, resolved when it is sent
  // (native/request-authority.js).
  app.use((req, _res, next) => runWithRequestAuthority(
    requestAuthorizer(nativeAuthority, () => nativeRequestEvidence(req, cookieOptions)),
    next,
  ));
  app.use(resolveSession);
  app.use(createCachePolicyMiddleware());

  // Expose the CSRF token for template rendering on every request. This must
  // run after resolveSession (which resolves the session's token) but before
  // any route handler that renders a form.
  app.use(exposeCsrfToken);

  // Phase 12.2: CSRF protection for all state-changing requests. This must
  // run after resolveSession + exposeCsrfToken so authenticated-session
  // context is available for token verification, but BEFORE the auth router
  // so POST /logout is also CSRF-protected. Login POST is exempt (it verifies
  // its own anonymous CSRF token). GET/HEAD/OPTIONS are always exempt.
  app.post(BOOK_CREATE_MULTIPART_PATH, withBookUploadLifetime(parseBookCreateMultipart));
  // Numeric Edit Book endpoint only; do not parse reorder or other Book actions.
  app.post(BOOK_EDIT_MULTIPART_PATH, withBookUploadLifetime(parseBookCreateMultipart));
  app.post(BOOK_IMPORT_MULTIPART_PATH, requireAuth, withBookUploadLifetime(parseBookImportUpload));
  app.use(requireCsrf);

  if (nativeAuthEnabled) {
    app.use(createNativeAuthRouter({
      appName,
      authority: nativeAuthority,
      cookieOptions,
      trustProxy: !!authConfig?.trustProxy,
      applicationLogger,
    }));
  } else {
    // Authentication is disabled, so there is no real login form. Point
    // visitors at the one place they can actually do something: Settings >
    // Security's enable-authentication workflow.
    app.get('/login', (_req, res) => res.redirect('/settings/security'));
  }

  // Phase 10.4A: shared application-shell context. Computed once per request
  // from req.path so every rendered page — and the centralized error handler
  // — receives one navigation model with correct active states. Individual
  // routes never assemble the navigation array themselves.
  app.use((req, res, next) => {
    res.locals.shell = buildShellModel({ appName, path: req.path });
    next();
  });

  // Protects everything mounted below. requireAuth internally exempts
  // /health and /login|/logout regardless of mount order; static assets are
  // already fully handled above and never reach this middleware.
  app.use(requireAuth);

  app.use('/health', healthRouter);
  // Images and their bytes show no setting. Their routes, with four path
  // segments under /projects, are no other router's.
  app.use('/managed-assets', createManagedMediaRouter({ managedMediaService: app.locals.managedMediaService }));
  // The comic manifest/page routes use this graph's one comic media service
  // (built above with the shared comic runtime); never one per request.
  if (mediaService || comicMediaService) {
    app.use('/projects', createMediaRouter({ mediaService, comicMediaService }));
  }

  // What every page below shows of the settings, read once for the request,
  // with those of the project its path names.
  app.use(asyncRoute((req, res, next) => {
    // Taken now: a router the request is passed on to sees a shorter path.
    const projectId = projectOfPath(req.path);
    return runWithRequestSettings(() => catalogueReads.settings.application(projectId), () => {
      res.locals.clockFormat = clockFormatSettingsService.getClockFormat();
      next();
    });
  }));

  app.use('/creation-operations', createCreationOperationsRouter({
    orchestrator: app.locals.creationOperationOrchestrator,
  }));
  // Isolated test construction only (ID-02 HTTP contract tests mount their
  // disposable keyed fixture routes here). Production wiring never supplies
  // it; real domain integrations add keyed delivery inside their own routers.
  if (opts.creationOperationIntegrationRouter) app.use(opts.creationOperationIntegrationRouter);

  app.use('/', createIndexRouter({
    appName,
    workflowQueryService,
    projectService,
  }));
  app.use('/projects', createProjectsRouter({
    appName,
    projectService,
    workflowQueryService,
  }));
  app.use('/asset-viewer', createAssetLibraryRouter({ appName, workflowQueryService }));
  app.use('/assets', createAssetLibraryCompatibilityRouter());
  // Managed resources are application-global. Project execution endpoints are
  // added by the same router only when rooted processing dependencies exist.
  app.use(createProcessingRouter({
    projectService,
    assetRepository,
    assetProcessingScopeService,
    assetProcessingPlanner,
    assetProcessingService,
    assetActionService,
    watermarkService,
    watermarkDefaultService,
    watermarkScaleMapService,
    processingPresetService,
    processingJobService,
    nativeProcessingClient,
    processingRecoveryGate,
    recoveryRestriction: nativeRecovery && ((projectId) => nativeRecovery.processingRestricted(projectId)),
    legacyEvidenceHandoff,
    alreadyCoordinatedProcessingExecutor,
    applicationLogger,
    creationOperationOrchestrator: app.locals.creationOperationOrchestrator,
    catalogueChanges,
  }));

  if (nativeRecovery) {
    app.use('/projects', createProcessingRecoveryRouter({
      projectService,
      processingRecoveryEvidenceRepository,
      processingRecoveryGate,
      nativeRecovery,
      isHandingOver: (projectId) => handingOver.has(projectId),
    }));
  }

  // The Assets and category-management routers combine database-backed browser
  // queries with filesystem-backed scanning and mutation handlers. Rootless
  // applications intentionally do not construct those filesystem services, so
  // omit both routers instead of mounting handlers that would receive null
  // dependencies and fail at request time.
  if (projectsRoot) {

    app.use('/projects', createAssetsRouter({
      appName,
      projectService,
      scanClient,
      workflowQueryService,
      assetWorkflowMetadataService,
      releaseService,
      projectAssetCategoryService,
      assetActionService,
      assetBrowserPreferenceService,
      autoRenameService,
      projectPrimaryImageService,
      bookService,
      bookPrimaryImageService,
      applicationLogger,
      // Viewer eligibility hint only; stored selections go through the
      // primary-image services' ownership-gated probe.
      previewProbe: previewService?.inspectKritaPreviewPresentation,
      projectImageSettingsService: app.locals.projectImageSettingsService,
    }));
    app.use('/projects', createProjectAssetCategoryManagementRouter({
      appName,
      projectService,
      workflowQueryService,
      releaseService,
      projectAssetCategoryService,
      assetBrowserPreferenceService,
      catalogueChanges,
      creationOperationOrchestrator: app.locals.creationOperationOrchestrator,
      nativeCategoryManagement,
    }));

    if (typeof workflowQueryService.getProjectAssetViewer === 'function') {
      app.use('/projects', createAssetTagsRouter({ appName, workflowQueryService }));
    }
  }

  // Phase 2 chunk 3: project-specific category routes. The router receives
  // the already-constructed `projectAssetCategoryService` explicitly — it
  // never constructs a repository or service of its own.
  if (projectAssetCategoryService) {
    app.use('/projects', createProjectAssetCategoriesRouter({
      appName,
      projectService,
      projectAssetCategoryService,
      assetBrowserPreferenceService,
    }));
  }

  app.use('/projects', createProjectTagsRouter({ appName, projectService }));
  if (app.locals.projectOwnershipRecoveryService) {
    app.use('/projects', createProjectOwnershipRecoveryRouter({
      projectOwnershipRecoveryService: app.locals.projectOwnershipRecoveryService,
    }));
  }

  // Phase: Open locally installer — serves the fixed Windows setup artifact
  // from the application-controlled downloads/ directory. Mounted before the
  // catch-all 404 so the download route is always reachable.
  app.use('/downloads', createDownloadsRouter({ downloadsRoot: opts.downloadsRoot }));

  app.use('/releases', createSocialPrepActivationRouter({
    catalogueChanges,
    creationOperationOrchestrator: app.locals.creationOperationOrchestrator,
  }));
  app.use('/releases', createReleasesRouter({
    appName, releaseService, projectService, workflowQueryService, catalogueChanges,
    creationOperationOrchestrator: app.locals.creationOperationOrchestrator,
  }));

  // Compatibility route for bookmarks and integrations using the former
  // release-management URL. It redirects to canonical /releases.
  app.use('/release-management', createReleaseManagementRouter());

  // Mount after /releases to retain its /releases/calendar compatibility redirect.
  app.use('/calendar', createCalendarRouter({
    appName, workflowQueryService, pageDefaultsService, projectService,
    projectTagService, nsfwFilterSettingsService,
  }));

  app.use('/notes', createNotesRouter({
    assetPicker: catalogueReads.picker,
    managedImageService: app.locals.managedImageService,
    managedMediaService: app.locals.managedMediaService,
    appName,
    bookService,
    bookPrimaryImageService,
    bookPagePreviewSettingsService,
    bookExportService,
    bookImportOrchestrationService,
    chapterService,
    catalogueChanges,
    noteService,
    markdownRenderer,
    projectService,
    assetReads: catalogueReads.assets,
    tags: catalogueReads.tags,
    nsfwFilterSettingsService,
    projectImageSettingsService: app.locals.projectImageSettingsService,
    creationOperationOrchestrator: app.locals.creationOperationOrchestrator,
    nativePageUndo: {
      ownerKey: (req) => nativeAuthority.pageUndoOwner(nativeRequestEvidence(req, cookieOptions)),
      token: (req, receipt) => nativeAuthority.pageUndoToken(nativeRequestEvidence(req, cookieOptions), receipt),
      verify: (req, receipt, submitted) => nativeAuthority.pageUndoVerify(
        nativeRequestEvidence(req, cookieOptions), receipt, submitted,
      ),
    },
  }));

  app.use(RELEASE_NOTIFICATION_SETTINGS_PATH, createReleaseNotificationSettingsRouter({
    appName,
    notifications: {
      read: () => catalogueReads.settings.releaseNotifications(effectiveTimeZone()),
      save: catalogueChanges.saveReleaseNotifications,
      recordTest: catalogueChanges.recordNotificationTest,
    },
    channels: releaseNotificationChannels,
    applicationLogger,
  }));

  // Read-only version presentation: an unreadable manifest shows as
  // unavailable on Settings instead of stopping the application.
  let releaseVersions = null;
  try {
    releaseVersions = opts.releaseVersions === undefined ? loadReleaseVersions() : opts.releaseVersions;
  } catch (err) {
    try {
      applicationLogger.warn({
        kind: 'diagnostic',
        subsystem: 'settings',
        event: 'runtime.release_versions.unavailable',
        message: 'The release version manifest could not be read.',
        error: err,
      });
    } catch {
    }
  }

  app.use('/settings', createSettingsRouter({
    appName,
    releaseVersions,
    // The version Core reported in its protocol handshake, only while that
    // connection is ready: a closing, closed or failed connection keeps its
    // handshake identity, but that Core is no longer the running one.
    runningCoreVersion: () => (nativeConnection.state === 'ready' ? nativeConnection.identity?.version ?? null : null),
    db,
    catalogueChanges,
    settingsReads: catalogueReads.settings,
    assetCategoryDefaultService: opts.assetCategoryDefaultService || createAssetCategoryDefaultService(settingsChange),
    backupService,
    maintenanceState,
    processingJobService,
    generatedImageRebuildService,
    beginReplacement,
    beginReplacementAfterRebuild: opts.beginReplacementAfterRebuild,
    cookieOptions,
    onDatabaseReplaced: opts.onDatabaseReplaced,
    // Phase 13.4: read-only overview values — deployment-controlled, never
    // user-editable from the Settings UI.
    projectsRoot,
    databasePath,
    appDataRoot,
    backupRetentionCount: opts.backupRetentionCount,
    autoScanIntervalMinutes: opts.autoScanIntervalMinutes,
    releaseSignatureSettingsService,
    creationOperationOrchestrator: app.locals.creationOperationOrchestrator,
    authSettings: opts.authSettings,
    assetBrowserPreferenceService,
    previewCategorySettingsService,
    applicationLogger,
    recordUnderMaintenance: opts.recordUnderMaintenance,
    nativeSecurity,
    hostedDatabase,
    blockApplication: opts.blockApplication,
    ...(opts.invalidateRestoredSessions ? { invalidateRestoredSessions: opts.invalidateRestoredSessions } : {}),
  }));

  app.use((_req, _res, next) => {
    const err = new Error('Not found');
    err.status = 404;
    next(err);
  });

  app.use((err, req, res, next) => {
    if (res.headersSent) {
      // No application graph dispatch remains. Express's final handler may
      // destroy the socket without end(); explicit graph-work holds still drain.
      req.bookUploadLifetime?.terminal();
      return next(err);
    }

    const status = err.status || err.statusCode || 500;
    const isClientError = status >= 400 && status < 500;
    // A catalogue read that has no answer now says what to do about it.
    const presentable = isClientError || err instanceof CatalogueReadError;

    // Unexpected server errors (5xx) may contain sensitive error-state
    // pages or stack traces. Prevent caching so stale error pages never
    // pollute a client's cache. Controlled domain statuses (4xx) are left
    // untouched — their cache policy is set by the route that handled them.
    if (status >= 500) {
      try {
        applicationLogger.error({
        kind: 'diagnostic',
        subsystem: 'http',
        event: 'runtime.http.unhandled_error',
        message: 'An unhandled request failed with a server error.',
        context: { method: req.method, status },
        error: err,
        });
      } catch {
      }
      res.setHeader('Cache-Control', 'no-store');
      res.removeHeader('Content-Type');
      res.removeHeader('Content-Length');
      res.removeHeader('Content-Disposition');
      res.removeHeader('ETag');
      res.removeHeader('X-Content-Type-Options');
    }

    res.status(status);

    if (req.accepts('html')) {
      // Controlled error / not-found pages render with no active nav item so
      // a missing record never highlights a section the request never reached.
      res.render('error.njk', {
        status,
        message: presentable ? err.message : 'Something went wrong.',
        shell: buildShellModel({ appName, path: req.path, noActive: true }),
      });
      return;
    }

    res.json({ status: 'error', message: presentable ? err.message : 'Internal server error.' });
  });

  app.use((err, req, _res, next) => {
    // The error renderer itself failed; no application graph dispatch remains.
    // Settle dispatch only: outstanding upload graph-work holds must still drain.
    req.bookUploadLifetime?.terminal();
    next(err);
  });

  return app;
}
