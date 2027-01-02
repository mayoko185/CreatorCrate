import { InvalidGeneratedImagePublicationError } from './generated-image-publication.js';

const MAX_RUNNER_RETRIES = 3;
const MAX_RETRY_DELAY_MS = 5000;
// Core could not be asked, which says nothing of the index: asked again for as
// long as this graph lives.
const UNREACHED = new Set(['busy', 'unavailable']);

/**
 * Generated-image publication lifecycle — makes the index of generated images
 * a trustworthy one: the committed snapshot is the normal runtime authority
 * every reader resolves (never current.json or meta.json), and until the index
 * is complete a presentation request for an asset without a committed
 * publication is refused as not ready. This service never serves a request and
 * no request path calls it; it alone reads the filesystem publication JSON
 * (backfill and intent recovery).
 *
 * `prepare()`, called by startup and by every database adoption, makes a
 * preparation due; `prepared()` performs it, once, for whichever work comes
 * first, this service's own or that of the rebuild:
 *   - after the rebuild's record is recovered, the lifecycle record is
 *     initialized: an install without one starts the one-time upgrade
 *     backfill; a restored database already carries its 'restore' record (no
 *     legacy import); an untrusted record becomes a regeneration record;
 *   - a durable repair need on a completed record is admitted to the rebuild,
 *     before any run begins: a run the user asked for that is still to start
 *     answers the need, one that began does not.
 *
 * `signal()` runs the background work, in order: targeted recovery of
 * every unresolved publication intent (the recovery set, as the index lists
 * them; while an intent exists the writer refuses to publish that asset as
 * 'pending', so recovery owns it, and other assets are unaffected), the remaining upgrade
 * backfill (bounded, restart-safe, resumed from its committed cursor), and
 * repair admission. Preview Service also signals it when a writer meets a
 * journal error, so an intent left behind in-process is recovered in the
 * background without a restart; the failing request itself recovers nothing. Once the record
 * is 'completed' an ordinary restart does no filesystem publication scan.
 *
 * All filesystem inspection happens in Preview Service helpers under the
 * per-asset lock. CreatorCrate Core keeps the index, the lifecycle record and
 * the rebuild's (`publications`,
 * src/native/generated-image-publication-client.js), and decides each step in
 * one transaction: an intent is given up with the repair need that causes, an
 * import is installed with the cursor that passes it, and a need is settled
 * with the rebuild that answers it. So a step that was interrupted was made or
 * was not, and is only decided again.
 *
 * Core writes an index entry for a publication already on disk (recovered
 * finalization, imported legacy pair) only while no unsettled native operation
 * protects its source, which it decides in the transaction of that write.
 * Recovery retains such an intent, also when the protected source fails
 * validation instead of abandoning the candidate; the backfill imports nothing
 * for it and records the asset for repair.
 */
export function createGeneratedImagePublicationLifecycleService({
  publications, previewService, rebuildService = null,
  maintenanceState = null, managedUploadTracker, applicationLogger = null,
  schedule = (callback, delay) => setTimeout(callback, delay),
} = {}) {
  if (!publications || !previewService || !managedUploadTracker) {
    throw new Error('Generated-image publication lifecycle requires publication, preview, and lifecycle dependencies.');
  }
  let stopped = false;
  let pauseCount = 0;
  let runner = null;
  let timer = null;
  let retryCount = 0;
  let wakeRequested = false;
  let preparationDue = false;
  let preparation = null;
  // assetId → { intent, status: 'pending'|'retained'|'resolved', outcome, reason }
  const recovery = new Map();

  const log = (level, event, message, extra = {}) => {
    try {
      applicationLogger?.[level]?.({ kind: 'diagnostic', subsystem: 'generated_images', event, message, ...extra });
    } catch { /* diagnostics never change lifecycle behavior */ }
  };

  const halted = () => stopped || pauseCount > 0 || Boolean(maintenanceState?.active);

  /**
   * Admit a durable repair need to the rebuild, but only once the index is
   * complete: before that, a missing publication only means "not imported
   * yet". Where no images are rebuilt the need stays. A 'deferred' admission
   * (a started manual run) keeps it as well; the rebuild service's
   * `onRunTerminal` signals this service when that run ends, and the run's
   * final step admits it again.
   */
  async function admitRepair(record) {
    if (!rebuildService || record?.phase !== 'completed' || !record.repairRequired) return null;
    const result = await publications.admitRepair();
    if (result === null) return null;
    if (result === 'queued') rebuildService.signal?.();
    log('info', 'generated_images.publication.repair_admitted', 'Generated-image publication repair admitted.',
      { context: { outcome: result } });
    return result;
  }

  // The recovery set is always the intent table itself. Re-reading it is
  // safe while a writer is live: a writer holds the asset lock from intent
  // acquisition to finalization, and recovery re-checks ownership under that
  // same lock, so it only ever decides an intent no writer still owns.
  async function refreshRecoverySet() {
    const intents = await publications.listIntents();
    const listed = new Set();
    for (const intent of intents) {
      listed.add(intent.assetId);
      recovery.set(intent.assetId, { intent, status: 'pending', outcome: null, reason: null });
    }
    for (const [assetId, entry] of recovery) {
      if (!listed.has(assetId)) entry.status = 'resolved';
    }
  }

  /** The startup/adoption step; see the module comment. */
  function prepare() {
    recovery.clear();
    preparationDue = true;
  }

  function prepared() {
    if (!preparationDue) return Promise.resolve();
    preparation ??= (async () => {
      await rebuildService?.recovered?.();
      await admitRepair(await publications.initializeLifecycle());
      preparationDue = false;
      // Its runner may have given up waiting for this.
      rebuildService?.signal?.();
    })().finally(() => { preparation = null; });
    return preparation;
  }

  async function readiness() {
    const record = await publications.readLifecycle().catch(() => null);
    const unresolved = [...recovery.entries()]
      .filter(([, entry]) => entry.status !== 'resolved').map(([assetId]) => assetId);
    return {
      publicationIndexReady: record?.phase === 'completed',
      backfill: record ? {
        mode: record.mode, phase: record.phase, cursor: record.cursor, upperBound: record.upperBound,
        repairRequired: record.repairRequired, counts: { ...record.counts },
      } : null,
      recovery: {
        unresolvedAssetIds: unresolved,
        retained: [...recovery.entries()].filter(([, entry]) => entry.status === 'retained')
          .map(([assetId, entry]) => ({ assetId, reason: entry.reason })),
      },
    };
  }

  // One intent, under the asset lock: Preview Service inspects, this commits.
  function recoverIntent(intent) {
    return previewService.withPublicationLock(intent.projectId, intent.assetId, async () => {
      const decision = await previewService.inspectPublicationIntent(intent);
      const { projectId, assetId, intentId } = intent;
      const withheld = Object.freeze({ outcome: 'retained', reason: 'native-pending' });
      const abandon = async (reason, options) => (
        await publications.abandonIntent(projectId, assetId, intentId, options)
          ? { outcome: 'abandoned', reason } : { outcome: 'superseded' });
      // A source that fails validation while a native operation protects it
      // may only be mid-effect (moved away, not yet restored), so the intent
      // is kept for a later run rather than abandoned. Core gives it up only
      // while nothing protects the source, so protection recorded after the
      // failed validation still keeps the intent.
      const abandonUnlessNativePending = async (reason) => {
        if (await publications.isSourceProtected(projectId, assetId)) return withheld;
        try {
          return await abandon(reason, { unlessProtected: decision.snapshot.sourceRelativePath });
        } catch (error) {
          if (error?.reason === 'protected') return withheld;
          throw error;
        }
      };
      switch (decision.action) {
        case 'finalize': {
          let finalized;
          try {
            const finalize = async () => {
              if (halted()) throw new Error('Publication recovery is paused.');
              return publications.finalizePublication(intentId, decision.snapshot);
            };
            finalized = previewService.acceptRecoveredPublication
              ? await previewService.acceptRecoveredPublication(intent, decision.snapshot, finalize) : await finalize();
          } catch (error) {
            if (error?.reason === 'protected') return withheld;
            if (error instanceof InvalidGeneratedImagePublicationError) return abandon('candidate-mismatch');
            if ([404, 409, 415].includes(error?.status)) return abandonUnlessNativePending('candidate-mismatch');
            throw error;
          }
          return { outcome: finalized ? 'finalized' : 'superseded' };
        }
        case 'revert': {
          await previewService.removeIntentRemnants(intent);
          const cleared = await publications.clearIntent(projectId, assetId, intentId);
          return { outcome: cleared ? 'reverted' : 'superseded' };
        }
        case 'abandon': return abandon(decision.reason);
        case 'retain': return { outcome: 'retained', reason: decision.reason };
        default: return { outcome: 'superseded' };
      }
    });
  }

  async function runRecovery() {
    for (const [assetId, entry] of [...recovery.entries()]) {
      if (halted()) return false;
      if (entry.status === 'resolved') continue;
      let result;
      try {
        result = await recoverIntent(entry.intent);
      } catch (error) {
        if (UNREACHED.has(error?.reason)) throw error;
        // One broken intent never blocks the others; it stays owned by
        // recovery and is retried on the next run.
        log('error', 'generated_images.publication.recovery_failed',
          'Generated-image publication intent recovery failed.', { error, context: { assetId } });
        result = { outcome: 'retained', reason: 'error' };
      }
      entry.outcome = result.outcome;
      entry.reason = result.reason ?? null;
      entry.status = result.outcome === 'retained' ? 'retained' : 'resolved';
      if (result.outcome !== 'finalized' && result.outcome !== 'superseded') {
        log(result.outcome === 'retained' ? 'warn' : 'info', 'generated_images.publication.recovered',
          'Generated-image publication intent recovered.', { context: { assetId, ...result } });
      }
    }
    return true;
  }

  async function backfillAsset(asset) {
    return previewService.withPublicationLock(asset.project_id, asset.id, async () => {
      // A committed publication or an unresolved intent already decides the
      // asset: skip the filesystem entirely.
      if (await publications.findPublication(asset.project_id, asset.id)) {
        return publications.importAsset(asset.id, 'alreadyPublished');
      }
      if (await publications.findIntent(asset.project_id, asset.id)) {
        return publications.importAsset(asset.id, 'recoveryPending');
      }
      // A pair found for a source a native operation still protects is not
      // imported: it is regenerated through the journaling writer.
      const inspection = await previewService.inspectLegacyPublication(asset.project_id, asset.id);
      return publications.importAsset(asset.id, inspection.outcome, inspection.snapshot ?? null);
    });
  }

  const importing = (record) => record?.mode === 'upgrade' && record.phase === 'running';

  /** Runs the import to its end; resolves with the record then, or with undefined where it was halted. */
  async function runBackfill() {
    let record = await publications.readLifecycle();
    if (!importing(record)) return record;
    while (importing(record)) {
      if (halted()) return undefined;
      const page = await publications.importPage(record.cursor, record.upperBound);
      if (!page.length) record = await publications.completeImport();
      for (const asset of page) {
        if (halted()) return undefined;
        record = (await backfillAsset(asset)) ?? await publications.readLifecycle();
        if (!importing(record)) break;
        await new Promise((resolve) => setImmediate(resolve));
      }
    }
    log('info', 'generated_images.publication.backfill_completed',
      'Generated-image publication backfill completed.', { context: { counts: record?.counts } });
    return record;
  }

  async function run() {
    await prepared();
    await refreshRecoverySet();
    if (!await runRecovery()) return;
    const record = await runBackfill();
    if (record !== undefined) await admitRepair(record);
  }

  function scheduleRetry(delay) {
    if (stopped || pauseCount || timer) return;
    timer = schedule(() => { timer = null; signal(); }, delay);
    timer?.unref?.();
  }

  function signal() {
    if (stopped || pauseCount) return;
    if (runner) { wakeRequested = true; return; }
    // Like the rebuild runner, one tracker lifetime spans the whole run so
    // replacement maintenance cannot retire this database underneath it.
    const lifetime = managedUploadTracker.begin();
    if (!lifetime) { scheduleRetry(250); return; }
    let failed = false;
    let unreached = false;
    runner = Promise.resolve().then(run).then(() => { retryCount = 0; }, (error) => {
      failed = true;
      unreached = UNREACHED.has(error?.reason);
      // One that is asked again and again is told of once.
      if (!unreached || retryCount === 0) {
        log('error', 'generated_images.publication.lifecycle_failed',
          'Generated-image publication lifecycle paused.', { error });
      }
    }).finally(() => {
      runner = null;
      lifetime.complete();
      if (wakeRequested) { wakeRequested = false; signal(); return; }
      if (failed && (++retryCount <= MAX_RUNNER_RETRIES || unreached)) {
        scheduleRetry(Math.min(250 * 2 ** (retryCount - 1), MAX_RETRY_DELAY_MS));
      }
    });
  }

  return {
    prepare,
    prepared,
    signal,
    readiness,
    /** False only while an unresolved intent for the asset awaits recovery. */
    isAssetRecoverySettled: (assetId) => (recovery.get(assetId)?.status ?? 'resolved') === 'resolved',
    /**
     * Explicit repair admission for a known missing/invalid derived
     * publication. The need is persisted first, then admitted when the index
     * is complete. Request paths do not call it: they republish a missing or
     * damaged committed pair themselves through the journaling writer.
     */
    async requestRepair() {
      await publications.requireRepair();
      return admitRepair(await publications.readLifecycle());
    },
    pauseForMaintenance() {
      pauseCount++;
      if (timer) clearTimeout(timer);
      timer = null;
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
      if (timer) clearTimeout(timer);
      timer = null;
    },
    waitForIdle() { return runner ?? Promise.resolve(); },
  };
}
