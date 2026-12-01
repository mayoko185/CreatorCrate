// Blocked-SMB qualification probe. Runs inside the disposable worker container
// started by smb-qualify.sh, as uid 1000, and drives the real worker through
// the existing supervisor, on one control connection per session:
//
//   /in        local tmpfs input root, with the CIFS share mounted at /in/smb
//   /ws        local tmpfs workspace root
//   /ctl       read-only directory the host writes pause/resume acknowledgements to
//
// The host pauses the disposable Samba server when this probe prints
// "QUAL-PAUSE <n>" and resumes it on "QUAL-RESUME <n>", acknowledging each by
// creating /ctl/paused-<n> or /ctl/resumed-<n>. The SMB inputs were created
// server-side before the share was mounted, so opening one needs the server.
//
// Session 1: blocked input preparation, same-worker control, capacity,
// project conflict, queued and running cancellation, resume and settlement;
// then shutdown during a blocked operation with orderly exit once resumed.
// Session 2: forced termination during a blocked operation.
//
// Ends with "QUAL-RESULT PASS|FAIL"; exit status 0 only if every check passed.
import {
  closeSync, mkdirSync, openSync, readFileSync, readdirSync, readlinkSync, readSync, rmSync, statfsSync, writeFileSync, writeSync,
} from 'node:fs';
import { randomFillSync } from 'node:crypto';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { startNativeWorker } from '/opt/cc/src/native/worker-supervisor.js';

const WORKER = '/work/worker';
const IN = '/in';
const WS = '/ws';
const CONTROL_THRESHOLD_MS = 500; // the accepted Stage 02 qualification reference
const SMB2_MAGIC = 0xfe534d42;
const TMPFS_MAGIC = 0x01021994;
const SYSCALLS = { 0: 'read', 17: 'pread64', 2: 'open', 257: 'openat', 437: 'openat2', 258: 'mkdirat', 262: 'newfstatat', 332: 'statx', 4: 'stat', 6: 'lstat' };
const PATH_ARG = new Set([257, 437, 258, 262, 332]);

const checks = [];
function check(name, ok, detail = '') {
  checks.push({ name, ok });
  console.log(`[${ok ? 'PASS' : 'FAIL'}] ${name}${detail ? `: ${detail}` : ''}`);
  return ok;
}
const log = (line) => console.log(`  ${line}`);

async function hostStep(kind, n) {
  console.log(`QUAL-${kind} ${n}`);
  const ack = `/ctl/${kind === 'PAUSE' ? 'paused' : 'resumed'}-${n}`;
  const deadline = Date.now() + 120_000;
  for (;;) {
    try { readFileSync(ack); break; } catch { /* not yet */ }
    if (Date.now() > deadline) throw new Error(`host did not acknowledge ${kind} ${n}`);
    await delay(50);
  }
  log(`host acknowledged ${kind.toLowerCase()} ${n}`);
}

function writeRandom(file, bytes) {
  mkdirSync(path.dirname(file), { recursive: true });
  const fd = openSync(file, 'wx');
  const block = Buffer.allocUnsafe(1 << 20);
  for (let done = 0; done < bytes;) {
    const n = Math.min(block.length, bytes - done);
    randomFillSync(block, 0, n);
    for (let w = 0; w < n;) w += writeSync(fd, block, w, n - w);
    done += n;
  }
  closeSync(fd);
}

function procState(pid) {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
    return stat.slice(stat.lastIndexOf(')') + 2).split(' ')[0];
  } catch {
    return 'gone';
  }
}

// Reads a NUL-terminated string from the worker's memory; permitted because
// this process is the worker's parent.
function readString(pid, address) {
  const fd = openSync(`/proc/${pid}/mem`, 'r');
  try {
    const buf = Buffer.alloc(512);
    const n = readSync(fd, buf, 0, buf.length, address);
    const end = buf.subarray(0, n).indexOf(0);
    return buf.subarray(0, end < 0 ? n : end).toString('utf8');
  } finally {
    closeSync(fd);
  }
}

function threadEvidence(pid) {
  const threads = [];
  for (const tid of readdirSync(`/proc/${pid}/task`)) {
    const base = `/proc/${pid}/task/${tid}`;
    const t = { tid: Number(tid) };
    try {
      t.comm = readFileSync(`${base}/comm`, 'utf8').trim();
      t.state = procState(`${pid}/task/${tid}`);
      t.wchan = readFileSync(`${base}/wchan`, 'utf8').trim();
      const fields = readFileSync(`${base}/syscall`, 'utf8').trim().split(' ');
      t.syscallNr = Number(fields[0]);
      t.syscall = SYSCALLS[t.syscallNr] ?? `nr ${fields[0]}`;
      const args = fields.slice(1, 7).map((a) => Number(BigInt(a)));
      t.args = args;
      try { t.dirfd = readlinkSync(`/proc/${pid}/fd/${args[0]}`); } catch { t.dirfd = undefined; }
      if (PATH_ARG.has(t.syscallNr)) {
        try { t.path = readString(pid, args[1]); } catch (err) { t.path = `unreadable (${err.code})`; }
      }
      try { t.stack = readFileSync(`${base}/stack`, 'utf8').trim().replace(/\n/g, ' | '); } catch (err) { t.stack = `unavailable (${err.code})`; }
    } catch (err) {
      t.error = err.code ?? err.message;
    }
    threads.push(t);
  }
  return threads;
}

function describeThread(t) {
  return `tid ${t.tid} comm ${t.comm} state ${t.state} wchan ${t.wchan} syscall ${t.syscall}`
    + `${t.dirfd ? ` dirfd->${t.dirfd}` : ''}${t.path !== undefined ? ` path "${t.path}"` : ''}; stack ${t.stack}`;
}

async function blockedOn(pid, input, timeoutMs = 15_000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    // Thread names are creatorcrate-job-N; the kernel truncates comm to 15 bytes.
    const found = threadEvidence(pid).find((t) => t.state === 'D' && t.comm?.startsWith('creatorcrate-jo')
      && ((t.path ?? '').includes(input) || (t.dirfd ?? '').includes(input)));
    if (found) return found;
    if (Date.now() > deadline) {
      for (const t of threadEvidence(pid)) log(`thread: ${describeThread(t)}`);
      return null;
    }
    await delay(100);
  }
}

let maxControl = 0;
let controlCount = 0;
async function timed(label, fn) {
  const started = performance.now();
  const result = await fn();
  const ms = performance.now() - started;
  maxControl = Math.max(maxControl, ms);
  controlCount += 1;
  if (ms > CONTROL_THRESHOLD_MS) log(`slow control ${label}: ${ms.toFixed(1)} ms`);
  return result;
}
async function rejectionCode(promise) {
  try { await promise; return null; } catch (err) { return err.code; }
}

let submission = 0;
function session(worker) {
  const req = (type, fields = {}) => timed(type, () => worker.jobRequest(type, fields));
  const submit = (job) => req('job_submit', { submission: ++submission, job });
  const query = (id) => req('job_query', { job_id: id });
  async function until(id, predicate, what, timeoutMs = 120_000) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const job = await query(id);
      if (predicate(job)) return job;
      if (Date.now() > deadline) throw new Error(`job ${id} never became ${what}: ${JSON.stringify(job)}`);
      await delay(20);
    }
  }
  const terminal = (job) => ['succeeded', 'failed', 'cancelled'].includes(job.state);
  return { req, submit, query, until, terminal };
}
const archive = (project, input, name = 'entry.jpg') => ({ kind: 'archive', project, format: 'zip', entries: [{ input, name }], verify: true });
const codecLines = (worker, op) => (worker.diagnostics().stderr.match(new RegExp(`codec ${op} pid \\d+`, 'g')) ?? []).length;

async function main() {
  check('input root is local tmpfs', statfsSync(IN).type === TMPFS_MAGIC, `f_type 0x${statfsSync(IN).type.toString(16)}`);
  check('workspace root is local tmpfs', statfsSync(WS).type === TMPFS_MAGIC, `f_type 0x${statfsSync(WS).type.toString(16)}`);
  check('/in/smb is the CIFS share (smb2)', statfsSync(`${IN}/smb`).type === SMB2_MAGIC, `f_type 0x${statfsSync(`${IN}/smb`).type.toString(16)}`);
  log(`mount: ${readFileSync('/proc/self/mounts', 'utf8').split('\n').filter((l) => l.includes(' /in/smb ')).join('').replace(/,?(password|pass)=[^,\s]*/g, '')}`);
  log(`ptrace_scope: ${(() => { try { return readFileSync('/proc/sys/kernel/yama/ptrace_scope', 'utf8').trim(); } catch { return 'n/a'; } })()}`);
  writeRandom(`${IN}/local/b.bin`, 32 << 20);
  writeFileSync(`${IN}/local/small.bin`, 'small');

  // ---------------------------------------------------------------- session 1
  console.log('== session 1: blocked input preparation, control, cancellation, shutdown');
  const w = await startNativeWorker({
    executable: WORKER, gracefulExitTimeoutMs: 120_000, terminateTimeoutMs: 5000, killTimeoutMs: 5000,
    qualifyJobs: { inputRoot: IN, workspaceRoot: WS, codec: true },
  });
  log(`worker pid ${w.pid}`);
  const s = session(w);
  check('ping before the block', (await timed('ping', () => w.ping('before'))).payload === 'before');

  await hostStep('PAUSE', 1);
  const pausedAt = performance.now();
  const { job_id: a } = await s.submit(archive('smb', 'smb/blocked/a.bin'));
  log(`job A ${a}: archive of smb/blocked/a.bin, project smb`);
  const blocked = await blockedOn(w.pid, 'blocked/a.bin');
  check('job A execution thread is blocked in the kernel on its CIFS input', blocked !== null, blocked ? describeThread(blocked) : 'no D-state thread found');
  if (!blocked) throw new Error('no genuine blocked operation');
  const jobA = await s.query(a);
  check('job A is running with no progress', jobA.state === 'running' && jobA.progress.completed === 0, JSON.stringify(jobA));

  // Same worker, same connection, while A is blocked.
  check('ping while blocked', (await timed('ping', () => w.ping('blocked'))).payload === 'blocked');
  let engine = await s.req('engine_query');
  check('engine: one running job, no codec held by blocked preparation', engine.running === 1 && engine.codec_active === 0, JSON.stringify(engine));
  const { job_id: b } = await s.submit(archive('local', 'local/b.bin', 'b.jpg'));
  let codecSeen = 0;
  for (;;) {
    const job = await s.query(b);
    engine = await s.req('engine_query');
    codecSeen = Math.max(codecSeen, engine.codec_active);
    if (s.terminal(job)) {
      check('job B (local input, other project) used the free slot and the codec and succeeded while A stayed blocked',
        job.state === 'succeeded' && codecSeen === 1, `B ${job.state}, codec_active seen ${codecSeen}`);
      break;
    }
    await delay(20);
  }
  const stillA = threadEvidence(w.pid).find((t) => t.tid === blocked.tid);
  check('job A thread still blocked after B', stillA?.state === 'D', stillA ? describeThread(stillA) : 'thread gone');
  check('job A still running', (await s.query(a)).state === 'running');

  const { job_id: c } = await s.submit(archive('smb', 'local/small.bin'));
  check('job C (same project smb) waits for the held project grant', (await s.query(c)).state === 'queued');
  const fillers = [c];
  for (let i = 0; i < 15; i++) fillers.push((await s.submit(archive('smb', 'local/small.bin'))).job_id);
  engine = await s.req('engine_query');
  check('queue filled to 16 waiting jobs', engine.queued === 16 && engine.running === 1, JSON.stringify(engine));
  check('admission capacity rejection while blocked', (await rejectionCode(s.submit(archive('other', 'local/small.bin')))) === 'capacity_reached');
  const cancelled = [];
  for (const id of fillers) cancelled.push((await s.req('job_cancel', { job_id: id })).state);
  check('queued cancellation while blocked', cancelled.every((st) => st === 'cancelled'), `${cancelled.length} cancelled`);

  const stop = await s.req('job_cancel', { job_id: a });
  check('running cancellation of the blocked job is accepted, not reported as done', stop.state === 'running' && stop.stop_requested === true, JSON.stringify(stop));
  const { job_id: d } = await s.submit(archive('smb', 'local/small.bin'));
  await delay(2000);
  const afterStop = threadEvidence(w.pid).find((t) => t.tid === blocked.tid);
  check('blocked operation not interrupted by the stop request', afterStop?.state === 'D', afterStop ? describeThread(afterStop) : 'thread gone');
  const aStopping = await s.query(a);
  engine = await s.req('engine_query');
  check('job A unsettled: running with stop requested, execution slot held', aStopping.state === 'running' && aStopping.stop_requested
    && engine.running === 1 && engine.stopping === 1 && !engine.settled, `${JSON.stringify(aStopping)} ${JSON.stringify(engine)}`);
  check('project grant held: job D of project smb still queued', (await s.query(d)).state === 'queued');
  const wsDuring = readdirSync(WS);
  check('job A private workspace still owned', wsDuring.length === 1, wsDuring.join(', '));
  log(`workspace contents: ${readdirSync(path.join(WS, wsDuring[0])).join(', ')}`);
  const encodesBefore = codecLines(w, 'zip_encode');
  log(`blocked for ${((performance.now() - pausedAt) / 1000).toFixed(1)} s; ${controlCount} control round trips, max ${maxControl.toFixed(1)} ms`);
  check(`control round trips below ${CONTROL_THRESHOLD_MS} ms while blocked`, maxControl < CONTROL_THRESHOLD_MS, `max ${maxControl.toFixed(1)} ms`);

  await hostStep('RESUME', 1);
  const resumedAt = performance.now();
  const aDone = await s.until(a, s.terminal, 'terminal');
  log(`job A settled ${(performance.now() - resumedAt).toFixed(0)} ms after resume`);
  check('job A cancelled once the blocked operation returned', aDone.state === 'cancelled', JSON.stringify(aDone));
  const dDone = await s.until(d, s.terminal, 'terminal');
  check('job D ran after A released project smb and succeeded', dDone.state === 'succeeded', JSON.stringify(dDone));
  check('no encode ran for cancelled job A (only B and D encoded)', codecLines(w, 'zip_encode') === encodesBefore + 1 && encodesBefore === 1,
    `zip_encode runs: ${encodesBefore} before resume, ${codecLines(w, 'zip_encode')} after D`);
  engine = await s.req('engine_query');
  check('engine settled, codec released', engine.settled && engine.codec_active === 0 && engine.running === 0, JSON.stringify(engine));
  check('workspace root empty after settlement', readdirSync(WS).length === 0);
  check('no codec process left', !/\bnode\b/.test(childCommands(w.pid)), childCommands(w.pid) || 'none');

  // Shutdown while genuine SMB I/O is blocked.
  console.log('== session 1: shutdown during blocked SMB I/O');
  await hostStep('PAUSE', 2);
  const { job_id: g } = await s.submit(archive('smb', 'smb/blocked/b.bin'));
  const blockedG = await blockedOn(w.pid, 'blocked/b.bin');
  check('job G thread blocked in the kernel on its CIFS input', blockedG !== null, blockedG ? describeThread(blockedG) : 'none');
  const { job_id: h } = await s.submit(archive('smb', 'local/small.bin'));
  const shutdown = await s.req('engine_shutdown');
  check('engine_shutdown: admission stopping, queue cancelled, blocked job unsettled',
    shutdown.admission === 'stopping' && shutdown.queued === 0 && shutdown.running === 1 && shutdown.stopping === 1 && !shutdown.settled, JSON.stringify(shutdown));
  check('queued job H cancelled by shutdown', (await s.query(h)).state === 'cancelled');
  check('admission closed after shutdown', (await rejectionCode(s.submit(archive('x', 'local/small.bin')))) === 'admission_closed');
  check('ping while stopping and blocked', (await timed('ping', () => w.ping('stopping'))).payload === 'stopping');
  check('job G still running with stop requested', (await s.query(g)).stop_requested === true);
  check(`control below ${CONTROL_THRESHOLD_MS} ms through shutdown`, maxControl < CONTROL_THRESHOLD_MS, `max ${maxControl.toFixed(1)} ms over ${controlCount} round trips`);
  const closing = w.close(); // end of input
  await delay(3000);
  const waiting = w.diagnostics().stderr;
  check('after end of input the worker waits for the blocked job, not claiming settlement',
    w.exit === null && procState(w.pid) !== 'gone' && waiting.includes('waiting for 1 running job(s) to settle') && !waiting.includes('job engine settled'),
    `exit ${JSON.stringify(w.exit)}, state ${procState(w.pid)}`);
  check('job G workspace still held during shutdown', readdirSync(WS).length === 1);
  await hostStep('RESUME', 2);
  const exit = await closing;
  check('orderly exit after the blocked operation returned', exit.code === 0 && exit.signal === null && exit.escalation === 'none', JSON.stringify(exit));
  check('worker reported confirmed settlement', /job engine settled\n$/.test(w.diagnostics().stderr));
  check('workspace root empty after orderly shutdown', readdirSync(WS).length === 0);
  for (const line of w.diagnostics().stderr.split('\n').filter(Boolean)) log(`| ${line}`);

  // ---------------------------------------------------------------- session 2
  console.log('== session 2: forced termination during blocked SMB I/O');
  const w2 = await startNativeWorker({
    executable: WORKER, gracefulExitTimeoutMs: 2000, terminateTimeoutMs: 2000, killTimeoutMs: 2000,
    qualifyJobs: { inputRoot: IN, workspaceRoot: WS, codec: true },
  });
  const s2 = session(w2);
  log(`worker pid ${w2.pid}`);
  await hostStep('PAUSE', 3);
  const { job_id: j } = await s2.submit(archive('smb', 'smb/blocked/c.bin'));
  const blockedJ = await blockedOn(w2.pid, 'blocked/c.bin');
  check('job J thread blocked in the kernel on its CIFS input', blockedJ !== null, blockedJ ? describeThread(blockedJ) : 'none');
  log(`job J ${j}: ${JSON.stringify(await s2.query(j))}`);
  // End of input, then SIGTERM after 2 s and SIGKILL after 2 s more. Whether a
  // signal can end a task blocked in this CIFS wait is the kernel's decision,
  // so both outcomes are accepted and reported; a clean result is not.
  const closeStarted = performance.now();
  let forced = null;
  let unconfirmed = null;
  try {
    forced = await w2.close();
  } catch (err) {
    unconfirmed = err;
  }
  log(`close() settled after ${(performance.now() - closeStarted).toFixed(0)} ms`);
  if (forced) {
    check('supervisor reports forced termination, not clean shutdown', forced.escalation !== 'none' && forced.signal !== null && forced.code === null, JSON.stringify(forced));
    await hostStep('RESUME', 3);
  } else {
    check('supervisor reports unconfirmed termination of the blocked worker', unconfirmed.code === 'termination_unconfirmed', `${unconfirmed.code}: ${unconfirmed.message}`);
    for (const t of threadEvidence(w2.pid)) log(`after SIGKILL: ${describeThread(t)}`);
    log(`worker process state after SIGKILL: ${procState(w2.pid)}; signals pending: ${(() => { try { return readFileSync(`/proc/${w2.pid}/status`, 'utf8').split('\n').filter((l) => /^(ShdPnd|SigPnd|State)/.test(l)).join('; '); } catch { return 'n/a'; } })()}`);
    await hostStep('RESUME', 3);
    const resumedAt = performance.now();
    const late = await Promise.race([w2.exited, delay(60_000, null)]);
    log(`worker exit observed ${(performance.now() - resumedAt).toFixed(0)} ms after resume: ${JSON.stringify(late)}`);
    forced = await w2.close();
    check('late exit is reported as a forced SIGKILL exit, never as clean', forced.lateExit === true && forced.signal === 'SIGKILL' && forced.code === null, JSON.stringify(forced));
  }
  check('worker process gone', ['gone', 'Z'].includes(procState(w2.pid)), procState(w2.pid));
  const stderr2 = w2.diagnostics().stderr;
  check('no settlement claimed after forced exit', !stderr2.includes('job engine settled'));
  const residue = readdirSync(WS);
  check('forced exit left the job workspace as residue (no ordinary cleanup ran)', residue.length === 1, residue.join(', '));
  log(`forced-exit residue: ${residue.map((r) => `${r} [${readdirSync(path.join(WS, r)).join(', ')}]`).join('; ')}`);
  rmSync(path.join(WS, residue[0] ?? 'none'), { recursive: true, force: true });
  log('disposable residue removed by the probe (stands in for future durable recovery)');
  check('workspace root empty after fixture cleanup', readdirSync(WS).length === 0);
}

function childCommands(ppid) {
  const out = [];
  for (const name of readdirSync('/proc')) {
    if (!/^\d+$/.test(name)) continue;
    try {
      const stat = readFileSync(`/proc/${name}/stat`, 'utf8');
      const [state, parent] = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      if (Number(parent) === ppid && state !== 'Z') out.push(readFileSync(`/proc/${name}/cmdline`, 'utf8').replace(/\0/g, ' '));
    } catch { /* gone */ }
  }
  return out.join('; ');
}

try {
  await main();
} catch (err) {
  check('probe completed', false, err.stack ?? String(err));
}
const failed = checks.filter((c) => !c.ok).length;
console.log(`QUAL-RESULT ${failed === 0 ? 'PASS' : 'FAIL'} (${checks.length - failed}/${checks.length} checks)`);
process.exit(failed === 0 ? 0 : 1);
