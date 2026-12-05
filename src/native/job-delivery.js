/**
 * Delivery of native jobs over one worker connection, shared by the thin
 * Node.js clients of that connection (src/native/processing-client.js and
 * src/native/recovery.js). The worker decides admission, ordering, execution,
 * project grants and outcomes; this module only relays requests, observes
 * the worker's snapshots and takes the Node.js coordination a selected job
 * needs. It keeps no job state beyond what one delivery needs to communicate.
 *
 * Order. In a gated session (the production composition) a job is submitted
 * and waits in the worker's queue without any Node.js coordination. Once the
 * worker selects it, the job holds its execution slot and project grant at
 * its execution gate; only then is the project's existing operation
 * coordination (`runAsync`) taken, and inside it the caller's `prepare`
 * validates the project and builds the specification from the application's
 * current state. Its actual size and affected paths are declared to the gate
 * with the first `job_proceed` page, the worker validating them against its
 * limits, and the specification is delivered in pages under that declaration,
 * the last authorizing execution. Registration rounds the job presents are
 * attempted inside that same coordination. The coordination is released once
 * the job is seen terminal (and any result it held released), or once the
 * worker's exit is confirmed: never on a timeout or a lost reply alone, and
 * never while the delivery's own Node.js work is still running. Every native
 * grant is taken before the Node.js coordination, so the two cannot deadlock.
 *
 * A transitional legacy body (Conversion or Workflow Prompt, until their
 * migration) is a gated job like any other, authorized with an empty
 * specification. It is started here, inside the same coordination, only once
 * the worker reports its job executing at its gate, so a stop the worker
 * accepted before that keeps it from starting. Once started it runs to
 * completion: nothing here interrupts it, and the coordination is not
 * released before it has finished, whatever happens to the worker session.
 * Its progress and its own outcome are then reported for the worker to
 * settle the job from; a worker exit is never taken for that outcome.
 *
 * An ungated session (the recovery qualification composition) has no gate to
 * wait at: there the caller takes the coordination before submitting, as such
 * a job runs as soon as it is selected.
 *
 * The worker alone limits admission: reservations only account for the
 * deliveries outstanding, from before submission until they finish.
 *
 * Failure. A worker refusal of a submission admitted nothing, nor did a
 * request the supervisor refused before writing it. A job record the worker
 * no longer has was pruned once terminal, as its retention allows: that job
 * no longer runs, and only what this delivery authorized tells whether it
 * may have executed; its outcome is not invented. A worker denying that it
 * ever issued an admitted job contradicts itself, and like any other failure
 * once a submission was sent ends the worker session: the connection is closed and
 * its exit awaited without a deadline, and the job is reported as
 * interrupted with its outcome unknown. Nothing here restarts the worker,
 * retries a request or falls back to another execution path; once retired,
 * the connection refuses every further delivery.
 */
import { AsyncLocalStorage } from 'node:async_hooks';
import { WorkerErrorResponse } from './worker-protocol.js';
import { NativeWorkerError } from './worker-supervisor.js';

const TERMINAL = new Set(['succeeded', 'failed', 'cancelled']);
// Page data, as JSON-encoded in the request, stays below the 64 KiB frame
// limit with room for the request's other fields, the declaration included.
const PAGE_DATA_BYTES = 60 * 1024;
// Refusals of a delivered page or its declaration; each leaves the gate as it was.
const PAGE_REFUSALS = new Set([
  'gate_mismatch', 'limit_exceeded', 'specification_declared', 'specification_undeclared',
  'specification_out_of_order', 'specification_too_large', 'specification_incomplete',
  'specification_unavailable',
]);

export class NativeJobError extends Error {
  constructor(code, message, { cause, jobId } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'NativeJobError';
    this.code = code;
    if (jobId !== undefined) this.jobId = jobId;
  }
}

// The projects whose coordination the current asynchronous context holds for
// a selected job. A submission from inside it would wait for a selection that
// needs the coordination its caller holds.
const held = new AsyncLocalStorage();
const channels = new WeakMap();

const sleep = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); });

/** The worker no longer retains the job's record: it was pruned once terminal. */
export function absent(err) {
  return err instanceof WorkerErrorResponse && err.code === 'job_expired';
}

/**
 * The worker denies having issued a job ID it admitted: its own authority is
 * contradicted, so nothing it reports about that job can be relied on and
 * only its confirmed exit settles the job.
 */
export function contradicted(err) {
  return err instanceof WorkerErrorResponse && err.code === 'unknown_job';
}

function notExecuted(jobId, err) {
  return new NativeJobError('not_executed', `Native job ${jobId} ended before it was authorized.`, { cause: err, jobId });
}

function outcomeUnavailable(jobId, err) {
  return new NativeJobError(
    'outcome_unavailable',
    `Native job ${jobId} settled, but the worker no longer retained its record; what it did is unknown.`,
    { cause: err, jobId },
  );
}

function isHighSurrogate(code) {
  return code >= 0xd800 && code <= 0xdbff;
}

// The end of the page of `text` starting at `start`: as much as fits the
// page budget once JSON-encoded, never splitting a surrogate pair.
function pageEnd(text, start) {
  let end = Math.min(text.length, start + PAGE_DATA_BYTES);
  for (;;) {
    if (end < text.length && isHighSurrogate(text.charCodeAt(end - 1))) end -= 1;
    if (end <= start) end = Math.min(text.length, start + 2);
    const size = Buffer.byteLength(JSON.stringify(text.slice(start, end)), 'utf8');
    if (size <= PAGE_DATA_BYTES) return end;
    end = start + Math.max(1, Math.floor(((end - start) * PAGE_DATA_BYTES) / size));
  }
}

/**
 * The delivery channel of `worker`, shared by every client of that
 * connection: the worker carries one request at a time and requires
 * increasing submission numbers across the session.
 *
 * @param {object} worker - a connection from `startNativeWorker` granted the
 *   job capability
 */
export function nativeJobChannel(worker) {
  let channel = channels.get(worker);
  if (!channel) {
    channel = createChannel(worker);
    channels.set(worker, channel);
  }
  return channel;
}

function createChannel(worker) {
  let tail = Promise.resolve();
  let submission = 0;
  let retirement = null;
  let stopping = false;
  const reservations = new Set();
  const idleWaiters = new Set();

  // Enqueued synchronously, so requests reach the worker in call order.
  function request(type, fields) {
    const sent = tail.then(() => worker.jobRequest(type, fields));
    tail = sent.catch(() => {});
    return sent;
  }

  function connected() {
    return retirement === null && worker.state === 'ready';
  }

  // Admits new deliveries: connected and not shutting down.
  function available() {
    return connected() && !stopping;
  }

  function unavailable() {
    return new NativeJobError('native_unavailable', 'Native processing is unavailable; restart the server to use it again.');
  }

  // Only the worker's exit proves that a job whose settlement can no longer
  // be observed is not still running. Termination is requested (or, after a
  // connection failure, already under way) and its exit awaited without a
  // deadline.
  function retire() {
    retirement ??= (async () => {
      try {
        return await worker.close();
      } catch {
        return worker.exited;
      }
    })();
    return retirement;
  }

  function notifyIdle() {
    if (reservations.size > 0) return;
    for (const resolve of idleWaiters) resolve();
    idleWaiters.clear();
  }

  function idle() {
    if (reservations.size === 0) return Promise.resolve();
    return new Promise((resolve) => { idleWaiters.add(resolve); });
  }

  /** Accounts for one delivery from before its submission until it has finished. */
  function reserve(projectId) {
    if (!available()) throw unavailable();
    const reservation = Object.freeze({
      projectId,
      release() {
        const released = reservations.delete(reservation);
        if (released) notifyIdle();
        return released;
      },
    });
    reservations.add(reservation);
    return reservation;
  }

  /**
   * Submits `job` and resolves with its native job ID once admitted. A worker
   * refusal rejects with its WorkerErrorResponse; a lost reply retires the
   * session and rejects as `interrupted` once its exit is confirmed.
   */
  async function admit(projectId, job) {
    if (held.getStore()?.has(projectId)) {
      throw new NativeJobError(
        'coordination_held',
        `A native job of project ${projectId} cannot be submitted while its coordination is held for another.`,
      );
    }
    if (!available()) throw unavailable();
    submission += 1;
    const number = submission;
    try {
      return (await request('job_submit', { submission: number, job })).job_id;
    } catch (err) {
      if (err instanceof WorkerErrorResponse) throw err;
      // Refused by the supervisor before it was written: the worker never saw it.
      if (err instanceof NativeWorkerError && err.code === 'invalid_request') {
        throw new NativeJobError('invalid_request', `Native job submission ${number} could not be sent: ${err.message}`, { cause: err });
      }
      await retire();
      throw new NativeJobError(
        'interrupted',
        `Native job submitted as ${number}, whose admission is unknown, did not report before the worker exited; what it did is unknown.`,
        { cause: err },
      );
    }
  }

  // Answers the job's registration wait with how the attempt ended. A stop
  // does not end the wait; only the end of the session does. A report the
  // worker no longer awaits is refused as `gate_unavailable`, and the round
  // settles from the receipt without it.
  async function register(jobId, gate, registration) {
    let attempt = 'failed';
    if (registration) {
      try {
        attempt = registration(gate);
      } catch {
        attempt = 'failed';
      }
    }
    try {
      await request('job_registration', {
        job_id: jobId, token: gate.token, operation_id: gate.operation_id, round: gate.round, attempt,
      });
    } catch (err) {
      if (!(err instanceof WorkerErrorResponse && err.code === 'gate_unavailable')) throw err;
    }
  }

  // Follows the job until the worker reports it terminal, servicing every
  // registration round it presents meanwhile.
  async function settle(jobId, reply, { registration, pollMs }) {
    let current = reply;
    for (;;) {
      if (TERMINAL.has(current.state)) return current;
      if (current.gate?.state === 'registration') await register(jobId, current.gate, registration);
      else await sleep(pollMs);
      current = await request('job_query', { job_id: jobId });
    }
  }

  // Delivers `text` in ordered pages under the gate's `token`, the first
  // declaring its size and `paths`, the last authorizing execution. An empty
  // specification affecting no paths is authorized undeclared, as it
  // declares itself. A stop observed before a page withholds it; the worker
  // refuses a page once a stop was accepted. Returns the last reply, or the
  // worker's refusal of a page or of the declaration.
  async function deliver(delivery, jobId, token, { text, paths }) {
    const bytes = Buffer.byteLength(text, 'utf8');
    let index = 0;
    let offset = 0;
    for (;;) {
      if (delivery.cancelRequested || stopping) return { withheld: true };
      const end = text.length === 0 ? 0 : pageEnd(text, index);
      const data = text.slice(index, end);
      const last = end >= text.length;
      const fields = { job_id: jobId, token, offset };
      if (index === 0 && (bytes > 0 || paths > 0)) fields.specification = { bytes, paths };
      if (data !== '') fields.data = data;
      if (last) fields.proceed = true;
      const sent = request('job_proceed', fields);
      // Set with the request enqueued: a cancellation decided while it is in
      // flight follows the worker's answer, as the worker may still refuse it.
      if (last) delivery.authorizing = sent.then(() => true, () => false);
      let reply;
      try {
        reply = await sent;
      } catch (err) {
        if (err instanceof WorkerErrorResponse && err.code === 'gate_unavailable') return { withheld: true };
        if (err instanceof WorkerErrorResponse && PAGE_REFUSALS.has(err.code)) return { refused: err };
        throw err;
      }
      if (last) return { reply };
      offset += Buffer.byteLength(data, 'utf8');
      index = end;
    }
  }

  // Relays a running legacy body's progress under its executing gate
  // `token`: the latest update at most once at a time, in order. A failure to
  // report is kept for after the body has finished, never thrown into it.
  function progressReporter(jobId, token) {
    let last = null;
    let pending = null;
    let sending = null;
    let failure;
    // Started only with an update pending and no failure, so it always
    // yields before it ends and clears `sending` only after it was set.
    async function pump() {
      while (pending !== null && failure === undefined) {
        const progress = pending;
        pending = null;
        try {
          await request('job_report', { job_id: jobId, token, progress });
        } catch (err) {
          failure = err;
        }
      }
      sending = null;
    }
    return {
      // `{ completed, total }`, validated by the caller. Completed work never
      // decreases: an update below the last is ignored and returns false.
      update({ completed, total }) {
        if (last !== null && completed < last.completed) return false;
        last = { completed, total };
        pending = last;
        if (sending === null && failure === undefined) sending = pump();
        return true;
      },
      async flush() {
        while (sending !== null) await sending;
        if (failure !== undefined) throw failure;
      },
    };
  }

  // Runs the legacy body `execute` once the worker reports the authorized
  // job executing at its gate, and reports its outcome; returns the
  // worker's last reply. A job the worker stopped before then settles without
  // it. Once started, the body is awaited before anything else can fail.
  async function runLegacyBody(delivery, jobId, execute, pollMs) {
    let reply;
    for (;;) {
      reply = await request('job_query', { job_id: jobId });
      if (TERMINAL.has(reply.state) || reply.gate?.state !== 'authorized') break;
      await sleep(pollMs);
    }
    if (reply.state !== 'running' || reply.gate?.state !== 'executing') return reply;
    const { token } = reply.gate;
    const progress = progressReporter(jobId, token);
    delivery.onStarted?.();
    try {
      delivery.outcome = { failed: false, value: await execute(progress.update) };
    } catch (error) {
      delivery.outcome = { failed: true, error };
    }
    await progress.flush();
    return request('job_report', {
      job_id: jobId, token, outcome: delivery.outcome.failed ? 'failed' : 'succeeded',
    });
  }

  // Inside the project's coordination: validates and delivers, or stops the
  // job, runs its legacy body if it has one, then follows it to its terminal
  // state.
  async function serveJob(delivery, jobId, { prepare, execute, registration, pollMs }) {
    let reply = await request('job_query', { job_id: jobId });
    const waiting = reply.state === 'running' && reply.gate?.state === 'waiting' && !reply.stop_requested;
    if (waiting && !delivery.cancelRequested && !stopping) {
      let specification;
      let refusal;
      try {
        specification = await prepare();
      } catch (err) {
        refusal = err;
      }
      if (refusal === undefined && !delivery.cancelRequested && !stopping) {
        const delivered = await deliver(delivery, jobId, reply.gate.token, specification);
        if (delivered.refused) refusal = delivered.refused;
        if (delivered.reply) {
          delivery.authorized = true;
          delivery.onAuthorized?.();
          reply = delivered.reply;
          if (execute) reply = await runLegacyBody(delivery, jobId, execute, pollMs);
        }
      }
      // A refusal is why the job did not run only if it came before any
      // cancellation; once one was requested, the stop decides instead.
      if (refusal !== undefined && !delivery.cancelRequested) delivery.refusal = refusal;
    }
    if (!delivery.authorized && !TERMINAL.has(reply.state)) {
      // Never authorized: the stop closes the gate and releases its grants.
      reply = await request('job_cancel', { job_id: jobId });
    }
    reply = await settle(jobId, reply, { registration, pollMs });
    if (delivery.release && reply.result !== undefined) {
      // The result was consumed with this reply; a held record no longer
      // needs its hold. A held record is never pruned, so one already gone
      // held nothing.
      try {
        await request('job_release', { job_id: jobId });
      } catch (err) {
        if (!absent(err)) throw err;
      }
    }
    return reply;
  }

  // A record is pruned only once terminal. A gated job this delivery never
  // authorized never ran; one it authorized may have, with an outcome unknown here.
  async function serve(delivery, jobId, options) {
    try {
      return await serveJob(delivery, jobId, options);
    } catch (err) {
      if (!absent(err)) throw err;
      throw delivery.authorized ? outcomeUnavailable(jobId, err) : notExecuted(jobId, err);
    }
  }

  function interrupted(jobId, err) {
    return new NativeJobError(
      'interrupted',
      `Native job ${jobId} did not report a settlement before the worker exited; what it did is unknown.`,
      { cause: err, jobId },
    );
  }

  /**
   * Follows an admitted job of a gated session through selection, the
   * project's coordination, delivery and settlement; resolves with its
   * terminal reply. `delivery` carries the transient bookkeeping a client
   * shares with it: `cancelRequested`, set by the client once a cancellation
   * is requested, before it asks the worker to stop the job; `authorizing`
   * (null until the authorizing page is enqueued, then resolving with
   * whether the worker accepted it), `authorized` and `refusal`, set here;
   * `outcome` of a legacy body, set here; `release`, `onAuthorized` and
   * `onStarted`, read here.
   *
   * @param {object} delivery
   * @param {object} options
   * @param {number} options.projectId
   * @param {number} options.jobId
   * @param {object} options.projectOperationCoordinator
   * @param {() => Promise<{ text: string, paths: number }>} options.prepare -
   *   runs inside the coordination: validates the project, builds the
   *   specification from the current state and returns it as well-formed
   *   `text` with the number of `paths` it may affect, or throws a refusal
   * @param {(updateProgress: Function) => Promise<any>} [options.execute] -
   *   the legacy body of a legacy-body job, run inside the coordination once
   *   the worker reports the job executing; its outcome is kept as
   *   `delivery.outcome` (`{ failed, value | error }`) and `delivery.onStarted`
   *   is called as it starts
   * @param {Function|null} options.registration
   * @param {number} options.pollMs
   */
  async function follow(delivery, {
    projectId, jobId, projectOperationCoordinator, prepare, execute = null, registration, pollMs,
  }) {
    let reply;
    try {
      // Queued: no Node.js coordination is held.
      do {
        reply = await request('job_query', { job_id: jobId });
        if (reply.state === 'queued') await sleep(pollMs);
      } while (reply.state === 'queued');
    } catch (err) {
      // Pruned once terminal before this delivery authorized it: it never ran.
      if (absent(err)) throw notExecuted(jobId, err);
      await retire();
      throw interrupted(jobId, err);
    }
    if (TERMINAL.has(reply.state)) return reply;
    const holding = new Set([...(held.getStore() ?? []), projectId]);
    return projectOperationCoordinator.runAsync(projectId, () => held.run(holding, async () => {
      try {
        return await serve(delivery, jobId, { prepare, execute, registration, pollMs });
      } catch (err) {
        if (err instanceof NativeJobError) throw err;
        // Released only once the worker's exit is confirmed.
        await retire();
        throw interrupted(jobId, err);
      }
    }));
  }

  /**
   * Follows an admitted job of an ungated session, inside the coordination
   * its caller took before submitting, until the worker reports it terminal.
   */
  async function followUngated(jobId, { registration, pollMs }) {
    try {
      return await settle(jobId, await request('job_query', { job_id: jobId }), { registration, pollMs });
    } catch (err) {
      // A selected job runs at once here, so a pruned one may have run.
      if (absent(err)) throw outcomeUnavailable(jobId, err);
      await retire();
      throw interrupted(jobId, err);
    }
  }

  return {
    request,
    reserve,
    admit,
    follow,
    followUngated,
    retire,
    connected,
    available,
    /** True while any delivery is reserved, from before its submission until it has finished. */
    busy() {
      return reservations.size > 0;
    },
    idle,
    /**
     * Connected shutdown: admission closes, queued jobs are cancelled and
     * running ones asked to stop, while every delivery keeps servicing the
     * registration rounds its job presents until the job settles. Then the
     * session is retired and its exit confirmed.
     */
    async shutdown() {
      stopping = true;
      if (retirement === null) {
        try {
          await request('engine_shutdown', {});
        } catch {
          // A failed connection is retired by the deliveries that observe it.
        }
      }
      await idle();
      return retire();
    },
  };
}
