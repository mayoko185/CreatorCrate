import crypto from 'node:crypto';
import { managedUploadTracker, beginReplacementMaintenance } from './services/managed-upload-tracker.js';
import { createApp } from './app.js';
import { closeDatabase, databaseGeneration } from './db.js';
import { createProjectOperationCoordinator } from './services/project-operation-coordinator.js';
import { createProcessingJobService } from './services/processing-job-service.js';
import { createProcessingConcurrencyService } from './services/processing-concurrency-service.js';
import { createApplicationLogger } from './services/application-logger.js';
import { createLoggingClient } from './native/logging-client.js';
import { createNotificationClient } from './native/notification-client.js';
import { createReleaseNotificationRuntime } from './services/release-notification-runtime.js';
import { createComicRuntime } from './services/comic-runtime.js';
import { requireCoreAuthentication } from './auth/native-authority.js';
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
 * caller has not already finished with. The Settings Restore closes the
 * previous live connection, and opens and verifies the database the native
 * worker then serves; this module only ever closes a *new* connection it was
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
 *   maintenanceState, etc). `nativeAuthority`, `nativeConnection` and
 *   `nativeAuthEnabled` are required. `onDatabaseReplaced` is always overridden with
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
  const { nativeAuthority } = requireCoreAuthentication(appOpts, 'createApplicationContext');

  // Mutable so a committed authentication transition (replaceAuthentication)
  // can update just its standing and browser settings without losing whatever
  // else a prior rebuild (e.g. a live restore) already carried forward. Never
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
  // replaceDatabase and replaceAuthentication rebuilds. This is what makes
  // processing and the asset action service share one lock across a live
  // database restore: buildApp always places it after `...opts`, so even a
  // stray same-named key in `opts` can never shadow the shared instance
  // with an independent one — exactly like onDatabaseReplaced below.
  const projectOperationCoordinator = createProjectOperationCoordinator();
  // This logger deliberately outlives an individual app graph. It serves one
  // database at a time, which this context alone names (`bind`): the initial
  // one here, a replacement as its graph is built, and the previous one again
  // if that fails. A graph rebuilt over the same database keeps the binding,
  // and with it the day its retention was last attempted. What it asks of
  // CreatorCrate Core goes through a client of its own, given to nothing else.
  const applicationLogger = activeAppOpts.applicationLogger || createApplicationLogger({
    client: createLoggingClient({ connection: activeAppOpts.nativeConnection }),
    persistDebug: activeAppOpts.persistDebugLogs,
    console: activeAppOpts.applicationLogConsole,
  });
  applicationLogger.bind?.(databaseGeneration(initialDb));
  applicationLogger.prune?.();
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
  // lanes, Send Test, and scheduled cycles live for the whole process. What it
  // asks of CreatorCrate Core goes through a client of its own over the
  // process's connection, which is given to nothing else: a graph gets only the
  // channels' status and their tests (`settings`).
  let current = null;
  const releaseNotificationRuntime = activeAppOpts.releaseNotificationRuntime
    || createReleaseNotificationRuntime({
      transportConfig: activeAppOpts.releaseNotifications,
      client: createNotificationClient({ connection: activeAppOpts.nativeConnection }),
      applicationLogger,
    });

  // The process's scheduler of the application's own project scans, once it
  // is made (server.js). It belongs to no graph: each of its cycles keeps to
  // the graph it began in, and a maintenance ends the cycle.
  let automaticProjectScans = null;

  function assertNoActiveProcessingJobs() {
    if (processingJobService.hasActiveJobs()) {
      throw new Error('Cannot replace the application context while processing jobs are active.');
    }
  }

  // Live security transitions (auth/native-security-transitions.js). A
  // committed transition the graph could not adopt blocks every new request
  // until an explicit restart.
  let blocked = null;
  const nativeSecurityTransitions = createNativeSecurityTransitions({
    authority: nativeAuthority,
    currentMode: () => activeAppOpts.nativeAuthEnabled,
    beginReplacement: () => beginReplacementAfterRebuild(),
    adopt: (enabled, owner) => adoptNativeStanding(enabled, owner),
    block: (reason) => { blocked ??= reason; },
    applicationLogger,
  });

  // Every request of every graph this context publishes is admitted here, so
  // retirement can close admission once and await the work already admitted,
  // whichever graph serves it.
  const admittedWork = createAdmittedRequestWork();

  // Of each maintenance that replaces the database, how its owner alone
  // records an event while it lasts.
  const maintenanceRecorders = new WeakMap();

  function buildApp(db, opts) {
    const app = appFactory(
      { appName, db, projectsRoot, previewRoot },
      {
        ...opts,
        nativeSecurityTransitions,
        applicationUnavailable: () => blocked,
        blockApplication: (reason) => { blocked ??= reason; },
        autoRenameSigningKey,
        projectOperationCoordinator,
        processingJobService,
        processingConcurrencyService,
        releaseNotificationChannels: releaseNotificationRuntime.settings,
        comicRuntime,
        startGeneratedImageRebuild: false,
        applicationLogger,
        assertNoActiveProcessingJobs,
        superseded: () => current !== null && current.app !== published,
        beginReplacement: () => beginReplacement(db, app),
        beginReplacementAfterRebuild: () => beginReplacementAfterRebuild(db, app, { replacesDatabase: true }),
        onDatabaseReplaced: replaceDatabase,
        /**
         * Appends one event to the log of the database then served, for the
         * `owner` of the maintenance that replaced it, while it holds it.
         * Resolves with whether the event was committed.
         */
        recordUnderMaintenance: async (owner, event) => (await maintenanceRecorders.get(owner)?.(event)) ?? false,
      }
    );
    const published = trackAdmittedHandlers(app);
    return published;
  }

  const initialApp = buildApp(initialDb, activeAppOpts);
  current = { db: initialDb, app: initialApp };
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
  // together for replacement. The first notification cycle after its pause
  // settles changed destinations in the database then served.
  // F2: the graph's comic media service joins the same pause. It refuses new
  // comic reads and preparations of that graph and cancels its queued and
  // running ones; waitForIdle() settles only when their admission slots,
  // descriptors, decoder workers and rendition children are released, so the
  // shared comic runtime never holds work that could reach a retired database.
  // A pause for another database joins the application's log: its events are
  // dropped, never told to the next database, but for what the maintenance's
  // owner itself records.
  function pauseGeneratedImageWork(app, { replacesDatabase }) {
    const logging = replacesDatabase ? applicationLogger.pauseForMaintenance?.() : null;
    const pauses = [
      logging,
      app.locals?.generatedImageRebuildService?.pauseForMaintenance(),
      app.locals?.generatedImagePublicationLifecycle?.pauseForMaintenance(),
      app.locals?.projectOwnershipAdoption?.pauseForMaintenance(),
      app.locals?.legacyManifestCleanup?.pauseForMaintenance(),
      app.locals?.comicMediaService?.pauseForMaintenance?.(),
      // A project scan still waiting to be asked for ends at once.
      app.locals?.stage4ScanFence?.pauseForMaintenance(),
      // The application's own cycle of scans ends with the scan Core carries
      // out for it, and none begins, nor records a time, until the release:
      // by then the graph that serves is the replacement, or this one again.
      // Released after the fence, which what it then records needs open.
      automaticProjectScans?.pauseForMaintenance(),
      releaseNotificationRuntime.pauseForMaintenance(),
    ].filter(Boolean);
    return {
      record: logging?.record,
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

  // Likewise for notifications: a claim, a send or its settlement under way
  // belongs to the database as it is, and only the path that waits may replace
  // it.
  function assertNoActiveNotificationWork() {
    if (!releaseNotificationRuntime.isIdle()) {
      throw new Error('Cannot replace the application context while release notification work is active.');
    }
  }

  // And for the application's own project scans, which only a wait can end.
  function assertNoActiveAutomaticScans() {
    if (automaticProjectScans && !automaticProjectScans.isIdle()) {
      throw new Error('Cannot replace the application context while an automatic project scan is active.');
    }
  }

  function beginReplacement(db = current.db, app = current.app) {
    const graph = current;
    assertNoActiveComicOperations(app);
    assertNoActiveNotificationWork();
    assertNoActiveAutomaticScans();
    const pause = pauseGeneratedImageWork(app, { replacesDatabase: true });
    try {
      return maintenanceOver(graph, db, app, pause);
    } catch (error) {
      pause.release();
      throw error;
    }
  }

  function maintenanceOver(graph, db, app, pause) {
    const owner = beginReplacementMaintenance(
      db, () => current === graph && current.db === db && current.app === app,
      assertNoActiveProcessingJobs, graph,
      () => { pause.release(); resumeGeneratedImageWork(); },
    );
    if (pause.record) maintenanceRecorders.set(owner, pause.record);
    return owner;
  }

  async function beginReplacementAfterRebuild(db = current.db, app = current.app, { replacesDatabase = false } = {}) {
    const graph = current;
    const pause = pauseGeneratedImageWork(app, { replacesDatabase });
    try {
      await pause.waitForIdle();
      return maintenanceOver(graph, db, app, pause);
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
    let unbind;
    let newApp;
    try {
      owner ??= beginReplacement();
      managedUploadTracker.assertMaintenanceOwner(owner, current.db, current);
      assertNoActiveProcessingJobs();
      unbind = applicationLogger.bind?.(databaseGeneration(newDb));
      newApp = buildApp(newDb, activeAppOpts);
      // A restored database carries its own ownership rows and adoption
      // record; one that predates PM-1C1 starts the one-time pass, which
      // adopts (never replaces) markers already on disk.
      newApp.locals?.projectOwnershipAdoption?.prepare();
      newApp.locals?.legacyManifestCleanup?.prepare();
      newApp.locals?.generatedImageRebuildService?.recover();
      // A restored database arrives with its publication index already reset
      // and marked for regeneration by the native worker, never for import.
      newApp.locals?.generatedImagePublicationLifecycle?.prepare();
    } catch (err) {
      unbind?.();
      if (newDb !== current.db) {
        try { closeDatabase(newDb); } catch { /* best-effort */ }
      }
      if (!maintenanceOwner && current.db.open) owner?.release();
      throw err;
    }
    current.app.locals?.projectOwnershipAdoption?.stop();
    current.app.locals?.legacyManifestCleanup?.stop();
    current.app.locals?.generatedImageRebuildService?.stop();
    current.app.locals?.generatedImagePublicationLifecycle?.stop();
    // F2: the replaced graph never serves or prepares comics again.
    current.app.locals?.comicMediaService?.stop?.();
    current.app.locals?.stage4ScanFence?.supersede();
    current = { db: newDb, app: newApp };
    if (!maintenanceOwner) owner.release();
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

  /**
   * Swap just the authentication standing against the *current* database,
   * with no restart. Builds against a candidate options object first;
   * `activeAppOpts` and `current` are only committed after `buildApp` returns
   * successfully, so a failed rebuild leaves the previous graph published and
   * its caller decides what the committed native standing then requires.
   */
  function replaceAuthentication(changes, maintenanceOwner) {
    managedUploadTracker.assertMaintenanceOwner(maintenanceOwner, current.db, current);
    assertNoActiveProcessingJobs();
    const candidateOpts = { ...activeAppOpts, ...changes };
    const newApp = buildApp(current.db, candidateOpts);
    newApp.locals?.projectOwnershipAdoption?.prepare();
    newApp.locals?.legacyManifestCleanup?.prepare();
    newApp.locals?.generatedImageRebuildService?.recover({ restartAutomatic: false });
    newApp.locals?.generatedImagePublicationLifecycle?.prepare();
    activeAppOpts = candidateOpts;
    current.app.locals?.projectOwnershipAdoption?.stop();
    current.app.locals?.legacyManifestCleanup?.stop();
    current.app.locals?.generatedImageRebuildService?.stop();
    current.app.locals?.generatedImagePublicationLifecycle?.stop();
    // Requests authorized under the replaced authentication standing end with it.
    current.app.locals?.comicMediaService?.stop?.();
    current.app.locals?.stage4ScanFence?.supersede();
    current = { db: current.db, app: newApp };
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
    get stage4ScanFence() {
      return current.app.locals?.stage4ScanFence;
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
    /** Has every maintenance pause `scheduler`, cancel its cycle and await its end. */
    attachAutomaticProjectScans(scheduler) {
      automaticProjectScans = scheduler;
    },
    replaceDatabase,
    beginReplacement,
    beginReplacementAfterRebuild,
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
