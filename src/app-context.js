import crypto from 'node:crypto';
import { managedUploadTracker, beginReplacementMaintenance } from './services/managed-upload-tracker.js';
import { createApp } from './app.js';
import { closeDatabase } from './db.js';
import { createProjectOperationCoordinator } from './services/project-operation-coordinator.js';
import { createProcessingJobService } from './services/processing-job-service.js';
import { createProcessingConcurrencyService } from './services/processing-concurrency-service.js';
import { createApplicationLogger } from './services/application-logger.js';
import { createReleaseNotificationRuntime } from './services/release-notification-runtime.js';
import { createComicRuntime } from './services/comic-runtime.js';
import { createNativeSecurityTransitions } from './auth/native-security-transitions.js';
import { createAdmittedRequestWork, trackAdmittedHandlers } from './services/admitted-request-work.js';

// The block reason a Restore whose adopted database could not be confirmed
// gives (routes/settings.js); every other reason is an authentication change.
const RESTORE_BLOCK = 'Restore';

/**
 * Phase 11.2 live-restore fix — the mutable application context that owns
 * the currently active database connection and the Express app built from
 * it.
 *
 * Every route/service/repository in this application resolves its `db` at
 * `createApp` construction time (none of them are per-request lazy), so the
 * only way to make a restored connection actually reach requests is to
 * rebuild the whole service graph against it and swap which built app
 * instance answers requests — swapping the raw `db` reference alone would
 * leave every already-constructed repository/service closed over the old,
 * closed connection.
 *
 * Connection ownership: this module never closes a database connection the
 * caller has not already finished with. The Restore owner closes the
 * previous live connection and opens and verifies the restored one
 * (`backup-service` `restoreBackup`, or under the native host the Settings
 * Restore of the worker's adopted database); this module only ever closes a
 * *new* connection it was
 * just handed, and only when building the new app around it throws, so
 * that connection is never leaked. The previous connection is not touched
 * here, successfully or otherwise.
 *
 * @param {object} deps
 * @param {string} deps.appName
 * @param {string} [deps.projectsRoot]
 * @param {string} [deps.previewRoot]
 * @param {object} [deps.appOpts] - forwarded to every `createApp` call
 *   (appDataRoot, databasePath, migrationsDir, backupService,
 *   maintenanceState, etc). `onDatabaseReplaced` is always overridden with
 *   this context's own `replaceDatabase`, so a restore always adopts into
 *   the same context that served the request that triggered it.
 * @param {import('better-sqlite3').Database} initialDb
 * @param {typeof createApp} [appFactory] - injectable for tests
 */
export function createApplicationContext(
  { appName, projectsRoot, previewRoot, appOpts = {} },
  initialDb,
  appFactory = createApp
) {
  // Phase 13: mutable so a runtime auth enable/disable (replaceAuthConfig)
  // can update just the `authConfig` slice without losing whatever else a
  // prior rebuild (e.g. a live restore) already carried forward. Never
  // mutated directly — always replaced wholesale by a candidate object only
  // after that candidate has already been proven to build successfully.
  let activeAppOpts = { ...appOpts };

  // Phase H3: keep one opaque signing key for this mutable application
  // context. Rebuilding the app against a replacement database must create
  // repositories/services for that database, but it must not create a new
  // Auto Rename signing identity during the same application lifetime.
  const autoRenameSigningKey = activeAppOpts.autoRenameSigningKey
    ?? crypto.randomBytes(32);

  // Phase: asset actions chunk 3 — constructed exactly once per application
  // context (i.e. once per process, since server.js creates exactly one
  // context) and threaded through every buildApp call below, including
  // replaceDatabase and replaceAuthConfig rebuilds. This is what makes the
  // scanner and the asset action service share one lock across a live
  // database restore: buildApp always places it after `...opts`, so even a
  // stray same-named key in `opts` can never shadow the shared instance
  // with an independent one — exactly like onDatabaseReplaced/
  // onAuthConfigReplaced below.
  const projectOperationCoordinator = createProjectOperationCoordinator();
  // This logger deliberately outlives an individual app graph. createApp
  // rebinds its repository to the candidate database before that graph is
  // published, so surviving services never write through a closed connection.
  const applicationLogger = activeAppOpts.applicationLogger || createApplicationLogger({
    persistDebug: activeAppOpts.persistDebugLogs,
    console: activeAppOpts.applicationLogConsole,
    now: activeAppOpts.applicationLogNow,
  });
  // Processing jobs outlive a single app build: database and auth-context
  // reconstruction must keep routing to this same lifecycle service and logger.
  const processingJobService = createProcessingJobService({ projectOperationCoordinator, applicationLogger });
  // Like processing jobs, the pool must survive every app-graph rebuild so
  // later processing operations across projects share one process-wide cap.
  const processingConcurrencyService = activeAppOpts.processingConcurrencyService
    || createProcessingConcurrencyService({ concurrency: activeAppOpts.processingConcurrency });
  // A3.3c-1: one comic admission and one preparation cache for the whole application, shared
  // by every graph like the pool above. server.js creates and recovers the runtime before this
  // context exists; a context built without one gets an admission-only runtime (no cache), so
  // its graphs still never own separate comic admissions.
  const comicRuntime = activeAppOpts.comicRuntime
    || createComicRuntime({ preparation: false });

  // Release-notification runtime: transport configuration, the four channel
  // lanes, Send Test, and scheduled cycles live for the whole process. Its
  // database-bound collaborators are always resolved from the currently
  // published graph, never cached, so a live restore cannot leave it holding
  // the previous database's core or recent-result store.
  let current = null;
  const releaseNotificationRuntime = activeAppOpts.releaseNotificationRuntime
    || createReleaseNotificationRuntime({
      transportConfig: activeAppOpts.releaseNotifications,
      applicationLogger,
      getServices: () => ({
        releaseNotificationService: current?.app.locals?.releaseNotificationService,
        recentResultService: current?.app.locals?.releaseNotificationRecentResultService,
      }),
    });

  function assertNoActiveProcessingJobs() {
    if (processingJobService.hasActiveJobs()) {
      throw new Error('Cannot replace the application context while processing jobs are active.');
    }
  }

  // The Rust-led connected composition's live security transitions
  // (auth/native-security-transitions.js). A committed transition the graph
  // could not adopt blocks every new request until an explicit restart.
  const nativeAuthority = activeAppOpts.nativeAuthority ?? null;
  let blocked = null;
  const nativeSecurityTransitions = nativeAuthority ? createNativeSecurityTransitions({
    authority: nativeAuthority,
    currentMode: () => activeAppOpts.nativeAuthEnabled === true,
    beginReplacement: () => beginReplacementAfterRebuild(),
    adopt: (enabled, owner) => adoptNativeStanding(enabled, owner),
    block: (reason) => { blocked ??= reason; },
    applicationLogger,
  }) : null;

  // Every request of every graph this context publishes is admitted here, so
  // retirement can close admission once and await the work already admitted,
  // whichever graph serves it.
  const admittedWork = createAdmittedRequestWork();

  function buildApp(db, opts, applicationLogRepository = opts.applicationLogRepository) {
    const app = appFactory(
      { appName, db, projectsRoot, previewRoot },
      {
        ...opts,
        ...(nativeSecurityTransitions ? { nativeSecurityTransitions } : {}),
        applicationUnavailable: () => blocked,
        blockApplication: (reason) => { blocked ??= reason; },
        autoRenameSigningKey,
        projectOperationCoordinator,
        processingJobService,
        processingConcurrencyService,
        releaseNotificationRuntime,
        comicRuntime,
        startGeneratedImageRebuild: false,
        applicationLogger,
        ...(applicationLogRepository ? { applicationLogRepository } : {}),
        assertNoActiveProcessingJobs,
        beginReplacement: () => beginReplacement(db, app),
        beginReplacementAfterRebuild: () => beginReplacementAfterRebuild(db, app),
        onDatabaseReplaced: replaceDatabase,
        onAuthConfigReplaced: replaceAuthConfig,
      }
    );
    return trackAdmittedHandlers(app);
  }

  const initialApp = buildApp(initialDb, activeAppOpts);
  let applicationLogRepository = initialApp.locals?.applicationLogRepository
    || applicationLogger.getRepository?.()
    || null;
  current = { db: initialDb, app: initialApp };
  // Establish current destination identities before any delivery can begin.
  releaseNotificationRuntime.reconcile();
  // PM-1C1: project ownership adoption is prepared first (lifecycle record)
  // and its background pass signalled before any other background work, so
  // existing unbound projects start binding right after migrations. The
  // automatic scan scheduler waits for the one-time pass (see
  // automatic-project-scan-scheduler.js); unresolved projects never block it.
  initialApp.locals?.projectOwnershipAdoption?.prepare();
  initialApp.locals?.projectOwnershipAdoption?.signal();
  // PM-2: legacy project.json cleanup waits for the adoption pass itself and
  // only ever touches bound projects; nothing else waits for it.
  initialApp.locals?.legacyManifestCleanup?.prepare();
  initialApp.locals?.legacyManifestCleanup?.signal();
  // Startup order after migrations: rebuild-record recovery, then the
  // publication lifecycle's synchronous readiness step (lifecycle record,
  // unresolved-intent recovery set, durable repair admission), and only then
  // the background runners. Readers resolve the committed SQLite publication.
  initialApp.locals?.generatedImageRebuildService?.recover();
  initialApp.locals?.generatedImagePublicationLifecycle?.prepare();
  initialApp.locals?.generatedImageRebuildService?.signal();
  initialApp.locals?.generatedImagePublicationLifecycle?.signal();

  // Background generated-image work (rebuild runner and publication
  // lifecycle runner), project ownership adoption of one graph, and release
  // notification admission (scheduled cycles, Send Test, lane work), paused
  // together for replacement. Releasing the notification pause reconciles
  // destinations against whichever graph is then current.
  // F2: the graph's comic media service joins the same pause. It refuses new
  // comic reads and preparations of that graph and cancels its queued and
  // running ones; waitForIdle() settles only when their admission slots,
  // descriptors, decoder workers and rendition children are released, so the
  // shared comic runtime never holds work that could reach a retired database.
  function pauseGeneratedImageWork(app) {
    const pauses = [
      app.locals?.generatedImageRebuildService?.pauseForMaintenance(),
      app.locals?.generatedImagePublicationLifecycle?.pauseForMaintenance(),
      app.locals?.projectOwnershipAdoption?.pauseForMaintenance(),
      app.locals?.legacyManifestCleanup?.pauseForMaintenance(),
      app.locals?.comicMediaService?.pauseForMaintenance?.(),
      releaseNotificationRuntime.pauseForMaintenance(),
    ].filter(Boolean);
    return {
      waitForIdle: () => Promise.all(pauses.map((pause) => pause.waitForIdle())),
      release: () => { for (const pause of pauses) pause.release(); },
    };
  }

  function resumeGeneratedImageWork() {
    current.app.locals?.projectOwnershipAdoption?.signal();
    current.app.locals?.legacyManifestCleanup?.signal();
    current.app.locals?.generatedImageRebuildService?.signal(true);
    current.app.locals?.generatedImagePublicationLifecycle?.signal();
  }

  // F2 (synchronous path): beginReplacement cannot await the comic pause's cleanup (cancellation
  // requested is not cleanup done: slots, descriptors, decoder workers and rendition children
  // settle asynchronously). It therefore grants ownership only when this graph's comic work is
  // already idle — queued, admitted and settling operations all count — and otherwise refuses
  // like the upload and processing guards, before pausing anything, so a refusal neither cancels
  // the graph's work nor touches another owner's pause. The check, the pause (which refuses new
  // comic work) and the acquisition run in one synchronous step: nothing can start in between.
  // beginReplacementAfterRebuild is the path that cancels and awaits that work instead.
  function assertNoActiveComicOperations(app) {
    const comics = app.locals?.comicMediaService;
    if (comics?.isIdle && !comics.isIdle()) {
      throw new Error('Cannot replace the application context while comic operations are active.');
    }
  }

  function beginReplacement(db = current.db, app = current.app) {
    const graph = current;
    assertNoActiveComicOperations(app);
    const pause = pauseGeneratedImageWork(app);
    try {
      return beginReplacementMaintenance(
        db, () => current === graph && current.db === db && current.app === app,
        assertNoActiveProcessingJobs, graph,
        () => { pause.release(); resumeGeneratedImageWork(); },
      );
    } catch (error) {
      pause.release();
      throw error;
    }
  }

  async function beginReplacementAfterRebuild(db = current.db, app = current.app) {
    const graph = current;
    const pause = pauseGeneratedImageWork(app);
    try {
      await pause.waitForIdle();
      return beginReplacementMaintenance(
        db, () => current === graph && current.db === db && current.app === app,
        assertNoActiveProcessingJobs, graph,
        () => { pause.release(); resumeGeneratedImageWork(); },
      );
    } catch (error) {
      pause.release();
      throw error;
    }
  }

  /**
   * Reconstruct every db-bound repository/service/route against `newDb` and
   * atomically swap the active context to it.
   *
   * On success: the new app becomes active in a single reference
   * assignment, so any request already resolving `current` before the swap
   * completes finishes against whichever context it read — there is no
   * window where a request sees a half-swapped context.
   *
   * On failure: `current` is left untouched (the previous context, if its
   * connection is still open, remains fully usable) and `newDb` is closed
   * here so it is never leaked.
   */
  function replaceDatabase(newDb, maintenanceOwner) {
    let owner = maintenanceOwner;
    const previousLoggerRepository = applicationLogRepository || applicationLogger.getRepository?.();
    const { applicationLogRepository: _previousApplicationLogRepository, ...replacementAppOpts } = activeAppOpts;
    let newApp;
    let replacementApplicationLogRepository;
    try {
      owner ??= beginReplacement();
      managedUploadTracker.assertMaintenanceOwner(owner, current.db, current);
      assertNoActiveProcessingJobs();
      newApp = buildApp(newDb, replacementAppOpts);
      // A restored database carries its own ownership rows and adoption
      // record; one that predates PM-1C1 starts the one-time pass, which
      // adopts (never replaces) markers already on disk.
      newApp.locals?.projectOwnershipAdoption?.prepare();
      newApp.locals?.legacyManifestCleanup?.prepare();
      newApp.locals?.generatedImageRebuildService?.recover();
      // A restored database arrives with its publication index already reset
      // and marked for regeneration (see backup-service), never for import.
      newApp.locals?.generatedImagePublicationLifecycle?.prepare();
      replacementApplicationLogRepository = newApp.locals?.applicationLogRepository
        || applicationLogger.getRepository?.()
        || null;
    } catch (err) {
      if (previousLoggerRepository) {
        applicationLogger.rebindRepository(previousLoggerRepository);
      }
      if (newDb !== current.db) {
        try { closeDatabase(newDb); } catch { /* best-effort */ }
      }
      if (!maintenanceOwner && current.db.open) owner?.release();
      throw err;
    }
    applicationLogRepository = replacementApplicationLogRepository;
    current.app.locals?.projectOwnershipAdoption?.stop();
    current.app.locals?.legacyManifestCleanup?.stop();
    current.app.locals?.generatedImageRebuildService?.stop();
    current.app.locals?.generatedImagePublicationLifecycle?.stop();
    // F2: the replaced graph never serves or prepares comics again.
    current.app.locals?.comicMediaService?.stop?.();
    current = { db: newDb, app: newApp };
    if (!maintenanceOwner) owner.release();
  }

  /**
   * Phase 13 — swap just the auth configuration (enable/disable/rebuild
   * auth) against the *current* database, with no restart. Builds against a
   * candidate options object first; `activeAppOpts` and `current` are only
   * committed after `buildApp` returns successfully, so a failed rebuild
   * (e.g. a malformed authConfig) never leaves the live context out of sync
   * with what it's supposed to be running — the caller (auth-transition-
   * service.js) sees the thrown error and is responsible for rolling back
   * whatever managed-state files it had already written.
   */
  function replaceAuthConfig(newAuthConfig, maintenanceOwner) {
    return replaceAuthentication({ authConfig: newAuthConfig }, maintenanceOwner);
  }

  /**
   * Adopt the native owner's committed standing: the graph of
   * `enabled`'s mode, with that mode's browser settings and nothing else of
   * authentication, under the maintenance the transition already holds.
   */
  function adoptNativeStanding(enabled, maintenanceOwner) {
    replaceAuthentication({
      nativeAuthEnabled: enabled,
      authConfig: enabled ? activeAppOpts.authSettings : null,
    }, maintenanceOwner);
  }

  function replaceAuthentication(changes, maintenanceOwner) {
    const owner = maintenanceOwner ?? beginReplacement();
    try {
      managedUploadTracker.assertMaintenanceOwner(owner, current.db, current);
      assertNoActiveProcessingJobs();
      const previousLoggerRepository = applicationLogger.getRepository?.();
      const candidateOpts = { ...activeAppOpts, ...changes };
      let newApp;
      try {
        newApp = buildApp(current.db, candidateOpts, applicationLogRepository);
        newApp.locals?.projectOwnershipAdoption?.prepare();
        newApp.locals?.legacyManifestCleanup?.prepare();
        newApp.locals?.generatedImageRebuildService?.recover({ restartAutomatic: false });
        newApp.locals?.generatedImagePublicationLifecycle?.prepare();
      } catch (err) {
        if (previousLoggerRepository) {
          applicationLogger.rebindRepository(previousLoggerRepository);
        }
        throw err;
      }
      activeAppOpts = candidateOpts;
      current.app.locals?.projectOwnershipAdoption?.stop();
      current.app.locals?.legacyManifestCleanup?.stop();
      current.app.locals?.generatedImageRebuildService?.stop();
      current.app.locals?.generatedImagePublicationLifecycle?.stop();
      // F2: requests authorized under the replaced auth configuration end with it.
      current.app.locals?.comicMediaService?.stop?.();
      current = { db: current.db, app: newApp };
    } finally {
      if (!maintenanceOwner) owner.release();
    }
  }

  return {
    get db() {
      return current.db;
    },
    get app() {
      return current.app;
    },
    get processingJobService() {
      return processingJobService;
    },
    get processingConcurrencyService() {
      return processingConcurrencyService;
    },
    get generatedImageRebuildService() {
      return current.app.locals?.generatedImageRebuildService;
    },
    get generatedImagePublicationLifecycle() {
      return current.app.locals?.generatedImagePublicationLifecycle;
    },
    get projectOwnershipAdoption() {
      return current.app.locals?.projectOwnershipAdoption;
    },
    get legacyManifestCleanup() {
      return current.app.locals?.legacyManifestCleanup;
    },
    get releaseNotificationRuntime() {
      return releaseNotificationRuntime;
    },
    get comicRuntime() {
      return comicRuntime;
    },
    get comicMediaService() {
      return current.app.locals?.comicMediaService;
    },
    replaceDatabase,
    beginReplacement,
    beginReplacementAfterRebuild,
    replaceAuthConfig,
    /** Why new requests are refused until restart, or null. */
    get blocked() {
      return blocked;
    },
    /**
     * The retirement fence: every later request is refused, while work
     * admitted before it continues and is awaited by waitForAdmittedWork().
     */
    closeAdmission() {
      admittedWork.close();
    },
    /** Resolves once every admitted request's work has settled. */
    waitForAdmittedWork() {
      return admittedWork.waitForIdle();
    },
    /** Admitted requests and handler promises not yet settled. */
    get admittedWorkOutstanding() {
      return admittedWork.outstanding;
    },
    handleRequest(req, res) {
      if (!admittedWork.admit(req, res)) {
        res.writeHead(503, {
          'Content-Type': 'text/plain; charset=utf-8', 'Cache-Control': 'no-store', Connection: 'close',
        });
        res.end('CreatorCrate is stopping.\n');
        return;
      }
      if (blocked !== null && !/^\/health(?:[/?]|$)/.test(req.url ?? '')) {
        res.writeHead(503, { 'Content-Type': 'text/plain; charset=utf-8', 'Cache-Control': 'no-store' });
        res.end(blocked.startsWith(RESTORE_BLOCK)
          ? 'CreatorCrate could not confirm the application database after a Restore. '
            + 'Restart CreatorCrate; if it refuses to start, follow the deployment guide for an unsettled Restore.\n'
          : 'CreatorCrate saved an authentication change it could not apply while running. '
            + 'Restart CreatorCrate to continue. Work already in progress continues.\n');
        return;
      }
      current.app(req, res);
    },
  };
}
