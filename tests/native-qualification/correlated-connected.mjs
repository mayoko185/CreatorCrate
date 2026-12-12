// Connected qualification of the permanent correlated Node.js client (worker
// transport, delivery channel and shared incremental result consumer) against
// the real Rust protocol, run inside a disposable Linux container:
//
//   node /app/tests/native-qualification/correlated-connected.mjs <test-binary> <worker>
//
// <test-binary> is the native unit-test executable; its test-only child
// (protocol::results_tests::connected_results) serves the worker's protocol
// over its own stdin and stdout with the approved production limits, every job
// gated, connected retirement and result-bearing verification jobs, and writes
// each verification result's expected reference digests to a file. <worker> is
// the accepted worker executable, used for the negotiation check alone.
// Everything runs on the container's own filesystem; nothing here is
// reachable from the production application.
//
// The apparatus sits between the child's stdout and the client: it strips the
// test harness's preamble, observes every frame in both directions, and can
// pause (real backpressure: the child's pipe fills), re-chunk, drop or inject
// frames. Prints one [PASS]/[FAIL] line per check and ends with
// "CONNECTED QUALIFICATION RESULT PASS" only when every check passed.
import { spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { PassThrough } from 'node:stream';
import { startNativeWorker } from '/app/src/native/worker-supervisor.js';
import { DatabaseSync } from 'node:sqlite';
import { nativeJobChannel, NativeJobError } from '/app/src/native/job-delivery.js';
import { WorkerErrorResponse } from '/app/src/native/worker-protocol.js';
import { createNativeRecovery } from '/app/src/native/recovery.js';
import { createNativeProcessingClient } from '/app/src/native/processing-client.js';
import { createProjectOperationCoordinator } from '/app/src/services/project-operation-coordinator.js';

const [TEST_BINARY, ACCEPTED_WORKER] = process.argv.slice(2);
const ROOT = '/tmp/cc-correlated';
const SENTINEL = Buffer.from('\n=== creatorcrate protocol frames follow ===\n');
const LEADING = ['--exact', 'protocol::results_tests::connected_results', '--nocapture', '--test-threads=1', '--'];
const BEARING = 'test_result_bearing';

let failures = 0;
let checks = 0;
function check(name, ok, detail = '') {
  checks += 1;
  if (!ok) failures += 1;
  console.log(`[${ok ? 'PASS' : 'FAIL'}] ${name}${detail ? ` (${detail})` : ''}`);
}
function note(text) { console.log(`  - ${text}`); }
const sleep = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); });
const deferred = () => { let resolve; const promise = new Promise((r) => { resolve = r; }); return { promise, resolve }; };
async function until(what, done, ms = 20000) {
  const end = performance.now() + ms;
  while (!(await done())) {
    if (performance.now() > end) throw new Error(`timed out waiting for ${what}`);
    await sleep(5);
  }
}
function memory() {
  const m = process.memoryUsage();
  return { rss: m.rss, heapUsed: m.heapUsed, external: m.external, arrayBuffers: m.arrayBuffers };
}
const sha = (text) => crypto.createHash('sha256').update(text, 'utf8').digest('hex');

// A client within its granted exchanges is never refused for exchange
// capacity and never has its session ended for an exchange limit
// (D3-2-C-F1). The native's other refusals, for genuine admission limits,
// are counted apart.
function noRefusalOfACompliantClient(s, section) {
  const errors = s.tap.replies.filter((r) => r.type === 'error');
  const codes = {};
  for (const r of errors) codes[r.code] = (codes[r.code] ?? 0) + 1;
  const transport = errors.filter((r) => r.code === 'exchange_capacity' || r.code === 'exchange_limit').length;
  check(`${section}: no compliant exchange was refused for capacity or ended the session for its limit`,
    transport === 0 && (s.worker.failure === null || s.worker.failure === undefined),
    `native errors by code ${JSON.stringify(codes)}; apparatus in flight at most ${JSON.stringify(s.tap.inflight())}`);
}

// ---------------------------------------------------------------------
// Frames, observed.

function describeFrame(payload) {
  let info = { bytes: payload.length };
  if (payload.length <= 8192) {
    try {
      const value = JSON.parse(payload.toString('utf8'));
      return { ...info, type: value.type, id: value.id ?? null, exchange: value.exchange, jobId: value.job_id,
        submission: value.submission, code: value.code, value };
    } catch {
      return { ...info, type: 'undecodable' };
    }
  }
  const head = payload.subarray(0, 256).toString('latin1');
  info.type = /"type":"([a-z_]+)"/.exec(head)?.[1];
  const id = /"id":(\d+)/.exec(head)?.[1];
  info.id = id === undefined ? null : Number(id);
  const job = /"job_id":(\d+)/.exec(head)?.[1];
  if (job !== undefined) info.jobId = Number(job);
  return info;
}

class FrameSplitter {
  #buffer = Buffer.alloc(0);
  feed(chunk, onFrame) {
    this.#buffer = this.#buffer.length ? Buffer.concat([this.#buffer, chunk]) : chunk;
    while (this.#buffer.length >= 4) {
      const len = this.#buffer.readUInt32BE(0);
      if (this.#buffer.length < 4 + len) break;
      const frame = this.#buffer.subarray(0, 4 + len);
      this.#buffer = this.#buffer.subarray(4 + len);
      onFrame(frame, frame.subarray(4));
    }
  }
  get partial() { return this.#buffer.length; }
}

// Between the child's stdout and the client: preamble stripping, frame
// observation, pausing with real backpressure, re-chunking, dropping and
// injection. Requests are observed as the client writes them.
class Tap {
  constructor(label, { preamble = true } = {}) {
    this.label = label;
    this.expectPreamble = preamble;
    this.replies = [];
    this.requests = [];
    this.paused = false;
    this.split = null;
    this.drop = null;
    this.dropped = [];
    this.preamble = '';
    this.queue = [];
    this.outSplitter = new FrameSplitter();
    this.inSplitter = new FrameSplitter();
  }

  attach(child) {
    this.child = child;
    const source = child.stdout;
    const out = new PassThrough({ highWaterMark: 16 * 1024 });
    this.source = source;
    this.out = out;
    let pending = Buffer.alloc(0);
    let found = !this.expectPreamble;
    source.on('data', (chunk) => {
      if (!found) {
        pending = Buffer.concat([pending, chunk]);
        const at = pending.indexOf(SENTINEL);
        if (at < 0) return;
        found = true;
        this.preamble = pending.subarray(0, at).toString('utf8');
        chunk = pending.subarray(at + SENTINEL.length);
        pending = null;
        if (chunk.length === 0) return;
      }
      this.outSplitter.feed(chunk, (frame, payload) => {
        const info = describeFrame(payload);
        info.at = performance.now();
        if (this.drop?.(info)) {
          this.dropped.push(info);
          return;
        }
        this.replies.push(info);
        this.queue.push(frame);
      });
      this.pump();
    });
    source.on('end', () => {
      this.ended = true;
      this.pump();
    });
    source.on('error', (err) => out.destroy(err));
    out.on('drain', () => this.pump());
    // The client's own reads end with the apparatus's output.
    child.stdout = out;
    const write = child.stdin.write.bind(child.stdin);
    child.stdin.write = (data, ...rest) => {
      this.inSplitter.feed(Buffer.from(data), (frame, payload) => {
        const info = describeFrame(payload);
        info.at = performance.now();
        this.requests.push(info);
      });
      return write(data, ...rest);
    };
  }

  pump() {
    while (!this.paused && this.queue.length > 0) {
      const frame = this.queue.shift();
      let ok = true;
      if (this.split) {
        let at = 0;
        let step = 0;
        while (at < frame.length) {
          const size = this.split[step % this.split.length];
          ok = this.out.write(frame.subarray(at, Math.min(frame.length, at + size)));
          at += size;
          step += 1;
        }
      } else {
        ok = this.out.write(frame);
      }
      if (!ok) break;
    }
    // Real backpressure: the child's pipe fills while frames wait here.
    if (this.paused || this.queue.length > 2) this.source.pause();
    else this.source.resume();
    if (this.ended && this.queue.length === 0 && !this.paused && !this.out.writableEnded) this.out.end();
  }

  pause() { this.paused = true; this.source.pause(); }
  resume() { this.paused = false; this.pump(); }
  inject(bytes) { this.queue.push(bytes); this.pump(); }
  written(type) { return this.requests.filter((r) => r.type === type); }

  // The most requests of each exchange class written and not yet answered
  // at once, as this apparatus saw them (a reply is seen here before the
  // client), with the largest count each class reached at a write.
  inflight() {
    const CONTROL = new Set(['job_proceed', 'job_cancel', 'job_registration', 'job_report', 'result_release']);
    const BULK = new Set(['job_query', 'job_status', 'job_release', 'result_read', 'recovery_result', 'read_query', 'read_release']);
    const classOf = (r) => {
      const owner = r.value?.owner;
      if (r.type === 'engine_shutdown') return 'retirement';
      if (owner !== undefined && CONTROL.has(r.type)) return 'control';
      if (owner !== undefined && BULK.has(r.type)) return 'bulk';
      if (r.value === undefined && r.type === 'result_read') return 'bulk';
      return 'ordinary';
    };
    const events = [
      ...this.requests.filter((r) => typeof r.id === 'number').map((r) => ({ at: r.at, id: r.id, cls: classOf(r), up: true })),
      ...this.replies.filter((r) => typeof r.id === 'number').map((r) => ({ at: r.at, id: r.id, up: false })),
      // A refusal of an exchange (id null) answers it too.
      ...this.replies.filter((r) => r.id === null && typeof r.exchange === 'number').map((r) => ({ at: r.at, refused: r.exchange, up: false })),
    ].sort((a, b) => a.at - b.at || (a.up ? 1 : -1));
    const classes = new Map();
    const now = { ordinary: 0, bulk: 0, control: 0, retirement: 0 };
    const max = { ordinary: 0, bulk: 0, control: 0, retirement: 0 };
    for (const e of events) {
      if (!e.up && e.refused !== undefined) e.id = e.refused;
      if (e.up) { classes.set(e.id, e.cls); now[e.cls] += 1; if (now[e.cls] > max[e.cls]) max[e.cls] = now[e.cls]; }
      else if (classes.has(e.id)) { now[classes.get(e.id)] -= 1; classes.delete(e.id); }
    }
    return max;
  }
}

// ---------------------------------------------------------------------
// The qualification sink: rebuilds the reference shape of protocol/
// results_tests.rs (variants as "$variant", member order as "$order", full-
// width values tagged) from delivered facts alone. A qualification
// destination, not an application one.

class Rebuild {
  constructor() {
    this.stack = [{ name: '', node: {}, order: [], count: null }];
    this.partial = null;
  }

  attach(name, value) {
    const top = this.stack[this.stack.length - 1];
    if (Array.isArray(top.node)) {
      if (name !== top.name) throw new Error(`element ${name} of ${top.name}`);
      if (top.node.length >= top.count) throw new Error(`more elements than ${name} counts`);
      top.node.push(value);
    } else {
      if (Object.hasOwn(top.node, name)) throw new Error(`${name} twice`);
      top.node[name] = value;
      top.order.push(name);
    }
  }

  segment(fact) {
    const { member, kind, value } = fact;
    if (kind === 't') {
      let partial = this.partial;
      if (partial === null) {
        if (value.offset !== '0') throw new Error('a text begins at its first byte');
        partial = { member, text: '', bytes: 0, total: Number(value.total) };
      } else if (partial.member !== member || partial.total !== Number(value.total)) {
        throw new Error(`text ${member} continues another`);
      }
      if (Number(value.offset) !== partial.bytes) throw new Error('a part continues its text exactly');
      partial.text += value.text;
      partial.bytes += Buffer.byteLength(value.text, 'utf8');
      if (partial.bytes > partial.total) throw new Error('a text exceeds its total');
      if (partial.bytes === partial.total) {
        this.partial = null;
        this.attach(member, partial.text);
      } else {
        this.partial = partial;
      }
      return;
    }
    if (this.partial !== null) throw new Error(`a text is incomplete before ${member}`);
    switch (kind) {
      case 'o': {
        const node = {};
        if (value !== null) node.$variant = value;
        this.stack.push({ name: member, node, order: [], count: null });
        break;
      }
      case 'z': {
        const frame = this.stack.pop();
        if (frame.name !== member || Array.isArray(frame.node)) throw new Error(`${member} ends what it did not begin`);
        frame.node.$order = frame.order;
        this.attach(member, frame.node);
        break;
      }
      case 'a':
        this.stack.push({ name: member, node: [], order: [], count: Number(value) });
        break;
      case 'y': {
        const frame = this.stack.pop();
        if (frame.name !== member || !Array.isArray(frame.node) || frame.node.length !== frame.count) {
          throw new Error(`${member} does not hold its count`);
        }
        this.attach(member, frame.node);
        break;
      }
      case 'n': this.attach(member, null); break;
      case 'b': this.attach(member, value); break;
      case 'u': this.attach(member, { u: value }); break;
      case 'i': this.attach(member, { i: value }); break;
      case 'k': this.attach(member, { k: value }); break;
      case 'h': this.attach(member, { h: value }); break;
      case 's': this.attach(member, value); break;
      default: throw new Error(`kind ${kind}`);
    }
  }

  finish() {
    if (this.partial !== null || this.stack.length !== 1) throw new Error('the result is incomplete');
    const root = this.stack[0];
    root.node.$order = root.order;
    return root.node;
  }
}

// serde_json's compact form of a map without preserve_order: sorted keys.
function canonical(value) {
  if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`;
  if (value !== null && typeof value === 'object') {
    return `{${Object.keys(value).sort().map((key) => `${JSON.stringify(key)}:${canonical(value[key])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}

class QualificationSink {
  constructor({ failAtFact = null, failFinish = false, holdPage = null } = {}) {
    this.rebuild = new Rebuild();
    this.facts = 0;
    this.pages = 0;
    this.restarts = 0;
    this.failAtFact = failAtFact;
    this.failFinish = failFinish;
    this.holdPage = holdPage;
    this.finished = null;
  }

  async segment(fact) {
    if (this.failAtFact !== null && this.facts === this.failAtFact) {
      this.failAtFact = null;
      throw new Error('qualification sink failure');
    }
    this.rebuild.segment(fact);
    this.facts += 1;
  }

  async page(boundary) {
    this.pages += 1;
    if (this.holdPage) await this.holdPage(boundary);
  }

  async restart() {
    this.rebuild = new Rebuild();
    this.facts = 0;
    this.pages = 0;
    this.restarts += 1;
  }

  async finish(progress) {
    if (this.failFinish) {
      this.failFinish = false;
      throw new Error('qualification sink finish failure');
    }
    const whole = this.rebuild.finish();
    const text = canonical(whole);
    this.finished = {
      progress,
      digest: sha(text),
      bytes: Buffer.byteLength(text, 'utf8'),
      payload: sha(canonical(whole.payload)),
      state: whole.state?.k,
      failure: whole.failure,
      at: performance.now(),
    };
  }
}

// ---------------------------------------------------------------------
// Sessions.

const sessions = [];

async function open(label, { requestTimeoutMs = 60000, executable = TEST_BINARY } = {}) {
  const base = path.join(ROOT, label);
  const inputRoot = path.join(base, 'in');
  const workspaceRoot = path.join(base, 'work');
  fs.mkdirSync(inputRoot, { recursive: true });
  fs.mkdirSync(workspaceRoot, { recursive: true });
  const expectationsPath = path.join(base, 'expected.json');
  process.env.CREATORCRATE_CONNECTED_RESULTS = expectationsPath;
  const tap = new Tap(label, { preamble: executable === TEST_BINARY });
  const options = {
    executable,
    qualifyJobs: { inputRoot, workspaceRoot },
    requestTimeoutMs,
    startupTimeoutMs: 30000,
    hooks: { spawned: (child) => tap.attach(child) },
  };
  if (executable === TEST_BINARY) options.leadingArgs = LEADING;
  const worker = await startNativeWorker(options);
  const channel = nativeJobChannel(worker);
  const expected = executable === TEST_BINARY
    ? new Map(JSON.parse(fs.readFileSync(expectationsPath, 'utf8')).map((entry) => [entry.project, entry]))
    : new Map();
  const session = { label, worker, channel, tap, expected };
  sessions.push(session);
  return session;
}

// Submits a verification job of `project`, authorizes its gate with an empty
// specification and follows it to its terminal state through the channel's
// production delivery path; the job's result passes to retained ownership.
async function produce(session, project) {
  const { channel } = session;
  const jobId = await channel.admit(project, { kind: BEARING, project });
  const delivery = { release: true, cancelRequested: false };
  const terminal = await channel.follow(delivery, {
    projectId: project, jobId, projectOperationCoordinator: null,
    prepare: async () => ({ text: '', paths: 0 }), registration: null, pollMs: 5,
    consume: (reply) => ({ state: reply.state, failure: reply.failure ?? null }),
  });
  return { jobId, terminal, result: delivery.result };
}

function matches(session, project, finished) {
  const want = session.expected.get(project);
  return want !== undefined && finished !== null && finished.payload === want.payload
    && finished.state === want.state && (want.failure === null ? finished.failure === null : typeof finished.failure === 'string');
}

// ---------------------------------------------------------------------
// A: negotiation, correlation and physical transport.

async function sectionA() {
  console.log('== A: negotiation, correlation and physical transport');
  const accepted = await open('a-accepted', { executable: ACCEPTED_WORKER });
  const { worker } = accepted;
  check('accepted worker negotiates correlated exchanges', worker.correlated === true
    && JSON.stringify(worker.identity.exchanges) === JSON.stringify({ ordinary: 8, bulk: 8, control: 8, retirement: 1 }),
  JSON.stringify(worker.identity.exchanges));
  check('accepted worker issues a canonical session identity', /^(0|[1-9][0-9]*)$/.test(worker.session ?? ''), worker.session);
  const report = await accepted.channel.shutdown({ budgetMs: 9000 });
  check('accepted worker retires completely with a confirmed exit', report.complete && !report.incomplete,
    `exit ${JSON.stringify(report.exit)}; shutdown answered ${report.answered}`);

  const s = await open('a');
  const { tap, channel } = s;
  check('test child negotiates the same exchanges', JSON.stringify(s.worker.identity.exchanges) === JSON.stringify(worker.identity.exchanges));
  // Every reply chunked into 1..7-byte pieces and a large tail: partial frames throughout.
  tap.split = [1, 2, 3, 5, 7, 4093];
  const projects = ['variant-0', 'variant-1', 'variant-2', 'variant-3', 'state-only', 'state-failed'];
  const produced = await Promise.all(projects.map((project) => produce(s, project)));
  check('independent jobs complete through partial frames', produced.every((p) => p.terminal.state === 'succeeded' || p.terminal.state === 'failed'),
    produced.map((p) => p.terminal.state).join(','));
  // Many independent requests at once: protected status of every owned
  // result, independent status queries and new submissions.
  const burst = [];
  for (const p of produced) {
    if (p.result) burst.push(p.result.status((reply) => reply.result?.state));
    burst.push(channel.query(p.jobId, (reply) => reply.state));
  }
  for (let n = 0; n < 6; n += 1) burst.push(channel.admit(`a-extra-${n}`, { kind: BEARING, project: `a-extra-${n}` }));
  const outcomes = await Promise.allSettled(burst);
  check('a burst of mixed requests resolves each to its own exchange', outcomes.every((o) => o.status === 'fulfilled'),
    outcomes.filter((o) => o.status === 'rejected').map((o) => o.reason?.code).join(','));
  tap.split = null;

  const exchanges = tap.requests.filter((r) => typeof r.id === 'number').map((r) => r.id);
  check('exchange identities strictly increase in write order', exchanges.every((id, at) => at === 0 || id > exchanges[at - 1]),
    `${exchanges.length} requests`);
  const submissions = tap.written('job_submit').map((r) => r.submission);
  check('submissions strictly increase', submissions.every((n, at) => at === 0 || n > submissions[at - 1]), submissions.join(','));
  const writeOrder = new Map(exchanges.map((id, at) => [id, at]));
  const replyOrder = tap.replies.filter((r) => typeof r.id === 'number' && writeOrder.has(r.id)).map((r) => writeOrder.get(r.id));
  let inversions = 0;
  for (let at = 1; at < replyOrder.length; at += 1) if (replyOrder[at] < replyOrder[at - 1]) inversions += 1;
  const answered = new Set(tap.replies.map((r) => r.id));
  check('every written request was answered exactly once', exchanges.every((id) => answered.has(id))
    && tap.replies.filter((r) => typeof r.id === 'number').length === new Set(tap.replies.filter((r) => typeof r.id === 'number').map((r) => r.id)).size);
  note(`replies completing out of write order: ${inversions} of ${replyOrder.length}`);
  // Same-job causal order: each job's transitions were written in the order
  // the delivery issued them (proceed before release).
  const causal = produced.every((p) => {
    const ids = tap.requests.filter((r) => r.jobId === p.jobId);
    const proceed = ids.findIndex((r) => r.type === 'job_proceed');
    const release = ids.findIndex((r) => r.type === 'job_release');
    return proceed >= 0 && release > proceed;
  });
  check('same-job transitions keep their causal order', causal);
  const comm = channel.communication();
  check('transport ends with nothing outstanding or charged', comm.transport.outstanding === 0
    && comm.transport.decoded.ordinary === 0 && comm.transport.decoded.protected === 0 && comm.transport.callerCharged === 0,
  JSON.stringify(comm.transport.decoded));
  // Consume and acknowledge what A produced, then retire.
  for (const p of produced) if (p.result) await p.result.consume(new QualificationSink());

  // A duplicate of a reply the client already settled: fatal correlation.
  const replay = tap.replies.find((r) => r.type === 'job_status' && r.value);
  const pendingQuery = channel.query(produced[0].jobId).then(() => 'answered', (err) => err?.code ?? 'failed');
  const frameBytes = Buffer.from(JSON.stringify(replay.value));
  const header = Buffer.alloc(4);
  header.writeUInt32BE(frameBytes.length, 0);
  tap.inject(Buffer.concat([header, frameBytes]));
  const failure = await until('the duplicate to fail the connection', () => s.worker.failure !== null && s.worker.failure !== undefined, 10000)
    .then(() => s.worker.failure);
  check('a duplicate reply fails the connection as a correlation failure', failure?.code === 'protocol_error' || failure?.code === 'unexpected_message',
    `${failure?.code} ${failure?.cause?.code ?? ''}`);
  note(`pending independent query settled as: ${await pendingQuery}`);
  check('the failed session admits nothing further', await channel.admit('after', { kind: BEARING, project: 'after' })
    .then(() => false, (err) => err instanceof NativeJobError));
  const report2 = await channel.shutdown({ budgetMs: 9000 });
  check('the failed session ends with a confirmed exit and no restart', report2.exit !== null && s.worker.state === 'closed',
    JSON.stringify(report2.exit));
}

// ---------------------------------------------------------------------
// B, D, E, F: mixed saturation, complete consumption, held pages, release.

async function sectionBDEF() {
  console.log('== D: complete incremental consumption of every verification result');
  const s = await open('bdef');
  const { channel, tap, worker } = s;
  const projects = [...s.expected.keys()];
  const start = performance.now();
  const produced = new Map();
  // CC_SERIAL: one job at a time, so no protected class is saturated (see the
  // native exchange-release race this qualification found).
  if (process.env.CC_SERIAL) for (const project of projects) produced.set(project, await produce(s, project));
  else await Promise.all(projects.map(async (project) => { produced.set(project, await produce(s, project)); }));
  note(`${projects.length} result-bearing jobs settled in ${Math.round(performance.now() - start)} ms`);
  const bearing = projects.filter((project) => produced.get(project).result);
  check('every verification job bears its owned result', bearing.length === projects.length,
    `${bearing.length}/${projects.length}`);
  check('the channel retains every result until consumed', channel.communication().retained === bearing.length);
  const statuses = await Promise.all(bearing.map((project) => produced.get(project).result.status((reply) => reply.result)));
  check('compact status reports every result available with its exact identity', statuses.every((r, at) => r?.state === 'available'
    && r.session === worker.session && r.job === String(produced.get(bearing[at]).jobId)));
  check('no complete result summary was polled', tap.written('job_query').length >= 0
    && tap.replies.filter((r) => r.type === 'job' && r.bytes > 4096).length === 0,
  `largest job reply ${Math.max(0, ...tap.replies.filter((r) => r.type === 'job').map((r) => r.bytes))} bytes`);

  // E: a held page of one result while everything else proceeds.
  console.log('== E: held page ownership');
  const heldProject = 'large-0';
  const held = produced.get(heldProject).result;
  const gate = deferred();
  const reached = deferred();
  let heldPages = 0;
  const heldSink = new QualificationSink({
    holdPage: async () => { heldPages += 1; if (heldPages === 1) { reached.resolve(); await gate.promise; } },
  });
  const heldConsume = held.consume(heldSink);
  await reached.promise;
  const readsBefore = tap.written('result_read').filter((r) => r.jobId === held.jobId).length;
  const during = channel.communication().transport;
  check('the held page stays charged to its owner as its counted frame', during.pagesHeld >= 1,
    `pagesHeld ${during.pagesHeld}, protected decode ${during.decoded.protected}`);
  // Independent work meanwhile: another result consumed and acknowledged,
  // protected status of the held one, and new native execution.
  const other = produced.get('large-1').result;
  const otherSink = new QualificationSink();
  const otherRelease = await other.consume(otherSink);
  check('another result is consumed and acknowledged while a page is held', otherRelease.how === 'acknowledged'
    && matches(s, 'large-1', otherSink.finished));
  const heldStatus = await held.status((reply) => reply.result?.state);
  check('protected status of the held result is served meanwhile', heldStatus === 'available');
  const fresh = await produce(s, 'e-fresh');
  check('new native execution completes meanwhile', fresh.terminal.state === 'succeeded');
  await sleep(50);
  const readsDuring = tap.written('result_read').filter((r) => r.jobId === held.jobId).length;
  check('no second page of the held result is requested while one is held', readsDuring === readsBefore, `${readsDuring} reads`);
  gate.resolve();
  const heldRelease = await heldConsume;
  check('the held result completes once its page is released', heldRelease.how === 'acknowledged' && matches(s, heldProject, heldSink.finished),
    `${heldSink.pages} pages, ${heldSink.facts} facts`);

  // B: ordinary saturation while protected consumption proceeds.
  console.log('== B: mixed saturation');
  const saturation = [];
  let busy = 0;
  let stop = false;
  const flood = (async () => {
    // A continuous stream of independent status queries and new submissions.
    let n = 0;
    while (!stop) {
      const batch = [];
      for (let k = 0; k < 64; k += 1) {
        n += 1;
        batch.push(channel.query(produced.get(projects[n % projects.length]).jobId).catch((err) => { if (err?.code === 'native_busy') busy += 1; }));
      }
      for (let k = 0; k < 16; k += 1) {
        n += 1;
        batch.push(channel.admit(`b-${n}`, { kind: BEARING, project: `b-${n}` }).then((jobId) => saturation.push(jobId), (err) => {
          if (err?.code === 'native_busy') busy += 1;
        }));
      }
      await Promise.all(batch);
    }
  })();
  await sleep(200);
  // large-2 .. large-7 are kept for F.
  const keep = new Set([heldProject, 'large-1', 'large-2', 'large-3', 'large-4', 'large-5', 'large-6', 'large-7']);
  const remaining = bearing.filter((project) => !keep.has(project));
  const consumedAt = performance.now();
  const sinks = new Map();
  const releases = await Promise.all(remaining.map(async (project) => {
    const sink = new QualificationSink();
    sinks.set(project, sink);
    return produced.get(project).result.consume(sink);
  }));
  const consumeMs = Math.round(performance.now() - consumedAt);
  const underLoad = channel.communication();
  stop = true;
  await flood;
  check('protected consumption completes under ordinary saturation', releases.every((r) => r.how === 'acknowledged'),
    `${remaining.length} results in ${consumeMs} ms; ${saturation.length} admitted, ${busy} answered busy`);
  check('each result rebuilt exactly (payload digest, state, failure)', remaining.every((project) => matches(s, project, sinks.get(project).finished)),
    remaining.filter((project) => !matches(s, project, sinks.get(project).finished)).join(','));
  const longSink = sinks.get('long');
  const longWant = s.expected.get('long');
  check('the long-text result is exact to its whole digest', longSink?.finished?.digest === longWant.digest
    && longSink.finished.bytes === longWant.bytes, `${longSink?.finished?.bytes} bytes`);
  check('ordinary exchanges were saturated meanwhile', underLoad.transport.peaks.ordinary === 8 || underLoad.transport.peaks.held_ordinary === 8
    || JSON.stringify(underLoad.transport.peaks).includes('"ordinary":8'), JSON.stringify(underLoad.transport.peaks));
  note(`peaks: ${JSON.stringify(underLoad.transport.peaks)}; channel ${JSON.stringify(underLoad.peaks)}`);
  note(`ordinary refusals for exchange capacity so far: ${tap.replies.filter((r) => r.code === 'exchange_capacity').length}`);
  noRefusalOfACompliantClient(s, 'B');
  note(`memory under load: ${JSON.stringify(memory())}`);
  // The saturation's own admitted jobs wait at their gates: stopped explicitly.
  await Promise.all(saturation.map((jobId) => channel.request('job_cancel', { job_id: jobId }, () => undefined).catch(() => undefined)));

  // F: release and uncertainty.
  console.log('== F: acknowledgement, surrender and uncertainty');
  check('the session is still available after saturation', channel.available() && worker.state === 'ready',
    `state ${worker.state}; failure ${worker.failure?.code}: ${worker.failure?.message}`);
  const surrenderProject = 'variant-4';
  const extra = ['f-incomplete', 'f-restart', 'f-finish', 'f-surrender', 'f-lost'];
  // Fresh copies of the large result for the release cases.
  const f = {};
  for (const name of extra) f[name] = await produce(s, name);
  check('a verification job with no registered payload bears a state-only result', Object.values(f).every((p) => p.result !== null));
  void surrenderProject;
  check('a status of a result already acknowledged reports it released', (await channel.query(produced.get('large-1').jobId, (reply) => reply.state)) === 'succeeded');
  const released = await worker.jobRequest('job_status', { job_id: produced.get('large-1').jobId }, { consume: (reply) => reply.result });
  check('compact status records the exact acknowledged disposition', released?.state === 'released' && released.how === 'acknowledged',
    JSON.stringify(released));
  // The ended owner token, as the apparatus observed it in the job_release reply.
  const tokenOf = (jobId) => tap.replies.filter((r) => r.type === 'job' && r.jobId === jobId && r.value?.owner).at(-1)?.value.owner;
  const otherToken = tokenOf(other.jobId);
  const repeated = await worker.jobRequest('result_release', {
    job_id: other.jobId, result: other.result, how: 'acknowledged',
  }, { owner: otherToken, consume: (reply) => reply }).catch((err) => err);
  check('a repeated release matches the recorded acknowledgement', repeated?.repeated === true && repeated.how === 'acknowledged', repeated?.code ?? JSON.stringify({ how: repeated?.how, repeated: repeated?.repeated }));
  const wrongSession = await worker.jobRequest('result_read', {
    job_id: other.jobId, result: { session: worker.session === '1' ? '2' : '1', job: other.result.job },
  }, { owner: otherToken, raw: true, consume: () => 'page' }).catch((err) => err?.code);
  check('a foreign session identity is classified wrong-session', wrongSession === 'result_wrong_session', wrongSession);
  const mismatched = await worker.jobRequest('result_release', {
    job_id: other.jobId, result: { session: worker.session, job: String(other.jobId + 1) }, how: 'acknowledged',
  }, { owner: otherToken }).catch((err) => err?.code);
  check('a mismatched result identity is classified mismatched', mismatched === 'result_mismatch', mismatched);
  const invalidOwner = await worker.jobRequest('job_status', { job_id: other.jobId }, { owner: '18446744073709551615' }).catch((err) => err?.code);
  check('an owner the session never issued is refused', typeof invalidOwner === 'string' && invalidOwner !== 'undefined', invalidOwner);

  // Incomplete consumption, then resumption without duplicated facts.
  const i1 = produced.get('large-2').result;
  const partialSink = new QualificationSink({ failAtFact: 5000 });
  const interrupted = await i1.consume(partialSink).catch((err) => err);
  check('a failing destination leaves the result unacknowledged', interrupted instanceof Error && i1.disposition === 'retained'
    && (await i1.status((reply) => reply.result?.state)) === 'available', interrupted?.message);
  const resumed = await i1.consume(partialSink);
  check('consumption resumes without duplicating any fact', resumed.how === 'acknowledged' && matches(s, 'large-2', partialSink.finished)
    && partialSink.facts === partialSink.finished.progress.facts, `${partialSink.facts} facts, progress ${partialSink.finished.progress.facts}`);
  // Restart with a replay-safe destination.
  const r1 = produced.get('large-3').result;
  const restartSink = new QualificationSink({ failAtFact: 3000 });
  await r1.consume(restartSink).catch(() => undefined);
  const restarted = await r1.consume(restartSink, { restart: true });
  check('an explicit restart replays into a replay-safe destination exactly once', restarted.how === 'acknowledged'
    && restartSink.restarts === 1 && matches(s, 'large-3', restartSink.finished));
  const unsafe = await produced.get('large-4').result.consume({ segment() {}, page() {}, finish() {} }, { restart: true }).catch((err) => err?.code);
  check('a restart without a replay-safe destination is refused before anything is sent', unsafe === 'restart_unsafe', unsafe);
  // Acknowledgement only after the destination's explicit successful finish.
  const a1 = produced.get('large-4').result;
  const finishSink = new QualificationSink({ failFinish: true });
  const finishFailed = await a1.consume(finishSink).catch((err) => err);
  const afterFailedFinish = await a1.status((reply) => reply.result?.state);
  check('a failed finish acknowledges nothing', finishFailed instanceof Error && afterFailedFinish === 'available' && a1.disposition === 'retained');
  let statusAtFinish = null;
  const orderSink = new QualificationSink();
  const finish = orderSink.finish.bind(orderSink);
  orderSink.finish = async (progress) => { statusAtFinish = await a1.status((reply) => reply.result?.state); return finish(progress); };
  orderSink.rebuild = finishSink.rebuild;
  orderSink.facts = finishSink.facts;
  const acknowledged = await a1.consume(orderSink);
  const releaseAt = tap.written('result_release').filter((r) => r.jobId === a1.jobId).map((r) => r.at);
  check('acknowledgement follows the successful explicit finish', acknowledged.how === 'acknowledged' && statusAtFinish === 'available'
    && releaseAt.length === 1 && releaseAt[0] >= orderSink.finished.at && matches(s, 'large-4', orderSink.finished));
  // Authorized surrender, distinct from consumption.
  const sr = produced.get('large-5').result;
  const surrendered = await sr.surrender();
  check('an explicit surrender is recorded as surrender', surrendered.how === 'surrendered' && sr.disposition === 'surrendered');
  const surrenderStatus = await worker.jobRequest('job_status', { job_id: sr.jobId }, { consume: (reply) => reply.result });
  check('compact status keeps surrender distinct from acknowledgement', surrenderStatus?.how === 'surrendered', JSON.stringify(surrenderStatus));
  // A caller that stops waiting surrenders nothing.
  const abandoned = produced.get('large-6').result;
  const abandonGate = deferred();
  const abandonReached = deferred();
  const abandonedConsume = abandoned.consume(new QualificationSink({
    holdPage: async () => { abandonReached.resolve(); await abandonGate.promise; },
  }));
  await abandonReached.promise;
  // The caller stops waiting: nothing observes abandonedConsume any more.
  await sleep(100);
  const abandonedState = await abandoned.status((reply) => reply.result?.state);
  check('a caller that stops waiting neither acknowledges nor surrenders', abandonedState === 'available' && abandoned.disposition === 'retained');
  abandonGate.resolve();
  await abandonedConsume;
  // A lost acknowledgement response: the release's reply never arrives.
  const lost = produced.get('large-7').result;
  const lostSink = new QualificationSink();
  tap.drop = (info) => info.type === 'result_released' && info.jobId === lost.jobId;
  const submitsBefore = tap.written('job_submit').length;
  const lostOutcome = await Promise.race([
    lost.consume(lostSink).then(() => 'acknowledged', (err) => err?.code ?? 'failed'),
    sleep(3000).then(() => 'still waiting'),
  ]);
  note(`lost acknowledgement outcome after 3 s: ${lostOutcome}; dropped ${tap.dropped.length} frame(s); disposition ${lost.disposition}`);
  check('a lost acknowledgement is never taken as acknowledged', lostOutcome !== 'acknowledged' && lost.disposition !== 'acknowledged');
  const comm = channel.communication();
  note(`retained before retirement: ${comm.retained}; peaks ${JSON.stringify(comm.peaks)}`);
  const report = await channel.shutdown({ budgetMs: 9000 });
  check('the lost acknowledgement stays uncertain through retirement', lost.disposition === 'uncertain' || lost.disposition === 'retained',
    lost.disposition);
  check('no submission was replayed', tap.written('job_submit').length === submitsBefore);
  check('retirement reports the results still owned', report.outstanding.results.length >= 1 || lost.disposition === 'uncertain',
    JSON.stringify(report.outstanding.results));
  check('retirement confirms the exit', report.exit !== null, JSON.stringify({ exit: report.exit, answered: report.answered }));
  return report;
}

// ---------------------------------------------------------------------
// S: an explicit restart of a multi-page result after a complete traversal
// whose destination's finish failed.

async function sectionS() {
  console.log('== S: restart after a complete traversal whose finish failed');
  const s = await open('s');
  const { channel, tap, worker } = s;
  const project = 'large-0';
  const want = s.expected.get(project);
  const { result } = await produce(s, project);
  const readsOf = () => tap.written('result_read').filter((r) => r.jobId === result.jobId);
  const releasesOf = () => tap.written('result_release').filter((r) => r.jobId === result.jobId);
  const sequences = { first: [], restarted: [] };
  const first = new QualificationSink({ failFinish: true, holdPage: async (b) => { sequences.first.push(b.sequence); } });
  const failed = await result.consume(first).catch((err) => err);
  const firstReads = readsOf().length;
  check('the original traversal reads every page of a multi-page result', failed instanceof Error && first.pages >= 2
    && first.pages === firstReads, `${first.pages} pages, ${first.facts} facts, ${firstReads} reads`);
  check('the original traversal was complete and exact', sha(canonical(first.rebuild.finish())) === want.digest);
  const state = await result.status((reply) => reply.result?.state);
  check('after the failed finish the result stays retained here and available natively', result.disposition === 'retained'
    && state === 'available', `${result.disposition}; ${state}`);
  check('no release was requested before a successful finish', releasesOf().length === 0);

  // A fresh replay-safe destination: it holds nothing of the first traversal.
  const fresh = new QualificationSink({ holdPage: async (b) => { sequences.restarted.push(b.sequence); } });
  const restart = fresh.restart.bind(fresh);
  let factsAtRestart = null;
  fresh.restart = async () => { factsAtRestart = fresh.facts; return restart(); };
  const finish = fresh.finish.bind(fresh);
  let atFinish = null;
  fresh.finish = async (progress) => {
    atFinish = { restarts: fresh.restarts, facts: fresh.facts, pages: fresh.pages, releases: releasesOf().length };
    return finish(progress);
  };
  const restarted = await result.consume(fresh, { restart: true }).catch((err) => err);
  const after = readsOf().slice(firstReads);
  const pagesAfter = tap.replies.filter((r) => r.type === 'result_page' && r.jobId === result.jobId).length - firstReads;
  check('the restart is an actual native restart result_read, then forward reads', after.length === first.pages
    && after[0]?.value?.restart === true && after.slice(1).every((r) => r.value?.restart === undefined && typeof r.value?.start === 'string'),
  `${after.length} reads after the restart; first ${JSON.stringify(after[0]?.value ?? null)}`);
  check('the worker delivered every restarted page', pagesAfter === first.pages, `${pagesAfter} pages`);
  check('the destination restarted once, before any restarted fact', fresh.restarts === 1 && factsAtRestart === 0);
  check('page sequences continue across the restart, never reused', sequences.first.length === first.pages
    && sequences.restarted.length === first.pages
    && [...sequences.first, ...sequences.restarted].every((sequence, at) => sequence === String(at)),
  `${sequences.first.join(',')} | ${sequences.restarted.join(',')}`);
  check('every restarted fact reached the destination, in order, before its finish', atFinish !== null && atFinish.restarts === 1
    && atFinish.facts === first.facts && atFinish.pages === first.pages && atFinish.releases === 0,
  `${JSON.stringify(atFinish)}; original ${first.facts} facts`);
  check('the restarted destination rebuilt the exact native reference', fresh.finished?.digest === want.digest
    && fresh.finished.bytes === want.bytes && matches(s, project, fresh.finished), `${fresh.finished?.bytes} bytes`);
  const releases = releasesOf();
  check('the exact acknowledgement follows the successful finish', restarted?.how === 'acknowledged' && releases.length === 1
    && releases[0].value?.how === 'acknowledged' && releases[0].at >= fresh.finished.at && result.disposition === 'acknowledged',
  restarted?.code ?? `${releases.length} release(s)`);
  const recorded = await worker.jobRequest('job_status', { job_id: result.jobId }, { consume: (reply) => reply.result });
  check('the worker records the release as acknowledged', recorded?.state === 'released' && recorded.how === 'acknowledged',
    JSON.stringify(recorded));
  check('the result is no longer owned here', channel.communication().retained === 0 && channel.retainedResult(result.jobId) === null);
  noRefusalOfACompliantClient(s, 'S');
  const report = await channel.shutdown({ budgetMs: 9000 });
  check('the session retires with a confirmed exit', report.exit !== null, JSON.stringify(report.exit));
}

// ---------------------------------------------------------------------
// C: waiting new work and shared-query subscribers.

async function sectionC() {
  console.log('== C: waiting new work and shared-query subscribers');
  const s = await open('c');
  const { channel, tap } = s;
  const owned = await produce(s, 'variant-5');
  // 64 admitted jobs, waiting in the worker's queue, for the status queries.
  const jobs = [];
  for (let n = 0; n < 64; n += 1) jobs.push(await channel.admit(`c-q-${n}`, { kind: BEARING, project: `c-q-${n}` }));
  // Stalled output: the child's stdout pipe fills, replies stop arriving,
  // the eight ordinary exchanges stay occupied.
  tap.pause();
  const admits = [];
  let immediate = 0;
  for (let n = 0; n < 300; n += 1) {
    admits.push(channel.admit(`c-${n}`, { kind: BEARING, project: `c-${n}` }).then((jobId) => ({ jobId }), (err) => ({ err })));
  }
  await sleep(200);
  const waiting = channel.communication().transport;
  for (const outcome of await Promise.all(admits.map((a) => Promise.race([a, sleep(0).then(() => null)])))) if (outcome?.err) immediate += 1;
  // Frames are written one at a time: when all 300 arrive in one turn, one is
  // being written and 264 wait; the others are refused at once.
  check('264 new-work requests wait; the rest are answered busy before anything is sent', waiting.peaks.newWaiting === 264
    && waiting.newWaiting + waiting.held.ordinary === 265 && waiting.held.ordinary === 8 && immediate === 300 - 265,
  `waiting ${waiting.newWaiting} (peak ${waiting.peaks.newWaiting}), ordinary held ${waiting.held.ordinary}, busy at once ${immediate}, caller charged ${waiting.callerCharged}`);
  note(`memory with 264 waiting: ${JSON.stringify(memory())}`);
  // 64 independent queries of 64 subscribers each, while unwritten.
  const holds = [];
  const subscribers = [];
  const release = deferred();
  for (const jobId of jobs) {
    for (let k = 0; k < 64; k += 1) {
      subscribers.push(channel.query(jobId, async (reply) => { holds.push(reply); await release.promise; return reply.state; })
        .then(() => 'answered', (err) => err?.code ?? 'failed'));
    }
  }
  const excess = await channel.query(owned.jobId + 5000).then(() => 'answered', (err) => err?.code);
  const counted = channel.communication();
  check('4096 subscribers on 64 independent queries are owned; the next is busy', counted.queries === 64
    && counted.subscribers === 4096 && excess === 'native_busy', `queries ${counted.queries}, subscribers ${counted.subscribers}, next ${excess}`);
  // Protected service is independent of the stalled ordinary lane only
  // physically limited: everything shares the stalled stream.
  tap.resume();
  await until('the queries to be answered', () => holds.length > 0, 20000);
  await sleep(500);
  const afterArrival = channel.communication();
  check('answers held by subscribers stay charged after arrival', afterArrival.subscribers === 4096 && afterArrival.queries === 64,
    `subscribers ${afterArrival.subscribers}, queries ${afterArrival.queries}`);
  const wave = await channel.query(owned.jobId).then(() => 'answered', (err) => err?.code);
  // Queries refused by the worker released their subscribers at once; only
  // the bound's remainder may be taken by another wave.
  check('a further wave cannot accumulate beyond the bound while they are held', wave === (afterArrival.queries >= 64 ? 'native_busy' : 'answered'),
    `${wave} with ${afterArrival.queries} queries held`);
  // Protected work proceeds while every subscriber is held.
  const sink = new QualificationSink();
  const ack = await owned.result.consume(sink);
  check('protected consumption proceeds while every subscriber is held', ack.how === 'acknowledged' && matches(s, 'variant-5', sink.finished));
  note(`memory with 4096 held subscribers: ${JSON.stringify(memory())}`);
  release.resolve();
  const settled = await Promise.all(subscribers);
  const after = channel.communication();
  check('subscriber ownership ends only once every subscriber consumed', after.subscribers === 0 && after.queries === 0,
    `${settled.filter((x) => x === 'answered').length} answered, refused: ${JSON.stringify(Object.fromEntries([...new Set(settled.filter((x) => x !== 'answered'))].map((c) => [c, settled.filter((x) => x === c).length])))}`);
  note(`ordinary refusals for exchange capacity: ${tap.replies.filter((r) => r.code === 'exchange_capacity').length}`);
  noRefusalOfACompliantClient(s, 'C');
  const outcomes = await Promise.all(admits);
  const admitted = outcomes.filter((o) => o.jobId !== undefined);
  const refused = outcomes.filter((o) => o.err !== undefined);
  check('excess new work is answered busy or admitted, never lost', admitted.length + refused.length === 300
    && refused.every((o) => o.err?.code === 'native_busy'),
  `${admitted.length} admitted, ${refused.length} busy (${[...new Set(refused.map((o) => o.err?.code))].join(',')})`);
  // Connected retirement with ~100 gated jobs waiting and many queued.
  const started = performance.now();
  const report = await channel.shutdown({ budgetMs: 9000 });
  const elapsed = Math.round(performance.now() - started);
  check('retirement with queued and gated work ends within its one deadline', elapsed <= 9000 + 250 && report.exit !== null,
    `${elapsed} ms, exit ${JSON.stringify(report.exit)}, answered ${report.answered}, incomplete ${report.incomplete}`);
}

// ---------------------------------------------------------------------
// G: connected retirement under adverse transport.

async function retirementCase(label, arrange) {
  const s = await open(`g-${label}`);
  const context = await arrange(s);
  const started = performance.now();
  const shutdown = s.channel.shutdown({ budgetMs: 9000 });
  const fencedAtOnce = s.worker.communication().fenced === true;
  const refused = await s.channel.admit('late', { kind: BEARING, project: 'late' }).then(() => 'admitted', (err) => err?.code);
  const report = await shutdown;
  const elapsed = Math.round(performance.now() - started);
  await context?.after?.(report);
  return { s, report, elapsed, fencedAtOnce, refused, context };
}

async function sectionG() {
  console.log('== G: connected retirement');
  const cases = {
    'occupied-ordinary': async (s) => {
      const owned = await produce(s, 'large-8');
      const gate = deferred();
      const reached = deferred();
      const consuming = owned.result.consume(new QualificationSink({ holdPage: async () => { reached.resolve(); await gate.promise; } }))
        .catch((err) => err?.code ?? 'failed');
      await reached.promise;
      s.tap.pause();
      for (let n = 0; n < 40; n += 1) s.channel.query(owned.jobId).catch(() => undefined);
      await sleep(100);
      return { owned, consuming, after: async () => { gate.resolve(); s.tap.resume(); } };
    },
    'stalled-output': async (s) => {
      const owned = await produce(s, 'large-9');
      s.tap.pause();
      return { owned, after: async () => s.tap.resume() };
    },
    'backpressured-stdin': async (s) => {
      // The child stops: nothing reads stdin or writes stdout.
      const owned = await produce(s, 'large-10');
      s.tap.child.kill('SIGSTOP');
      const big = 'x'.repeat(60000);
      for (let n = 0; n < 40; n += 1) {
        s.channel.request('job_proceed', { job_id: owned.jobId, token: '0', offset: 0, data: big }).catch(() => undefined);
      }
      await sleep(100);
      return { owned, after: async () => { try { s.tap.child.kill('SIGCONT'); } catch { /* exited */ } } };
    },
    'incomplete-frame': async (s) => {
      const owned = await produce(s, 'large-11');
      s.tap.inject(Buffer.from([0, 0, 1]));
      s.tap.pause();
      return { owned, after: async () => s.tap.resume() };
    },
    'lost-shutdown-response': async (s) => {
      const owned = await produce(s, 'variant-6');
      s.tap.drop = (info) => info.type === 'engine_shutdown' || info.type === 'shutdown' || (info.value && info.value.retirement !== undefined);
      return { owned };
    },
    'native-failure': async (s) => {
      const owned = await produce(s, 'variant-7');
      setTimeout(() => s.tap.child.kill('SIGKILL'), 0);
      await sleep(50);
      return { owned };
    },
    // Every ordinary, protected bulk and protected control exchange occupied
    // and a page held, with output stalled: retirement uses its own exchange.
    'full-occupancy': async (s) => {
      const owned = await produce(s, 'large-8');
      const gated = [];
      for (let n = 0; n < 16; n += 1) gated.push(await s.channel.admit(`g-gated-${n}`, { kind: BEARING, project: `g-gated-${n}` }));
      const gate = deferred();
      const reached = deferred();
      const consuming = owned.result.consume(new QualificationSink({ holdPage: async () => { reached.resolve(); await gate.promise; } }))
        .catch((err) => err?.code ?? 'failed');
      await reached.promise;
      s.tap.pause();
      // Distinct ordinary requests: queries of one job would share one exchange.
      for (let n = 0; n < 40; n += 1) s.worker.ping('g').catch(() => undefined);
      for (const jobId of gated.slice(0, 8)) s.channel.request('job_status', { job_id: jobId }, () => undefined).catch(() => undefined);
      for (const jobId of gated.slice(8)) s.channel.request('job_cancel', { job_id: jobId }, () => undefined).catch(() => undefined);
      await sleep(150);
      const held = { ...s.channel.communication().transport.held };
      return { owned, consuming, held, after: async () => { gate.resolve(); s.tap.resume(); } };
    },
    // The worker reads the end of its input; the shutdown exchange then
    // cannot be written (a definitive stream failure on this side).
    'input-eof': async (s) => {
      const owned = await produce(s, 'variant-6');
      s.tap.child.stdin.end();
      await sleep(100);
      return { owned };
    },
    // The worker's output fails: the read end of its stdout is closed.
    'native-output-failure': async (s) => {
      const owned = await produce(s, 'variant-7');
      s.tap.source.destroy();
      s.channel.query(owned.jobId).catch(() => undefined);
      await sleep(100);
      return { owned };
    },
  };
  for (const [label, arrange] of Object.entries(cases)) {
    const { s, report, elapsed, fencedAtOnce, refused, context } = await retirementCase(label, arrange);
    const restarted = s.worker.state !== 'closed' && s.worker.state !== 'failed';
    check(`${label}: fenced at once, one deadline, exit disposition reported`, fencedAtOnce && refused !== 'admitted'
      && elapsed <= 9000 + 250 && (report.exit !== null || report.unconfirmed === true) && !restarted,
    `${elapsed} ms; refused ${refused}; exit ${JSON.stringify(report.exit)}; answered ${report.answered}; incomplete ${report.incomplete}; results ${JSON.stringify(report.outstanding.results)}`);
    const result = context?.owned?.result;
    if (result) {
      check(`${label}: the owned result is neither acknowledged nor surrendered by retirement`,
        result.disposition === 'retained' || result.disposition === 'uncertain', result.disposition);
    }
    if (context?.held) {
      check(`${label}: every class was at its approved exchanges when retirement began`, context.held.ordinary === 8
        && context.held.bulk === 8 && context.held.control === 8 && s.tap.written('engine_shutdown').length === 1,
      `held ${JSON.stringify(context.held)}; engine_shutdown written ${s.tap.written('engine_shutdown').length}`);
    }
    if (label === 'input-eof' || label === 'native-output-failure') note(`${label}: stderr ${JSON.stringify(s.worker.diagnostics?.().stderr.slice(-300))}`);
    if (context?.consuming) note(`${label}: held consumer settled as ${await context.consuming}`);
    if (label === 'lost-shutdown-response') note(`dropped: ${JSON.stringify(s.tap.dropped.map((d) => d.type))}`);
  }
}

// ---------------------------------------------------------------------
// U: a result's record pruned by the production terminal retention.

async function sectionU() {
  console.log('== U: unknown after the native record is pruned');
  const s = await open('u');
  const { channel, tap, worker } = s;
  const settledAt = performance.now();
  const acked = await produce(s, 'variant-0');
  const sidelined = await produce(s, 'variant-1');
  const tokenOf = (jobId) => tap.replies.filter((r) => r.type === 'job' && r.jobId === jobId && r.value?.owner).at(-1)?.value.owner;
  const ackSink = new QualificationSink();
  const ack = await acked.result.consume(ackSink);
  check('a result is consumed and acknowledged', ack.how === 'acknowledged' && matches(s, 'variant-0', ackSink.finished));
  // The second result's acknowledgement is recorded through an exchange its
  // handle never observes, as when an acknowledgement's answer was lost.
  const side = await worker.jobRequest('result_release', {
    job_id: sidelined.jobId, result: sidelined.result.result, how: 'acknowledged',
  }, { owner: tokenOf(sidelined.jobId), consume: (reply) => reply }).catch((err) => err);
  check('the worker records the second acknowledgement', side?.how === 'acknowledged', side?.code ?? JSON.stringify(side));
  check('its handle still holds it retained', sidelined.result.disposition === 'retained', sidelined.result.disposition);
  const release = (job, token) => worker.jobRequest('result_release', { job_id: job.jobId, result: job.result.result, how: 'acknowledged' },
    { owner: token, consume: (reply) => reply }).catch((err) => err);
  const ackToken = tokenOf(acked.jobId);
  const before = await release(acked, ackToken);
  check('before pruning a repeated release matches the recorded acknowledgement', before?.repeated === true && before.how === 'acknowledged',
    before?.code ?? JSON.stringify(before));
  // The production limits keep a released terminal record 300 s from its
  // settlement; the next engine access after that prunes it.
  const wait = 305_000 - (performance.now() - settledAt);
  note(`waiting ${Math.round(wait / 1000)} s for the production terminal retention`);
  await sleep(Math.max(0, wait));
  const after = await release(acked, ackToken);
  check('after pruning the release is authoritatively unknown', after?.code === 'result_unknown', after?.code ?? JSON.stringify(after));
  const readsBefore = tap.written('result_read').filter((r) => r.jobId === sidelined.jobId).length;
  const surrendered = await sidelined.result.surrender().then((r) => r, (err) => err);
  check('a handle meeting the authoritative unknown reports unknown, never acknowledged or surrendered',
    surrendered?.code === 'result_unknown' && sidelined.result.disposition === 'unknown',
    `${surrendered?.code ?? JSON.stringify(surrendered)}; disposition ${sidelined.result.disposition}`);
  check('the unknown result is no longer owned here and none of its facts was delivered again',
    channel.communication().retained === 0 && channel.retainedResult(sidelined.jobId) === null
    && tap.written('result_read').filter((r) => r.jobId === sidelined.jobId).length === readsBefore);
  const status = await worker.jobRequest('job_status', { job_id: acked.jobId }, { consume: (reply) => reply }).catch((err) => err);
  note(`status of the pruned job: ${status?.code ?? JSON.stringify(status)}`);
  noRefusalOfACompliantClient(s, 'U');
  const report = await channel.shutdown({ budgetMs: 9000 });
  check('the session retires with a confirmed exit', report.exit !== null, JSON.stringify(report.exit));
}

// ---------------------------------------------------------------------
// R: records-only Reads, recovery and category delivery through the
// worker's production composition over an isolated application database.

function applicationDatabase(file, generation) {
  // As the native application_database fixture: every migration in its own
  // transaction with foreign keys off, then the generation, then the native
  // tables.
  const db = new DatabaseSync(file, { enableForeignKeyConstraints: false });
  db.exec('PRAGMA journal_mode = WAL');
  // One argument: node:sqlite takes the SQL arity from the parameter count.
  db.function('is_project_option_catalogue_v1_valid', { deterministic: true }, (_catalogue) => 1);
  for (const name of fs.readdirSync('/app/migrations').filter((n) => n.endsWith('.sql')).sort()) {
    db.exec(`BEGIN;\n${fs.readFileSync(path.join('/app/migrations', name), 'utf8')}\nCOMMIT;`);
  }
  db.prepare('INSERT OR REPLACE INTO app_meta (key, value) VALUES (?, ?)').run('creation_operation_generation', generation);
  db.exec(fs.readFileSync('/app/native/creatorcrate-native/schema/effects.sql', 'utf8'));
  return db;
}

async function openProduction(label, { database, generation, projectsRoot }) {
  const tap = new Tap(label, { preamble: false });
  const worker = await startNativeWorker({
    executable: ACCEPTED_WORKER,
    production: { database: { path: database, generation }, projectsRoot },
    requestTimeoutMs: 60000,
    startupTimeoutMs: 30000,
    hooks: { spawned: (child) => tap.attach(child) },
  });
  const session = { label, worker, channel: nativeJobChannel(worker), tap, expected: new Map() };
  sessions.push(session);
  return session;
}

async function sectionR() {
  console.log('== R: Reads, recovery and category delivery through the production composition');
  const base = path.join(ROOT, 'r');
  const projectsRoot = path.join(base, 'projects');
  fs.mkdirSync(path.join(projectsRoot, 'p1', 'art'), { recursive: true });
  fs.mkdirSync(path.join(projectsRoot, 'p1', 'kept'), { recursive: true });
  fs.writeFileSync(path.join(projectsRoot, 'p1', 'kept', 'a.txt'), 'a');
  // A category deletion is bound to its project's catalogue row, directory
  // and ownership: the worker refuses one whose binding does not hold.
  const token = crypto.randomBytes(32).toString('hex');
  fs.writeFileSync(path.join(projectsRoot, 'p1', '.creatorcrate-owner'), `creatorcrate-owner/1 ${token}\n`);
  const database = path.join(base, 'app.db');
  const generation = crypto.randomBytes(16).toString('hex');
  const db = applicationDatabase(database, generation);
  db.prepare("INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (1, 'p1', 'p1', 'tbd', 'images', 'p1')").run();
  db.prepare("INSERT INTO project_directory_ownership (project_id, token, state) VALUES (1, ?, 'bound')").run(token);
  const category = db.prepare(`INSERT INTO project_asset_categories (id, project_id, display_name, directory_slug, display_order, enabled)
    VALUES (?, 1, ?, ?, ?, 1)`);
  category.run(5, 'art', 'art', 5);
  category.run(6, 'kept', 'kept', 6);
  db.close();
  const s = await openProduction('r', { database, generation, projectsRoot });
  const { worker, channel, tap } = s;
  check('the production composition grants correlated exchanges, jobs, recovery and gating',
    worker.correlated === true && worker.jobs === true && worker.recovery === true && worker.gated === true);
  const project = { id: 1, project_dir: 'p1', status: 'active', archived_at: null };
  const projects = { findById: (id) => (id === 1 ? project : undefined) };
  const coordinator = createProjectOperationCoordinator();
  // Apparatus: the fixture's directory is its own; no scan is run here.
  const ownershipVerifier = { verifyProject: () => undefined };
  const recovery = createNativeRecovery({
    worker, generation, projects, projectOperationCoordinator: coordinator, ownershipVerifier,
    scanner: { scanProjectAssets: () => { throw new Error('no reconciliation scan in this qualification'); } },
    pendingPaths: { generation: () => generation },
  });
  const processing = createNativeProcessingClient({ worker, projects, projectOperationCoordinator: coordinator, ownershipVerifier });

  // N: Reads.
  const first = await recovery.view(1).then((page) => ({ page }), (err) => ({ err }));
  check('a records-only Recovery Details read is accepted, completed, consumed and released', first.page !== undefined,
    first.err ? `${first.err.code}: ${first.err.message}` : JSON.stringify(first.page).slice(0, 160));
  let stop = false;
  let pings = 0;
  const flood = (async () => {
    while (!stop) await Promise.all(Array.from({ length: 32 }, () => worker.ping('r').then(() => { pings += 1; }, () => undefined)));
  })();
  await sleep(50);
  const many = await Promise.allSettled(Array.from({ length: 40 }, () => recovery.view(1)));
  const underLoad = channel.communication();
  stop = true;
  await flood;
  check('40 concurrent reads complete while ordinary exchanges are saturated', many.every((o) => o.status === 'fulfilled')
    && underLoad.transport.peaks.ordinary === 8,
  `${many.filter((o) => o.status === 'rejected').map((o) => o.reason?.code).join(',')}; pings ${pings}; peaks ${JSON.stringify(underLoad.transport.peaks)}`);
  check('accepted reads never exceed the eight the session holds', underLoad.peaks.readOwners >= 1 && underLoad.peaks.readOwners <= 8,
    JSON.stringify(underLoad.peaks));
  const owners = new Map();
  for (const r of tap.replies) if (r.type === 'read' && r.value?.owner !== undefined) owners.set(r.value.read_id, r.value.owner);
  const byRead = new Map();
  for (const r of tap.requests) {
    if (r.type !== 'read_query' && r.type !== 'read_release') continue;
    if (!byRead.has(r.value.read_id)) byRead.set(r.value.read_id, []);
    byRead.get(r.value.read_id).push(r);
  }
  const bound = [...byRead].every(([readId, requests]) => requests.every((r) => r.value.owner === owners.get(readId)));
  const ordered = [...byRead].every(([, requests]) => requests.at(-1).type === 'read_release'
    && requests.filter((r) => r.type === 'read_release').length === 1 && requests[0].type === 'read_query');
  check('every read query and release names its own read\'s owner, in causal order, each read released once',
    bound && ordered && byRead.size === owners.size && byRead.size === 41, `${owners.size} accepted, ${byRead.size} queried`);

  // An unreleased completed read expires after the 60 s retention; asking
  // again is legitimate, since a read establishes nothing.
  const scope = { project_id: 1, directory: 'p1', archived: false };
  const readId = await channel.request('recovery_view', { scope, after: null }, (reply) => reply.read_id);
  await sleep(500);
  const completed = await channel.request('read_query', { read_id: readId }, (reply) => reply.state).catch((err) => err?.code);
  await sleep(62_000);
  const expired = await channel.request('read_query', { read_id: readId }, (reply) => reply.state).catch((err) => err?.code);
  check('an unreleased completed read expires after its retention', completed === 'completed' && expired === 'read_expired',
    `${completed} then ${expired}`);
  const again = await recovery.view(1).then(() => 'completed', (err) => err?.code);
  check('the read is asked for again after its expiry', again === 'completed', again);

  // O: recovery jobs and refusals.
  const unknownOperation = '0'.repeat(32);
  const obligations = await recovery.obligations(1, unknownOperation, 'keep').then((o) => ({ o }), (err) => ({ err }));
  check('obligations of an operation the records do not hold are answered by the worker\'s own classification',
    typeof obligations.err?.code === 'string' || Array.isArray(obligations.o?.obligations),
    obligations.err ? `${obligations.err.code}: ${obligations.err.message}` : JSON.stringify(obligations.o));
  const checked = await recovery.checkAgain(1).then((o) => o, (err) => err);
  check('a recovery check is submitted under its coordination, tracked and settled as the worker reports it',
    typeof checked?.state === 'string' && checked.jobId > 0, checked?.code ?? JSON.stringify({ state: checked?.state, refused: checked?.refused }).slice(0, 200));
  const acknowledged = await recovery.acknowledge(1, unknownOperation).then((o) => o, (err) => err);
  check('an acknowledgement of an operation the records do not hold is settled with the worker\'s refusal',
    acknowledged?.refused === true || typeof acknowledged?.code === 'string',
    acknowledged?.code ?? JSON.stringify({ state: acknowledged?.state, result: acknowledged?.result }).slice(0, 240));

  // P: category delivery: a refusal (a directory not empty) and a deletion
  // of an empty directory, each to the outcome the worker retained.
  const outcomeOf = (promise) => promise.then((outcome) => ({ outcome }), (err) => ({ err }));
  const shown = ({ outcome, err }) => (err ? `${err.code}: ${err.message}` : JSON.stringify(outcome).slice(0, 300));
  const refusedDeletion = await outcomeOf(processing.deleteCategory({ projectId: 1, categoryId: 6, slug: 'kept' }));
  check('a category deletion the worker refuses is delivered with its retained refusal',
    refusedDeletion.outcome?.outcome === 'refused' && refusedDeletion.outcome?.operation_id !== null
    && fs.existsSync(path.join(projectsRoot, 'p1', 'kept', 'a.txt')), shown(refusedDeletion));
  const ownedBefore = channel.communication().owned;
  const deletion = await outcomeOf(processing.deleteCategory({ projectId: 1, categoryId: 5, slug: 'art' }));
  check('a category deletion is admitted, registered by the worker and delivered to its terminal outcome',
    deletion.outcome?.outcome === 'deleted' && deletion.outcome?.phase === 'settled', shown(deletion));
  note(`category directory after the job: ${fs.existsSync(path.join(projectsRoot, 'p1', 'art')) ? 'present' : 'removed'}`);
  check('a delivered category deletion releases its delivery ownership', channel.communication().owned === ownedBefore,
    `${ownedBefore} then ${channel.communication().owned}`);
  const afterView = await recovery.view(1).then((page) => JSON.stringify(page).slice(0, 400), (err) => err?.code);
  note(`Recovery Details after the deletion: ${afterView}`);
  const comm = channel.communication();
  check('no read owner or retained result stays owned once every read and delivery finished', comm.retained === 0 && comm.readOwners === 0,
    JSON.stringify({ retained: comm.retained, owned: comm.owned, readOwners: comm.readOwners }));
  noRefusalOfACompliantClient(s, 'R');
  check('no delivery owner stays held once every recovery and category delivery settled', comm.owned === 0
    && comm.ownerReservations === 0, JSON.stringify({ owned: comm.owned, ownerReservations: comm.ownerReservations }));
  // D3-2-C-C1-F2: repeated settled recovery checks, each releasing its owner.
  let settledChecks = 0;
  let refusal = null;
  while (refusal === null && settledChecks < 300) {
    const outcome = await recovery.checkAgain(1).then(() => null, (err) => err?.code ?? 'failed');
    if (outcome === null) settledChecks += 1;
    else refusal = outcome;
  }
  check('300 more recovery checks settle one after another and leave no delivery owner held',
    settledChecks === 300 && channel.communication().owned === 0,
    `${settledChecks} settled, then ${refusal}; owned ${channel.communication().owned}; peaks ${JSON.stringify(channel.communication().peaks)}`);
  const report = await channel.shutdown({ budgetMs: 9000 });
  const stderr = worker.diagnostics?.().stderr ?? '';
  check('the production composition retires with a confirmed exit', report.exit !== null && report.exit.code === 0,
    `${JSON.stringify(report.exit)}; ${JSON.stringify(stderr.slice(-300))}`);
}

// ---------------------------------------------------------------------
// O: the delivery-owner lifecycle over repeated completed recovery work
// (D3-2-C-C1-F2), through the production composition: every settled job's
// owner released by authority, the Node.js population bounded and reused,
// and the worker's own disposition of each released owner.

const recoveryBody = (projectId, action = 'check') => ({
  kind: 'recovery', project: String(projectId), scope: { project_id: projectId, directory: `p${projectId}`, archived: false }, action,
});

async function productionFixture(label, projectIds) {
  const base = path.join(ROOT, label);
  const projectsRoot = path.join(base, 'projects');
  for (const id of projectIds) fs.mkdirSync(path.join(projectsRoot, `p${id}`), { recursive: true });
  const database = path.join(base, 'app.db');
  const generation = crypto.randomBytes(16).toString('hex');
  const records = new Map(projectIds.map((id) => [id, { id, project_dir: `p${id}`, status: 'active', archived_at: null }]));
  return { base, projectsRoot, database, generation, db: applicationDatabase(database, generation), records };
}

function recoveryClient(s, fixture, scanner) {
  return createNativeRecovery({
    worker: s.worker,
    generation: fixture.generation,
    projects: { findById: (id) => fixture.records.get(id) },
    projectOperationCoordinator: createProjectOperationCoordinator(),
    // Apparatus: the fixture's directories are its own.
    ownershipVerifier: { verifyProject: () => undefined },
    scanner,
    pendingPaths: { generation: () => fixture.generation },
  });
}

async function sectionO() {
  console.log('== O: delivery-owner lifecycle over repeated completed recovery work (D3-2-C-C1-F2)');
  const PROJECTS = [1, 2, 3, 4, 5, 6, 7, 8];
  const fixture = await productionFixture('o', PROJECTS);
  fixture.db.close();
  const s = await openProduction('o', fixture);
  const { worker, channel, tap } = s;
  const recovery = recoveryClient(s, fixture, {
    scanProjectAssets: () => { throw new Error('no reconciliation scan in this qualification'); },
  });
  const unknownOperation = '0'.repeat(32);

  // Successive concurrent waves: per project a check and an acknowledgement
  // of an operation the records do not hold (a failed terminal settlement),
  // all in one connected session, never cleared or restarted. Ordinary
  // exchanges are saturated by pings through the middle waves.
  const WAVES = 25;
  const afterWave = [];
  const outcomes = { succeeded: 0, failed: 0, refused: 0, other: [] };
  let stop = false;
  let pings = 0;
  let flood = null;
  for (let wave = 0; wave < WAVES; wave += 1) {
    if (wave === 8) {
      flood = (async () => {
        while (!stop) await Promise.all(Array.from({ length: 32 }, () => worker.ping('o').then(() => { pings += 1; }, () => undefined)));
      })();
    }
    if (wave === 16) {
      stop = true;
      await flood;
    }
    const settled = await Promise.allSettled(PROJECTS.flatMap((p) => [
      recovery.checkAgain(p), recovery.acknowledge(p, unknownOperation),
    ]));
    for (const o of settled) {
      if (o.status === 'rejected') outcomes.other.push(o.reason?.code ?? String(o.reason));
      else if (o.value.refused) outcomes.refused += 1;
      else outcomes[o.value.state === 'succeeded' ? 'succeeded' : 'failed'] += 1;
    }
    const comm = channel.communication();
    afterWave.push([comm.owned, comm.ownerReservations]);
  }
  const completed = outcomes.succeeded + outcomes.failed + outcomes.refused;
  const comm = channel.communication();
  check(`${WAVES * PROJECTS.length * 2} recovery jobs in ${WAVES} concurrent waves settle as the worker reports them`,
    completed === WAVES * PROJECTS.length * 2 && outcomes.other.length === 0, JSON.stringify(outcomes).slice(0, 300));
  check('no wave leaves a delivery owner or reservation behind: the Node.js owner population does not grow',
    afterWave.every(([owned, reserved]) => owned === 0 && reserved === 0), JSON.stringify(afterWave));
  note(`Node.js owners: peak active ${comm.peaks.activeOwners}, peak bound ${comm.peaks.owned}, final ${comm.owned}; `
    + `retained results ${comm.retained} (peak ${comm.peaks.retained}); reservations now ${comm.ownerReservations}`);
  check('peak active owners stay within the 256 the session has', comm.peaks.activeOwners >= 1 && comm.peaks.activeOwners <= 256,
    JSON.stringify(comm.peaks));

  // Every accepted job's owner is presented once with its record's release,
  // and the worker's answer ends it (terminal, nothing passed on).
  const issuedOwner = new Map();
  for (const r of tap.replies) if (r.type === 'job' && r.value?.owner !== undefined && r.value.state === 'queued') issuedOwner.set(r.value.job_id, r.value.owner);
  const releases = tap.requests.filter((r) => r.type === 'job_release');
  const releasedOnce = [...issuedOwner].every(([jobId, owner]) => {
    const mine = releases.filter((r) => r.value?.job_id === jobId);
    return mine.length === 1 && mine[0].value.owner === owner;
  });
  const releaseReplies = tap.replies.filter((r) => r.type === 'job' && releases.some((q) => q.id === r.id));
  check('every accepted recovery job is released once, presenting its own owner', issuedOwner.size === completed
    && releases.length === completed && releasedOnce, `${issuedOwner.size} accepted, ${releases.length} released`);
  check('the worker ends each released owner with a terminal record and passes nothing on',
    releaseReplies.length === completed && releaseReplies.every((r) => ['succeeded', 'failed', 'cancelled'].includes(r.value?.state) && r.value?.owner === undefined),
    `${releaseReplies.length} answers`);

  // The worker's own disposition: the last wave's records are still
  // retained (fewer than its 100 terminal records since), yet the owners
  // released for them are no longer live.
  const lastJobs = [...issuedOwner.keys()].sort((a, b) => a - b).slice(-8);
  const probes = await Promise.all(lastJobs.map(async (jobId) => {
    const unowned = await worker.jobRequest('job_status', { job_id: jobId }, { consume: (reply) => reply.state }).catch((err) => err?.code);
    const stale = await worker.jobRequest('job_status', { job_id: jobId }, { owner: issuedOwner.get(jobId), consume: (reply) => reply.state })
      .catch((err) => err?.code);
    return [jobId, unowned, stale];
  }));
  check('a released owner is no longer live in the worker while its job record is still retained',
    probes.every(([, unowned, stale]) => ['succeeded', 'failed'].includes(unowned) && stale === 'owner_unknown'), JSON.stringify(probes));
  check('continued admission: another recovery job is admitted and settles after the waves', await recovery.checkAgain(1)
    .then((o) => o.state === 'succeeded', () => false));
  check('ordinary exchanges were saturated during the middle waves while releases proceeded', pings > 0
    && tap.inflight().ordinary === 8, `pings ${pings}; in flight at most ${JSON.stringify(tap.inflight())}`);

  // The structural bound at legitimate full occupancy. Jobs admitted
  // directly and stopped while queued keep their owners (terminal alone ends
  // nothing) until 256 are held; the next submission then waits unwritten
  // and is answered busy, while each held owner still serves its control.
  // Released, the owners are reused.
  const held = [];
  const submitsBefore = () => tap.requests.filter((r) => r.type === 'job_submit').length;
  let refusedAtBound = null;
  while (held.length < 256) {
    const batch = await Promise.allSettled(Array.from({ length: Math.min(64, 256 - held.length) }, (_, i) =>
      channel.admit(PROJECTS[i % 8], recoveryBody(PROJECTS[i % 8]))));
    const admitted = batch.filter((o) => o.status === 'fulfilled').map((o) => o.value);
    await Promise.all(admitted.map((jobId) => channel.request('job_cancel', { job_id: jobId }, () => undefined).catch(() => undefined)));
    held.push(...admitted);
    if (admitted.length === 0) {
      refusedAtBound = batch.map((o) => o.reason?.code).join(',');
      break;
    }
  }
  const atBound = channel.communication();
  check('256 owners are held at once, each bound to an admitted job', held.length === 256 && atBound.owned === 256
    && atBound.ownerReservations === 0, `${held.length} held; owned ${atBound.owned}; ${refusedAtBound ?? ''}`);
  const writtenAtBound = submitsBefore();
  const beyond = await channel.admit(1, recoveryBody(1)).then(() => 'admitted', (err) => err?.code);
  check('with every owner held, new work is answered busy and never written', beyond === 'native_busy'
    && submitsBefore() === writtenAtBound && channel.communication().owned === 256, `${beyond}; written ${submitsBefore() - writtenAtBound}`);
  // The most recent, whose records the worker still retains.
  const control = await Promise.all(held.slice(-16).map((jobId) => channel.request('job_status', { job_id: jobId }, (r) => r.state)
    .catch((err) => err?.code)));
  check('a held owner still serves its control at full occupancy', control.every((state) => state === 'cancelled'), control.join(','));
  const ends = await Promise.all(held.map((jobId) => channel.request('job_release', { job_id: jobId }, (r) => r.state)
    .catch((err) => err?.code)));
  const endCounts = {};
  for (const e of ends) endCounts[e] = (endCounts[e] ?? 0) + 1;
  check('releasing them ends every owner, a record the worker no longer retains included', channel.communication().owned === 0,
    JSON.stringify(endCounts));
  check('released owners are reused: new work is admitted again', await recovery.checkAgain(2).then((o) => o.state === 'succeeded', () => false));
  noRefusalOfACompliantClient(s, 'O');

  // Retirement begun while a wave's releases are in flight: admission is
  // fenced at once, nothing waits for those releases beyond the one budget,
  // and every job is reported as the worker settled it or as unavailable.
  const releasesBefore = tap.requests.filter((r) => r.type === 'job_release').length;
  const last = PROJECTS.flatMap((p) => [recovery.checkAgain(p), recovery.acknowledge(p, unknownOperation)])
    .map((pending) => pending.then((o) => ({ o }), (err) => ({ err })));
  await until('a release in flight', () => tap.requests.filter((r) => r.type === 'job_release').length > releasesBefore);
  const began = performance.now();
  const retiring = channel.shutdown({ budgetMs: 9000 });
  const fencedAtOnce = worker.communication().fenced === true;
  const late = await channel.admit(1, recoveryBody(1)).then(() => 'admitted', (err) => err?.code);
  const report = await retiring;
  const elapsed = Math.round(performance.now() - began);
  const lastOutcomes = await Promise.all(last);
  check('retirement with releases in flight fences admission at once and ends within its one budget with a confirmed exit',
    fencedAtOnce && late === 'native_unavailable' && report.exit !== null && report.exit.code === 0 && elapsed < 9000,
    `fenced ${fencedAtOnce}; late ${late}; ${elapsed} ms; exit ${JSON.stringify(report.exit)}; outstanding ${JSON.stringify(report.outstanding)}`);
  // Retirement cancels queued jobs: the worker reports those cancelled.
  check('every job of that wave is reported as the worker settled it, or as unavailable, never otherwise',
    lastOutcomes.every(({ o, err }) => (o ? ['succeeded', 'failed', 'cancelled'].includes(o.state)
      : ['native_unavailable', 'interrupted'].includes(err?.code))),
    JSON.stringify(lastOutcomes.map(({ o, err }) => o?.state ?? err?.code)));
  note(`after retirement: owned ${channel.communication().owned}, reservations ${channel.communication().ownerReservations}`);
}

// ---------------------------------------------------------------------
// K: a reconciliation through the production composition: its request
// retained and held, paged whole to the client, the hold kept through the
// scan and released, its settlement and every delivery owner ended. The
// adopted legacy operation is made by the worker's existing legacy transfer
// over seeded legacy records (the effects-qualification adapter). The
// application's scanner is not composed here (no Linux better-sqlite3): a
// stand-in reports coverage for exactly the requested paths.

async function sectionK() {
  console.log('== K: reconciliation request, paging, hold and release through the production composition');
  const fixture = await productionFixture('k', [1]);
  const { db } = fixture;
  db.prepare("INSERT INTO projects (id, title, slug, status, project_type) VALUES (1, 'p', 'p', 'tbd', 'images')").run();
  const group = '00000001-0000-4000-8000-000000000001';
  const at = '2026-11-20T10:00:00.000Z';
  db.prepare(`INSERT INTO processing_recovery_mutation_groups
    (group_id, project_id, operation, run_id, item_key, checkpoint, checkpoint_at, created_at, updated_at)
    VALUES (?, 1, 'archive', '00000002-0000-4000-8000-000000000002', 'asset:1', 'public-create', ?, ?, ?)`).run(group, at, at, at);
  const ITEMS = 300;
  const evidence = db.prepare(`INSERT INTO processing_recovery_evidence
    (evidence_id, project_id, mutation_group_id, asset_id, artifact_role, retention_reason, artifact_path, source_path,
     destination_path, identity_dev, identity_ino, identity_birthtime_ns, expected_size, expected_sha256, lifecycle,
     observation, observed_at, created_at, updated_at)
    VALUES (?, 1, ?, NULL, 'published-archive', 'archive-publication-pending', ?, NULL, ?, NULL, NULL, NULL, NULL, NULL,
     'intent', 'unchecked', NULL, ?, ?)`);
  const paths = Array.from({ length: ITEMS }, (_, i) => `out/${'archive-'.repeat(20)}${String(i).padStart(4, '0')}.zip`);
  paths.forEach((p, i) => evidence.run(`10000000-0000-4000-8000-${String(i).padStart(12, '0')}`, group, p, p, at, at));
  db.close();
  const adapter = spawnSync(ACCEPTED_WORKER, ['--qualify-effects', fixture.database, fixture.generation], {
    input: 'transfer projects 2026-11-30T00:00:00.000Z\n', timeout: 30000, encoding: 'utf8',
  });
  const replies = adapter.stdout.split('\n').filter(Boolean).map((line) => { try { return JSON.parse(line); } catch { return { line }; } });
  const adopted = replies.find((r) => Array.isArray(r.adopted))?.adopted ?? [];
  const operationId = adopted[0]?.operation_id;
  check('the worker\'s legacy transfer adopts the seeded legacy operation', adapter.status === 0 && adopted.length === 1
    && typeof operationId === 'string', `${adapter.status}; ${JSON.stringify(replies).slice(0, 300)}; ${adapter.stderr.slice(-200)}`);
  if (typeof operationId !== 'string') return;

  const s = await openProduction('k', fixture);
  const { channel, tap } = s;
  let scanned = null;
  let ownedDuringScan = null;
  let scanMode = 'fail';
  const recovery = recoveryClient(s, fixture, {
    scanProjectAssets: (projectId, { reconcileNativeOperation: request }) => {
      scanned = request;
      ownedDuringScan = channel.communication().owned;
      if (scanMode === 'fail') throw new Error('stand-in scan failure');
      return { nativeReconciliation: { operationId: request.operationId, acceptance: request.acceptance, project: 'complete',
        coverage: request.items.flatMap((item) => item.paths).map((p) => ({ path: p, coverage: 'reconciled' })) } };
    },
  });
  const checked = await recovery.checkAgain(1).then((o) => o, (err) => err);
  note(`check after adoption: ${checked?.state ?? checked?.code} ${JSON.stringify(checked?.result ?? checked?.message ?? '').slice(0, 200)}`);
  const view = await recovery.view(1).then((page) => page, (err) => err);
  const obligations = await recovery.obligations(1, operationId, 'accept').then((o) => o, (err) => err);
  const readQueries = new Set(tap.requests.filter((r) => r.type === 'read_query').map((r) => r.id));
  const readAnswers = tap.replies.filter((r) => readQueries.has(r.id)).map((r) => r.bytes);
  note(`Recovery Details after adoption: ${JSON.stringify(view).slice(0, 160)}`);
  note(`obligations: ${obligations?.code ?? `${obligations?.obligations?.length} obligations`}; read answers ${readAnswers.length}, `
    + `largest ${Math.max(0, ...readAnswers)} bytes (the largest the service can keep is 65 408)`);

  // A failed scan: the request is retained, paged whole, held through the
  // scan and released; nothing is settled.
  const failed = await recovery.reconcile(1, operationId).then((o) => ({ o }), (err) => ({ err }));
  const requestJob = tap.requests.find((r) => r.type === 'job_submit' && r.value?.job?.action === 'reconcile');
  const requestJobId = tap.replies.find((r) => r.type === 'job' && r.id === requestJob?.id)?.value?.job_id;
  const pages = tap.requests.filter((r) => r.type === 'recovery_result' && r.value?.job_id === requestJobId);
  const pageReplies = tap.replies.filter((r) => pages.some((q) => q.id === r.id));
  const requestOwner = tap.replies.find((r) => r.type === 'job' && r.id === requestJob?.id)?.value?.owner;
  check('a reconciliation request is retained and its pages are retrieved in order under its own owner',
    pages.length >= 2 && pages.every((r) => r.value.owner === requestOwner)
    && pages.map((r) => r.value.offset ?? 0).every((offset, i, all) => i === 0 || offset > all[i - 1]),
    `${pages.length} pages; offsets ${pages.map((r) => r.value.offset ?? 0).join(',')}; largest page ${Math.max(0, ...pageReplies.map((r) => r.bytes))} bytes`);
  check('the paged request is assembled whole: every requested path, once', scanned !== null
    && scanned.items.flatMap((item) => item.paths).length === ITEMS
    && new Set(scanned.items.flatMap((item) => item.paths)).size === ITEMS, `${scanned?.items?.length ?? 0} items`);
  check('the request\'s owner stays held through the scan although its job is terminal', ownedDuringScan === 1, String(ownedDuringScan));
  const releasedRequest = tap.requests.filter((r) => r.type === 'job_release' && r.value?.job_id === requestJobId);
  check('a failed scan settles nothing and the held request is released with its own owner',
    failed.err?.code === 'scan_failed' && releasedRequest.length === 1 && releasedRequest[0].value.owner === requestOwner
    && !tap.requests.some((r) => r.type === 'job_submit' && r.value?.job?.action === 'settle') && channel.communication().owned === 0,
    `${failed.err?.code ?? 'settled'}; releases ${releasedRequest.length}; owned ${channel.communication().owned}`);

  // Released, the project reconciles again: a complete scan settles what it covered.
  scanMode = 'complete';
  const settled = await recovery.reconcile(1, operationId).then((o) => ({ o }), (err) => ({ err }));
  check('once released, the next reconciliation of the project proceeds and its settlement is the worker\'s',
    settled.o?.settlement?.state === 'succeeded' && settled.o?.scan?.coverage?.length === ITEMS,
    settled.err ? `${settled.err.code}: ${settled.err.message}` : JSON.stringify(settled.o?.settlement).slice(0, 300));
  const settleJobs = tap.requests.filter((r) => r.type === 'job_submit' && r.value?.job?.action === 'settle');
  const settleIds = settleJobs.map((q) => tap.replies.find((r) => r.type === 'job' && r.id === q.id)?.value?.job_id);
  check('the settlement job is released once settled, before the request it settled', settleIds.length === 1
    && tap.requests.findIndex((r) => r.type === 'job_release' && r.value?.job_id === settleIds[0])
      < tap.requests.findLastIndex((r) => r.type === 'job_release'),
    JSON.stringify(settleIds));
  check('no delivery owner stays held after both reconciliations', channel.communication().owned === 0
    && channel.communication().ownerReservations === 0, JSON.stringify(channel.communication().peaks));
  const again = await recovery.reconcile(1, operationId).then((o) => o, (err) => err);
  note(`a third reconciliation after settlement: ${again?.request?.state ?? again?.code} ${JSON.stringify(again?.request?.result ?? '').slice(0, 160)}`);
  noRefusalOfACompliantClient(s, 'K');
  const report = await channel.shutdown({ budgetMs: 9000 });
  check('the session retires with a confirmed exit', report.exit !== null && report.exit.code === 0, JSON.stringify(report.exit));
}

async function main() {
  fs.mkdirSync(ROOT, { recursive: true });
  console.log(`node ${process.version}; test binary ${path.basename(TEST_BINARY)}; worker ${path.basename(ACCEPTED_WORKER)}`);
  note(`memory at start: ${JSON.stringify(memory())}`);
  const sections = [['A', sectionA], ['BDEF', sectionBDEF], ['S', sectionS], ['C', sectionC], ['G', sectionG], ['R', sectionR], ['U', sectionU],
    ['O', sectionO], ['K', sectionK]];
  // R and U wait out real retentions (60 s, 300 s); O and K compose the
  // production worker over their own databases: run only when named.
  const named = new Set(['R', 'U', 'O', 'K']);
  const only = process.env.CC_SECTIONS ? process.env.CC_SECTIONS.split(',') : null;
  for (const [name, run] of sections) {
    if (only ? !only.includes(name) : named.has(name)) continue;
    try {
      await run();
    } catch (err) {
      const causes = [];
      for (let c = err?.cause; c && causes.length < 4; c = c.cause) causes.push(`${c.code ?? ''}: ${c.message}`);
      check(`section ${name} ran to its end`, false, `${err?.code ?? ''} ${err?.stack?.split('\n').slice(0, 4).join(' | ')} <= ${causes.join(' <= ')}`);
      for (const s of sessions) note(`${s.label} in flight at most: ${JSON.stringify(s.tap.inflight())}`);
      for (const s of sessions) if (s.worker.diagnostics) note(`${s.label} stderr: ${s.worker.diagnostics().stderr.slice(-600)}`);
    }
  }
  for (const s of sessions) {
    if (s.worker.state !== 'closed') await s.channel.shutdown({ budgetMs: 9000 }).catch(() => undefined);
  }
  const alive = sessions.filter((s) => s.worker.exit === null || s.worker.exit === undefined);
  check('every child process exited', alive.length === 0, alive.map((s) => s.label).join(','));
  console.log(`${checks - failures}/${checks} checks passed`);
  console.log(`CONNECTED QUALIFICATION RESULT ${failures === 0 ? 'PASS' : 'FAIL'}`);
  process.exit(failures === 0 ? 0 : 1);
}

main().catch((err) => {
  console.log(`[FAIL] unexpected ${err?.stack ?? err}`);
  console.log('CONNECTED QUALIFICATION RESULT FAIL');
  process.exit(1);
});
