import { managedUploadTracker } from './services/managed-upload-tracker.js';

import http from 'node:http';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { createConfig, ConfigError } from './config.js';
import { validateMounts, FilesystemError } from './filesystem.js';
import { ensurePreviewRoot, StorageError } from './storage/path-manager.js';
import {
  openDatabase, assertMigrationsApplied, closeDatabase, DatabaseError,
} from './db.js';
import { createAutomaticProjectScanScheduler } from './services/automatic-project-scan-scheduler.js';
import { createReleaseNotificationScheduler } from './services/release-notification-scheduler.js';
import { createApplicationContext } from './app-context.js';
import { createComicRuntime, reportComicRuntimeClose, reportComicRuntimeStart } from './services/comic-runtime.js';
import { ASSET_MODES, resolveAssetMode } from './app.js';
import { createNativeAuthority } from './auth/native-authority.js';
import { NATIVE_CHANNEL_VARIABLE, NATIVE_GENERATION_VARIABLE, connectNativeHost } from './native/worker-supervisor.js';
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
    // A project scan not yet asked of Core is not begun any more.
    appContext.stage4ScanFence?.stop();
    applicationLogger.info({
      kind: 'diagnostic',
      subsystem: 'runtime',
      event: 'runtime.shutdown.requested',
      message: 'CreatorCrate shutdown requested.',
    });
    // The cycle under way ends here too, with the scan Core carries out for
    // it; what is left of it is awaited below.
    automaticProjectScanScheduler.stop();
    // Release notifications: no new cycles, claims, test sends or lane work.
    // Sends already in flight, their settlement and the return of claims
    // nothing was sent for drain below, within the same retirement deadline as
    // everything else; a claim it cuts off is Core's to recover by its lease.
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
      // At most four records are under way, and nothing waits behind them.
      await applicationLogger.waitForIdle?.();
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
 * Starts the web application under CreatorCrate Core, its only supported
 * launcher (`creatorcrate-native-worker --serve`; `pnpm start` and `pnpm dev`
 * run it). The host's session is connected once, here, and outlives every
 * application graph; each graph composes its own native recovery over it
 * (src/native/connected-recovery.js).
 */
export async function main() {
  // Core is the only application authority. Without its channel nothing is
  // read, opened or created, so this process can never compete with, or stand
  // in for, the installation's owner.
  const channelValue = process.env[NATIVE_CHANNEL_VARIABLE];
  if (channelValue === undefined) {
    console.error(
      'CreatorCrate Core is required: this web process is launched only by creatorcrate-native-worker --serve. '
      + 'Start CreatorCrate with pnpm start, pnpm dev or Docker Compose.',
    );
    process.exit(1);
  }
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

  // The native authentication owner is the only authority. A host that cannot
  // serve authentication stops startup: there is no fallback authority.
  const hosted = await connectHostAuthority(channelValue);
  // Startup failures after the host connection end its session explicitly
  // (the host treats the frontend's exit as its failure either way).
  const endHostSession = async () => {
    await hosted.connection.close().catch(() => {});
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

  // Only the database the host initialized is attached: the generation the
  // host launched this frontend with is confirmed on the opened file.
  let db;
  try {
    db = openDatabase(config.databasePath, { generation: process.env[NATIVE_GENERATION_VARIABLE] ?? '' });
  } catch (err) {
    await endHostSession();
    if (err instanceof DatabaseError) {
      console.error(`Database error: ${err.message}${err.cause instanceof Error ? ` (${err.cause.message})` : ''}`);
      process.exit(1);
    }
    throw err;
  }

  const migrationsDir = fileURLToPath(new URL('../migrations', import.meta.url));
  try {
    // The host's native initializer is the only migration authority; it ran
    // under installation ownership before this frontend was launched, so this
    // only confirms its result.
    assertMigrationsApplied(db, migrationsDir);
  } catch (err) {
    closeDatabase(db);
    await endHostSession();
    if (err instanceof DatabaseError) {
      console.error(`Database error: ${err.message}`);
      process.exit(1);
    }
    throw err;
  }

  // Phase 11.2: shared maintenance boundary so the 503 middleware, health
  // endpoint, and settings router all see the same flag.
  const maintenanceState = { active: false };

  const authConfig = hosted.standing.enabled ? { ...config.auth } : null;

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
      backupRetentionCount: config.backupRetentionCount,
      autoScanIntervalMinutes: config.autoScanIntervalMinutes,
      persistDebugLogs: config.persistDebugLogs,
      releaseNotifications: config.releaseNotifications,
      maintenanceState,
      authConfig,
      authSettings: config.auth,
      nativeAuthority: hosted.authority,
      nativeConnection: hosted.connection,
      nativeAuthEnabled: hosted.standing.enabled,
      assetManifest,
      assetMode: resolveAssetMode(config.nodeEnv),
      comicRuntime,
    },
  }, db);
  const applicationLogger = appContext.app.locals.applicationLogger;
  // The logger drops what comes while its few operations are under way, and a
  // start says more in one go than that: each step waits for what was logged
  // before it, so that every start leaves its whole record.
  const settleLog = async () => { await applicationLogger.waitForIdle?.(); };
  await settleLog();
  applicationLogger.info({
    kind: 'diagnostic',
    subsystem: 'runtime',
    event: 'runtime.migrations.completed',
    message: 'Database migrations completed.',
  });
  reportComicRuntimeStart(comicStart, applicationLogger);
  await settleLog();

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
  await settleLog();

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
    // Of one graph: a cycle keeps what it is given here to its end.
    getScanDependencies: () => {
      const { scheduledScans, watermarkService, projectOwnershipAdoption } = appContext.app.locals;
      return { scheduledScans, watermarkService, projectOwnershipAdoption };
    },
  });
  appContext.attachAutomaticProjectScans(automaticProjectScanScheduler);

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
  hosted.connection.exited.then(() => shutdown());
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
