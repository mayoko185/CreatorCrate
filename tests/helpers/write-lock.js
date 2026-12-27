import { once } from 'node:events';
import { Worker } from 'node:worker_threads';

/**
 * Calls `operation` while another connection holds the write lock of the
 * database at `databasePath`, as CreatorCrate Core does while it appends a log
 * record. The other connection commits its record `holdMs` after the call
 * began, well within the busy timeout of the application's connection.
 *
 * Rejects as `operation` does; otherwise resolves with its value and with
 * whether the other connection had committed by then, which an operation that
 * did not wait for the lock ends before.
 *
 * @returns {Promise<{ value: any, waited: boolean }>}
 */
export async function duringCompetingWrite(databasePath, operation, { holdMs = 200 } = {}) {
  const gate = new Int32Array(new SharedArrayBuffer(8));
  const worker = new Worker(new URL('./write-lock-worker.js', import.meta.url), {
    workerData: { databasePath, holdMs, shared: gate.buffer },
  });
  const exited = once(worker, 'exit');
  const release = () => { Atomics.store(gate, 0, 1); Atomics.notify(gate, 0); };
  try {
    await once(worker, 'message');
    release();
    const value = await operation();
    return { value, waited: Atomics.load(gate, 1) === 1 };
  } finally {
    release();
    await exited;
  }
}
