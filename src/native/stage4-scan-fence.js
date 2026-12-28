/**
 * Keeps a project scan of CreatorCrate Core and the file actions this process
 * still carries out itself (rename, move, copy, delete, Auto Rename, project
 * and category directories) from misreading each other.
 *
 * Core protects from a scan every path a recorded operation still acts on.
 * These actions record none, so a scan that traverses while one of them moves
 * a file could take the old name for missing and the new one for another
 * file. This fence closes that gap without either ever refusing the other:
 *
 * - An action never waits and is never refused here (`mutate`). It is only
 *   counted: a project's epoch changes as an action begins and as it ends.
 * - A scan waits, in this process alone, until no action of its project is
 *   under way (`settled`), and only then asks Core for anything. While it
 *   waits it holds no job, grant or capacity of Core's.
 * - A scan whose project's epoch changed while Core ran it may have seen files
 *   in between, and is repeated once (src/native/scan-client.js).
 *
 * What remains: an action that falls into the repeated scan as well can still
 * have its file recorded as a new asset, until the next scan.
 *
 * A fence belongs to one application graph. A maintenance that may replace the
 * graph (`pauseForMaintenance`), the application's shutdown (`stop`) and the
 * scan's own request ending (`signal`) each end the wait at once. A replaced
 * graph's fence (`supersede`) no longer sees the actions of its successor, so
 * it never confirms that nothing changed.
 *
 * It is transitional: an action Core comes to carry out is protected by its
 * recorded operation and leaves this fence, which goes with the last of them.
 */

/** The scan was not begun, or not repeated: its request, graph or process ended first. */
export class ScanInterruptedError extends Error {
  constructor(reason) {
    super(`The project scan was not carried out: ${reason}.`);
    this.name = 'ScanInterruptedError';
    this.code = 'SCAN_INTERRUPTED';
  }
}

export function createStage4ScanFence() {
  // By project: `epoch`, the actions `active` now, and what waits for a change.
  const projects = new Map();
  let pauses = 0;
  let stopped = false;
  let superseded = false;

  function entryOf(projectId) {
    let entry = projects.get(projectId);
    if (!entry) {
      entry = { epoch: 0, active: 0, waiting: new Set() };
      projects.set(projectId, entry);
    }
    return entry;
  }

  function wake(entry) {
    const { waiting } = entry;
    entry.waiting = new Set();
    for (const resume of waiting) resume();
  }

  function wakeAll() {
    for (const entry of projects.values()) wake(entry);
  }

  function assertOpen(signal) {
    if (signal?.aborted) throw new ScanInterruptedError('its request ended');
    if (stopped) throw new ScanInterruptedError('the application is stopping');
    if (superseded || pauses > 0) throw new ScanInterruptedError('the application is under maintenance');
  }

  async function changed(entry, signal) {
    let resume;
    const woken = new Promise((resolve) => { resume = resolve; });
    entry.waiting.add(resume);
    signal?.addEventListener('abort', resume, { once: true });
    try {
      await woken;
    } finally {
      entry.waiting.delete(resume);
      signal?.removeEventListener('abort', resume);
    }
  }

  /**
   * Runs `action`, which changes files of the project, and counts it from
   * before it begins until it ended, however it ends. Returns what it
   * returns: synchronously for a synchronous action.
   */
  function mutate(projectId, action) {
    const entry = entryOf(projectId);
    entry.epoch += 1;
    entry.active += 1;
    const end = () => {
      entry.epoch += 1;
      entry.active -= 1;
      if (entry.active === 0) wake(entry);
    };
    let result;
    try {
      result = action();
    } catch (err) {
      end();
      throw err;
    }
    if (typeof result?.then === 'function') return Promise.resolve(result).finally(end);
    end();
    return result;
  }

  return Object.freeze({
    mutate,

    /**
     * `service` with each of `methods`, whose first argument is the project
     * they change files of, counted by this fence.
     */
    counting(service, methods) {
      if (!service) return service;
      const counted = {};
      for (const name of methods) {
        const uncounted = service[name];
        if (typeof uncounted !== 'function') continue;
        counted[name] = (projectId, ...rest) => mutate(projectId, () => uncounted.call(service, projectId, ...rest));
      }
      return Object.isFrozen(service) ? Object.freeze({ ...service, ...counted }) : Object.assign(service, counted);
    },

    /**
     * Resolves, once no action of the project is under way, with the epoch
     * the scan then begins in. Throws ScanInterruptedError as soon as no scan
     * may begin any more.
     */
    async settled(projectId, { signal = null } = {}) {
      for (;;) {
        assertOpen(signal);
        const entry = projects.get(projectId);
        if (!entry || entry.active === 0) return entry?.epoch ?? 0;
        // eslint-disable-next-line no-await-in-loop
        await changed(entry, signal);
      }
    },

    /** Throws ScanInterruptedError where no scan may begin. */
    assertOpen,

    /** Whether no action changed files of the project since `epoch`. */
    unchanged(projectId, epoch) {
      return !superseded && (projects.get(projectId)?.epoch ?? 0) === epoch;
    },

    /** Nothing here outlives the wait it ends, so there is nothing to drain. */
    pauseForMaintenance() {
      pauses += 1;
      wakeAll();
      let released = false;
      return Object.freeze({
        waitForIdle: async () => {},
        release() {
          if (released) return;
          released = true;
          pauses -= 1;
        },
      });
    },

    /** The application is stopping: no further scan begins. */
    stop() {
      stopped = true;
      wakeAll();
    },

    /** Another graph took this one's place. */
    supersede() {
      superseded = true;
      wakeAll();
    },
  });
}
