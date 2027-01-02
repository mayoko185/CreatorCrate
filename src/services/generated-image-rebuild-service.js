import { projectImageRebuildScope } from './project-image-policy.js';

const ACTIVE_PHASES = new Set(['queued', 'running']);
const MAX_RUNNER_RETRIES = 3;
// What a record keeps of a failure. A cut through a character leaves half of
// one, which is no text.
const brief = (error) => String(error?.message || error).slice(0, 180).toWellFormed();

// The rebuild may keep B logical assets submitted but not yet checkpointed,
// where B leaves at least one of the C shared processing slots for other
// callers whenever C > 1. This is a submission reservation, not a priority:
// Preview Service still takes each actual permit from the one FIFO pool.
// B is capped at 2 because each rebuilt asset also does substantial
// synchronous cache/source work on the main thread; beyond two in flight
// that work, not Sharp, bounds throughput while foreground requests queue
// behind it.
export const MAX_BACKGROUND_REBUILD_WINDOW = 2;

export function backgroundRebuildWindow(capacity, maxWindow = MAX_BACKGROUND_REBUILD_WINDOW) {
  return Number.isInteger(capacity) && capacity > 1 ? Math.max(1, Math.min(capacity - 1, maxWindow)) : 1;
}

/**
 * The worker that makes the generated images again: it walks the recorded
 * rebuild, asset by asset, and keeps its progress. CreatorCrate Core keeps the
 * record (`publications`, src/native/generated-image-publication-client.js)
 * and decides every step of it in one transaction, which writes only while
 * this worker's run is the recorded one and of the policy in effect. Core also
 * records the rebuild a changed image policy needs, the one a user asks for
 * and the one a repair of publications needs; each is followed by a `signal`.
 */
export function createGeneratedImageRebuildService({
  publications, imageSettings, previewService,
  maintenanceState, managedUploadTracker, applicationLogger,
  processingConcurrency = 1,
  // Only tests widen this to exercise the frontier with larger windows.
  maxBackgroundWindow = MAX_BACKGROUND_REBUILD_WINDOW,
  schedule = (callback, delay) => setTimeout(callback, delay),
  // Awaited before the first run is taken up, and again until it succeeds.
  beforeRuns = null,
  // Told once a run this service drove reaches a terminal phase, e.g. so a
  // publication repair deferred to a started manual run is admitted again.
  onRunTerminal = null,
} = {}) {
  if (!publications || !imageSettings || !previewService
    || !maintenanceState || !managedUploadTracker) {
    throw new Error('Generated-image rebuild requires publication, settings, preview, and lifecycle dependencies.');
  }
  let stopped = false;
  let pauseCount = 0;
  let runner = null;
  let timer = null;
  let timerRunId = null;
  let retryRunId = null;
  let retryCount = 0;
  let exhaustedRunId = null;
  let wakeRequested = false;
  // A signal that arrived while a runner was active and that the runner has
  // not read the record since.
  let signalled = false;
  // The run the record was last seen to hold.
  let knownRunId = null;
  let recoveryDue = null;
  let recovery = null;
  const windowSize = backgroundRebuildWindow(processingConcurrency, maxBackgroundWindow);

  /** Makes the recovery of the record due; `recovered` performs it. */
  function recover({ restartAutomatic = true } = {}) { recoveryDue = { restartAutomatic }; }

  /** Performs a due recovery, once, for whichever work comes first. */
  function recovered() {
    if (!recoveryDue) return Promise.resolve();
    recovery ??= publications.recoverRebuild(recoveryDue)
      .then(() => { recoveryDue = null; }).finally(() => { recovery = null; });
    return recovery;
  }

  async function readRebuild() {
    const standing = await publications.readRebuild();
    knownRunId = standing.record?.runId ?? null;
    return standing;
  }

  async function isCurrent({ runId }) {
    const { record, policyCurrent } = await readRebuild();
    return !stopped && record?.runId === runId && policyCurrent;
  }

  // What Preview Service asks between two steps that may not wait. The policy
  // is read then and there; a run replaced by another of the same policy is
  // noticed with the next read of the record, and what the old one still
  // publishes until then is right under either.
  const isStillWanted = (record) => !stopped && knownRunId === record.runId
    && JSON.stringify(imageSettings.getPolicy()) === JSON.stringify(record.targetPolicy);

  // A retry that came due while a runner was active wakes its successor.
  function retryIn(delay, runId) {
    timerRunId = runId;
    timer = schedule(() => { timer = null; timerRunId = null; signal(true); }, delay);
    timer?.unref?.();
  }

  function scheduleRetry() {
    if (stopped || pauseCount || timer) return;
    retryIn(250, knownRunId);
  }

  // Starts one logical asset. The returned entry settles (never rejects) and
  // records its terminal outcome; the durable effect is applied later, only
  // when the entry reaches the contiguous committed prefix of the window.
  function startAsset(record, asset, lifetime) {
    const entry = { asset, done: false, outcome: 'skipped', failure: null, faulted: false, fatal: null };
    // Authority checks are rebuild control, not asset work. The first one
    // that throws marks the entry fatal at once, so the window stops
    // refilling even while Preview Service is still pending or has absorbed
    // the error; it stays a runner fault however Preview rewraps it. A read
    // that succeeds and answers false is ordinary supersession.
    const markFatal = (error) => {
      if (!entry.faulted) { entry.faulted = true; entry.fatal = error; }
    };
    const authoritative = () => {
      try { return isStillWanted(record); } catch (error) { markFatal(error); throw error; }
    };
    entry.settled = (async () => {
      let result = null;
      let failed = false;
      let assetError;
      try {
        const resolved = imageSettings.getPresentationPolicy(record.targetPolicy).resolveAsset(asset);
        const relevant = record.mode === 'manual' || record.reconcileAll
          || projectImageRebuildScope(record.previousPolicy, record.targetPolicy, resolved).needsRebuild;
        if (relevant && authoritative()) {
          // Preview Service admits actual generation through the shared
          // processing pool itself; holding a permit here would nest.
          result = await previewService.ensureTargetGeneration(
            asset.project_id, asset.id, record.targetPolicy, authoritative,
            { force: record.mode === 'manual' },
          );
        }
      } catch (error) {
        // Neither says anything of the asset: the run is taken up again there.
        if (error?.code === 'PROCESSING_BUSY' || error?.code === 'PUBLICATION_INDEX_UNAVAILABLE') { markFatal(error); return; }
        failed = true;
        assetError = error;
      }
      if (entry.faulted) return;
      if (!failed) {
        if (result) entry.outcome = result.cacheState === 'regenerated' ? 'succeeded' : 'skipped';
      } else if (authoritative()) {
        entry.outcome = 'failed';
        entry.failure = { assetId: asset.id, message: brief(assetError) };
      }
    })().catch(markFatal).finally(() => {
      lifetime.complete();
      entry.done = true;
    });
    return entry;
  }

  function applyOutcome(record, { asset, outcome, failure }) {
    return {
      ...record, cursor: asset.id,
      attempted: record.attempted + (outcome === 'skipped' ? 0 : 1),
      succeeded: record.succeeded + (outcome === 'succeeded' ? 1 : 0),
      failed: record.failed + (outcome === 'failed' ? 1 : 0),
      skipped: record.skipped + (outcome === 'skipped' ? 1 : 0),
      failures: failure && record.failures.length < 8 ? [...record.failures, failure] : record.failures,
    };
  }

  // Walks one run's keyset with at most `windowSize` dispatched but not yet
  // durably checkpointed assets. Entries finish out of order; the cursor and
  // counters advance only through the longest completed traversal prefix,
  // and a slot is refilled only after that prefix is persisted. Every exit
  // path drains the window first, so no dispatched asset outlives the runner.
  async function runWindow(initial) {
    let record = initial;
    const frontier = [];
    let buffer = [];
    let position = record.cursor;
    let exhausted = false;
    let halted = false;
    let retryLater = false;
    // A window fault (dispatch, checkpoint) stops every further checkpoint.
    // An entry's authority fault only stops refill: the prefix strictly
    // before that entry may still commit, never through it.
    let fatal = null;
    let superseded = false;
    const fail = (error) => { if (!fatal) fatal = { error }; halted = true; };
    for (;;) {
      if (!fatal && !superseded) {
        let count = 0;
        while (count < frontier.length && frontier[count].done && !frontier[count].faulted) count++;
        if (count) {
          const next = frontier.slice(0, count).reduce(applyOutcome, record);
          let saved = false;
          try { saved = !stopped && await publications.checkpointRebuild(next); } catch (error) { fail(error); }
          if (saved) {
            record = next;
            frontier.splice(0, count);
            retryRunId = record.runId;
            retryCount = 0;
            await new Promise((resolve) => setImmediate(resolve));
            continue;
          }
          halted = true;
          superseded = true;
        }
      }
      // A faulted entry may still be pending: its fault is visible from the
      // moment the authority check threw, not from Preview settlement. One
      // that was dispatched may fault, and this service may be stopped or
      // paused, while the next one is being looked for.
      const halting = () => halted || stopped || pauseCount > 0 || frontier.some((entry) => entry.faulted);
      while (!halting() && frontier.length < windowSize) {
        try {
          if (!await isCurrent(record)) { halted = true; break; }
          if (!buffer.length) {
            if (exhausted) break;
            buffer = await publications.rebuildPage(position, record.upperBound);
            if (!buffer.length) { exhausted = true; break; }
          }
          if (halting()) break;
          const lifetime = maintenanceState.active ? null : managedUploadTracker.begin();
          if (!lifetime) { halted = true; retryLater = true; break; }
          const asset = buffer.shift();
          position = asset.id;
          frontier.push(startAsset(record, asset, lifetime));
        } catch (error) { fail(error); }
      }
      if (halting()) halted = true;
      const pending = frontier.filter((entry) => !entry.done);
      if (pending.length) { await Promise.race(pending.map((entry) => entry.settled)); continue; }
      // What settled while the next asset was being looked for is committed
      // first, if it can be.
      if (fatal || superseded || !frontier.length || frontier[0].faulted) break;
    }
    if (fatal) throw fatal.error;
    const broken = frontier.find((entry) => entry.faulted);
    if (broken) throw broken.fatal;
    if (retryLater) { scheduleRetry(); return false; }
    if (stopped || pauseCount) return false;
    if (!exhausted || frontier.length) return true;
    if (await publications.finishRebuild(record.runId)) {
      retryRunId = record.runId;
      retryCount = 0;
    }
    return true;
  }

  // Whether a pending retry already covers the recorded run, so that this
  // signal has nothing to do; else the retry is dropped and this runner goes on
  // in its place. While the record cannot be read the retry stays the one that
  // finds out.
  async function isLeftToRetry() {
    const current = await readRebuild().then(({ record }) => record?.runId, () => timerRunId);
    if (!timer) return false;
    if (timerRunId === current) return true;
    dropTimer();
    return false;
  }

  async function run(attempt) {
    if (attempt.deferring && await isLeftToRetry()) { attempt.left = true; return; }
    if (stopped || pauseCount) return;
    await recovered();
    await beforeRuns?.();
    while (!stopped && !pauseCount) {
      signalled = false;
      let { record, policyCurrent } = await readRebuild();
      if (!record || !ACTIVE_PHASES.has(record.phase)) return;
      attempt.runId = record.runId;
      if (record.runId === exhaustedRunId) return;
      if (!policyCurrent) return;
      if (maintenanceState.active) { scheduleRetry(); return; }
      if (stopped || pauseCount) return;
      if (record.phase === 'queued') {
        // Durably records that this run may publish assets ahead of its
        // checkpointed cursor, which a superseding run must reconcile.
        if (!await publications.claimRebuild(record.runId)) continue;
        record = { ...record, phase: 'running', started: true };
      }
      if (!await runWindow(record)) return;
    }
  }

  function dropTimer() {
    if (timer) clearTimeout(timer);
    timer = null;
    timerRunId = null;
  }

  function signal(force = false) {
    if (stopped || pauseCount) return;
    if (runner) {
      if (force) wakeRequested = true;
      else signalled = true;
      return;
    }
    // One tracker lifetime spans the whole runner, not just its dispatched
    // assets: checkpoints, the terminal phase, and fault/retry handling all
    // still touch this graph's database after the last asset settles, so
    // replacement ownership must stay unavailable until the runner is done.
    // It is taken synchronously, before the runner can start any work.
    const lifetime = managedUploadTracker.begin();
    if (!lifetime) { scheduleRetry(); return; }
    if (force) dropTimer();
    runner = startRunner(lifetime);
  }

  // Applies the bounded runner retry policy to one failed attempt and
  // reports whether it decided (retry or exhaustion). The decision never
  // needs the record: when it is unreadable the in-memory counter still
  // advances under the attempt's last known run, so a broken store spends
  // the same 250/500/1000 ms budget instead of stranding an active run.
  async function retryRunner(error, { readable, current, attemptRunId }) {
    if (stopped || pauseCount) return false;
    // A start that is not done yet is tried again whatever the record says.
    if (readable && !recoveryDue && !ACTIVE_PHASES.has(current?.phase)) return false;
    const runId = (readable ? current?.runId : attemptRunId) ?? retryRunId;
    if (retryRunId !== runId) { retryRunId = runId; retryCount = 0; }
    if (++retryCount <= MAX_RUNNER_RETRIES) {
      // One failed attempt leaves exactly one timer, whatever else queued.
      dropTimer();
      retryIn(250 * 2 ** (retryCount - 1), runId);
      return true;
    }
    exhaustedRunId = runId;
    if (!readable) {
      applicationLogger?.error?.({ kind: 'diagnostic', subsystem: 'generated_images',
        event: 'generated_images.rebuild.failed',
        message: 'Generated-image rebuild exhausted retries; could not read state to persist failed state.', error });
      return true;
    }
    try {
      if (current) await publications.failRebuild(runId, brief(error));
    } catch (saveError) {
      applicationLogger?.error?.({ kind: 'diagnostic', subsystem: 'generated_images',
        event: 'generated_images.rebuild.failed',
        message: 'Generated-image rebuild exhausted retries; could not persist failed state.', error: saveError });
    }
    return true;
  }

  // After a runner ends: if the last run it drove is now terminal
  // ('completed', 'completed_with_failures', or 'failed' once retries are
  // exhausted), report it. Neither a read failure nor a hook error changes
  // the runner's own retry decision.
  async function notifyTerminal(runId) {
    if (!onRunTerminal || !runId || stopped) return;
    try {
      const { record: current } = await readRebuild();
      if (current?.runId !== runId || ACTIVE_PHASES.has(current.phase)) return;
      onRunTerminal({ runId, mode: current.mode, phase: current.phase });
    } catch (error) {
      applicationLogger?.error?.({ kind: 'diagnostic', subsystem: 'generated_images',
        event: 'generated_images.rebuild.failed', message: 'Could not report a terminal rebuild run.', error });
    }
  }

  // What is left to do once a runner has ended, while it still counts as one:
  // a signal that arrives meanwhile is kept for its successor.
  async function settleRunner(attempt, retryDecided) {
    if (attempt.left) return;
    await notifyTerminal(attempt.runId);
    if (wakeRequested || signalled || stopped || pauseCount || maintenanceState.active || timer || retryDecided) return;
    try {
      const { record: current, policyCurrent } = await readRebuild();
      if (current?.runId !== exhaustedRunId && ACTIVE_PHASES.has(current?.phase) && policyCurrent) scheduleRetry();
    } catch (error) {
      applicationLogger?.error?.({ kind: 'diagnostic', subsystem: 'generated_images',
        event: 'generated_images.rebuild.failed', message: 'Could not read rebuild state after runner stopped.', error });
      // An unreadable store is itself a control fault: it enters the
      // same bounded policy rather than leaving an active run stranded.
      await retryRunner(error, { readable: false, attemptRunId: attempt.runId });
    }
  }

  // Returns the runner with its lifetime-completing `.finally()` attached.
  function startRunner(lifetime) {
    const attempt = { runId: null, deferring: timer !== null, left: false };
    let retryDecided = false;
    return Promise.resolve().then(() => run(attempt)).catch(async (error) => {
      applicationLogger?.error?.({ kind: 'diagnostic', subsystem: 'generated_images',
        event: 'generated_images.rebuild.failed', message: 'Generated-image rebuild paused.', error });
      let current;
      let readable = true;
      try { current = (await readRebuild()).record; } catch (readError) {
        readable = false;
        applicationLogger?.error?.({ kind: 'diagnostic', subsystem: 'generated_images',
          event: 'generated_images.rebuild.failed', message: 'Could not read rebuild state after runner failure.', error: readError });
      }
      // The original fault stays the runner error; a failed recovery read
      // only means the retry decision proceeds without the record.
      retryDecided = await retryRunner(error, { readable, current, attemptRunId: attempt.runId });
    }).then(() => settleRunner(attempt, retryDecided)).finally(() => {
      try {
        runner = null;
        // A woken successor takes its own lifetime before this one ends.
        const [woken, asked] = [wakeRequested, signalled];
        wakeRequested = false;
        signalled = false;
        if (woken) signal(true);
        else if (asked) signal();
      } finally {
        // A pending retry timer is not covered: replacement pauses the
        // service first, which cancels it, and stops the old service.
        lifetime.complete();
      }
    });
  }

  return {
    recover, recovered, signal,
    pauseForMaintenance() {
      pauseCount++;
      dropTimer();
      let released = false;
      return {
        waitForIdle: () => runner ?? Promise.resolve(),
        release() {
          if (released) return;
          released = true;
          pauseCount--;
          if (!pauseCount) signal();
        },
      };
    },
    stop() {
      stopped = true;
      dropTimer();
    },
    waitForIdle() { return runner ?? Promise.resolve(); },
  };
}
