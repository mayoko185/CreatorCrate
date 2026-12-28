import { describe, it, expect, vi } from 'vitest';
import { createApplicationContext } from './helpers/app.js';
import { ScanInterruptedError } from '../src/native/stage4-scan-fence.js';
import { createAutomaticProjectScanScheduler } from '../src/services/automatic-project-scan-scheduler.js';

const AT = '2026-01-01T01:00:00.000Z';
const at = (instant = AT) => () => new Date(instant);
const COUNTS = { skipped: false, added: 0, updated: 0, removed: 0, total: 0 };

function makeLogger() {
  return { log: vi.fn(), error: vi.fn() };
}

function makeTimerHarness() {
  let callback;
  const handle = { timer: true };
  const setIntervalFn = vi.fn((fn) => {
    callback = fn;
    return handle;
  });
  const clearIntervalFn = vi.fn();
  return { get callback() { return callback; }, handle, setIntervalFn, clearIntervalFn };
}

/** The scheduled scans of one graph (createScheduledScanClient), of `projects`. */
function scansOf(projects = [], scan = async () => COUNTS) {
  return {
    listEligibleProjects: vi.fn(async () => projects),
    scanScheduledProject: vi.fn(scan),
    recordScheduleTiming: vi.fn(async () => {}),
    scanned() { return this.scanScheduledProject.mock.calls.map(([projectId]) => projectId); },
    recorded() { return this.recordScheduleTiming.mock.calls.map(([{ signal, ...timing }]) => timing); },
  };
}

/** A scan that ends only when its signal says so, as Core's does. */
function interruptible() {
  let begun;
  const started = new Promise((resolve) => { begun = resolve; });
  const scan = (projectId, { signal }) => new Promise((resolve, reject) => {
    begun(signal);
    signal.addEventListener('abort', () => reject(new ScanInterruptedError('it was cancelled')), { once: true });
  });
  return { started, scan };
}

function schedulerOf(scheduledScans, { graph = {}, logger = makeLogger(), ...options } = {}) {
  return createAutomaticProjectScanScheduler({
    intervalMinutes: 15, getScanDependencies: () => ({ scheduledScans, ...graph }), logger, now: at(), ...options,
  });
}

const CYCLE_TIMING = { lastCompletedAt: AT, nextScheduledAt: '2026-01-01T01:15:00.000Z' };

describe('automatic project scan scheduler', () => {
  it('does not create a timer or scan when automatic scanning is disabled', async () => {
    const timer = makeTimerHarness();
    const getScanDependencies = vi.fn();
    const scheduler = createAutomaticProjectScanScheduler({
      intervalMinutes: null, getScanDependencies, ...timer, logger: makeLogger(),
    });

    expect(scheduler.start()).toBe(false);
    await expect(scheduler.runCycle()).resolves.toEqual({ skipped: true, reason: 'disabled' });
    scheduler.pauseForMaintenance().release();
    await scheduler.waitForIdle();
    expect(timer.setIntervalFn).not.toHaveBeenCalled();
    expect(getScanDependencies).not.toHaveBeenCalled();
  });

  it('schedules enabled scanning at the configured minute interval without an immediate scan', async () => {
    const timer = makeTimerHarness();
    const scans = scansOf([1]);
    const scheduler = schedulerOf(scans, { ...timer, now: at('2026-01-01T00:00:00.000Z') });

    expect(scheduler.start()).toBe(true);
    expect(scheduler.start()).toBe(false);
    await scheduler.waitForIdle();
    expect(timer.setIntervalFn).toHaveBeenCalledOnce();
    expect(timer.setIntervalFn).toHaveBeenCalledWith(expect.any(Function), 15 * 60 * 1000);
    expect(scans.recorded()).toEqual([{ nextScheduledAt: '2026-01-01T00:15:00.000Z' }]);
    expect(scans.listEligibleProjects).not.toHaveBeenCalled();
  });

  it('rejects an interval whose timer delay exceeds Node timer limits', () => {
    expect(() => schedulerOf(scansOf(), { intervalMinutes: 35792 })).toThrow(
      "Automatic project scan interval must not exceed Node's maximum timer delay of 2147483647 milliseconds."
    );
    for (const intervalMinutes of [0, -1, 1.5, '15']) {
      expect(() => schedulerOf(scansOf(), { intervalMinutes })).toThrow('must be null or a positive safe integer');
    }
  });

  it('scans every eligible project one after another, in the order Core tells, then records the timing', async () => {
    const events = [];
    const scans = scansOf([3, 1, 2], async (projectId) => {
      events.push(`start:${projectId}`);
      await Promise.resolve();
      expect(scans.recorded()).toEqual([]);
      events.push(`end:${projectId}`);
      return COUNTS;
    });

    await expect(schedulerOf(scans).runCycle()).resolves.toEqual({ scanned: 3, failed: 0, coalesced: 0 });
    expect(events).toEqual(['start:3', 'end:3', 'start:1', 'end:1', 'start:2', 'end:2']);
    expect(scans.recorded()).toEqual([CYCLE_TIMING]);
  });

  it('isolates one project failure, records one safe diagnostic of it and continues with later projects', async () => {
    const applicationLogger = { warn: vi.fn() };
    const logger = makeLogger();
    const scans = scansOf([1, 2, 3], async (projectId) => {
      if (projectId === 2) throw new Error('directory unavailable');
      return COUNTS;
    });

    await expect(schedulerOf(scans, { applicationLogger, logger }).runCycle()).resolves.toEqual({ scanned: 2, failed: 1, coalesced: 0 });
    expect(scans.scanned()).toEqual([1, 2, 3]);
    expect(logger.error.mock.calls).toEqual([['[CreatorCrate] Automatic scan failed for project 2: directory unavailable']]);
    expect(applicationLogger.warn).toHaveBeenCalledOnce();
    expect(applicationLogger.warn).toHaveBeenCalledWith(expect.objectContaining({
      event: 'project.scan.partial', kind: 'diagnostic', projectId: 2, error: expect.any(Error),
    }));
    expect(scans.recorded()).toEqual([CYCLE_TIMING]);
  });

  it('takes a project that is being scanned already for served, never for failed', async () => {
    const applicationLogger = { warn: vi.fn() };
    const logger = makeLogger();
    const scans = scansOf([1, 2], async (projectId) => (projectId === 1 ? { skipped: true } : COUNTS));

    await expect(schedulerOf(scans, { applicationLogger, logger }).runCycle()).resolves.toEqual({ scanned: 1, failed: 0, coalesced: 1 });
    expect(applicationLogger.warn).not.toHaveBeenCalled();
    expect(logger.error).not.toHaveBeenCalled();
    expect(scans.recorded()).toEqual([CYCLE_TIMING]);
  });

  it('skips a cycle while another is under way, and none after it, however it ended', async () => {
    let release;
    let started;
    const begun = new Promise((resolve) => { started = resolve; });
    const held = new Promise((resolve) => { release = resolve; });
    const scans = scansOf([1], async () => { started(); await held; throw new Error('transient'); });
    const scheduler = schedulerOf(scans);

    const first = scheduler.runCycle();
    await begun;
    expect(scheduler.isIdle()).toBe(false);
    await expect(scheduler.runCycle()).resolves.toEqual({ skipped: true, reason: 'overlap' });
    expect(scans.scanned()).toEqual([1]);
    release();
    await expect(first).resolves.toEqual({ scanned: 0, failed: 1, coalesced: 0 });
    expect(scheduler.isIdle()).toBe(true);
    await scheduler.runCycle();
    expect(scans.scanned()).toEqual([1, 1]);
  });

  it('can run again after the projects could not be read, without recording a completed cycle', async () => {
    const logger = makeLogger();
    const scans = scansOf([1]);
    scans.listEligibleProjects.mockRejectedValueOnce(new Error('database temporarily unavailable'));
    const scheduler = schedulerOf(scans, { logger });

    await expect(scheduler.runCycle()).resolves.toEqual({ scanned: 0, failed: 0, coalesced: 0 });
    expect(scans.recorded()).toEqual([]);
    expect(logger.error).toHaveBeenCalledWith('[CreatorCrate] Automatic project scan cycle failed: database temporarily unavailable');
    await expect(scheduler.runCycle()).resolves.toEqual({ scanned: 1, failed: 0, coalesced: 0 });
  });

  it('tells a timing that could not be recorded, and lets nothing else fail for it', async () => {
    const logger = makeLogger();
    const scans = scansOf([1]);
    scans.recordScheduleTiming.mockRejectedValue(new Error('no room'));
    await expect(schedulerOf(scans, { logger }).runCycle()).resolves.toEqual({ scanned: 1, failed: 0, coalesced: 0 });
    expect(logger.error.mock.calls).toEqual([['[CreatorCrate] Automatic scan timing persistence failed: no room']]);
  });

  it('scans the global Watermark source once, before the projects, whatever becomes of it', async () => {
    const events = [];
    const logger = makeLogger();
    const watermarkService = { scanWatermarks: vi.fn(async () => { events.push('watermarks'); throw new Error('unreadable'); }) };
    const scans = scansOf([1, 2], async (projectId) => { events.push(projectId); return COUNTS; });
    await schedulerOf(scans, { graph: { watermarkService }, logger }).runCycle();
    expect(events).toEqual(['watermarks', 1, 2]);
    expect(logger.error).toHaveBeenCalledWith('[CreatorCrate] Automatic global Watermark scan failed: unreadable');
  });

  it('defers the projects while the first ownership adoption pass is not over', async () => {
    let complete = false;
    const projectOwnershipAdoption = { isInitialPassComplete: () => complete, waitForIdle: vi.fn(async () => {}) };
    const scans = scansOf([1]);
    const scheduler = schedulerOf(scans, { graph: { projectOwnershipAdoption } });
    await expect(scheduler.runCycle()).resolves.toEqual({
      scanned: 0, failed: 0, coalesced: 0, skipped: true, reason: 'ownership-adoption-pending',
    });
    expect(projectOwnershipAdoption.waitForIdle).toHaveBeenCalledOnce();
    expect(scans.listEligibleProjects).not.toHaveBeenCalled();
    expect(scans.recorded()).toEqual([]);
    complete = true;
    await scheduler.runCycle();
    expect(scans.scanned()).toEqual([1]);
  });

  it('keeps to the graph a cycle began in, and takes the serving one for the next', async () => {
    const second = { scheduledScans: scansOf([9]), watermarkService: { scanWatermarks: vi.fn() } };
    const first = { scheduledScans: scansOf([1, 2, 3], async () => { serving = second; return COUNTS; }), watermarkService: { scanWatermarks: vi.fn() } };
    let serving = first;
    const getScanDependencies = vi.fn(() => serving);
    const scheduler = createAutomaticProjectScanScheduler({ intervalMinutes: 15, getScanDependencies, logger: makeLogger(), now: at() });

    await scheduler.runCycle();
    expect(getScanDependencies).toHaveBeenCalledOnce();
    expect(first.scheduledScans.scanned()).toEqual([1, 2, 3]);
    expect(first.scheduledScans.recorded()).toEqual([CYCLE_TIMING]);
    expect(second.scheduledScans.listEligibleProjects).not.toHaveBeenCalled();
    expect(second.scheduledScans.recordScheduleTiming).not.toHaveBeenCalled();

    await scheduler.runCycle();
    expect(second.scheduledScans.scanned()).toEqual([9]);
    expect(first.scheduledScans.scanned()).toEqual([1, 2, 3]);
    expect(first.watermarkService.scanWatermarks).toHaveBeenCalledOnce();
    expect(second.watermarkService.scanWatermarks).toHaveBeenCalledOnce();
  });

  it('ends a cycle whose graph was closed or replaced, without a diagnostic or a time', async () => {
    const applicationLogger = { warn: vi.fn() };
    const logger = makeLogger();
    const scans = scansOf([1, 2], async () => { throw new ScanInterruptedError('the application is under maintenance'); });
    await expect(schedulerOf(scans, { applicationLogger, logger }).runCycle()).resolves.toEqual({
      scanned: 0, failed: 0, coalesced: 0, skipped: true, reason: 'interrupted',
    });
    expect(scans.scanned()).toEqual([1]);
    expect(scans.recorded()).toEqual([]);
    expect(applicationLogger.warn).not.toHaveBeenCalled();
    expect(logger.error).not.toHaveBeenCalled();
  });

  it('clears the recurring timer and cancels the cycle under way when stopped', async () => {
    const timer = makeTimerHarness();
    const { started, scan } = interruptible();
    const scans = scansOf([1, 2], scan);
    const scheduler = schedulerOf(scans, timer);

    scheduler.start();
    const cycle = scheduler.runCycle();
    const signal = await started;
    expect(scheduler.stop()).toBe(true);
    expect(signal.aborted).toBe(true);
    await scheduler.waitForIdle();
    await expect(cycle).resolves.toMatchObject({ skipped: true, reason: 'interrupted' });
    expect(timer.clearIntervalFn.mock.calls).toEqual([[timer.handle]]);
    expect(scheduler.stop()).toBe(false);
    expect(scans.scanned()).toEqual([1]);
    expect(scans.recorded()).toEqual([{ nextScheduledAt: '2026-01-01T01:15:00.000Z' }]);
    await expect(scheduler.runCycle()).resolves.toEqual({ skipped: true, reason: 'stopped' });
  });

  it('pauses, cancels and drains for a maintenance, and tells the database served after it when the timer fires next', async () => {
    const timer = makeTimerHarness();
    const { started, scan } = interruptible();
    const before = scansOf([1, 2], scan);
    const after = scansOf([5]);
    let serving = before;
    let now = AT;
    const scheduler = createAutomaticProjectScanScheduler({
      intervalMinutes: 15, getScanDependencies: () => ({ scheduledScans: serving }), ...timer, logger: makeLogger(), now: () => new Date(now),
    });
    scheduler.start();
    await scheduler.waitForIdle();
    before.recordScheduleTiming.mockClear();

    now = '2026-01-01T01:15:00.000Z';
    timer.callback();
    const signal = await started;
    const [outer, inner] = [scheduler.pauseForMaintenance(), scheduler.pauseForMaintenance()];
    expect(signal.aborted).toBe(true);
    await outer.waitForIdle();
    expect(scheduler.isIdle()).toBe(true);
    await expect(scheduler.runCycle()).resolves.toEqual({ skipped: true, reason: 'maintenance' });

    serving = after;
    inner.release();
    inner.release();
    expect(scheduler.isIdle()).toBe(true);
    await expect(scheduler.runCycle()).resolves.toEqual({ skipped: true, reason: 'maintenance' });
    outer.release();
    await scheduler.waitForIdle();
    expect(before.recorded()).toEqual([]);
    expect(after.recorded()).toEqual([{ nextScheduledAt: '2026-01-01T01:30:00.000Z' }]);

    now = '2026-01-01T01:30:00.000Z';
    timer.callback();
    await scheduler.waitForIdle();
    expect(before.scanned()).toEqual([1]);
    expect(after.scanned()).toEqual([5]);
    expect(timer.setIntervalFn).toHaveBeenCalledOnce();
  });

  it('is paused, cancelled and awaited by every maintenance of the application context', async () => {
    const { started, scan } = interruptible();
    const graphs = [scansOf([1, 2], scan), scansOf([7])];
    const apps = graphs.map((scheduledScans) => ({ locals: { scheduledScans } }));
    let built = 0;
    const context = createApplicationContext({ appName: 'CreatorCrate', appOpts: {} }, { close: vi.fn(), open: true }, () => apps[built++]);
    const timer = makeTimerHarness();
    const scheduler = createAutomaticProjectScanScheduler({
      intervalMinutes: 15, getScanDependencies: () => ({ scheduledScans: context.app.locals.scheduledScans }), ...timer, logger: makeLogger(), now: at(),
    });
    context.attachAutomaticProjectScans(scheduler);
    scheduler.start();
    await scheduler.waitForIdle();

    const cycle = scheduler.runCycle();
    const signal = await started;
    // What cannot wait for the cycle refuses, and leaves it alone.
    expect(() => context.beginReplacement()).toThrow('while an automatic project scan is active');
    expect(signal.aborted).toBe(false);

    const aborted = await context.beginReplacementAfterRebuild(undefined, undefined, { replacesDatabase: true });
    await expect(cycle).resolves.toMatchObject({ reason: 'interrupted' });
    await expect(scheduler.runCycle()).resolves.toEqual({ skipped: true, reason: 'maintenance' });
    // Not replaced after all: the same graph goes on.
    aborted.release();
    await scheduler.waitForIdle();
    expect(graphs[0].recorded()).toEqual([{ nextScheduledAt: '2026-01-01T01:15:00.000Z' }, { nextScheduledAt: '2026-01-01T01:15:00.000Z' }]);

    const owner = await context.beginReplacementAfterRebuild(undefined, undefined, { replacesDatabase: true });
    context.replaceDatabase({ close: vi.fn(), open: true }, owner);
    expect(graphs[1].recorded()).toEqual([]);
    owner.release();
    await scheduler.waitForIdle();
    await scheduler.runCycle();
    expect(graphs[0].scanned()).toEqual([1]);
    expect(graphs[1].scanned()).toEqual([7]);
    expect(graphs[1].recorded()).toEqual([{ nextScheduledAt: '2026-01-01T01:15:00.000Z' }, CYCLE_TIMING]);
  });
});
