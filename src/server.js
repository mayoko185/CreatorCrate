import 'dotenv/config';
import { managedUploadTracker } from './services/managed-upload-tracker.js';

import http from 'node:http';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { createConfig, ConfigError } from './config.js';
import { validateMounts, FilesystemError } from './filesystem.js';
import { ensurePreviewRoot, StorageError } from './storage/path-manager.js';
import {
  openDatabase, runMigrations, assertMigrationsApplied, closeDatabase, DatabaseError,
} from './db.js';
import { createBackupService } from './services/backup-service.js';
import { createAutomaticProjectScanScheduler } from './services/automatic-project-scan-scheduler.js';
import { createReleaseNotificationScheduler } from './services/release-notification-scheduler.js';
import { createApplicationContext } from './app-context.js';
import { createComicRuntime, reportComicRuntimeClose, reportComicRuntimeStart } from './services/comic-runtime.js';
import { ASSET_MODES, resolveAssetMode } from './app.js';
import { createManagedCredentialProvider, CredentialError } from './auth/credential-provider.js';
import { ensureAuthEnablement, AuthStateError } from './auth/auth-state.js';
import { createNativeAuthority } from './auth/native-authority.js';
import { assertNoNativeAuthority, NativeInstallationError } from './auth/native-installation-guard.js';
import { NATIVE_CHANNEL_VARIABLE, connectNativeHost } from './native/worker-supervisor.js';
import {
  AssetManifestError,
  createAssetManifest,
  VITE_ENTRY_KEY,
} from './asset-manifest.js';

export function loadProductionAssetManifest(options = {}) {
  return createAssetManifest({
    ...options,
    requiredEntries: [VITE_ENTRY_KEY],
  });
}

export async function createDevelopmentViteServer({
  nodeEnv,
  parentServer,
  loadVite = () => import('vite'),
} = {}) {
  if (resolveAssetMode(nodeEnv) !== ASSET_MODES.DEVELOPMENT) return null;
  if (!parentServer) {
    throw new TypeError('createDevelopmentViteServer requires a parent HTTP server.');
  }
  if (typeof loadVite !== 'function') {
    throw new TypeError('createDevelopmentViteServer requires a Vite module loader.');
  }

  const vite = await loadVite();
  if (!vite || typeof vite.createServer !== 'function') {
    throw new TypeError('The Vite module must expose createServer().');
  }

  return vite.createServer({
    configFile: false,
    server: {
      hmr: { server: parentServer },
      middlewareMode: { server: parentServer },
    },
    appType: 'custom',
  });
}

export function createApplicationRequestHandler(appContext, viteServer = null) {
  if (!appContext || typeof appContext.handleRequest !== 'function') {
    throw new TypeError('createApplicationRequestHandler requires an application context.');
  }
  if (viteServer && typeof viteServer.middlewares !== 'function') {
    throw new TypeError('createApplicationRequestHandler requires Vite middlewares().');
  }

  if (!viteServer) {
    return (req, res) => appContext.handleRequest(req, res);
  }

  return (req, res) => viteServer.middlewares(req, res, () => appContext.handleRequest(req, res));
}

export async function runInitialWatermarkScan(appContext, logger = console, applicationLogger = null) {
  const watermarkService = appContext?.app?.locals?.watermarkService;
  if (!watermarkService || typeof watermarkService.scanWatermarks !== 'function') {
    throw new TypeError('Initial startup scan requires a global Watermark service.');
  }

  try {
    const scan = await watermarkService.scanWatermarks();
    logger.log(
      `[CreatorCrate] Initial global Watermark scan completed: ` +
      `${scan.total} present, ${scan.added} added, ${scan.updated} updated, ` +
      `${scan.restored} restored, ${scan.removed} removed, ${scan.failed || 0} failed.`
    );
    try {
      applicationLogger?.[scan.failed > 0 ? 'warn' : 'info']?.({
        kind: 'diagnostic',
        subsystem: 'runtime',
        event: 'runtime.watermark.initial_scan.completed',
        message: 'Initial global Watermark scan completed.',
        context: {
          total: scan.total,
          added: scan.added,
          updated: scan.updated,
          restored: scan.restored,
          removed: scan.removed,
          failed: scan.failed || 0,
        },
      });
    } catch {
      // Runtime diagnostics must not change startup behavior.
    }
    return scan;
  } catch (err) {
    logger.error(`[CreatorCrate] Initial global Watermark scan failed: ${err instanceof Error ? err.message : String(err)}`);
    try {
      applicationLogger?.error?.({
        kind: 'diagnostic',
        subsystem: 'runtime',
        event: 'runtime.watermark.initial_scan.failed',
        message: 'Initial global Watermark scan failed.',
        error: err,
      });
    } catch {
      // Runtime diagnostics must not change startup behavior.
    }
    return null;
  }
}

// The process tracker, not HTTP connection lifetime, owns upload resource safety.
// Admission closes first; the database is retired only after the work admitted
// before then, which outlives HTTP delivery, and the scheduler's issued cycle
// have settled. Nothing here bounds those waits: under the native host the
// enclosing retirement deadline (RET-01) does, and a frontend still waiting at
// its drain is killed, never reported as settled.
export function createShutdownHandler({
  appContext, server, viteServer, automaticProjectScanScheduler, releaseNotificationScheduler = null,
  applicationLogger, retireDatabase = closeDatabase, exit = (code) => process.exit(code),
}) {
  let shuttingDown = false;
  return async function shutdown() {
    if (shuttingDown) return;
    shuttingDown = true;
    appContext.closeAdmission?.();
    managedUploadTracker.beginShutdown();
    // Comic preparation stops accepting work now; queued and running preparations are
    // cancelled. Awaited below, after HTTP has drained (in-flight reads hold cache leases).
    const comicClosing = startComicClose(appContext);
    appContext.generatedImageRebuildService?.stop();
    appContext.generatedImagePublicationLifecycle?.stop();
    appContext.projectOwnershipAdoption?.stop();
    appContext.legacyManifestCleanup?.stop();
    applicationLogger.info({
      kind: 'diagnostic',
      subsystem: 'runtime',
      event: 'runtime.shutdown.requested',
      message: 'CreatorCrate shutdown requested.',
    });
    automaticProjectScanScheduler.stop();
    // Release notifications: no new cycles, test sends, or lane work; sends
    // already in flight drain below (bounded by the transports' timeouts).
    releaseNotificationScheduler?.stop();
    appContext.releaseNotificationRuntime?.stop();
    try {
      await viteServer?.close();
    } finally {
      await new Promise((resolve) => server.close(resolve));
      await appContext.waitForAdmittedWork?.();
      await automaticProjectScanScheduler.waitForIdle?.();
      await managedUploadTracker.waitForIdle();
      await appContext.processingJobService.waitForIdle();
      await appContext.generatedImageRebuildService?.waitForIdle();
      await appContext.generatedImagePublicationLifecycle?.waitForIdle();
      await appContext.projectOwnershipAdoption?.waitForIdle();
      await appContext.legacyManifestCleanup?.waitForIdle();
      await releaseNotificationScheduler?.waitForIdle();
      await appContext.releaseNotificationRuntime?.waitForIdle();
      await finishComicClose(comicClosing, applicationLogger);
      applicationLogger.info({
        kind: 'diagnostic',
        subsystem: 'runtime',
        event: 'runtime.shutdown.completed',
        message: 'CreatorCrate shutdown completed.',
      });
      // Close whichever connection is currently active — a live restore may
      // have replaced the startup handle with a new one by now.
      retireDatabase(appContext.db);
      exit(0);
    }
  };
}

function startComicClose(appContext) {
  try {
    return Promise.resolve(appContext.comicRuntime?.close());
  } catch (err) {
    return Promise.reject(err);
  }
}

// Comic preparation workers and staging are settled before the database is retired; retained
// temporary storage is reported, never dropped. A failure here does not stop shutdown.
async function finishComicClose(comicClosing, applicationLogger) {
  try {
    reportComicRuntimeClose(await comicClosing, applicationLogger);
  } catch (err) {
    try {
      applicationLogger.error?.({
        kind: 'diagnostic',
        subsystem: 'comics',
        event: 'comics.runtime.close_failed',
        message: 'Comic resources could not be closed cleanly.',
        error: err,
      });
    } catch {
      // Diagnostics must not change shutdown behavior.
    }
  }
}

// How long a frontend launched by the native host waits for the host's
// authentication owner to become ready (the host launches it before its
// owner's opening completes; RET-01 governs the host, not this wait).
const HOST_AUTHENTICATION_READY_MS = 60_000;

// Set by the native host at launch (`connected::GENERATION_VARIABLE`): the
// creation generation of the database its initializer established and its
// own store verified.
const NATIVE_GENERATION_VARIABLE = 'CREATORCRATE_NATIVE_GENERATION';

/**
 * Connects this frontend to its native host and reads the native
 * authentication owner's standing once it is ready. It runs before the
 * application database is opened or migrated, so nothing of the installation
 * is touched until the channel, its handshake, its capabilities and the
 * owner's readiness are established. Any failure stops startup (status 1,
 * which the host treats as its frontend's failure); no other authority is
 * ever composed.
 */
async function connectHostAuthority(channelValue) {
  const fail = async (message, connection = null) => {
    console.error(`Native host error: ${message}`);
    await connection?.close().catch(() => {});
    process.exit(1);
  };
  // Only a plain descriptor number names the channel; anything else present
  // in the variable is an unusable channel, never a reason to start without
  // the host.
  if (!/^[0-9]+$/.test(channelValue)) {
    return fail(`${NATIVE_CHANNEL_VARIABLE} does not name a channel descriptor`);
  }
  let connection;
  try {
    connection = await connectNativeHost();
  } catch (err) {
    return fail(err.message);
  }
  const authority = createNativeAuthority({
    connection,
    onSessionUnusable: (reason) => {
      // Ending the session begins the host's governed retirement.
      console.error(`Native authentication session unusable (${reason}); ending the native session.`);
      connection.close().catch(() => {});
    },
  });
  const deadline = Date.now() + HOST_AUTHENTICATION_READY_MS;
  for (;;) {
    try {
      // eslint-disable-next-line no-await-in-loop
      const standing = await authority.standing();
      return { connection, authority, standing };
    } catch (err) {
      if (err?.code !== 'authentication_unavailable' || Date.now() >= deadline) {
        return fail(`native authentication is not available: ${err.message}`, connection);
      }
    }
    // eslint-disable-next-line no-await-in-loop
    await new Promise((resolve) => { setTimeout(resolve, 200); });
  }
}

/**
 * Starts the application. Ordinary startup (`node src/server.js`) passes no
 * options. `createNativeComposition({ db, connection })`, accepted only for a
 * start launched by the native host, supplies the isolated native processing
 * and recovery composition (`createApp`'s `nativeRecoveryComposition`) over
 * the host's own session; only qualification frontends pass it, and nothing
 * activates it in production.
 */
export async function main({ createNativeComposition = null } = {}) {
  // The variable's presence alone selects the hosted composition: an empty,
  // malformed or unusable value fails closed and never selects the outgoing
  // one.
  const channelValue = process.env[NATIVE_CHANNEL_VARIABLE];
  const connectedComposition = channelValue !== undefined;
  let config;
  try {
    config = createConfig();
  } catch (err) {
    if (err instanceof ConfigError) {
      console.error(`Configuration error: ${err.message}`);
      process.exit(1);
    }
    throw err;
  }

  try {
    validateMounts(config);
  } catch (err) {
    if (err instanceof FilesystemError) {
      console.error(`Filesystem error: ${err.message}`);
      process.exit(1);
    }
    throw err;
  }

  // Launched by the native host (the Rust-led deployment), the native
  // authentication owner is the only authority. No outgoing authentication
  // state, credential, pepper or session secret is read or written, and a
  // host that cannot serve authentication stops startup: there is no
  // fallback authority.
  //
  // Started directly, an installation the native owner has initialized or
  // converted is refused before the application database is opened or any
  // outgoing authentication is established: the outgoing composition would
  // otherwise create a competing (disabled) authority beside it.
  let hosted = null;
  if (connectedComposition) {
    hosted = await connectHostAuthority(channelValue);
  } else {
    if (createNativeComposition) {
      console.error('Configuration error: a native composition is supplied only under the native host.');
      process.exit(1);
    }
    try {
      assertNoNativeAuthority(config.appDataRoot);
    } catch (err) {
      if (err instanceof NativeInstallationError) {
        console.error(`Installation error: ${err.message}`);
        process.exit(1);
      }
      throw err;
    }
  }
  // Startup failures after the host connection end its session explicitly
  // (the host treats the frontend's exit as its failure either way).
  const endHostSession = async () => {
    await hosted?.connection.close().catch(() => {});
  };

  // Phase 10.1A: ensure the derived preview root exists before serving.
  try {
    ensurePreviewRoot(config.previewRoot);
  } catch (err) {
    if (err instanceof StorageError) {
      console.error(`Storage error: ${err.message}`);
      await endHostSession();
      process.exit(1);
    }
    await endHostSession();
    throw err;
  }

  let assetManifest;
  if (config.nodeEnv === 'production') {
    try {
      assetManifest = loadProductionAssetManifest();
    } catch (err) {
      if (err instanceof AssetManifestError) {
        console.error(`Asset manifest error: ${err.message}`);
        await endHostSession();
        process.exit(1);
      }
      await endHostSession();
      throw err;
    }
  }

  // Hosted, only the database the host initialized is attached: the generation
  // the host launched this frontend with is confirmed on the opened file.
  let db;
  try {
    db = openDatabase(
      config.databasePath,
      hosted ? { existing: true, generation: process.env[NATIVE_GENERATION_VARIABLE] ?? '' } : {},
    );
  } catch (err) {
    await endHostSession();
    if (hosted && err instanceof DatabaseError) {
      console.error(`Database error: ${err.message}${err.cause instanceof Error ? ` (${err.cause.message})` : ''}`);
      process.exit(1);
    }
    throw err;
  }

  try {
    const migrations = fileURLToPath(new URL('../migrations', import.meta.url));
    if (hosted) {
      // The host's native initializer is the only migration authority of the
      // hosted composition; it ran under installation ownership before this
      // frontend was launched, so this only confirms its result.
      assertMigrationsApplied(db, migrations);
    } else {
      runMigrations(db, migrations);
    }
  } catch (err) {
    closeDatabase(db);
    await endHostSession();
    if (err instanceof DatabaseError) {
      console.error(`Database error: ${err.message}`);
      process.exit(1);
    }
    throw err;
  }

  let nativeComposition = null;
  if (hosted && createNativeComposition) {
    try {
      nativeComposition = await createNativeComposition({ db, connection: hosted.connection });
    } catch (err) {
      closeDatabase(db);
      console.error(`Native composition error: ${err instanceof Error ? err.message : String(err)}`);
      await endHostSession();
      process.exit(1);
    }
  }

  // Phase 11.2: shared maintenance boundary so the 503 middleware, health
  // endpoint, and settings router all see the same flag.
  const maintenanceState = { active: false };

  const migrationsDir = fileURLToPath(new URL('../migrations', import.meta.url));

  // Built once and reused across every restore: backupService holds no
  // reference to a `db` connection (callers pass one to createBackup/
  // restoreBackup per call), so there is nothing to rebuild here. Under the
  // native host the worker owns the managed Backups (DBF-L4-WP3) and the
  // application builds its client of that owner; the outgoing service is
  // never constructed there, so nothing can fall back to it.
  const backupService = hosted ? null : createBackupService({
    appDataRoot: config.appDataRoot,
    databasePath: config.databasePath,
    migrationsDir,
    retentionCount: config.backupRetentionCount,
  });

  // Started directly (the outgoing deployment), authentication is optional
  // and browser-managed. The managed auth-enablement file is the sole
  // authority for whether login is required; an absent file means "never
  // enabled yet" and is lazily created as an explicit disabled state (with a
  // fresh CSRF pepper) rather than silently defaulting anything
  // auth-identity-related.
  let authState = null;
  if (!hosted) {
    try {
      authState = ensureAuthEnablement(config.appDataRoot);
    } catch (err) {
      if (err instanceof AuthStateError) {
        closeDatabase(db);
        console.error(`Auth-state error: ${err.message}`);
        process.exit(1);
      }
      throw err;
    }
  }

  let authConfig = hosted?.standing.enabled ? { ...config.auth } : null;
  if (authState?.enabled) {
    let credentialProvider;
    try {
      // No bootstrap: an enabled managed state without a credential file is
      // a malformed/incomplete configuration and must fail startup safely,
      // never silently create a default credential.
      credentialProvider = createManagedCredentialProvider({ appDataRoot: config.appDataRoot });
    } catch (err) {
      if (err instanceof CredentialError) {
        closeDatabase(db);
        console.error(`Credential error: ${err.message}`);
        process.exit(1);
      }
      throw err;
    }
    authConfig = { ...config.auth, sessionSecret: authState.sessionSecret, credentialProvider };
  }

  // A3.3c-1: the application's one comic admission and preparation cache. The cache lives in
  // the reviewed automatic private location derived from APP_DATA_ROOT (platform temporary
  // storage, not the app-data directory) and is recovered before any comic service can use it.
  // An unusable location degrades to on-demand comic reads; anything else fails startup.
  let comicRuntime;
  let comicStart;
  try {
    // F1b: the server's runtime is the one owner of the preloaded rendition spare.
    comicRuntime = createComicRuntime({
      appDataRoot: config.appDataRoot, projectsRoot: config.projectsRoot, renditionSpare: true,
    });
    comicStart = await comicRuntime.start();
  } catch (err) {
    closeDatabase(db);
    console.error(`Comic preparation cache error: ${err instanceof Error ? err.message : String(err)}`);
    await endHostSession();
    throw err;
  }

  // Phase 11.2 (fixed): the application context owns the currently active
  // `db` and the Express app built from it. A live restore rebuilds every
  // db-bound repository/service/route against the restored connection and
  // atomically swaps the active app in-process — no supervisor restart.
  // See app-context.js for the reconstruction/swap/ownership contract.
  const appContext = createApplicationContext({
    appName: config.appName,
    projectsRoot: config.projectsRoot,
    previewRoot: config.previewRoot,
    appOpts: {
      appDataRoot: config.appDataRoot,
      managedAssetRoot: config.managedAssetRoot,
      databasePath: config.databasePath,
      migrationsDir,
      backupService,
      backupRetentionCount: config.backupRetentionCount,
      autoScanIntervalMinutes: config.autoScanIntervalMinutes,
      persistDebugLogs: config.persistDebugLogs,
      releaseNotifications: config.releaseNotifications,
      maintenanceState,
      authConfig,
      authSettings: config.auth,
      ...(hosted
        ? {
          nativeAuthority: hosted.authority,
          nativeConnection: hosted.connection,
          nativeAuthEnabled: hosted.standing.enabled,
          ...(nativeComposition ? { nativeRecoveryComposition: nativeComposition } : {}),
        }
        : { authState: { csrfPepper: authState.csrfPepper } }),
      assetManifest,
      assetMode: resolveAssetMode(config.nodeEnv),
      comicRuntime,
    },
  }, db);
  const applicationLogger = appContext.app.locals.applicationLogger;
  applicationLogger.info({
    kind: 'diagnostic',
    subsystem: 'runtime',
    event: 'runtime.migrations.completed',
    message: 'Database migrations completed.',
  });
  reportComicRuntimeStart(comicStart, applicationLogger);

  if (config.releaseNotifications.baseUrlInvalid) {
    // The value itself is never logged; notifications are sent without links.
    applicationLogger.warn({
      kind: 'diagnostic',
      subsystem: 'release_notifications',
      event: 'release_notifications.base_url.invalid',
      message: 'RELEASE_NOTIFICATIONS_BASE_URL is not a valid http(s) URL; notification links are omitted.',
    });
  }

  await runInitialWatermarkScan(appContext, console, applicationLogger);

  const server = http.createServer();
  let viteServer;
  try {
    viteServer = await createDevelopmentViteServer({
      nodeEnv: config.nodeEnv,
      parentServer: server,
    });
  } catch (err) {
    closeDatabase(appContext.db);
    await endHostSession();
    throw err;
  }

  const automaticProjectScanScheduler = createAutomaticProjectScanScheduler({
    intervalMinutes: config.autoScanIntervalMinutes,
    applicationLogger: appContext.app.locals.applicationLogger,
    getScanDependencies: () => ({
      projectService: appContext.app.locals.projectService,
      assetScanner: appContext.app.locals.assetScanner,
      appMetaRepository: appContext.app.locals.appMetaRepository,
      watermarkService: appContext.app.locals.watermarkService,
      projectOwnershipAdoption: appContext.app.locals.projectOwnershipAdoption,
    }),
  });

  // Independent of project scanning: one timer for all release notifications,
  // always resolving the runtime (and through it the current graph) per cycle.
  const releaseNotificationScheduler = createReleaseNotificationScheduler({
    runCycle: (options) => appContext.releaseNotificationRuntime.runCycle(options),
    applicationLogger,
  });

  server.on('request', createApplicationRequestHandler(appContext, viteServer));
  server.listen(config.port, () => {
    console.log(`${config.appName} listening on port ${config.port} in ${config.nodeEnv} mode`);
    applicationLogger.info({
      kind: 'diagnostic',
      subsystem: 'runtime',
      event: 'runtime.server.ready',
      message: 'CreatorCrate is ready to serve requests.',
      context: { port: config.port },
    });
    automaticProjectScanScheduler.start();
    releaseNotificationScheduler.start();
  });

  const shutdown = createShutdownHandler({
    appContext, server, viteServer, automaticProjectScanScheduler, releaseNotificationScheduler, applicationLogger,
  });

  process.on('SIGTERM', shutdown);
  process.on('SIGINT', shutdown);
  // The host ended the session: nothing here can be served without it.
  hosted?.connection.exited.then(() => shutdown());
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
