// Real Node-to-Rust communication: spawns the compiled worker in its private
// protocol mode and talks to it through src/native/worker-protocol.js. The
// spawning here is a disposable test harness, not worker supervision.
//
// CREATORCRATE_NATIVE_WORKER names a Linux worker executable built from
// native/. An explicit qualification run also sets
// CREATORCRATE_NATIVE_QUALIFICATION=1; the suite then fails instead of skipping
// when the worker is missing or unusable, so a qualification result always
// comes from the real worker. Without either variable (for example ordinary
// development on Windows) the suite is skipped.
import { execFileSync, spawn } from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';
import { describe, expect, it } from 'vitest';
import {
  FrameDecoder, WORKER_PROTOCOL, WorkerErrorResponse,
  encodeFrame, helloMessage, pingMessage, readHelloReply, readPingReply,
} from '../src/native/worker-protocol.js';

const WORKER = process.env.CREATORCRATE_NATIVE_WORKER;
const QUALIFICATION = Boolean(process.env.CREATORCRATE_NATIVE_QUALIFICATION);
const PROTOCOL_FLAG = '--protocol-stdio';
const { headerBytes, maxMessageBytes } = WORKER_PROTOCOL;

// Runs `--build-info`; a missing, non-executable or non-Linux worker throws.
function readBuildInfo() {
  if (!WORKER) {
    throw new Error('CREATORCRATE_NATIVE_QUALIFICATION is set but CREATORCRATE_NATIVE_WORKER is not');
  }
  let buildInfo;
  try {
    buildInfo = execFileSync(WORKER, ['--build-info'], { encoding: 'utf8' });
  } catch (err) {
    throw new Error(`native worker ${WORKER} is not usable: ${err.message}`);
  }
  if (!/^creatorcrate-native-worker \d+\.\d+\.\d+\n/.test(buildInfo) || !/^target: \S+-linux-\S+$/m.test(buildInfo)) {
    throw new Error(`native worker ${WORKER} is not a Linux creatorcrate-native-worker:\n${buildInfo}`);
  }
  return buildInfo;
}

function rawFrame(payload) {
  const body = Buffer.from(payload);
  const header = Buffer.alloc(headerBytes);
  header.writeUInt32BE(body.length, 0);
  return Buffer.concat([header, body]);
}

function lengthHeader(length) {
  const header = Buffer.alloc(headerBytes);
  header.writeUInt32BE(length, 0);
  return header;
}

function pingOfPayloadSize(id, size) {
  const skeleton = JSON.stringify(pingMessage(id, '')).length;
  return pingMessage(id, 'x'.repeat(size - skeleton));
}

function startWorker(args = [PROTOCOL_FLAG]) {
  const child = spawn(WORKER, args, { stdio: ['pipe', 'pipe', 'pipe'] });
  const stdout = [];
  const stderr = [];
  const decoder = new FrameDecoder();
  const messages = [];
  let decodeError = null;
  let wake = null;
  child.stdout.on('data', (chunk) => {
    stdout.push(chunk);
    try {
      messages.push(...decoder.push(chunk));
    } catch (err) {
      decodeError = err;
    }
    wake?.();
  });
  child.stderr.on('data', (chunk) => stderr.push(chunk));
  // Writes after a fatal protocol error may hit a closed pipe; the exit status reports it.
  child.stdin.on('error', () => {});
  const closed = new Promise((resolve) => {
    child.on('close', (code, signal) => {
      resolve({ code, signal });
      wake?.();
    });
  });
  let exited = false;
  closed.then(() => { exited = true; });

  return {
    send: (bytes) => new Promise((resolve) => child.stdin.write(bytes, () => resolve())),
    end: () => child.stdin.end(),
    async next() {
      while (messages.length === 0) {
        if (decodeError) throw decodeError;
        if (exited) throw new Error('worker exited without a reply');
        await new Promise((resolve) => { wake = resolve; });
      }
      return messages.shift();
    },
    // Waits for exit and requires stdout to be nothing but complete frames.
    async finish() {
      const { code, signal } = await closed;
      if (decodeError) throw decodeError;
      decoder.end();
      return {
        code,
        signal,
        messages: messages.splice(0),
        stdout: Buffer.concat(stdout),
        stderr: Buffer.concat(stderr).toString('utf8'),
      };
    },
  };
}

async function handshake(worker) {
  await worker.send(encodeFrame(helloMessage()));
  return readHelloReply(await worker.next());
}

function expectWorkerError(message, code, id = null) {
  expect(message).toMatchObject({ type: 'error', code, id });
  expect(typeof message.message).toBe('string');
}

const RUN_WORKER_TESTS = Boolean(WORKER) || QUALIFICATION;

describe.skipIf(!RUN_WORKER_TESTS)('native worker protocol with the compiled worker', () => {
  // Vitest collects a skipped suite's body too. When the suite runs, throwing
  // here fails it rather than skipping its tests.
  const buildInfo = RUN_WORKER_TESTS ? readBuildInfo() : '';
  const field = (name) => buildInfo.match(new RegExp(`^${name}: (.+)$`, 'm'))?.[1];

  it('completes the handshake and answers a correlated ping during a live session', async () => {
    const worker = startWorker();
    const identity = await handshake(worker);
    expect(identity).toEqual({
      protocol: WORKER_PROTOCOL.version,
      name: 'creatorcrate-native-worker',
      version: buildInfo.split('\n')[0].split(' ')[1],
      target: field('target'),
      profile: field('profile'),
    });
    await worker.send(encodeFrame(pingMessage(1, 'live')));
    expect(readPingReply(await worker.next(), 1)).toBe('live');
    worker.end();
    const result = await worker.finish();
    expect(result).toMatchObject({ code: 0, signal: null, messages: [] });
    expect(result.stderr).toContain('protocol session started (protocol 1)');
    expect(result.stderr).toContain('input ended');
  });

  it('keeps request correlation for pipelined requests', async () => {
    const worker = startWorker();
    await handshake(worker);
    const ids = [10, 0, Number.MAX_SAFE_INTEGER];
    await worker.send(Buffer.concat(ids.map((id) => encodeFrame(pingMessage(id, `p${id}`)))));
    for (const id of ids) expect(readPingReply(await worker.next(), id)).toBe(`p${id}`);
    worker.end();
    expect((await worker.finish()).code).toBe(0);
  });

  it('reassembles frames written in fragments and in combined chunks', async () => {
    const worker = startWorker();
    const stream = Buffer.concat([
      encodeFrame(helloMessage()),
      encodeFrame(pingMessage(1)),
      encodeFrame(pingMessage(2, 'two')),
    ]);
    // One-byte writes for the hello, then a chunk ending inside the second ping's header.
    const helloLength = encodeFrame(helloMessage()).length;
    for (const byte of stream.subarray(0, helloLength)) {
      await worker.send(Buffer.from([byte]));
      await delay(1);
    }
    const split = stream.length - encodeFrame(pingMessage(2, 'two')).length + 2;
    await worker.send(stream.subarray(helloLength, split));
    await delay(20);
    await worker.send(stream.subarray(split));
    readHelloReply(await worker.next());
    expect(readPingReply(await worker.next(), 1)).toBeUndefined();
    expect(readPingReply(await worker.next(), 2)).toBe('two');
    worker.end();
    expect((await worker.finish()).code).toBe(0);
  });

  it('exchanges frames of exactly the size limit in both directions', async () => {
    const worker = startWorker();
    await handshake(worker);
    const request = encodeFrame(pingOfPayloadSize(5, maxMessageBytes));
    expect(request.length).toBe(headerBytes + maxMessageBytes);
    await worker.send(request);
    const reply = await worker.next();
    expect(Buffer.byteLength(JSON.stringify(reply))).toBe(maxMessageBytes);
    expect(readPingReply(reply, 5)).toHaveLength(maxMessageBytes - JSON.stringify(pingMessage(5, '')).length);
    worker.end();
    expect((await worker.finish()).code).toBe(0);
  });

  it('rejects a frame one byte over the limit', async () => {
    const worker = startWorker();
    await handshake(worker);
    const oversized = JSON.stringify(pingOfPayloadSize(6, maxMessageBytes + 1));
    expect(() => encodeFrame(JSON.parse(oversized))).toThrow(/exceeds/);
    await worker.send(rawFrame(oversized));
    const result = await worker.finish();
    expect(result.code).toBe(1);
    expect(result.messages).toHaveLength(1);
    expectWorkerError(result.messages[0], 'message_too_large');
    expect(result.stderr).toContain('protocol session failed: message_too_large');
  });

  it('rejects an oversized frame from its header without waiting for the payload', async () => {
    for (const length of [maxMessageBytes + 1, 0xffffffff]) {
      const worker = startWorker();
      await handshake(worker);
      await worker.send(lengthHeader(length));
      // stdin stays open: the worker must decide from the header alone.
      expectWorkerError(await worker.next(), 'message_too_large');
      const result = await worker.finish();
      expect(result.code).toBe(1);
    }
  });

  it('echoes valid Unicode payloads unchanged', async () => {
    const worker = startWorker();
    await handshake(worker);
    const payloads = ['plain ASCII', 'é漢字Ωж', '😀', '👍🏽 🇺🇳 𝄞', '\u{10FFFF}'];
    await worker.send(Buffer.concat(payloads.map((payload, id) => encodeFrame(pingMessage(id, payload)))));
    for (const [id, payload] of payloads.entries()) expect(readPingReply(await worker.next(), id)).toBe(payload);
    worker.end();
    expect((await worker.finish()).code).toBe(0);
  });

  it('rejects the escaped lone surrogate that the Node ping builder refuses to produce', async () => {
    const worker = startWorker();
    await handshake(worker);
    await worker.send(Buffer.concat([rawFrame('{"type":"ping","id":1,"payload":"\\ud800"}'), encodeFrame(pingMessage(2, 'ok'))]));
    expectWorkerError(await worker.next(), 'malformed_message');
    expect(readPingReply(await worker.next(), 2)).toBe('ok');
    worker.end();
    expect((await worker.finish()).code).toBe(0);
  });

  it('accepts only the integer id spellings that Node accepts', async () => {
    const worker = startWorker();
    await handshake(worker);
    const invalid = ['9007199254740990.5', '1.0', '1e0', '-0', '-1', '9007199254740992'];
    await worker.send(Buffer.concat([
      ...invalid.map((id) => rawFrame(`{"type":"ping","id":${id}}`)),
      rawFrame('{"type":"ping","id":9007199254740991}'),
      rawFrame('{"type":"ping","id":0}'),
    ]));
    // Each invalid id is answered by an uncorrelated error, never by a pong.
    for (let i = 0; i < invalid.length; i += 1) {
      const reply = await worker.next();
      expectWorkerError(reply, 'malformed_message');
      expect(() => readPingReply(reply, 9007199254740990)).toThrow(WorkerErrorResponse);
    }
    expect(readPingReply(await worker.next(), Number.MAX_SAFE_INTEGER)).toBeUndefined();
    expect(readPingReply(await worker.next(), 0)).toBeUndefined();
    worker.end();
    expect((await worker.finish()).code).toBe(0);
  });

  it('ignores unknown fields on hello in both directions, including a non-integer id', async () => {
    const worker = startWorker();
    await worker.send(rawFrame('{"type":"hello","protocol":1,"id":0.5,"extra":{"id":1e0}}'));
    const reply = await worker.next();
    expect(readHelloReply(reply).protocol).toBe(WORKER_PROTOCOL.version);
    // Node must likewise accept the worker's own hello carrying such a field.
    const echoed = new FrameDecoder().push(rawFrame(JSON.stringify({ ...reply, id: 0.5 })));
    expect(readHelloReply(echoed[0])).toEqual(readHelloReply(reply));
    await worker.send(encodeFrame(pingMessage(2)));
    expect(readPingReply(await worker.next(), 2)).toBeUndefined();
    worker.end();
    expect((await worker.finish()).code).toBe(0);
  });

  it('rejects an incompatible protocol version', async () => {
    const worker = startWorker();
    await worker.send(encodeFrame(helloMessage(WORKER_PROTOCOL.version + 1)));
    const reply = await worker.next();
    expect(() => readHelloReply(reply)).toThrow(WorkerErrorResponse);
    expectWorkerError(reply, 'incompatible_protocol');
    expect(reply.message).toContain('this worker supports protocol 1');
    const result = await worker.finish();
    expect(result.code).toBe(1);
    expect(result.stderr).toContain('incompatible_protocol');
  });

  it('requires the handshake before any request', async () => {
    const worker = startWorker();
    await worker.send(encodeFrame(pingMessage(1)));
    expectWorkerError(await worker.next(), 'handshake_required');
    expect((await worker.finish()).code).toBe(1);
  });

  it('answers malformed and unsupported messages and keeps the session usable', async () => {
    const worker = startWorker();
    await handshake(worker);
    await worker.send(Buffer.concat([
      rawFrame('not json'),
      rawFrame(Buffer.from([0xff, 0xfe])),
      encodeFrame({ type: 'ping' }),
      encodeFrame({ type: 'frobnicate', id: 6 }),
      encodeFrame(helloMessage()),
      encodeFrame(pingMessage(7)),
    ]));
    expectWorkerError(await worker.next(), 'malformed_message');
    expectWorkerError(await worker.next(), 'malformed_message');
    expectWorkerError(await worker.next(), 'malformed_message');
    const unsupported = await worker.next();
    expectWorkerError(unsupported, 'unsupported_message', 6);
    expect(() => readPingReply(unsupported, 6)).toThrow(WorkerErrorResponse);
    expectWorkerError(await worker.next(), 'unsupported_message');
    expect(readPingReply(await worker.next(), 7)).toBeUndefined();
    worker.end();
    const result = await worker.finish();
    expect(result.code).toBe(0);
    expect(result.stderr).toContain('rejected message: unsupported_message');
  });

  it('reports truncated input', async () => {
    for (const partial of [Buffer.from([0, 0]), encodeFrame(pingMessage(1)).subarray(0, 9)]) {
      const worker = startWorker();
      await handshake(worker);
      await worker.send(partial);
      worker.end();
      const result = await worker.finish();
      expect(result.code).toBe(1);
      expect(result.messages).toHaveLength(1);
      expectWorkerError(result.messages[0], 'truncated_message');
    }
  });

  it('exits cleanly at end of input with no protocol output', async () => {
    const worker = startWorker();
    worker.end();
    const result = await worker.finish();
    expect(result.code).toBe(0);
    expect(result.stdout).toHaveLength(0);
    expect(result.stderr).toContain('input ended');
  });

  it('keeps diagnostics on stderr and only frames on stdout', async () => {
    const worker = startWorker();
    await handshake(worker);
    await worker.send(Buffer.concat([rawFrame('not json'), encodeFrame(pingMessage(1)), lengthHeader(maxMessageBytes + 1)]));
    const result = await worker.finish();
    expect(result.code).toBe(1);
    // finish() decoded all of stdout into complete frames with no stray bytes.
    expect(result.messages.map((m) => m.type)).toEqual(['error', 'pong', 'error']);
    expect(result.stdout.includes('creatorcrate-native-worker:')).toBe(false);
    const lines = result.stderr.trim().split('\n');
    expect(lines.length).toBeGreaterThanOrEqual(3);
    for (const line of lines) expect(line).toMatch(/^creatorcrate-native-worker: /);
  });

  it('does not start a session without the explicit protocol flag', async () => {
    for (const args of [[], ['--protocol-stdio', 'extra'], ['--help']]) {
      const worker = startWorker(args);
      // stdin is left open: an accidental session would wait instead of exiting.
      const result = await worker.finish();
      expect(result.code).toBe(2);
      expect(result.stdout).toHaveLength(0);
      expect(result.stderr).toMatch(/^usage: /);
    }
    expect(execFileSync(WORKER, ['--version'], { encoding: 'utf8' })).toMatch(/^creatorcrate-native-worker \d+\.\d+\.\d+\n$/);
  });
});
