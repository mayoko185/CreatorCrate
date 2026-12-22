#!/usr/bin/env node
// Explicit native worker qualification: resolves the worker, starts it under
// the supervisor, validates the handshake, exchanges qualification pings, shuts
// it down and confirms the process exited. Run by hand only; nothing in server
// startup, routes or jobs invokes it. It lives under src/ because the Docker
// runtime image ships src/ (and not scripts/), so the packaged worker can be
// qualified in place:
//
//   node src/native/qualify-worker.js [--worker <path>]
//   node src/native/qualify-worker.js [--worker <path>] --staging <disposable-dir> [--bytes <n>]
//   node src/native/qualify-worker.js [--worker <path>] --archive <disposable-dir> [--bytes <n>] [--entries <n>]
//   node src/native/qualify-worker.js [--worker <path>] --watermark <disposable-dir> [--images <n>] [--megapixels <n>]
//
// `--staging` qualifies the worker's private staging workload (Linux worker
// only): it creates one fresh run directory inside <disposable-dir> holding an
// input root with a generated fixture (512 MiB by default) and an empty
// workspace root, starts the job composition for those two roots, runs one
// verified `stage_file` job while timing control requests, reports progress,
// the worker's peak memory and leftover workspaces, and removes the run
// directory. Only the worker reads the fixture or touches the workspace root.
//
// `--archive` qualifies native Archive execution the same way: generated
// entries (512 MiB in 64 entries by default, alternating incompressible and
// highly compressible) are encoded by one verified `archive` job through the
// worker's fixed codec, while control requests are timed and capacity
// rejection, queued and codec-waiting cancellation, running cancellation and
// admission closure are exercised. It reports the job, codec and worker
// evidence against thresholds fixed below before the run.
//
// `--watermark` qualifies native Watermark batch execution the same way (it
// needs Sharp): generated photographic-noise images are rendered by one
// `watermark` job, one codec run per image, and every rendition must match
// the existing renderer's output for the same input by decoded pixels. The
// default batch is 24 renditions cycling through six mixed cases (PNG, JPEG
// and WebP in and out, landscape, portrait, EXIF-rotated, 3.7 to 33
// megapixels, with and without resizing); `--megapixels <n>` instead renders
// one n-megapixel JPEG `--images` times, for comparing decoded sizes.
//
// Exit status: 0 qualified, 1 qualification failed, 2 usage error.

import { createHash, randomFillSync } from 'node:crypto';
import {
  closeSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, writeSync,
} from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { bundledWorkerPath, startNativeWorker } from './worker-supervisor.js';

const PINGS = ['qualification', '', 'unicode ✓ ünïcödé'];
const USAGE = 'usage: node src/native/qualify-worker.js [--worker <path>] '
  + '[--staging <disposable-dir> [--bytes <n>] | --archive <disposable-dir> [--bytes <n>] [--entries <n>]'
  + ' | --watermark <disposable-dir> [--images <n>] [--megapixels <n>]]';
const MIB = 1024 * 1024;
const DEFAULT_STAGING_BYTES = 512 * MIB;
const DEFAULT_ARCHIVE_ENTRIES = 64;
// The accepted WP 2.1 synthetic control threshold.
const CONTROL_THRESHOLD_MS = 500;
// Archive qualification thresholds, fixed before measurement. The worker
// streams through two 1 MiB buffers and its accepted staging peak was about
// 2.6 MB, so 32 MiB leaves room for the engine and codec bookkeeping while
// staying far below any payload. The codec is a Node.js process (about 50 MiB
// at rest) streaming through bounded buffers; 192 MiB is generous for that and
// still well below the 512 MiB representative payload, so holding the payload
// would fail it.
const ARCHIVE_WORKER_PEAK_KIB = 32 * 1024;
const ARCHIVE_CODEC_PEAK_KIB = 192 * 1024;
// Watermark qualification thresholds, fixed before measurement. The worker
// does the same bounded streaming as for Archive, so the Archive worker bound
// applies unchanged, whatever the batch length. A rendition codec is one
// Node.js process running the existing renderer on one image: about 100 MiB
// for Node.js and Sharp, plus the image's working set. The renderer keeps the
// encoded source, an oriented re-encoded copy, the resized base and the
// output, and libvips materializes up to about four 4-byte-per-pixel rasters
// while rotating, compositing and encoding; 24 bytes per source pixel (six
// RGBA rasters) over a 256 MiB base bounds that with margin. It scales with
// the largest decoded image, never with the batch.
const WATERMARK_WORKER_PEAK_KIB = ARCHIVE_WORKER_PEAK_KIB;
const WATERMARK_CODEC_BASE_KIB = 256 * 1024;
const WATERMARK_CODEC_BYTES_PER_PIXEL = 24;
const DEFAULT_WATERMARK_IMAGES = 24;
const MAX_WATERMARK_IMAGES = 100;
const MAX_MEGAPIXELS = 50;

function parseArgs(argv) {
  const args = {
    worker: undefined, staging: undefined, archive: undefined, watermark: undefined,
    bytes: undefined, entries: undefined, images: undefined, megapixels: undefined,
  };
  const flags = {
    '--worker': 'worker', '--staging': 'staging', '--archive': 'archive', '--watermark': 'watermark',
    '--bytes': 'bytes', '--entries': 'entries', '--images': 'images', '--megapixels': 'megapixels',
  };
  for (let i = 0; i < argv.length; i += 2) {
    const [flag, value] = [argv[i], argv[i + 1]];
    const key = flags[flag];
    if (!key || value === undefined || value === '' || args[key] !== undefined) return null;
    args[key] = value;
  }
  if ([args.staging, args.archive, args.watermark].filter((mode) => mode !== undefined).length > 1) return null;
  for (const key of ['bytes', 'entries', 'images', 'megapixels']) {
    if (args[key] === undefined) continue;
    if (!/^[1-9][0-9]*$/.test(args[key])) return null;
    args[key] = Number(args[key]);
    if (!Number.isSafeInteger(args[key])) return null;
  }
  if (args.bytes !== undefined && args.staging === undefined && args.archive === undefined) return null;
  if (args.entries !== undefined && (args.archive === undefined || args.entries > 1000)) return null;
  if (args.images !== undefined && (args.watermark === undefined || args.images > MAX_WATERMARK_IMAGES)) return null;
  if (args.megapixels !== undefined && (args.watermark === undefined || args.megapixels > MAX_MEGAPIXELS)) return null;
  return args;
}

// The 'exit' event is the proof of termination; this probe only confirms that
// the PID is no longer signalable (ESRCH) as supplementary evidence.
function pidGone(pid) {
  try {
    process.kill(pid, 0);
    return false;
  } catch (err) {
    return err.code === 'ESRCH';
  }
}

function printDiagnostics(log, diagnostics) {
  if (!diagnostics) return;
  const truncated = diagnostics.stderrTruncated ? ', truncated to the most recent bytes' : '';
  log(`worker stderr (${diagnostics.stderrBytes} bytes${truncated}):`);
  for (const line of diagnostics.stderr.split('\n').filter(Boolean)) log(`  | ${line}`);
}

export async function qualifyWorker({ worker, log = console.log } = {}) {
  log(`executable: ${worker ?? `${bundledWorkerPath()} (bundled)`}`);
  let connection;
  try {
    connection = await startNativeWorker({ executable: worker });
    const { identity } = connection;
    log(`started: pid ${connection.pid}, executable ${connection.executable}`);
    log(`handshake: protocol ${identity.protocol}, ${identity.name} ${identity.version}, target ${identity.target}, profile ${identity.profile}`);
    for (const payload of PINGS) {
      const reply = await connection.ping(payload);
      if (reply.payload !== payload) throw new Error(`ping ${reply.id} echoed a different payload`);
      log(`ping ${reply.id}: echoed ${Buffer.byteLength(payload)} bytes in ${reply.roundTripMs.toFixed(1)} ms`);
    }
    const exit = await connection.close();
    log(`shutdown: exit status ${exit.code}, signal ${exit.signal ?? 'none'}, escalation ${exit.escalation}`);
    const gone = pidGone(exit.pid);
    log(`termination: exit event received for pid ${exit.pid}; pid signalable afterwards: ${gone ? 'no (ESRCH)' : 'yes'}`);
    printDiagnostics(log, connection.diagnostics());
    if (exit.code !== 0 || exit.signal !== null || exit.escalation !== 'none') {
      throw new Error('the worker did not exit cleanly at end of input');
    }
    if (!gone) throw new Error(`pid ${exit.pid} is still signalable after its exit event`);
    log('RESULT: PASS');
    return true;
  } catch (err) {
    log(`error: ${err.code ? `${err.code}: ` : ''}${err.message}`);
    if (err.cause?.message) log(`cause: ${err.cause.message}`);
    if (err.exit) log(`worker exit: status ${err.exit.code}, signal ${err.exit.signal ?? 'none'}, escalation ${err.exit.escalation}`);
    printDiagnostics(log, err.diagnostics ?? connection?.diagnostics());
    if (connection) {
      try {
        const exit = await connection.close();
        log(`shutdown after failure: exit status ${exit.code}, signal ${exit.signal ?? 'none'}, escalation ${exit.escalation}`);
      } catch (closeError) {
        log(`shutdown after failure: ${closeError.message}`);
      }
    }
    log('RESULT: FAIL');
    return false;
  }
}

// Node loads the main module from its real path, so a symlinked invocation
// path must be resolved before comparing; importing the module runs nothing.
function invokedAsMain() {
  if (!process.argv[1]) return false;
  try {
    return realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return false;
  }
}

// Random 1 MiB blocks, so a copy cannot pass by reproducing a pattern.
function writeFixture(file, bytes) {
  const fd = openSync(file, 'wx');
  try {
    const block = Buffer.allocUnsafe(MIB);
    for (let written = 0; written < bytes;) {
      const length = Math.min(MIB, bytes - written);
      randomFillSync(block, 0, length);
      writeSync(fd, block, 0, length);
      written += length;
    }
  } finally {
    closeSync(fd);
  }
}

function peakResident(pid) {
  try {
    const line = readFileSync(`/proc/${pid}/status`, 'utf8').split('\n').find((l) => l.startsWith('VmHWM:'));
    return line ? line.slice('VmHWM:'.length).trim() : 'unavailable';
  } catch {
    return 'unavailable';
  }
}

export async function qualifyStaging({ worker, staging, bytes = DEFAULT_STAGING_BYTES, log = console.log } = {}) {
  log(`executable: ${worker ?? `${bundledWorkerPath()} (bundled)`}`);
  let run;
  let connection;
  let passed = false;
  try {
    run = mkdtempSync(path.join(staging, 'creatorcrate-staging-qualification-'));
    const inputRoot = path.join(run, 'in');
    const workspaceRoot = path.join(run, 'work');
    mkdirSync(inputRoot);
    mkdirSync(workspaceRoot);
    log(`run directory: ${run}`);
    const started = performance.now();
    writeFixture(path.join(inputRoot, 'input.bin'), bytes);
    log(`fixture: ${bytes} random bytes written in ${(performance.now() - started).toFixed(0)} ms`);

    connection = await startNativeWorker({ executable: worker, qualifyJobs: { inputRoot, workspaceRoot } });
    log(`started: pid ${connection.pid}, capabilities ${connection.identity.capabilities.join(', ')}`);
    const submitted = performance.now();
    const { job_id: jobId } = await connection.jobRequest('job_submit', {
      submission: 1, job: { kind: 'stage_file', project: 'qualification', input: 'input.bin', verify: true },
    });
    const roundTrips = [];
    const timed = async (call) => {
      const t = performance.now();
      try {
        return await call();
      } finally {
        roundTrips.push(performance.now() - t);
      }
    };
    const progress = new Set();
    let sawWorkspace = false;
    let job;
    for (;;) {
      job = await timed(() => connection.jobRequest('job_query', { job_id: jobId }));
      progress.add(job.progress.completed);
      if (['succeeded', 'failed', 'cancelled'].includes(job.state)) break;
      if (job.state === 'running' && readdirSync(workspaceRoot).length > 0) sawWorkspace = true;
      await timed(() => connection.ping('qualification'));
      await timed(() => connection.jobRequest('engine_query'));
    }
    const elapsed = performance.now() - submitted;
    const max = Math.max(...roundTrips);
    log(`job ${jobId}: ${job.state}${job.failure ? ` (${job.failure})` : ''}; progress ${job.progress.completed}/${job.progress.total}; ${progress.size} distinct progress values; ${elapsed.toFixed(0)} ms`);
    log(`private workspace observed while running: ${sawWorkspace ? 'yes' : 'no'}`);
    log(`control: ${roundTrips.length} round trips while staging, max ${max.toFixed(1)} ms (threshold ${CONTROL_THRESHOLD_MS} ms)`);
    log(`worker peak resident memory (VmHWM): ${peakResident(connection.pid)}`);
    const leftover = readdirSync(workspaceRoot);
    log(`workspace root after the job: ${leftover.length === 0 ? 'empty' : leftover.join(', ')}`);
    const exit = await connection.close();
    log(`shutdown: exit status ${exit.code}, signal ${exit.signal ?? 'none'}, escalation ${exit.escalation}`);
    passed = job.state === 'succeeded' && job.progress.completed === 2 * bytes && job.progress.total === 2 * bytes
      && leftover.length === 0 && max < CONTROL_THRESHOLD_MS
      && exit.code === 0 && exit.signal === null && exit.escalation === 'none';
  } catch (err) {
    log(`error: ${err.code ? `${err.code}: ` : ''}${err.message}`);
    printDiagnostics(log, err.diagnostics ?? connection?.diagnostics());
    if (connection) await connection.close().catch(() => {});
  }
  if (run) {
    try {
      rmSync(run, { recursive: true, force: true });
      log(`cleanup: removed ${run}`);
    } catch (err) {
      passed = false;
      log(`cleanup: could not remove ${run}: ${err.message}`);
    }
  }
  log(`RESULT: ${passed ? 'PASS' : 'FAIL'}`);
  return passed;
}

// One /proc/<pid>/status field in kB, or null.
function statusKiB(pid, field) {
  try {
    const line = readFileSync(`/proc/${pid}/status`, 'utf8').split('\n').find((l) => l.startsWith(`${field}:`));
    return line ? Number.parseInt(line.slice(field.length + 1), 10) : null;
  } catch {
    return null;
  }
}

// Live children of `ppid` running the codec adapter.
function codecChildren(ppid) {
  const pids = [];
  for (const name of readdirSync('/proc')) {
    if (!/^\d+$/.test(name)) continue;
    try {
      const stat = readFileSync(`/proc/${name}/stat`, 'utf8');
      const [state, parent] = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      if (Number(parent) === ppid && state !== 'Z' && readFileSync(`/proc/${name}/cmdline`, 'utf8').includes('codec-adapter')) {
        pids.push(Number(name));
      }
    } catch {
      // Ended while being read.
    }
  }
  return pids;
}

// Bytes in regular files under `dir`, for observing private workspace use.
// The worker removes workspaces while they are being counted, so a file or
// nested directory that disappears (ENOENT) is skipped; any other error, and
// any error on `dir` itself, propagates rather than understating the sample.
// Exported for its regression tests only.
export function treeBytes(dir, nested = false) {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch (err) {
    if (nested && err.code === 'ENOENT') return 0;
    throw err;
  }
  let total = 0;
  for (const entry of entries) {
    const entryPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      total += treeBytes(entryPath, true);
    } else if (entry.isFile()) {
      try {
        total += statSync(entryPath).size;
      } catch (err) {
        if (err.code !== 'ENOENT') throw err;
      }
    }
  }
  return total;
}

// Alternating incompressible (random) and highly compressible (one repeated
// random 4 KiB block) entries summing to `bytes`.
function writeArchiveFixtures(inputRoot, bytes, count) {
  const entries = [];
  const base = Math.floor(bytes / count);
  for (let index = 0; index < count; index++) {
    const size = index === count - 1 ? bytes - base * (count - 1) : base;
    const input = `pages/${String(index + 1).padStart(4, '0')}.bin`;
    const file = path.join(inputRoot, input);
    mkdirSync(path.dirname(file), { recursive: true });
    if (index % 2 === 0) {
      writeFixture(file, size);
    } else {
      const block = randomFillSync(Buffer.allocUnsafe(4096));
      const chunk = Buffer.alloc(MIB);
      for (let offset = 0; offset < MIB; offset += block.length) block.copy(chunk, offset);
      const fd = openSync(file, 'wx');
      try {
        for (let written = 0; written < size;) {
          const length = Math.min(MIB, size - written);
          writeSync(fd, chunk, 0, length);
          written += length;
        }
      } finally {
        closeSync(fd);
      }
    }
    entries.push({ input, name: `${index % 2 ? 'text' : 'image'}/${String(index + 1).padStart(4, '0')}.jpg` });
  }
  return entries;
}

export async function qualifyArchive({
  worker, archive, bytes = DEFAULT_STAGING_BYTES, entries: count = DEFAULT_ARCHIVE_ENTRIES, log = console.log,
} = {}) {
  log(`executable: ${worker ?? `${bundledWorkerPath()} (bundled)`}`);
  log(`thresholds: control < ${CONTROL_THRESHOLD_MS} ms; worker VmHWM < ${ARCHIVE_WORKER_PEAK_KIB} kB; `
    + `codec VmHWM < ${ARCHIVE_CODEC_PEAK_KIB} kB; zero leftover workspaces and codec processes`);
  let run;
  let connection;
  let passed = false;
  const checks = [];
  const check = (name, ok, detail) => {
    checks.push(ok);
    log(`${ok ? 'PASS' : 'FAIL'} ${name}: ${detail}`);
  };
  try {
    run = mkdtempSync(path.join(archive, 'creatorcrate-archive-qualification-'));
    const inputRoot = path.join(run, 'in');
    const workspaceRoot = path.join(run, 'work');
    mkdirSync(inputRoot);
    mkdirSync(workspaceRoot);
    log(`run directory: ${run}`);
    let started = performance.now();
    const entries = writeArchiveFixtures(inputRoot, bytes, count);
    writeFixture(path.join(inputRoot, 'side.bin'), 8 * MIB);
    log(`fixture: ${count} entries, ${bytes} bytes (alternating random and compressible) in ${(performance.now() - started).toFixed(0)} ms`);

    connection = await startNativeWorker({ executable: worker, qualifyJobs: { inputRoot, workspaceRoot, codec: true } });
    log(`started: pid ${connection.pid}, capabilities ${connection.identity.capabilities.join(', ')}`);
    let submission = 0;
    const request = (type, fields) => connection.jobRequest(type, fields);
    // The worker hands each submission its delivery owner, whose token every
    // later transition of that job must present.
    const owners = new Map();
    const submit = async (job) => {
      const accepted = await request('job_submit', { submission: ++submission, job });
      owners.set(accepted.job_id, accepted.owner);
      return accepted;
    };
    const cancel = (id) => connection.jobRequest('job_cancel', { job_id: id }, { owner: owners.get(id) });
    const roundTrips = [];
    const timed = async (call) => {
      const t = performance.now();
      try {
        return await call();
      } finally {
        roundTrips.push(performance.now() - t);
      }
    };
    const rejection = async (promise) => {
      try {
        await promise;
        return null;
      } catch (err) {
        return err.code;
      }
    };

    started = performance.now();
    const { job_id: jobId } = await submit({ kind: 'archive', project: 'qualification', format: 'cbz', entries, verify: true });
    const progress = new Set();
    let job;
    let preparedAt;
    let encodingSeen;
    let codecPeak = 0;
    let codecAnonPeak = 0;
    let workspacePeak = 0;
    let maxCodec = 0;
    const exercised = {};
    for (;;) {
      job = await timed(() => request('job_query', { job_id: jobId }));
      progress.add(job.progress.completed);
      if (['succeeded', 'failed', 'cancelled'].includes(job.state)) break;
      const engine = await timed(() => request('engine_query'));
      maxCodec = Math.max(maxCodec, engine.codec_active);
      await timed(() => connection.ping('qualification'));
      workspacePeak = Math.max(workspacePeak, treeBytes(workspaceRoot));
      for (const pid of codecChildren(connection.pid)) {
        codecPeak = Math.max(codecPeak, statusKiB(pid, 'VmHWM') ?? 0);
        codecAnonPeak = Math.max(codecAnonPeak, statusKiB(pid, 'RssAnon') ?? 0);
      }
      if (job.progress.total > 0 && job.progress.completed >= job.progress.total / 2 && preparedAt === undefined
        && job.progress.total === 2 * bytes) {
        preparedAt = performance.now();
      }
      if (preparedAt !== undefined && engine.codec_active === 1 && !encodingSeen) {
        encodingSeen = true;
        // Same worker, while it encodes: a codec waiter is cancelled, the
        // queue is filled to capacity and its queued jobs are cancelled.
        const side = await timed(() => submit({ kind: 'archive', project: 'side', format: 'zip', entries: [{ input: 'side.bin', name: 'side.jpg' }] }));
        let waiting;
        for (let i = 0; i < 2000; i++) {
          waiting = await timed(() => request('job_query', { job_id: side.job_id }));
          if (waiting.progress.total > 0 && waiting.progress.completed === waiting.progress.total / 2) break;
          await delay(2);
        }
        const summary = await timed(() => request('engine_query'));
        exercised.codecWaiting = summary.running === 2 && summary.codec_active === 1;
        await timed(() => cancel(side.job_id));
        for (let i = 0; i < 5000; i++) {
          waiting = await timed(() => request('job_query', { job_id: side.job_id }));
          if (waiting.state !== 'running') break;
          await delay(2);
        }
        exercised.waiterCancelled = waiting.state === 'cancelled';
        const queued = [];
        for (let i = 0; i < 16; i++) {
          queued.push((await timed(() => submit({ kind: 'stage_file', project: 'qualification', input: 'side.bin' }))).job_id);
        }
        exercised.capacity = (await rejection(timed(() => submit({ kind: 'stage_file', project: 'other', input: 'side.bin' })))) === 'capacity_reached';
        const cancelled = [];
        for (const id of queued) cancelled.push((await timed(() => cancel(id))).state);
        exercised.queuedCancelled = cancelled.every((state) => state === 'cancelled');
      }
      await delay(5);
    }
    const elapsed = performance.now() - started;
    const encodeMs = preparedAt === undefined ? NaN : performance.now() - preparedAt;
    const workerPeak = statusKiB(connection.pid, 'VmHWM');
    const workerAnon = statusKiB(connection.pid, 'RssAnon');
    const workerFile = statusKiB(connection.pid, 'RssFile');
    log(`job ${jobId}: ${job.state}${job.failure ? ` (${job.failure})` : ''}; progress ${job.progress.completed}/${job.progress.total}; `
      + `${progress.size} distinct progress values; ${elapsed.toFixed(0)} ms total, ${(preparedAt - started).toFixed(0)} ms preparing, `
      + `${encodeMs.toFixed(0)} ms encoding and validating (${(bytes / MIB / (encodeMs / 1000)).toFixed(1)} MiB/s)`);
    const max = Math.max(...roundTrips);
    log(`control: ${roundTrips.length} round trips during the job, max ${max.toFixed(1)} ms`);
    log(`worker: VmHWM ${workerPeak} kB, RssAnon ${workerAnon} kB, RssFile ${workerFile} kB`);
    log(`codec (sampled by this process): VmHWM ${codecPeak} kB, RssAnon peak ${codecAnonPeak} kB`);
    log(`workspace: peak observed ${workspacePeak} bytes in private files`);
    try {
      log(`container cgroup memory.peak: ${readFileSync('/sys/fs/cgroup/memory.peak', 'utf8').trim()} bytes (includes page cache and tmpfs)`);
    } catch {
      log('container cgroup memory.peak: unavailable');
    }

    // Running cancellation of a second archive while it encodes.
    const { job_id: runningId } = await submit({ kind: 'archive', project: 'qualification', format: 'zip', entries, verify: false });
    let running;
    for (let i = 0; i < 60_000; i++) {
      running = await timed(() => request('job_query', { job_id: runningId }));
      if (running.progress.total === 2 * bytes && running.progress.completed > bytes) break;
      if (['succeeded', 'failed', 'cancelled'].includes(running.state)) break;
      await delay(5);
    }
    const [runningCodec] = codecChildren(connection.pid);
    await timed(() => cancel(runningId));
    for (;;) {
      running = await timed(() => request('job_query', { job_id: runningId }));
      if (running.state !== 'running') break;
      await delay(5);
    }
    exercised.runningCancelled = running.state === 'cancelled' && runningCodec !== undefined
      && codecChildren(connection.pid).length === 0;
    const drained = await timed(() => request('engine_drain'));
    exercised.admissionClosed = drained.admission === 'draining'
      && (await rejection(submit({ kind: 'stage_file', project: 'late', input: 'side.bin' }))) === 'admission_closed';
    const finalMax = Math.max(...roundTrips);

    const leftover = readdirSync(workspaceRoot);
    const stderr = connection.diagnostics().stderr;
    const reaped = [...stderr.matchAll(/codec (zip_\w+) pid (\d+): (.*?), reaped; peak rss (\S+)/g)];
    for (const [, operation, pid, status, rss] of reaped) log(`codec run: ${operation} pid ${pid} ${status}, reaped, peak rss ${rss} kB (worker-sampled)`);
    const exit = await connection.close();
    log(`shutdown: exit status ${exit.code}, signal ${exit.signal ?? 'none'}, escalation ${exit.escalation}`);

    // Prepared input and archive of the main job (see archive::output_limit),
    // plus the 8 MiB side job that may overlap it.
    const payloadBound = 2 * bytes + bytes / 2048 + count * 4096 + 64 * 1024 + MIB + 32 * MIB;
    check('archive job', job.state === 'succeeded' && job.progress.completed === 2 * bytes, `${job.state}, verified CRC-32, names, order, sizes and metadata of ${count} entries`);
    check('control responsiveness', finalMax < CONTROL_THRESHOLD_MS, `max ${finalMax.toFixed(1)} ms over ${roundTrips.length} round trips`);
    check('worker memory', workerPeak !== null && workerPeak < ARCHIVE_WORKER_PEAK_KIB, `VmHWM ${workerPeak} kB`);
    check('codec memory', codecPeak > 0 && codecPeak < ARCHIVE_CODEC_PEAK_KIB, `VmHWM ${codecPeak} kB for a ${bytes}-byte payload`);
    check('one codec at a time', maxCodec <= 1 && exercised.codecWaiting === true, `max codec_active ${maxCodec}; waiter observed: ${exercised.codecWaiting}`);
    check('codec waiter cancelled', exercised.waiterCancelled === true, String(exercised.waiterCancelled));
    check('capacity rejection', exercised.capacity === true, String(exercised.capacity));
    check('queued cancellation', exercised.queuedCancelled === true, String(exercised.queuedCancelled));
    check('running cancellation', exercised.runningCancelled === true, `codec ${runningCodec} gone after cancel: ${exercised.runningCancelled}`);
    check('admission closure', exercised.admissionClosed === true, String(exercised.admissionClosed));
    check('workspace bound', workspacePeak > 0 && workspacePeak <= payloadBound, `peak ${workspacePeak} <= ${payloadBound}`);
    check('codec exits confirmed', reaped.length >= 2 && reaped.every(([, , pid]) => !codecChildren(connection.pid).includes(Number(pid))),
      `${reaped.length} codec runs reaped`);
    check('owned cleanup', leftover.length === 0, leftover.length === 0 ? 'workspace root empty' : leftover.join(', '));
    check('clean shutdown', exit.code === 0 && exit.signal === null && exit.escalation === 'none', `exit ${exit.code}`);
    passed = checks.every(Boolean);
  } catch (err) {
    log(`error: ${err.code ? `${err.code}: ` : ''}${err.message}`);
    printDiagnostics(log, err.diagnostics ?? connection?.diagnostics());
    if (connection) await connection.close().catch(() => {});
  }
  if (run) {
    try {
      rmSync(run, { recursive: true, force: true });
      log(`cleanup: removed ${run}`);
    } catch (err) {
      passed = false;
      log(`cleanup: could not remove ${run}: ${err.message}`);
    }
  }
  log(`RESULT: ${passed ? 'PASS' : 'FAIL'}`);
  return passed;
}

// The representative mixed Watermark cases: [source width, height, format,
// EXIF orientation, rendition format, max dimension]. Stored dimensions; the
// 6000x4000 orientation-6 JPEG is a 4000x6000 portrait. One option set
// applies to a whole batch, as in production.
const WATERMARK_CASES = Object.freeze([
  [6000, 4000, 'jpeg', null, 'jpeg', null],
  [6000, 4000, 'jpeg', 6, 'webp', 2048],
  [4096, 4096, 'png', null, 'png', null],
  [2560, 1440, 'webp', null, 'jpeg', 1100],
  [3000, 5000, 'png', null, 'webp', null],
  [7680, 4320, 'jpeg', null, 'png', 3840],
]);
const WATERMARK_OPTIONS = Object.freeze({ position: 'br', opacity: 0.65, scale: 0.25, quality: 88 });

// Gaussian noise over a gradient, so encoded sizes are photographic rather
// than trivially compressible and every decode does real work.
async function writeImage(sharp, file, width, height, format, orientation) {
  const gradient = await sharp({
    create: { width: 2, height: 2, channels: 3, background: '#000' },
  }).raw().toBuffer();
  gradient.set([30, 60, 200, 220, 40, 90, 90, 200, 60, 240, 230, 210]);
  const noise = await sharp({
    create: { width, height, channels: 3, noise: { type: 'gaussian', mean: 0, sigma: 24 } },
  }).raw().toBuffer();
  let image = sharp(gradient, { raw: { width: 2, height: 2, channels: 3 } })
    .resize(width, height, { kernel: 'linear' })
    .composite([{ input: noise, raw: { width, height, channels: 3 }, blend: 'add' }]);
  image = format === 'png' ? image.png() : format === 'jpeg' ? image.jpeg({ quality: 92 }) : image.webp({ quality: 90 });
  if (orientation) image = image.withMetadata({ orientation });
  await image.toFile(file);
}

async function writeWatermark(sharp, file) {
  const text = Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="900" height="300">'
    + '<rect x="60" y="60" width="780" height="180" rx="40" fill="rgba(255,255,255,0.85)"/>'
    + '<rect x="120" y="110" width="660" height="80" fill="rgba(200,30,60,0.9)"/></svg>');
  await sharp(text).png().toFile(file);
}

export async function qualifyWatermark({
  worker, watermark: base, images: count = DEFAULT_WATERMARK_IMAGES, megapixels, log = console.log,
} = {}) {
  log(`executable: ${worker ?? `${bundledWorkerPath()} (bundled)`}`);
  let run;
  let connection;
  let passed = false;
  const checks = [];
  const check = (name, ok, detail) => {
    checks.push(ok);
    log(`${ok ? 'PASS' : 'FAIL'} ${name}: ${detail}`);
  };
  try {
    const [{ default: sharp }, engine] = await Promise.all([import('sharp'), import('../services/watermark-engine.js')]);
    run = mkdtempSync(path.join(base, 'creatorcrate-watermark-qualification-'));
    const inputRoot = path.join(run, 'in');
    const workspaceRoot = path.join(run, 'work');
    mkdirSync(inputRoot);
    mkdirSync(workspaceRoot);
    log(`run directory: ${run}`);
    log(`sharp ${sharp.versions.sharp}, libvips ${sharp.versions.vips}, ${process.version}`);

    let cases = WATERMARK_CASES;
    if (megapixels !== undefined) {
      const width = Math.round(Math.sqrt(megapixels * 1e6 * 1.5));
      cases = [[width, Math.round(width / 1.5), 'jpeg', null, 'jpeg', null]];
    }
    let started = performance.now();
    await writeWatermark(sharp, path.join(inputRoot, 'watermark.png'));
    const watermarkBytes = readFileSync(path.join(inputRoot, 'watermark.png'));
    const specs = [];
    for (const [index, [width, height, format, orientation, output, maxDimension]] of cases.entries()) {
      const input = `sources/${index + 1}-${width}x${height}${orientation ? `-o${orientation}` : ''}.${format === 'jpeg' ? 'jpg' : format}`;
      const file = path.join(inputRoot, input);
      mkdirSync(path.dirname(file), { recursive: true });
      await writeImage(sharp, file, width, height, format, orientation);
      specs.push({ input, width, height, format, orientation, output, maxDimension, bytes: statSync(file).size });
    }
    log(`fixture: watermark 900x300 PNG ${watermarkBytes.length} bytes; ${specs.length} sources in ${(performance.now() - started).toFixed(0)} ms`);
    log(`options: ${JSON.stringify(WATERMARK_OPTIONS)}`);

    // What every rendition must be: the existing renderer's output with the
    // application's own Sharp settings, decoded. Production prepares the
    // watermark once per batch, as the worker does.
    started = performance.now();
    const options = engine.normalizeWatermarkOptions(WATERMARK_OPTIONS, { requireOutputCategory: false });
    const prepared = await engine.prepareWatermark(watermarkBytes, sharp, options.trimWatermark);
    const preparedBytes = prepared.buffer.length;
    for (const spec of specs) {
      const source = readFileSync(path.join(inputRoot, spec.input));
      const rendered = await engine.renderWatermarkedImage({
        baseInput: source, watermarkInput: prepared, options: { ...options, maxDimension: spec.maxDimension }, outputFormat: spec.output,
      });
      const metadata = await sharp(rendered.buffer).metadata();
      const { data, info } = await sharp(rendered.buffer).raw().toBuffer({ resolveWithObject: true });
      spec.expect = {
        width: info.width, height: info.height, channels: info.channels,
        pixels: createHash('sha256').update(data).digest('hex'),
        exif: metadata.exif !== undefined, icc: metadata.icc !== undefined,
      };
      spec.outputBytes = rendered.buffer.length;
      const pixels = spec.orientation ? `${spec.height}x${spec.width}` : `${spec.width}x${spec.height}`;
      log(`case ${spec.input}: ${spec.format} ${pixels} (${((spec.width * spec.height) / 1e6).toFixed(1)} MP decoded), ${spec.bytes} bytes `
        + `-> ${spec.output} ${info.width}x${info.height}${spec.maxDimension ? ` (max ${spec.maxDimension})` : ''}, ${spec.outputBytes} bytes`);
    }
    log(`reference renditions by the existing renderer in ${(performance.now() - started).toFixed(0)} ms`);
    const batch = Array.from({ length: count }, (_, index) => specs[index % specs.length]);
    const largestPixels = Math.max(...specs.map((spec) => spec.width * spec.height));
    const codecLimitKiB = WATERMARK_CODEC_BASE_KIB + Math.ceil((WATERMARK_CODEC_BYTES_PER_PIXEL * largestPixels) / 1024);
    const privateBound = watermarkBytes.length + 2 * preparedBytes + Math.max(...specs.map((spec) => spec.bytes))
      + Math.max(...specs.map((spec) => spec.outputBytes)) + 3 * 64 * 1024;
    log(`batch: ${count} renditions; largest source ${largestPixels} pixels; ${batch.reduce((sum, spec) => sum + spec.bytes, 0)} source bytes in total`);
    log(`thresholds: control < ${CONTROL_THRESHOLD_MS} ms; worker VmHWM < ${WATERMARK_WORKER_PEAK_KIB} kB; codec VmHWM < ${codecLimitKiB} kB `
      + `(${WATERMARK_CODEC_BASE_KIB} kB + ${WATERMARK_CODEC_BYTES_PER_PIXEL} B x ${largestPixels} pixels); `
      + `private bytes <= ${privateBound} (one rendition at a time); zero leftover workspaces and codec processes`);

    writeFixture(path.join(inputRoot, 'side.bin'), 8 * MIB);
    connection = await startNativeWorker({
      executable: worker, stderrLimitBytes: 1024 * 1024, qualifyJobs: { inputRoot, workspaceRoot, codec: true },
    });
    log(`started: pid ${connection.pid}, capabilities ${connection.identity.capabilities.join(', ')}`);
    let submission = 0;
    const request = (type, fields) => connection.jobRequest(type, fields);
    // The worker hands each submission its delivery owner, whose token every
    // later transition of that job must present.
    const owners = new Map();
    const submit = async (job) => {
      const accepted = await request('job_submit', { submission: ++submission, job });
      owners.set(accepted.job_id, accepted.owner);
      return accepted;
    };
    const cancel = (id) => connection.jobRequest('job_cancel', { job_id: id }, { owner: owners.get(id) });
    const roundTrips = [];
    const timed = async (call) => {
      const t = performance.now();
      try {
        return await call();
      } finally {
        roundTrips.push(performance.now() - t);
      }
    };
    const rejection = async (promise) => {
      try {
        await promise;
        return null;
      } catch (err) {
        return err.code;
      }
    };
    const terminal = (job) => ['succeeded', 'failed', 'cancelled'].includes(job.state);
    const images = batch.map((spec) => ({ input: spec.input, format: spec.output, max_dimension: spec.maxDimension, expect: spec.expect }));
    const watermarkJob = (project, renditions) => ({
      kind: 'watermark', project, watermark: 'watermark.png', options: WATERMARK_OPTIONS, images: renditions,
    });

    let maxCodec = 0;
    let maxChildren = 0;
    let codecPeak = 0;
    let codecAnonPeak = 0;
    let workspacePeak = 0;
    const exercised = {};
    const progress = [];
    const sample = async () => {
      const summary = await timed(() => request('engine_query'));
      maxCodec = Math.max(maxCodec, summary.codec_active);
      const children = codecChildren(connection.pid);
      maxChildren = Math.max(maxChildren, children.length);
      for (const pid of children) {
        codecPeak = Math.max(codecPeak, statusKiB(pid, 'VmHWM') ?? 0);
        codecAnonPeak = Math.max(codecAnonPeak, statusKiB(pid, 'RssAnon') ?? 0);
      }
      workspacePeak = Math.max(workspacePeak, treeBytes(workspaceRoot));
      return summary;
    };

    started = performance.now();
    const { job_id: jobId } = await timed(() => submit(watermarkJob('qualification', images)));
    let job;
    for (;;) {
      job = await timed(() => request('job_query', { job_id: jobId }));
      progress.push(job.progress.completed);
      if (terminal(job)) break;
      await sample();
      await timed(() => connection.ping('qualification'));
      if (!exercised.contention && job.state === 'running' && job.progress.completed >= 1) {
        exercised.contention = true;
        // Same worker, while it renders: a small Archive job in another
        // project shares the codec grant and completes between renditions;
        // a second Watermark job is cancelled while it waits or runs; the
        // queue is filled to capacity and its queued jobs are cancelled.
        const side = await timed(() => submit({ kind: 'archive', project: 'side', format: 'zip', entries: [{ input: 'side.bin', name: 'side.jpg' }], verify: true }));
        let sideJob;
        do {
          await sample();
          sideJob = await timed(() => request('job_query', { job_id: side.job_id }));
          await delay(5);
        } while (!terminal(sideJob));
        exercised.archiveBetweenRenditions = sideJob.state === 'succeeded';
        const waiter = await timed(() => submit(watermarkJob('side', [images[0]])));
        let waiting;
        for (let i = 0; i < 2000; i++) {
          waiting = await timed(() => request('job_query', { job_id: waiter.job_id }));
          if (waiting.state === 'running') break;
          await delay(2);
        }
        const summary = await sample();
        exercised.waiterObserved = summary.running === 2 && summary.codec_active === 1 && waiting.progress.completed === 0;
        await timed(() => cancel(waiter.job_id));
        do {
          waiting = await timed(() => request('job_query', { job_id: waiter.job_id }));
          await delay(2);
        } while (!terminal(waiting));
        exercised.waiterCancelled = waiting.state === 'cancelled';
        const queued = [];
        for (let i = 0; i < 16; i++) {
          queued.push((await timed(() => submit({ kind: 'stage_file', project: 'qualification', input: 'side.bin' }))).job_id);
        }
        exercised.capacity = (await rejection(timed(() => submit({ kind: 'stage_file', project: 'other', input: 'side.bin' })))) === 'capacity_reached';
        const cancelled = [];
        for (const id of queued) cancelled.push((await timed(() => cancel(id))).state);
        exercised.queuedCancelled = cancelled.every((state) => state === 'cancelled');
      }
      await delay(5);
    }
    const elapsed = performance.now() - started;
    const workerPeak = statusKiB(connection.pid, 'VmHWM');
    const workerAnon = statusKiB(connection.pid, 'RssAnon');
    const workerFile = statusKiB(connection.pid, 'RssFile');
    log(`job ${jobId}: ${job.state}${job.failure ? ` (${job.failure})` : ''}; progress ${job.progress.completed}/${job.progress.total}`);
    const monotonic = progress.every((value, i) => i === 0 || value >= progress[i - 1]);
    const distinct = new Set(progress).size;
    const stderr = connection.diagnostics().stderr;
    const rendered = [...stderr.matchAll(/watermark: image (\d+)\/(\d+) (\S+): (\w+) (\d+)x(\d+) ch(\d+), (\d+) input bytes prepared, (\d+) output bytes, rendered in (\d+) ms, render peak rss (\S+)(?: kB)?, pixels ([0-9a-f]{64})/g)]
      .map(([, n, of, input, format, width, height, channels, inputBytes, outputBytes, ms, rss, pixels]) => ({
        n: Number(n), of: Number(of), input, format, width: Number(width), height: Number(height), channels: Number(channels),
        inputBytes: Number(inputBytes), outputBytes: Number(outputBytes), ms: Number(ms), rss, pixels,
      }))
      // The side waiter, if it rendered at all, is a batch of one.
      .filter((item) => item.of === count);
    const batchLines = [...stderr.matchAll(/watermark: (\d+) images rendered and validated in (\d+) ms; (\d+) private input bytes, (\d+) output bytes, peak (\d+) private bytes, render codec peak rss (\d+) kB/g)];
    const reportedPrivatePeak = Math.max(0, ...batchLines.map((line) => Number(line[5])));
    const outputTotal = rendered.reduce((sum, item) => sum + item.outputBytes, 0);
    const inputTotal = rendered.reduce((sum, item) => sum + item.inputBytes, 0);
    const renderMs = rendered.reduce((sum, item) => sum + item.ms, 0);
    const decodedMp = batch.reduce((sum, spec) => sum + spec.width * spec.height, 0) / 1e6;
    for (const item of rendered) {
      log(`rendition: ${item.input} -> ${item.format} ${item.width}x${item.height}, ${item.inputBytes} private input bytes, ${item.outputBytes} output bytes, `
        + `${item.ms} ms, render codec peak rss ${item.rss} kB (worker-sampled)`);
    }
    log(`batch: ${(elapsed / 1000).toFixed(1)} s total; ${rendered.length} renditions; ${(renderMs / Math.max(1, rendered.length)).toFixed(0)} ms mean render; `
      + `${(rendered.length / (elapsed / 1000)).toFixed(2)} images/s, ${(decodedMp / (elapsed / 1000)).toFixed(1)} decoded MP/s, `
      + `${(outputTotal / MIB / (elapsed / 1000)).toFixed(1)} MiB/s encoded output`);
    log(`private bytes: ${inputTotal} prepared input, ${outputTotal} output, largest output ${Math.max(0, ...rendered.map((item) => item.outputBytes))}; `
      + `peak ${reportedPrivatePeak} (worker), ${workspacePeak} (sampled)`);
    log(`worker: VmHWM ${workerPeak} kB, RssAnon ${workerAnon} kB, RssFile ${workerFile} kB`);
    log(`codec (sampled by this process): VmHWM ${codecPeak} kB, RssAnon peak ${codecAnonPeak} kB`);
    try {
      log(`container cgroup memory.peak: ${readFileSync('/sys/fs/cgroup/memory.peak', 'utf8').trim()} bytes (includes page cache and tmpfs)`);
      const stat = readFileSync('/sys/fs/cgroup/memory.stat', 'utf8');
      const field = (name) => stat.match(new RegExp(`^${name} (\\d+)$`, 'm'))?.[1];
      log(`container cgroup now: anon ${field('anon')} bytes, file ${field('file')} bytes, shmem ${field('shmem')} bytes`);
    } catch {
      log('container cgroup memory: unavailable');
    }

    // Running cancellation while a rendition is active, and cancellation
    // between renditions, of further batches.
    const repeat = (n) => Array.from({ length: n }, (_, index) => images[index % images.length]);
    const { job_id: activeId } = await submit(watermarkJob('qualification', repeat(4)));
    let renderPid;
    for (let i = 0; i < 120_000 && renderPid === undefined; i++) {
      [renderPid] = codecChildren(connection.pid).filter((pid) => readFileSync(`/proc/${pid}/cmdline`, 'utf8').includes('watermark_render'));
      if (renderPid === undefined) await delay(1);
    }
    await timed(() => cancel(activeId));
    let active;
    do {
      active = await timed(() => request('job_query', { job_id: activeId }));
      await delay(5);
    } while (!terminal(active));
    exercised.activeCancelled = active.state === 'cancelled' && renderPid !== undefined && codecChildren(connection.pid).length === 0
      && new RegExp(`codec watermark_render pid ${renderPid}: was terminated by signal 9, reaped; .*; stopped`).test(connection.diagnostics().stderr);

    const before = (connection.diagnostics().stderr.match(/watermark: image /g) ?? []).length;
    const { job_id: betweenId } = await submit(watermarkJob('qualification', repeat(4)));
    let between;
    do {
      between = await timed(() => request('job_query', { job_id: betweenId }));
      await delay(2);
    } while (!terminal(between) && between.progress.completed < 2);
    await timed(() => cancel(betweenId));
    do {
      between = await timed(() => request('job_query', { job_id: betweenId }));
      await delay(5);
    } while (!terminal(between));
    const after = (connection.diagnostics().stderr.match(/watermark: image /g) ?? []).length;
    exercised.betweenCancelled = between.state === 'cancelled' && after - before >= 1 && after - before < 4;

    const drained = await timed(() => request('engine_drain'));
    exercised.admissionClosed = drained.admission === 'draining'
      && (await rejection(submit({ kind: 'stage_file', project: 'late', input: 'side.bin' }))) === 'admission_closed';
    const finalMax = Math.max(...roundTrips);
    const leftover = readdirSync(workspaceRoot);
    const reaped = [...connection.diagnostics().stderr.matchAll(/codec (\w+) pid (\d+): (.*?), reaped; peak rss (\S+)/g)];
    for (const [, operation, pid, status, rss] of reaped) log(`codec run: ${operation} pid ${pid} ${status}, reaped, peak rss ${rss} kB (worker-sampled)`);
    const exit = await connection.close();
    log(`shutdown: exit status ${exit.code}, signal ${exit.signal ?? 'none'}, escalation ${exit.escalation}`);

    const expectedOrder = batch.map((spec) => spec.input);
    const parity = rendered.length >= count
      && rendered.slice(0, count).every((item, index) => item.input === expectedOrder[index] && item.pixels === batch[index].expect.pixels
        && item.width === batch[index].expect.width && item.height === batch[index].expect.height);
    const formats = new Set(rendered.slice(0, count).map((item) => item.format));
    const workerRenderPeak = Math.max(0, ...rendered.map((item) => Number.parseInt(item.rss, 10) || 0));
    check('watermark batch', job.state === 'succeeded' && job.progress.completed === job.progress.total && job.progress.total === count + 1,
      `${job.state}; every rendition decoded from its closed stage and matched the existing renderer`);
    check('rendering parity and order', parity, `${count} renditions in request order with the reference pixel digests and sizes`);
    check('formats', megapixels !== undefined || ['png', 'jpeg', 'webp'].every((format) => formats.has(format)), [...formats].join(', '));
    check('progress', monotonic && distinct > 2, `monotonic; ${distinct} distinct values`);
    check('control responsiveness', finalMax < CONTROL_THRESHOLD_MS, `max ${finalMax.toFixed(1)} ms over ${roundTrips.length} round trips`);
    check('worker memory', workerPeak !== null && workerPeak < WATERMARK_WORKER_PEAK_KIB, `VmHWM ${workerPeak} kB`);
    check('codec memory', codecPeak > 0 && codecPeak < codecLimitKiB && workerRenderPeak < codecLimitKiB,
      `VmHWM ${codecPeak} kB sampled here, ${workerRenderPeak} kB worker-sampled, limit ${codecLimitKiB} kB`);
    // The worker accounts each job's own private bytes. The workspace root
    // also holds, while they overlap the batch, the side Archive job (its
    // prepared input and archive; see archive::output_limit) and the side
    // Watermark job (at most one rendition of the same images).
    const sideBound = 2 * 8 * MIB + (8 * MIB) / 2048 + 4096 + 64 * 1024 + MIB + privateBound;
    check('private bytes', reportedPrivatePeak > 0 && reportedPrivatePeak <= privateBound
      && workspacePeak > 0 && workspacePeak <= privateBound + sideBound,
      `batch job peak ${reportedPrivatePeak} <= ${privateBound}, independent of batch length; `
      + `workspace root sampled peak ${workspacePeak} <= ${privateBound + sideBound} with the side jobs`);
    check('one codec at a time', maxCodec <= 1 && maxChildren <= 1, `max codec_active ${maxCodec}, max live codec processes ${maxChildren}`);
    check('shared codec grant', exercised.archiveBetweenRenditions === true, `Archive job beside the batch: ${exercised.archiveBetweenRenditions}`);
    check('codec waiter cancelled', exercised.waiterCancelled === true, `cancelled: ${exercised.waiterCancelled}; observed waiting: ${exercised.waiterObserved}`);
    check('capacity rejection', exercised.capacity === true, String(exercised.capacity));
    check('queued cancellation', exercised.queuedCancelled === true, String(exercised.queuedCancelled));
    check('active rendition cancelled', exercised.activeCancelled === true, `codec ${renderPid} killed and reaped: ${exercised.activeCancelled}`);
    check('cancellation between renditions', exercised.betweenCancelled === true, `${after - before} of 4 renditions completed before the stop took effect`);
    check('admission closure', exercised.admissionClosed === true, String(exercised.admissionClosed));
    check('codec exits confirmed', reaped.length > 2 * count && reaped.every(([, , pid]) => !codecChildren(connection.pid).includes(Number(pid))),
      `${reaped.length} codec runs reaped`);
    check('owned cleanup', leftover.length === 0, leftover.length === 0 ? 'workspace root empty' : leftover.join(', '));
    check('clean shutdown', exit.code === 0 && exit.signal === null && exit.escalation === 'none', `exit ${exit.code}`);
    passed = checks.every(Boolean);
  } catch (err) {
    log(`error: ${err.code ? `${err.code}: ` : ''}${err.message}`);
    printDiagnostics(log, err.diagnostics ?? connection?.diagnostics());
    if (connection) await connection.close().catch(() => {});
  }
  if (run) {
    try {
      rmSync(run, { recursive: true, force: true });
      log(`cleanup: removed ${run}`);
    } catch (err) {
      passed = false;
      log(`cleanup: could not remove ${run}: ${err.message}`);
    }
  }
  log(`RESULT: ${passed ? 'PASS' : 'FAIL'}`);
  return passed;
}

if (invokedAsMain()) {
  const args = parseArgs(process.argv.slice(2));
  if (!args) {
    console.error(USAGE);
    process.exitCode = 2;
  } else if (args.staging !== undefined) {
    process.exitCode = (await qualifyStaging(args)) ? 0 : 1;
  } else if (args.archive !== undefined) {
    process.exitCode = (await qualifyArchive(args)) ? 0 : 1;
  } else if (args.watermark !== undefined) {
    process.exitCode = (await qualifyWatermark(args)) ? 0 : 1;
  } else {
    process.exitCode = (await qualifyWorker(args)) ? 0 : 1;
  }
}
