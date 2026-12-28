const MINUTE_IN_MILLISECONDS = 60 * 1000;
const MAX_NODE_TIMER_DELAY_MILLISECONDS = 2_147_483_647;

export const AUTO_SCAN_LAST_COMPLETED_AT_KEY = 'auto_scan.last_completed_at';
export const AUTO_SCAN_NEXT_SCHEDULED_AT_KEY = 'auto_scan.next_scheduled_at';

function formatError(error) {
  return error instanceof Error ? error.message : String(error);
}

function isPromiseLike(value) {
  return value !== null &&
    (typeof value === 'object' || typeof value === 'function') &&
    typeof value.then === 'function';
}

// The graph's own word that its work is over, not that it failed
// (ScanInterruptedError, src/native/stage4-scan-fence.js).
function isInterruption(error) {
  return error?.code === 'SCAN_INTERRUPTED';
}

/**
 * Create the process-local recurring project scan scheduler. CreatorCrate Core
 * decides which projects are scanned, scans them and keeps the timing shown in
 * Settings; only the timer and the order of a cycle are here.
 *
 * One cycle, one graph. `getScanDependencies` is asked once as a cycle begins
 * and everything the cycle does goes through what it answered, whose
 * `scheduledScans` are of one database generation. A cycle whose graph is
 * paused, replaced or closed ends where it is: it neither goes on in the next
 * graph nor records a time.
 *
 * Maintenance (`pauseForMaintenance`, app-context.js) and `stop` cancel the
 * cycle under way at once, the scan Core is carrying out for it included;
 * `waitForIdle` settles once nothing of it is left. While paused, the timer
 * goes on and its ticks do nothing. When the last pause ends, the next due time
 * is recorded in the database then served, which may be another.
 *
 * @param {object} deps
 * @param {number|null} deps.intervalMinutes - null disables scheduling
 * @param {() => {scheduledScans: object, watermarkService?: object, projectOwnershipAdoption?: object}} deps.getScanDependencies
 *   - of the graph serving now; `scheduledScans` as createScheduledScanClient
 *   (src/native/scan-client.js) makes them
 * @param {typeof setInterval} [deps.setIntervalFn]
 * @param {typeof clearInterval} [deps.clearIntervalFn]
 * @param {Console} [deps.logger]
 * @param {object|null} [deps.applicationLogger]
 * @param {() => Date|number|string} [deps.now]
 */
export function createAutomaticProjectScanScheduler({
  intervalMinutes,
  getScanDependencies,
  setIntervalFn = setInterval,
  clearIntervalFn = clearInterval,
  logger = console,
  applicationLogger = null,
  now = () => new Date(),
} = {}) {
  if (intervalMinutes !== null && (!Number.isSafeInteger(intervalMinutes) || intervalMinutes <= 0)) {
    throw new Error('Automatic project scan interval must be null or a positive safe integer.');
  }
  const intervalMilliseconds = intervalMinutes === null
    ? null
    : intervalMinutes * MINUTE_IN_MILLISECONDS;
  if (
    intervalMilliseconds !== null &&
    intervalMilliseconds > MAX_NODE_TIMER_DELAY_MILLISECONDS
  ) {
    throw new Error(
      `Automatic project scan interval must not exceed Node's maximum timer delay of ${MAX_NODE_TIMER_DELAY_MILLISECONDS} milliseconds.`
    );
  }
  if (typeof getScanDependencies !== 'function') {
    throw new Error('Automatic project scan scheduler requires a dependency getter.');
  }
  if (typeof now !== 'function') {
    throw new Error('Automatic project scan scheduler requires a clock function.');
  }

  let timerHandle = null;
  // When the timer fires next, by this clock.
  let nextTickAt = null;
  let cycling = false;
  let stopped = false;
  let pauses = 0;
  // The cycle and the timing writes under way: how each is cancelled, and when
  // nothing of it is left.
  const underWay = new Map();

  // Runs `work(signal)`, cancelled by the next pause or stop.
  function run(work) {
    const controller = new AbortController();
    const settled = (async () => work(controller.signal))().finally(() => { underWay.delete(controller); });
    underWay.set(controller, settled);
    return settled;
  }

  function cancelAll() {
    for (const controller of underWay.keys()) controller.abort();
  }

  async function waitForIdle() {
    // eslint-disable-next-line no-await-in-loop
    while (underWay.size > 0) await Promise.allSettled(underWay.values());
  }

  function logPartialProjectScan(projectId, error) {
    try {
      applicationLogger?.warn?.({
        event: 'project.scan.partial',
        kind: 'diagnostic',
        subsystem: 'projects',
        message: 'Scheduled project asset scan completed with an error.',
        projectId,
        error,
      });
    } catch {
      // Scheduler diagnostics must never alter cycle recovery behavior.
    }
  }

  function resolveScheduledScans(dependencies) {
    const { scheduledScans } = dependencies ?? {};
    if (typeof scheduledScans?.recordScheduleTiming !== 'function') {
      throw new Error('Automatic project scan scheduler requires the scheduled scans of the serving graph.');
    }
    return scheduledScans;
  }

  function resolveNow() {
    const value = now();
    const date = value instanceof Date ? new Date(value.getTime()) : new Date(value);
    if (!Number.isFinite(date.getTime())) {
      throw new Error('Automatic project scan scheduler clock returned an invalid date.');
    }
    return date;
  }

  function intervalAfter(date) {
    return new Date(date.getTime() + intervalMilliseconds);
  }

  async function persistTimingSafely(operation) {
    try {
      await operation();
    } catch (error) {
      if (isInterruption(error)) return;
      logger.error(`[CreatorCrate] Automatic scan timing persistence failed: ${formatError(error)}`);
    }
  }

  // Tells the database served now when the timer fires next.
  function persistNextTick() {
    void run((signal) => persistTimingSafely(async () => {
      const nextScheduledAt = nextTickAt?.toISOString();
      if (nextScheduledAt === undefined) return;
      await resolveScheduledScans(getScanDependencies()).recordScheduleTiming({ nextScheduledAt, signal });
    }));
  }

  function persistCycleTimestamps(scheduledScans, signal) {
    return persistTimingSafely(async () => {
      const completedAt = resolveNow();
      await scheduledScans.recordScheduleTiming({
        lastCompletedAt: completedAt.toISOString(),
        nextScheduledAt: intervalAfter(completedAt).toISOString(),
        signal,
      });
    });
  }

  function interrupted(summary) {
    logger.log('[CreatorCrate] Automatic project scan cycle interrupted; the application is stopping or under maintenance.');
    return { ...summary, skipped: true, reason: 'interrupted' };
  }

  async function cycle(signal) {
    const summary = { scanned: 0, failed: 0, coalesced: 0 };
    try {
      logger.log('[CreatorCrate] Automatic project scan cycle started.');

      const dependencies = getScanDependencies();
      const scheduledScans = resolveScheduledScans(dependencies);
      const { watermarkService, projectOwnershipAdoption: adoption } = dependencies;
      if (watermarkService && typeof watermarkService.scanWatermarks === 'function') {
        try {
          const watermarkResult = watermarkService.scanWatermarks();
          const scan = isPromiseLike(watermarkResult) ? await watermarkResult : watermarkResult;
          if (scan?.failed > 0) {
            logger.error(`[CreatorCrate] Automatic global Watermark scan completed with ${scan.failed} failed source read(s).`);
          }
        } catch (error) {
          logger.error(`[CreatorCrate] Automatic global Watermark scan failed: ${formatError(error)}`);
        }
      }
      if (signal.aborted) return interrupted(summary);

      // PM-1C1: project scans never race ahead of the one-time ownership
      // adoption pass. Wait for an in-flight run; if the pass still has not
      // classified every existing project, skip project scans this cycle
      // (the next interval tries again). Projects left unresolved by a
      // completed pass do not hold scanning back: each fails closed alone.
      if (adoption && typeof adoption.isInitialPassComplete === 'function' && !adoption.isInitialPassComplete()) {
        await adoption.waitForIdle?.();
        if (signal.aborted) return interrupted(summary);
        if (!adoption.isInitialPassComplete()) {
          logger.log('[CreatorCrate] Automatic project scan deferred; project ownership adoption is still running.');
          return { ...summary, skipped: true, reason: 'ownership-adoption-pending' };
        }
      }

      for (const projectId of await scheduledScans.listEligibleProjects({ signal })) {
        if (signal.aborted) return interrupted(summary);
        try {
          // eslint-disable-next-line no-await-in-loop
          const { skipped } = await scheduledScans.scanScheduledProject(projectId, { signal });
          // The project is being scanned already, which serves as well.
          if (skipped) summary.coalesced += 1;
          else summary.scanned += 1;
        } catch (error) {
          if (signal.aborted || isInterruption(error)) return interrupted(summary);
          summary.failed += 1;
          logPartialProjectScan(projectId, error);
          logger.error(
            `[CreatorCrate] Automatic scan failed for project ${projectId}: ${formatError(error)}`
          );
        }
      }
      if (signal.aborted) return interrupted(summary);

      logger.log(
        `[CreatorCrate] Automatic project scan cycle completed: ` +
        `${summary.scanned} scanned, ${summary.failed} failed` +
        `${summary.coalesced > 0 ? `, ${summary.coalesced} already being scanned` : ''}.`
      );
      await persistCycleTimestamps(scheduledScans, signal);
      return summary;
    } catch (error) {
      if (signal.aborted || isInterruption(error)) return interrupted(summary);
      // Enumeration or another cycle-level failure must not make the timer's
      // callback reject or leave the overlap guard permanently set.
      logger.error(`[CreatorCrate] Automatic project scan cycle failed: ${formatError(error)}`);
      return summary;
    }
  }

  async function runCycle() {
    if (intervalMinutes === null) {
      return { skipped: true, reason: 'disabled' };
    }

    if (stopped) {
      return { skipped: true, reason: 'stopped' };
    }

    if (pauses > 0) {
      return { skipped: true, reason: 'maintenance' };
    }

    if (cycling) {
      logger.log('[CreatorCrate] Automatic project scan skipped; a previous cycle is still running.');
      return { skipped: true, reason: 'overlap' };
    }

    cycling = true;
    try {
      return await run(cycle);
    } finally {
      cycling = false;
    }
  }

  function triggerCycle() {
    void (async () => {
      nextTickAt = intervalAfter(resolveNow());
      await runCycle();
    })().catch((error) => {
      // `runCycle` handles expected failures; this is a final safety net for
      // unexpected logger/dependency failures from a timer callback.
      logger.error(`[CreatorCrate] Automatic project scan cycle failed: ${formatError(error)}`);
    });
  }

  function start() {
    if (intervalMinutes === null || timerHandle !== null) {
      return false;
    }

    stopped = false;
    try {
      nextTickAt = intervalAfter(resolveNow());
      if (pauses === 0) persistNextTick();
    } catch (error) {
      logger.error(`[CreatorCrate] Automatic scan timing persistence failed: ${formatError(error)}`);
    }
    timerHandle = setIntervalFn(triggerCycle, intervalMilliseconds);
    logger.log(
      `[CreatorCrate] Automatic project scanning enabled: every ${intervalMinutes} minute` +
      `${intervalMinutes === 1 ? '' : 's'}.`
    );
    return true;
  }

  function stop() {
    stopped = true;
    cancelAll();
    if (timerHandle === null) {
      return false;
    }

    clearIntervalFn(timerHandle);
    timerHandle = null;
    return true;
  }

  function pauseForMaintenance() {
    pauses += 1;
    cancelAll();
    let released = false;
    return Object.freeze({
      waitForIdle,
      release() {
        if (released) return;
        released = true;
        pauses -= 1;
        if (pauses === 0 && timerHandle !== null) persistNextTick();
      },
    });
  }

  return {
    start,
    stop,
    runCycle,
    pauseForMaintenance,
    /** Resolves once no cycle and no timing write is under way. */
    waitForIdle,
    isIdle: () => underWay.size === 0,
  };
}
