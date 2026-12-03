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
const sendHello = (overrides = {}) => send({ type: 'hello', protocol: 1, worker: identity, ...overrides });
const helloFrame = () => encodeFrame({ type: 'hello', protocol: 1, worker: identity });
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
  incompatible: () => sendHello({ protocol: 2 }),
  'wrong-name': () => sendHello({ worker: { ...identity, name: 'some-other-worker' } }),
  'echo-hello': () => send({ type: 'hello', protocol: 1 }),
  jobs: () => sendHello({ capabilities: ['jobs'] }),
  'jobs-wrong-id': () => sendHello({ capabilities: ['jobs'] }),
  'jobs-denied': () => sendHello({ capabilities: [] }),
  'jobs-recovery': () => sendHello({ capabilities: ['jobs', 'recovery'] }),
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
        if (onHello[mode]) onHello[mode]();
        else sendHello();
        continue;
      }
      // Canned job replies exercise the supervisor's transport only; the real
      // job engine is covered by the Rust tests and the job process tests. A
      // string `reply` field is sent verbatim, with $ID replaced by the
      // request id, so tests can deliver replies JSON.stringify cannot write.
      if (mode === 'jobs-recovery-silent') continue;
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
