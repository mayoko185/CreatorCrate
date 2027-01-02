// Stand-in worker for supervisor failure cases the real Rust worker cannot
// produce on demand. Run as `node native-worker-fixture.js <mode> --protocol-stdio`.
import { closeSync, readSync } from 'node:fs';
import { FrameDecoder, encodeFrame } from '../../src/native/worker-protocol.js';

const [mode, flag] = process.argv.slice(2);
if (flag !== '--protocol-stdio') {
  process.stderr.write('fixture: expected --protocol-stdio\n');
  process.exit(2);
}

const identity = { name: 'creatorcrate-native-worker', version: '0.0.0', target: 'fixture', profile: 'test' };
const send = (message) => process.stdout.write(encodeFrame(message));
const sendHello = (overrides = {}) => send({ type: 'hello', protocol: 3, worker: identity, ...overrides });
const helloFrame = () => encodeFrame({ type: 'hello', protocol: 3, worker: identity });
const sendRaw = (text) => {
  const body = Buffer.from(text);
  const header = Buffer.alloc(4);
  header.writeUInt32BE(body.length, 0);
  process.stdout.write(Buffer.concat([header, body]));
};
// Keeps the process alive regardless of stdin.
const stayAlive = () => setInterval(() => {}, 1 << 30);
const STAYS_AFTER_EOF = new Set(['silent', 'ignore-eof', 'ignore-term', 'close-stdout', 'close-stdin', 'jobs-recovery-silent']);

const onHello = {
  silent: () => {},
  incompatible: () => sendHello({ protocol: 1 }),
  'wrong-name': () => sendHello({ worker: { ...identity, name: 'some-other-worker' } }),
  'echo-hello': () => send({ type: 'hello', protocol: 3 }),
  jobs: () => sendHello({ capabilities: ['jobs'] }),
  'jobs-wrong-id': () => sendHello({ capabilities: ['jobs'] }),
  'jobs-denied': () => sendHello({ capabilities: [] }),
  'jobs-recovery': () => sendHello({ capabilities: ['jobs', 'recovery'] }),
  'jobs-recovery-reads': () => sendHello({ capabilities: ['jobs', 'recovery'] }),
  // Never answers a job request, as a worker whose reply was lost.
  'jobs-recovery-silent': () => sendHello({ capabilities: ['jobs', 'recovery'] }),
  // A valid hello and an unsolicited pong in a single write, so the
  // supervisor receives both in one stdout chunk.
  'hello-pong': () => process.stdout.write(Buffer.concat([helloFrame(), encodeFrame({ type: 'pong', id: 1 })])),
  'not-json': () => {
    const body = Buffer.from('not json');
    const header = Buffer.alloc(4);
    header.writeUInt32BE(body.length, 0);
    process.stdout.write(Buffer.concat([header, body]));
  },
};

function readFullySync(buffer) {
  let filled = 0;
  while (filled < buffer.length) {
    try {
      const count = readSync(0, buffer, filled, buffer.length - filled, null);
      if (count === 0) process.exit(5);
      filled += count;
    } catch (err) {
      if (err.code !== 'EAGAIN') throw err;
    }
  }
}

if (mode === 'exit-early') {
  process.stderr.write('fixture: failing before the handshake\n');
  process.exit(3);
}
// process.exit() discards stderr output Node has not yet written, so a normal
// exit waits for the flood's write to complete.
let stderrWritten = Promise.resolve();
if (mode === 'stderr-flood') {
  stderrWritten = new Promise((resolve) => {
    process.stderr.write(`${'x'.repeat(1023)}\n`.repeat(256), () => resolve());
  });
}
if (STAYS_AFTER_EOF.has(mode)) stayAlive();

// `jobs-recovery-reads`: answers every exchange at once, as protocol 3
// requires. A `recovery_view` is accepted pending and completes only on its
// third query, as a slow read would; job queries meanwhile report job 1
// waiting for a deferred database write. Each release is logged to stderr.
const reads = new Map();
let nextRead = 1;
function serveReads(message) {
  const read = (state, extra = {}) => send({ type: 'read', id: message.id, read_id: message.read_id, state, ...extra });
  if (message.type === 'recovery_view') {
    const readId = nextRead;
    nextRead += 1;
    reads.set(readId, 0);
    send({ type: 'read', id: message.id, read_id: readId, state: 'pending' });
  } else if (message.type === 'read_query' || message.type === 'read_release') {
    if (!reads.has(message.read_id)) {
      send({ type: 'error', id: message.id, code: 'read_expired', message: `read ${message.read_id} is no longer retained` });
    } else if (message.type === 'read_release') {
      reads.delete(message.read_id);
      process.stderr.write(`fixture: read ${message.read_id} released\n`);
      read('released');
    } else {
      const queries = reads.get(message.read_id) + 1;
      reads.set(message.read_id, queries);
      if (queries < 3) read('pending');
      else read('completed', { result: { type: 'recovery_view', page: { processing_restricted: false, unadopted_legacy: { groups: 0, files: 0, gated: false }, entries: [], next: null } } });
    }
  } else if (message.type === 'job_query') {
    send({
      type: 'job', id: message.id, job_id: message.job_id, kind: 'recovery', project: '7', state: 'running',
      stop_requested: false, progress: { completed: 0, total: 0 },
      write: { state: 'deferred', reason: 'contention', uncertain: false },
    });
  } else {
    send({ type: 'error', id: message.id, code: 'unsupported_message', message: `unsupported message type "${message.type}"` });
  }
}
// `correlated`: grants the requested capabilities, correlated exchanges
// included, and answers each request by its id as directed by its own
// fields: after `delay_ms`; with `reply` sent verbatim ($ID replaced by the
// request id, $SID by the session); `hold: true` until a request with
// `release: true` arrives; `big: n` with a reply whose failure is n bytes.
// `engine_query` reports `max_outstanding`, the most requests it held
// unanswered at once, and each held request is logged to stderr.
const SESSION = '18446744073709551615';
let outstanding = 0;
let maxOutstanding = 0;
const heldReplies = [];
function correlatedHello(message) {
  const requested = Array.isArray(message.capabilities) ? message.capabilities : [];
  const granted = ['jobs', 'recovery', 'correlated'].filter((name) => requested.includes(name));
  sendHello({ capabilities: granted, exchanges: { ordinary: 8, bulk: 8, control: 8, retirement: 1 }, session: SESSION });
}
function serveCorrelated(message) {
  outstanding += 1;
  maxOutstanding = Math.max(maxOutstanding, outstanding);
  const answer = () => {
    outstanding -= 1;
    if (typeof message.reply === 'string') {
      sendRaw(message.reply.replaceAll('$ID', String(message.id)).replaceAll('$SID', SESSION));
    } else if (message.type === 'engine_query' || message.type === 'engine_shutdown') {
      const admission = message.type === 'engine_shutdown' ? 'stopping' : 'open';
      send({
        type: 'engine', id: message.id, admission, queued: 0, running: 0, stopping: 0, retained: 0, settled: true,
        max_outstanding: maxOutstanding,
      });
    } else {
      send({
        type: 'job', id: message.id, job_id: message.job_id ?? 1, kind: 'stage_file', project: 'p',
        state: message.big ? 'failed' : 'queued', stop_requested: false, progress: { completed: 0, total: 1 },
        ...(message.big ? { failure: 'f'.repeat(message.big) } : {}),
        ...(message.type === 'job_submit' ? { owner: String(100 + message.submission) } : {}),
      });
    }
  };
  if (message.release) for (const held of heldReplies.splice(0)) held();
  if (message.hold) {
    heldReplies.push(answer);
    process.stderr.write(`fixture: holding ${message.id}\n`);
  } else if (message.delay_ms) setTimeout(answer, message.delay_ms);
  else answer();
}

// Linux honours this; on Windows a SIGTERM request terminates the process regardless.
if (mode === 'ignore-term') process.on('SIGTERM', () => {});

if (mode === 'close-stdin') {
  // process.stdin is never used here: closing a descriptor libuv is polling
  // aborts Node. With the only read end closed, the supervisor's next write
  // fails with a broken pipe.
  const header = Buffer.alloc(4);
  readFullySync(header);
  readFullySync(Buffer.alloc(header.readUInt32BE(0)));
  sendHello();
  closeSync(0);
} else {
  const decoder = new FrameDecoder();
  let greeted = false;
  process.stdin.on('data', (chunk) => {
    for (const message of decoder.push(chunk)) {
      if (!greeted) {
        greeted = true;
        if (mode === 'correlated') correlatedHello(message);
        else if (onHello[mode]) onHello[mode]();
        else sendHello();
        continue;
      }
      if (mode === 'correlated') {
        serveCorrelated(message);
        continue;
      }
      // Canned job replies exercise the supervisor's transport only; the real
      // job engine is covered by the Rust tests and the job process tests. A
      // string `reply` field is sent verbatim, with $ID replaced by the
      // request id, so tests can deliver replies JSON.stringify cannot write.
      if (mode === 'jobs-recovery-silent') continue;
      if (mode === 'jobs-recovery-reads') {
        serveReads(message);
        continue;
      }
      if (mode.startsWith('jobs') && message.type !== 'ping') {
        if (typeof message.reply === 'string') {
          sendRaw(message.reply.replaceAll('$ID', String(message.id)));
        } else if (message.type === 'job_query' && message.job_id === 404) {
          send({ type: 'error', id: message.id, code: 'unknown_job', message: 'job 404 was not issued by this worker session' });
        } else if (message.type.startsWith('engine_')) {
          const admission = { engine_drain: 'draining', engine_shutdown: 'stopping' }[message.type] ?? 'open';
          send({ type: 'engine', id: message.id, admission, queued: 0, running: 0, stopping: 0, retained: 0, settled: true });
        } else {
          send({
            type: 'job', id: mode === 'jobs-wrong-id' ? message.id + 1 : message.id, job_id: 1, kind: 'stage_file',
            project: 'p', state: 'queued', stop_requested: false, progress: { completed: 0, total: 1 },
          });
        }
        continue;
      }
      if (message.type !== 'ping') continue;
      if (mode === 'exit-on-ping') {
        process.stderr.write('fixture: exiting on ping\n');
        process.exit(4);
      }
      if (mode === 'no-pong') continue;
      if (mode === 'wrong-id') send({ type: 'pong', id: message.id + 1 });
      else if (mode === 'oversized') {
        const header = Buffer.alloc(4);
        header.writeUInt32BE(70_000, 0);
        process.stdout.write(header);
      } else if (mode === 'close-stdout') {
        // fd 1 is only written, never polled, so closing it directly is safe;
        // Node refuses to destroy process.stdout.
        closeSync(1);
      } else send({ type: 'pong', id: message.id, payload: message.payload });
    }
  });
  process.stdin.on('end', () => {
    if (!STAYS_AFTER_EOF.has(mode)) stderrWritten.then(() => process.exit(0));
  });
}
