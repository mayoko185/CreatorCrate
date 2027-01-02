// Node side of the private native worker protocol, without a worker process.
// Communication with the real compiled worker is covered by
// native-worker-protocol-process.test.js.
import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  BULK_REQUESTS, CONTROL_REQUESTS, FrameDecoder, WORKER_PROTOCOL, WorkerErrorResponse, WorkerProtocolError,
  JOB_CAPABILITY, decodeMessage, encodeFrame, helloMessage, jobRequestMessage, pingMessage, readHelloReply, readJobReply, readPingReply,
  readReadResult,
} from '../src/native/worker-protocol.js';

const { headerBytes, maxMessageBytes } = WORKER_PROTOCOL;

function rawFrame(payload) {
  const body = Buffer.from(payload);
  const header = Buffer.alloc(headerBytes);
  header.writeUInt32BE(body.length, 0);
  return Buffer.concat([header, body]);
}

function pingOfPayloadSize(size) {
  const skeleton = JSON.stringify(pingMessage(1, '')).length;
  return pingMessage(1, 'x'.repeat(size - skeleton));
}

function expectProtocolError(fn, code) {
  let caught;
  try {
    fn();
  } catch (err) {
    caught = err;
  }
  expect(caught).toBeInstanceOf(WorkerProtocolError);
  expect(caught.code).toBe(code);
  return caught;
}

function lengthHeader(length) {
  const header = Buffer.alloc(headerBytes);
  header.writeUInt32BE(length, 0);
  return header;
}

// Records the size of every buffer Buffer's factories create or concatenate
// while `fn` runs, so tests can bound what the decoder copies.
function bufferSizesDuring(fn) {
  const sizes = [];
  for (const name of ['alloc', 'allocUnsafe', 'allocUnsafeSlow', 'concat', 'from']) {
    const original = Buffer[name];
    vi.spyOn(Buffer, name).mockImplementation(function recordSize(...args) {
      const result = original.apply(this, args);
      sizes.push(result.length);
      return result;
    });
  }
  let error = null;
  try {
    fn();
  } catch (err) {
    error = err;
  } finally {
    vi.restoreAllMocks();
  }
  return { sizes, error };
}

function decodeAll(chunks) {
  const decoder = new FrameDecoder();
  const messages = chunks.flatMap((chunk) => decoder.push(chunk));
  decoder.end();
  return messages;
}

afterEach(() => vi.restoreAllMocks());

const identity = { name: 'creatorcrate-native-worker', version: '0.1.0', target: 'x86_64-unknown-linux-musl', profile: 'release' };

describe('frame encoding', () => {
  it('writes a big-endian length header followed by the JSON payload', () => {
    const frame = encodeFrame({ type: 'ping', id: 3 });
    const payload = Buffer.from('{"type":"ping","id":3}');
    expect(frame.readUInt32BE(0)).toBe(payload.length);
    expect(frame.subarray(headerBytes)).toEqual(payload);
  });

  it('accepts a payload of exactly the limit and rejects one byte more', () => {
    expect(encodeFrame(pingOfPayloadSize(maxMessageBytes)).length).toBe(headerBytes + maxMessageBytes);
    expectProtocolError(() => encodeFrame(pingOfPayloadSize(maxMessageBytes + 1)), 'message_too_large');
  });

  it('measures the limit in UTF-8 bytes, not characters', () => {
    const room = maxMessageBytes - JSON.stringify(pingMessage(1, '')).length;
    const fill = 'é'.repeat(Math.floor(room / 2)) + 'x'.repeat(room % 2);
    expect(encodeFrame(pingMessage(1, fill)).length).toBe(headerBytes + maxMessageBytes);
    expectProtocolError(() => encodeFrame(pingMessage(1, `${fill}x`)), 'message_too_large');
  });

  it('rejects values that are not typed messages', () => {
    for (const value of [null, [], 'hello', { id: 1 }, { type: 1 }]) {
      expectProtocolError(() => encodeFrame(value), 'malformed_message');
    }
  });

  it('builds requests only with valid ids and payloads', () => {
    expect(helloMessage()).toEqual({ type: 'hello', protocol: 3 });
    expect(pingMessage(0)).toEqual({ type: 'ping', id: 0 });
    expect(pingMessage(Number.MAX_SAFE_INTEGER, 'a')).toEqual({ type: 'ping', id: Number.MAX_SAFE_INTEGER, payload: 'a' });
    for (const id of [-1, 1.5, '1', Number.MAX_SAFE_INTEGER + 1, null]) {
      expectProtocolError(() => pingMessage(id), 'malformed_message');
    }
    expectProtocolError(() => pingMessage(1, 5), 'malformed_message');
  });

  it('rejects ping payloads with unpaired UTF-16 surrogates before encoding', () => {
    for (const payload of ['\uD800', '\uDFFF', 'a\uD83Dz', '\uDE00\uD83D', 'ok\uD83D']) {
      expectProtocolError(() => pingMessage(1, payload), 'malformed_message');
    }
  });

  it('round-trips valid Unicode ping payloads', () => {
    const payloads = ['plain ASCII', 'é漢字Ωж', '😀', '👍🏽 🇺🇳 𝄞', '\u{10FFFF}', ''];
    const frames = payloads.map((payload, id) => encodeFrame(pingMessage(id, payload)));
    expect(decodeAll(frames).map((message) => message.payload)).toEqual(payloads);
  });
});

describe('frame decoding', () => {
  it('decodes frames split at every byte and frames combined in one chunk', () => {
    const stream = Buffer.concat([encodeFrame({ type: 'pong', id: 1 }), encodeFrame({ type: 'pong', id: 2, payload: 'é' })]);
    const byteWise = new FrameDecoder();
    const messages = [];
    for (const byte of stream) messages.push(...byteWise.push(Buffer.from([byte])));
    byteWise.end();
    expect(messages).toEqual([{ type: 'pong', id: 1 }, { type: 'pong', id: 2, payload: 'é' }]);

    const combined = new FrameDecoder();
    expect(combined.push(stream)).toEqual(messages);
    combined.end();
  });

  it('accepts a frame of exactly the limit', () => {
    const decoder = new FrameDecoder();
    const [message] = decoder.push(encodeFrame(pingOfPayloadSize(maxMessageBytes)));
    expect(JSON.stringify(message).length).toBe(maxMessageBytes);
  });

  it('rejects an oversized frame from its header alone and stays failed', () => {
    for (const length of [maxMessageBytes + 1, 0xffffffff]) {
      const decoder = new FrameDecoder();
      const header = Buffer.alloc(headerBytes);
      header.writeUInt32BE(length, 0);
      const first = expectProtocolError(() => decoder.push(header), 'message_too_large');
      expect(() => decoder.push(encodeFrame({ type: 'pong', id: 1 }))).toThrow(first);
      expect(() => decoder.end()).toThrow(first);
    }
  });

  it('rejects an oversized header split across chunks without copying its payload', () => {
    // A header split 2+2 whose second chunk also carries 65,535 payload bytes;
    // the declared length must be rejected from the four header bytes alone.
    for (const length of [maxMessageBytes + 1, 0xffffffff]) {
      const header = lengthHeader(length);
      const decoder = new FrameDecoder();
      expect(decoder.push(header.subarray(0, 2))).toEqual([]);
      const rest = Buffer.concat([header.subarray(2), Buffer.alloc(maxMessageBytes - 1, 0x78)]);
      const { sizes, error } = bufferSizesDuring(() => decoder.push(rest));
      expect(error).toBeInstanceOf(WorkerProtocolError);
      expect(error.code).toBe('message_too_large');
      expect(sizes.filter((size) => size > headerBytes)).toEqual([]);
    }
  });

  it('allocates no more than one declared payload while a frame arrives in pieces', () => {
    const frame = encodeFrame(pingOfPayloadSize(maxMessageBytes));
    const decoder = new FrameDecoder();
    const messages = [];
    const { sizes, error } = bufferSizesDuring(() => {
      for (let offset = 0; offset < frame.length; offset += 1000) {
        messages.push(...decoder.push(frame.subarray(offset, offset + 1000)));
      }
    });
    expect(error).toBeNull();
    expect(messages).toHaveLength(1);
    expect(sizes).toEqual([maxMessageBytes]);
    decoder.end();
  });

  it('keeps no view of a pushed chunk once push returns', () => {
    // A large chunk ending in a few bytes of the next frame: overwriting the
    // chunk afterwards must not change what the decoder has buffered.
    const next = encodeFrame({ type: 'pong', id: 2, payload: 'tail' });
    for (const cut of [2, headerBytes + 3]) {
      const chunk = Buffer.concat([encodeFrame(pingOfPayloadSize(maxMessageBytes)), next.subarray(0, cut)]);
      const decoder = new FrameDecoder();
      expect(decoder.push(chunk)).toHaveLength(1);
      chunk.fill(0xff);
      expect(decoder.push(next.subarray(cut))).toEqual([{ type: 'pong', id: 2, payload: 'tail' }]);
      decoder.end();
    }
  });

  it('decodes a limit-size frame and small frames split across header and payload boundaries', () => {
    const big = encodeFrame(pingOfPayloadSize(maxMessageBytes));
    const small = encodeFrame({ type: 'pong', id: 3 });
    const empty = encodeFrame({ type: 'pong', id: 4, payload: '' });
    const stream = Buffer.concat([small, big, empty, small]);
    const cuts = [1, small.length + 2, small.length + headerBytes, small.length + big.length - 1, stream.length - 3];
    const chunks = [0, ...cuts].map((start, i) => stream.subarray(start, cuts[i] ?? stream.length));
    const messages = decodeAll(chunks);
    expect(messages.map((m) => m.id)).toEqual([3, 1, 4, 3]);
    expect(Buffer.byteLength(JSON.stringify(messages[1]))).toBe(maxMessageBytes);
  });

  it('rejects a top-level id that is not written as a non-negative integer', () => {
    // JSON.parse would round 9007199254740990.5 to the integer 9007199254740990.
    for (const id of ['9007199254740990.5', '1.0', '1e0', '1E2', '-0', '-1', '0.0']) {
      const decoder = new FrameDecoder();
      expectProtocolError(() => decoder.push(rawFrame(`{"type":"pong","id":${id}}`)), 'malformed_message');
    }
    for (const id of ['0', '7', '9007199254740991']) {
      const [message] = new FrameDecoder().push(rawFrame(`{"type":"pong","id":${id}}`));
      expect(readPingReply(message, Number(id))).toBeUndefined();
    }
    const [nested] = new FrameDecoder().push(rawFrame('{"type":"pong","id":1,"extra":{"id":1.5}}'));
    expect(readPingReply(nested, 1)).toBeUndefined();
    const [uncorrelated] = new FrameDecoder().push(rawFrame('{"type":"error","id":null,"code":"c","message":"m"}'));
    expect(uncorrelated.id).toBeNull();
  });

  it('applies id spelling checks to every id-bearing type, including errors and pings', () => {
    for (const id of ['0.5', '1.5', '1e0', '1E2', '-1']) {
      for (const frame of [
        `{"type":"error","id":${id},"code":"c","message":"m"}`,
        `{"type":"ping","id":${id}}`,
      ]) {
        expectProtocolError(() => new FrameDecoder().push(rawFrame(frame)), 'malformed_message');
      }
    }
  });

  it('requires both identifiers of a page of a retained result to be written as non-negative integers', () => {
    const page = (id, readId) => rawFrame(`{"type":"read_page","id":${id},"read_id":${readId},"offset":0,"next":1,"records":[[1]]}`);
    for (const spelling of ['9007199254740990.5', '1.0', '1e0', '1E2', '-0', '-1', '0.5']) {
      expectProtocolError(() => new FrameDecoder().push(page(spelling, '1')), 'malformed_message');
      expectProtocolError(() => new FrameDecoder().push(page('1', spelling)), 'malformed_message');
    }
    const [message] = new FrameDecoder().push(page('4', '9007199254740991'));
    expect(message).toMatchObject({ type: 'read_page', id: 4, read_id: 9007199254740991 });
  });

  it('requires the identifier of a skipped scan to be written as a non-negative integer', () => {
    const skipped = (id) => `{"type":"scan_skipped","id":${id},"project":"7","outcome":"skipped_active"}`;
    for (const spelling of ['1.0', '1e0', '9007199254740990.5', '1E2', '-0', '-1', '0.5']) {
      expectProtocolError(() => decodeMessage(Buffer.from(skipped(spelling))), 'malformed_message');
      expectProtocolError(() => new FrameDecoder().push(rawFrame(skipped(spelling))), 'malformed_message');
    }
    for (const id of ['1', '9007199254740991']) {
      const message = { type: 'scan_skipped', id: Number(id), project: '7', outcome: 'skipped_active' };
      expect(decodeMessage(Buffer.from(skipped(id)))).toEqual(message);
      expect(new FrameDecoder().push(rawFrame(skipped(id)))).toEqual([message]);
    }
  });

  it('ignores an unknown id field on a successful hello, as with any unknown field', () => {
    const worker = JSON.stringify(identity);
    const hellos = [
      `{"type":"hello","protocol":3,"worker":${worker}}`,
      `{"type":"hello","protocol":3,"worker":${worker},"id":0.5}`,
      `{"type":"hello","protocol":3,"worker":${worker},"id":1e0}`,
      `{"type":"hello","protocol":3,"worker":${worker},"id":-1,"extra":{"id":2.5},"note":"x"}`,
      `{"type":"hello","protocol":3,"worker":{"extra":[1],"id":0.5,${worker.slice(1)},"unknown":true}`,
    ];
    for (const frame of hellos) {
      const [message] = new FrameDecoder().push(rawFrame(frame));
      expect(readHelloReply(message)).toEqual({ protocol: 3, ...identity });
    }
  });

  it('rejects malformed payloads', () => {
    for (const payload of ['not json', '', '"text"', '[1]', '{"id":1}', '{"type":3}', Buffer.from([0xff, 0xfe])]) {
      expectProtocolError(() => new FrameDecoder().push(rawFrame(payload)), 'malformed_message');
    }
  });

  it('distinguishes a clean end from a truncated frame', () => {
    const frame = encodeFrame({ type: 'pong', id: 1 });
    const clean = new FrameDecoder();
    clean.push(frame);
    expect(() => clean.end()).not.toThrow();
    expect(() => new FrameDecoder().end()).not.toThrow();
    for (const cut of [1, headerBytes, frame.length - 1]) {
      const decoder = new FrameDecoder();
      expect(decoder.push(frame.subarray(0, cut))).toEqual([]);
      expectProtocolError(() => decoder.end(), 'truncated_message');
    }
  });
});

describe('reply validation', () => {
  it('returns the worker identity from a compatible hello', () => {
    expect(readHelloReply({ type: 'hello', protocol: 3, worker: identity })).toEqual({ protocol: 3, ...identity });
  });

  it('rejects an incompatible or unidentified worker', () => {
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: 1, worker: identity }), 'incompatible_protocol');
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: 2, worker: identity }), 'incompatible_protocol');
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: '1', worker: identity }), 'incompatible_protocol');
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: 3, worker: { ...identity, name: 'other' } }), 'incompatible_protocol');
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: 3 }), 'malformed_message');
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: 3, worker: { ...identity, target: '' } }), 'malformed_message');
    expectProtocolError(() => readHelloReply({ type: 'pong', id: 1 }), 'handshake_required');
  });

  it('surfaces worker error frames distinctly from local violations', () => {
    const err = (() => {
      try {
        readHelloReply({ type: 'error', id: null, code: 'incompatible_protocol', message: 'no' });
      } catch (caught) {
        return caught;
      }
    })();
    expect(err).toBeInstanceOf(WorkerErrorResponse);
    expect(err).toMatchObject({ code: 'incompatible_protocol', id: null });
    expectProtocolError(() => readPingReply({ type: 'error', id: 'x', code: 'c', message: 'm' }, 1), 'malformed_message');
  });

  it('correlates a pong with its request id', () => {
    expect(readPingReply({ type: 'pong', id: 4 }, 4)).toBeUndefined();
    expect(readPingReply({ type: 'pong', id: 4, payload: 'p' }, 4)).toBe('p');
    expectProtocolError(() => readPingReply({ type: 'pong', id: 5 }, 4), 'correlation_mismatch');
    expectProtocolError(() => readPingReply({ type: 'pong', id: 4, payload: 1 }, 4), 'malformed_message');
    expectProtocolError(() => readPingReply({ type: 'hello', protocol: 3 }, 4), 'unsupported_message');
  });

  it('accepts request ids at both ends of the supported range', () => {
    for (const id of [0, Number.MAX_SAFE_INTEGER]) {
      expect(readPingReply({ type: 'pong', id, payload: 'b' }, id)).toBe('b');
    }
  });

  it('requires a valid expected request id', () => {
    for (const expectedId of [undefined, null, -1, 1.5, '1', Number.MAX_SAFE_INTEGER + 1, Number.NaN]) {
      expectProtocolError(() => readPingReply({ type: 'pong', id: 1 }, expectedId), 'malformed_message');
    }
    // A pong with no id must not match an absent expectation.
    expectProtocolError(() => readPingReply({ type: 'pong' }, undefined), 'malformed_message');
  });

  it('requires a valid pong id', () => {
    for (const id of [undefined, null, -1, 1.5, '1', Number.MAX_SAFE_INTEGER + 1]) {
      const message = id === undefined ? { type: 'pong' } : { type: 'pong', id };
      expectProtocolError(() => readPingReply(message, 1), 'malformed_message');
    }
  });

  it('rejects worker errors correlated with another request', () => {
    const error = (id) => ({ type: 'error', id, code: 'unsupported_message', message: 'm' });
    expectProtocolError(() => readPingReply(error(42), 1), 'correlation_mismatch');
    expectProtocolError(() => readHelloReply(error(0)), 'correlation_mismatch');
    expect(() => readPingReply(error(1), 1)).toThrow(WorkerErrorResponse);
    for (const read of [() => readPingReply(error(null), 1), () => readHelloReply(error(null))]) {
      expect(read).toThrow(WorkerErrorResponse);
    }
    for (const id of [undefined, -1, 1.5, Number.MAX_SAFE_INTEGER + 1]) {
      expectProtocolError(() => readPingReply(error(id), 1), 'malformed_message');
    }
  });
});

describe('protected exchange classes', () => {
  // The worker ends a session whose peer exceeds the exchanges of a protected
  // class, so a request it counts there and this side does not is fatal.
  it('are those of the worker', () => {
    const source = readFileSync(new URL('../native/creatorcrate-native/src/protocol.rs', import.meta.url), 'utf8');
    const native = (name) => {
      const [, count, body] = new RegExp(`^const ${name}: \\[&str; (\\d+)\\] = \\[([^\\]]*)\\];`, 'm').exec(source);
      const types = [...body.matchAll(/"([a-z_]+)"/g)].map(([, type]) => type);
      expect(types).toHaveLength(Number(count));
      return types.sort();
    };
    expect([...CONTROL_REQUESTS].sort()).toEqual(native('CONTROL_REQUESTS'));
    expect([...BULK_REQUESTS].sort()).toEqual(native('BULK_REQUESTS'));
  });
});

describe('job capability and job requests', () => {
  const identity = { name: 'creatorcrate-native-worker', version: '1.2.3', target: 't', profile: 'debug' };
  const hello = (extra = {}) => ({ type: 'hello', protocol: 3, worker: identity, ...extra });
  const job = (extra = {}) => ({
    type: 'job', id: 3, job_id: 7, kind: 'stage_file', project: 'p', state: 'running',
    stop_requested: false, progress: { completed: 1, total: 4 }, ...extra,
  });
  const engine = (extra = {}) => ({
    type: 'engine', id: 3, admission: 'open', queued: 0, running: 1, stopping: 0, retained: 2, settled: false, ...extra,
  });

  it('requests capabilities only when asked, keeping the original hello otherwise', () => {
    expect(helloMessage()).toEqual({ type: 'hello', protocol: 3 });
    expect(helloMessage(undefined, [JOB_CAPABILITY])).toEqual({ type: 'hello', protocol: 3, capabilities: ['jobs'] });
    for (const capabilities of ['jobs', [''], ['jobs', 'jobs'], [1], null]) {
      expectProtocolError(() => helloMessage(1, capabilities), 'malformed_message');
    }
  });

  it('reports granted capabilities, which must be a requested subset', () => {
    const requested = { capabilities: ['jobs'] };
    expect(readHelloReply(hello({ capabilities: ['jobs'] }), requested)).toEqual({ protocol: 3, ...identity, capabilities: ['jobs'] });
    expect(readHelloReply(hello({ capabilities: [] }), requested).capabilities).toEqual([]);
    expect(Object.isFrozen(readHelloReply(hello({ capabilities: ['jobs'] }), requested).capabilities)).toBe(true);
    // Without a request the identity keeps its original shape.
    expect(readHelloReply(hello({ capabilities: ['jobs'] }))).toEqual({ protocol: 3, ...identity });
    for (const capabilities of [undefined, 'jobs', [3], ['jobs', 'jobs']]) {
      expectProtocolError(() => readHelloReply(hello({ capabilities }), requested), 'malformed_message');
    }
    expectProtocolError(() => readHelloReply(hello({ capabilities: ['other'] }), requested), 'malformed_message');
  });

  it('shapes job requests without interpreting their fields', () => {
    expect(jobRequestMessage(4, 'job_submit', { submission: 1, job: { kind: 'x' } }))
      .toEqual({ type: 'job_submit', id: 4, submission: 1, job: { kind: 'x' } });
    expect(jobRequestMessage(5, 'engine_query')).toEqual({ type: 'engine_query', id: 5 });
    expectProtocolError(() => jobRequestMessage(1, 'ping'), 'malformed_message');
    expectProtocolError(() => jobRequestMessage(1, 'job_query', { id: 2 }), 'malformed_message');
    expectProtocolError(() => jobRequestMessage(1, 'job_query', { type: 'x' }), 'malformed_message');
    expectProtocolError(() => jobRequestMessage(1, 'job_query', []), 'malformed_message');
    expectProtocolError(() => jobRequestMessage(-1, 'job_query'), 'malformed_message');
  });

  const query = (extra = {}) => ({ type: 'job_query', id: 3, job_id: 7, ...extra });
  const request = (type, extra = {}) => ({ type, id: 3, ...extra });

  it('accepts report replies only for the result and section asked, with a report summary', () => {
    const result = { session: '42', job: '7' };
    const summary = {
      operation: 'archive_create', project: 7, state: 'succeeded', outputs: 1, counts: { published: 1 },
      sources: 2, members: 2, diagnostics: 0, registered: true, registration: null, conditions: 0, bytes: 10,
    };
    const ask = (type, extra = {}) => request(type, { job_id: 7, result, ...extra });
    const reply = (type, extra = {}) => ({ type, id: 3, job_id: 7, result, ...extra });
    expect(readJobReply(reply('report_published', { replayed: true, summary }), ask('result_publish_report')))
      .toEqual({ job_id: 7, result, replayed: true, summary });
    const page = { section: 'members', items: [], total: 4, next: { position: 2, offset: 0 }, summary };
    expect(readJobReply(reply('report_page', page), ask('report_read', { section: 'members' }))).toMatchObject(page);
    expect(readJobReply(reply('report_page', { ...page, next: null }), ask('report_read', { section: 'members' })).next).toBeNull();
    // The registered identities are a section of their own.
    const identities = { ...page, section: 'identities', items: [{ ordinal: 0, role: 'artifact', entity_id: 5 }], next: null };
    expect(readJobReply(reply('report_page', identities), ask('report_read', { section: 'identities' }))).toMatchObject(identities);
    expectProtocolError(() => readJobReply(reply('report_page', { ...identities, section: 'identity' }),
      ask('report_read', { section: 'identity' })), 'correlation_mismatch');
    expect(readJobReply(reply('report_released'), ask('report_release'))).toEqual({ job_id: 7, result });
    const other = { session: '42', job: '8' };
    expectProtocolError(() => readJobReply(reply('report_released', { result: other }), ask('report_release')), 'correlation_mismatch');
    expectProtocolError(() => readJobReply(reply('report_page', page), ask('report_read', { section: 'sources' })), 'correlation_mismatch');
    expectProtocolError(() => readJobReply(reply('report_page', { ...page, next: { position: -1, offset: 0 } }),
      ask('report_read', { section: 'members' })), 'malformed_message');
    expectProtocolError(() => readJobReply(reply('report_published', { replayed: 'no', summary }), ask('result_publish_report')),
      'malformed_message');
    expectProtocolError(() => readJobReply(reply('report_published', { replayed: false, summary: { ...summary, bytes: -1 } }),
      ask('result_publish_report')), 'malformed_message');
    expectProtocolError(() => readJobReply(reply('report_page', page), ask('result_publish_report')), 'unsupported_message');
  });

  it('returns correlated job and engine replies without transport fields', () => {
    const reply = readJobReply(job(), query());
    expect(reply).toEqual({
      job_id: 7, kind: 'stage_file', project: 'p', state: 'running',
      stop_requested: false, progress: { completed: 1, total: 4 },
    });
    expect(Object.isFrozen(reply)).toBe(true);
    expect(readJobReply(job({ stop_requested: true }), request('job_cancel', { job_id: 7 })).stop_requested).toBe(true);
    expect(readJobReply(job({ state: 'queued', job_id: 9 }), request('job_submit', { submission: 1 })).job_id).toBe(9);
    expect(readJobReply(job({ state: 'failed', failure: 'boom' }), query()).failure).toBe('boom');
    for (const state of ['succeeded', 'cancelled']) expect(readJobReply(job({ state }), query()).state).toBe(state);
    expect(readJobReply(engine(), request('engine_query'))).toMatchObject({ admission: 'open', settled: false });
    expect(readJobReply(engine({ admission: 'draining' }), request('engine_drain')).admission).toBe('draining');
    expect(readJobReply(engine({ admission: 'stopping', queued: 0, running: 0, settled: true }), request('engine_shutdown')))
      .toMatchObject({ settled: true });
    expectProtocolError(() => readJobReply(job(), request('frobnicate')), 'malformed_message');
    expectProtocolError(() => readJobReply(job(), null), 'malformed_message');
  });

  it('refuses a reply of the wrong type or for another request or job', () => {
    expectProtocolError(() => readJobReply(job({ id: 4 }), request('job_cancel', { job_id: 7 })), 'correlation_mismatch');
    expectProtocolError(() => readJobReply(engine(), request('job_submit')), 'unsupported_message');
    expectProtocolError(() => readJobReply(job(), request('engine_query')), 'unsupported_message');
    expectProtocolError(() => readJobReply({ type: 'pong', id: 3 }, query()), 'unsupported_message');
    expectProtocolError(() => readJobReply(job({ job_id: 8 }), query()), 'correlation_mismatch');
    expectProtocolError(() => readJobReply(job({ job_id: 8 }), request('job_cancel', { job_id: 7 })), 'correlation_mismatch');
  });

  it('refuses job replies with missing or invalid essential fields', () => {
    const invalid = [
      { job_id: undefined }, { job_id: '7' }, { job_id: 0 }, { job_id: -1 }, { job_id: 1.5 },
      { job_id: Number.MAX_SAFE_INTEGER + 1 },
      { kind: undefined }, { kind: '' }, { project: undefined }, { project: 3 }, { project: '' },
      { state: undefined }, { state: 'paused' }, { state: 'Running' }, { state: 3 },
      { stop_requested: undefined }, { stop_requested: 1 },
      // A stop request is reported only while running.
      { state: 'cancelled', stop_requested: true }, { state: 'queued', stop_requested: true },
      { progress: undefined }, { progress: [] }, { progress: { completed: 1 } },
      { progress: { completed: -1, total: 4 } }, { progress: { completed: 5, total: 4 } },
      { progress: { completed: 0.5, total: 4 } },
      // Failure information is present exactly when the job failed.
      { state: 'failed' }, { state: 'failed', failure: 3 }, { failure: 'boom' }, { state: 'succeeded', failure: 'boom' },
    ];
    for (const fields of invalid) {
      expectProtocolError(() => readJobReply(job(fields), query()), 'malformed_message');
    }
    // A newly admitted job is queued, never already running or terminal.
    for (const state of ['running', 'succeeded', 'failed', 'cancelled']) {
      const fields = state === 'failed' ? { state, failure: 'x' } : { state };
      expectProtocolError(() => readJobReply(job(fields), request('job_submit')), 'malformed_message');
    }
  });

  it('refuses engine replies with invalid summary fields', () => {
    const invalid = [
      { admission: undefined }, { admission: 'closed' }, { queued: undefined }, { queued: -1 }, { running: '1' },
      { stopping: 1.5 }, { retained: undefined }, { stopping: 2 }, { settled: 'no' }, { settled: true },
      { queued: 0, running: 0, settled: false },
      { codec_active: -1 }, { codec_active: '1' }, { codec_active: 2 }, { codec_active: null },
    ];
    expect(readJobReply(engine({ codec_active: 1 }), request('engine_query'))).toMatchObject({ codec_active: 1 });
    for (const fields of invalid) {
      expectProtocolError(() => readJobReply(engine(fields), request('engine_query')), 'malformed_message');
    }
    expectProtocolError(() => readJobReply(engine(), request('engine_drain')), 'malformed_message');
    expectProtocolError(() => readJobReply(engine({ admission: 'draining' }), request('engine_shutdown')), 'malformed_message');
    expectProtocolError(
      () => readJobReply(engine({ admission: 'stopping', queued: 1, running: 0 }), request('engine_shutdown')),
      'malformed_message',
    );
  });

  it('accepts a retirement report only from a stopping engine, with what it still has under way', () => {
    const stopping = (retirement, extra = {}) => engine({ admission: 'stopping', queued: 0, running: 1, retirement, ...extra });
    const shutdown = request('engine_shutdown', { budget_ms: 7500 });
    expect(readJobReply(stopping({ remaining_ms: 7400, issuing: 2, writing: 1 }), shutdown).retirement)
      .toEqual({ remaining_ms: 7400, issuing: 2, writing: 1 });
    expect(readJobReply(stopping({ remaining_ms: 0, issuing: 0, writing: 0 }), request('engine_query')).retirement)
      .toEqual({ remaining_ms: 0, issuing: 0, writing: 0 });
    for (const retirement of [
      null, [], 'soon', {}, { remaining_ms: -1, issuing: 0, writing: 0 }, { remaining_ms: 1, issuing: 0.5, writing: 0 },
      { remaining_ms: 1, issuing: 0 }, { remaining_ms: 1, issuing: 0, writing: 2 },
    ]) {
      expectProtocolError(() => readJobReply(stopping(retirement), shutdown), 'malformed_message');
    }
    // Nothing is issued once nothing runs, and retirement never reopens admission.
    expectProtocolError(
      () => readJobReply(stopping({ remaining_ms: 1, issuing: 1, writing: 0 }, { running: 0, settled: true }), shutdown),
      'malformed_message',
    );
    expectProtocolError(
      () => readJobReply(engine({ retirement: { remaining_ms: 1, issuing: 0, writing: 0 } }), request('engine_query')),
      'malformed_message',
    );
  });

  it('surfaces only a correlated job rejection as a worker error', () => {
    const rejection = { type: 'error', id: 3, code: 'duplicate_submission', message: 'm' };
    let caught;
    try {
      readJobReply(rejection, request('job_submit'));
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(WorkerErrorResponse);
    expect(caught).toMatchObject({ code: 'duplicate_submission', id: 3 });
    // A duplicate rejection never names an existing job, even if a reply did.
    expect(caught).not.toHaveProperty('jobId');
    try {
      readJobReply({ ...rejection, job_id: 7 }, request('job_submit'));
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(WorkerErrorResponse);
    expect(caught).not.toHaveProperty('jobId');
    expect(() => readJobReply({ ...rejection, code: 'capacity_reached' }, request('job_submit')))
      .toThrow(WorkerErrorResponse);
    expectProtocolError(() => readJobReply({ ...rejection, id: null }, request('job_submit')), 'correlation_mismatch');
    expectProtocolError(() => readJobReply({ ...rejection, id: 9 }, request('job_submit')), 'correlation_mismatch');
    expectProtocolError(() => readJobReply({ ...rejection, id: undefined }, query()), 'malformed_message');
    expectProtocolError(() => readJobReply({ ...rejection, code: 3 }, query()), 'malformed_message');
    // Outside job requests an uncorrelated error is still surfaced as is.
    expect(() => readPingReply({ ...rejection, id: null }, 3)).toThrow(WorkerErrorResponse);
    expect(() => readHelloReply({ ...rejection, id: null, code: 'incompatible_protocol' })).toThrow(WorkerErrorResponse);
  });

  it('accepts a retained result only on a terminal job reply, with a status for recovery', () => {
    const recovery = (extra) => job({ kind: 'recovery', ...extra });
    const result = { status: 'refused', reason: 'r' };
    expect(readJobReply(recovery({ state: 'failed', failure: 'refused: r', result }), query()).result).toEqual(result);
    expect(readJobReply(recovery({ state: 'succeeded', result: { status: 'kept' } }), query()).result).toEqual({ status: 'kept' });
    // An Archive outcome is its own summary, without a status.
    const archive = { operation: 'archive_create', registered: true, archives: [] };
    expect(readJobReply(job({ kind: 'archive_create', state: 'succeeded', result: archive }), query()).result).toEqual(archive);
    for (const fields of [{ result }, { state: 'succeeded', result: 'kept' }, { state: 'succeeded', result: {} },
      { state: 'succeeded', result: null }]) {
      expectProtocolError(() => readJobReply(recovery(fields), query()), 'malformed_message');
    }
    for (const fields of [{ result: archive }, { state: 'succeeded', result: [] }, { state: 'succeeded', result: null }]) {
      expectProtocolError(() => readJobReply(job({ kind: 'archive_create', ...fields }), query()), 'malformed_message');
    }
  });

  it('relays job_proceed and accepts a gate only in its reply contract', () => {
    const token = 'ab'.repeat(16);
    const waiting = { state: 'waiting', token, bytes: 9, paths: 2, received: 5 };
    const proceed = jobRequestMessage(3, 'job_proceed', { job_id: 7, token, offset: 5, data: '[1]}', proceed: true });
    expect(proceed).toEqual({ type: 'job_proceed', id: 3, job_id: 7, token, offset: 5, data: '[1]}', proceed: true });
    expect(readJobReply(job({ gate: { state: 'authorized' } }), proceed).gate).toEqual({ state: 'authorized' });
    expect(readJobReply(job({ gate: waiting }), query()).gate).toEqual(waiting);
    // Selected but not yet declared: nothing received.
    const undeclared = { state: 'waiting', token, received: 0 };
    expect(readJobReply(job({ gate: undeclared }), query()).gate).toEqual(undeclared);
    expect(readJobReply(job({ state: 'cancelled', gate: { state: 'closed' } }), query()).gate).toEqual({ state: 'closed' });
    expectProtocolError(() => readJobReply(job({ job_id: 8, gate: waiting }), proceed), 'correlation_mismatch');
    for (const fields of [
      { state: 'queued', gate: waiting },
      { state: 'cancelled', gate: waiting },
      { gate: { ...waiting, received: 10 } },
      { gate: { ...undeclared, received: 1 } },
      { gate: { state: 'waiting', token, bytes: 9, received: 5 } },
      { gate: { ...waiting, token: 'x' } },
      { gate: { state: 'open' } },
      { gate: null },
    ]) {
      expectProtocolError(() => readJobReply(job(fields), query()), 'malformed_message');
    }
  });

  it('accepts a successful job_proceed reply only with the gate its page leads to', () => {
    const token = 'ab'.repeat(16);
    const waiting = (received) => ({ state: 'waiting', token, bytes: 9, paths: 2, received });
    const final = jobRequestMessage(3, 'job_proceed', { job_id: 7, token, offset: 5, data: 'abcd', proceed: true });
    // 'é' and '€' are 2 and 3 UTF-8 bytes: the worker counts bytes, not code units.
    const page = jobRequestMessage(3, 'job_proceed', { job_id: 7, token, offset: 1, data: 'é€' });
    const empty = jobRequestMessage(3, 'job_proceed', { job_id: 7, token, offset: 0 });
    const declaring = jobRequestMessage(3, 'job_proceed', {
      job_id: 7, token, specification: { bytes: 9, paths: 2 }, offset: 0, data: 'abc',
    });
    expect(readJobReply(job({ gate: waiting(6) }), page).gate).toEqual(waiting(6));
    expect(readJobReply(job({ gate: waiting(0) }), empty).gate).toEqual(waiting(0));
    // A declaring page leaves the gate reporting exactly its declaration.
    expect(readJobReply(job({ gate: waiting(3) }), declaring).gate).toEqual(waiting(3));
    for (const gate of [{ ...waiting(3), paths: 1 }, { ...waiting(3), bytes: 8 }, { state: 'waiting', token, received: 3 }]) {
      expectProtocolError(() => readJobReply(job({ gate }), declaring), 'malformed_message');
    }
    for (const gate of [undefined, waiting(9), { state: 'closed' }]) {
      expectProtocolError(() => readJobReply(job({ gate }), final), 'malformed_message');
    }
    for (const gate of [
      undefined, { state: 'authorized' }, waiting(3), waiting(5), { ...waiting(6), token: 'cd'.repeat(16) },
    ]) {
      expectProtocolError(() => readJobReply(job({ gate }), page), 'malformed_message');
    }
    // Correlation is still checked first.
    expectProtocolError(() => readJobReply(job({ job_id: 8, gate: { state: 'authorized' } }), final), 'correlation_mismatch');
  });

  it('validates the acceptance, retrieval and release of records-only reads, and their results', () => {
    const digest = 'a'.repeat(32);
    const page = { processing_restricted: false, unadopted_legacy: { groups: 2, files: 3, gated: false }, entries: [], next: null };
    const read = (extra = {}) => ({ type: 'read', id: 3, read_id: 1, state: 'pending', ...extra });
    const viewRequest = request('recovery_view');
    // A records-only read is accepted, never answered at once.
    expect(readJobReply(read(), viewRequest)).toEqual({ read_id: 1, state: 'pending' });
    expectProtocolError(() => readJobReply(read({ read_id: 0 }), viewRequest), 'malformed_message');
    expectProtocolError(() => readJobReply(read({ state: 'completed', result: { type: 'recovery_view', page } }), viewRequest),
      'malformed_message');
    expectProtocolError(() => readJobReply({ type: 'recovery_view', id: 3, page }, viewRequest), 'unsupported_message');
    expect(() => new FrameDecoder().push(rawFrame('{"type":"read","id":3,"read_id":1.0,"state":"pending"}')))
      .toThrow(WorkerProtocolError);

    const query = request('read_query', { read_id: 1 });
    expect(readJobReply(read(), query)).toEqual({ read_id: 1, state: 'pending' });
    const completed = read({ state: 'completed', result: { type: 'recovery_view', page } });
    expect(readJobReply(completed, query).result).toEqual({ type: 'recovery_view', page });
    const failed = read({ state: 'failed', error: { code: 'recovery_refused', message: 'no' } });
    expect(readJobReply(failed, query).error).toEqual({ code: 'recovery_refused', message: 'no' });
    expectProtocolError(() => readJobReply(read({ read_id: 2 }), query), 'correlation_mismatch');
    for (const reply of [
      read({ state: 'completed' }), read({ result: { type: 'recovery_view', page } }), read({ state: 'failed' }),
      read({ state: 'failed', error: { code: '', message: 'no' } }), read({ state: 'released' }), read({ state: 'done' }),
    ]) {
      expectProtocolError(() => readJobReply(reply, query), 'malformed_message');
    }
    const release = request('read_release', { read_id: 1 });
    expect(readJobReply(read({ state: 'released' }), release)).toEqual({ read_id: 1, state: 'released' });
    expectProtocolError(() => readJobReply(read(), release), 'malformed_message');
    let expired;
    try {
      readJobReply({ type: 'error', id: 3, code: 'read_expired', message: 'gone' }, release);
    } catch (err) {
      expired = err;
    }
    expect(expired).toBeInstanceOf(WorkerErrorResponse);
    expect(expired.code).toBe('read_expired');

    // A completed read's result is checked against the request it was accepted for.
    expect(readReadResult({ type: 'recovery_view', page }, viewRequest)).toEqual({ page });
    for (const unadopted of [undefined, null, 2, {}, { groups: -1, files: 0, gated: false }, { groups: 1, files: 1.5, gated: false }, { groups: 1, files: 1, gated: 'no' }]) {
      const uncounted = { type: 'recovery_view', page: { ...page, unadopted_legacy: unadopted } };
      expectProtocolError(() => readReadResult(uncounted, viewRequest), 'malformed_message');
    }
    expectProtocolError(() => readReadResult({ type: 'recovery_view', page: { entries: [] } }, viewRequest),
      'malformed_message');
    const obligationsRequest = request('recovery_obligations', { operation_id: 'o', decision: 'accept', offset: 1 });
    expectProtocolError(() => readReadResult({ type: 'recovery_view', page }, obligationsRequest), 'unsupported_message');
    expectProtocolError(() => readReadResult({ type: 'recovery_view', page }, request('recovery_result')), 'malformed_message');
    const obligations = (extra = {}) => ({
      type: 'recovery_obligations', operation_id: 'o', decision: 'accept', digest,
      total: 3, offset: 1, obligations: [['uncertain', 0, 'a.png']], next: 2, ...extra,
    });
    expect(readReadResult(obligations(), obligationsRequest)).toMatchObject({ digest, next: 2 });
    expect(readReadResult(obligations({ obligations: [1, 2], next: null }), obligationsRequest).next).toBe(null);
    for (const extra of [{ digest: 'A'.repeat(32) }, { next: 3 }, { next: null }, { offset: 0 }, { total: -1 }]) {
      expectProtocolError(() => readReadResult(obligations(extra), obligationsRequest), 'malformed_message');
    }
    expectProtocolError(() => readReadResult(obligations({ decision: 'keep' }), obligationsRequest), 'correlation_mismatch');

    const resultRequest = request('recovery_result', { job_id: 5 });
    const result = (extra = {}) => ({
      type: 'recovery_result', id: 3, job_id: 5, request: { items: 2, accepted: 1 }, offset: 0,
      items: [{ ordinal: 0 }, { ordinal: 1 }], accepted: [], next: 2, ...extra,
    });
    expect(readJobReply(result(), resultRequest)).toMatchObject({ job_id: 5, next: 2 });
    expect(readJobReply(result({ accepted: [['uncertain', 1, 'b']], next: null }), resultRequest).next).toBe(null);
    expectProtocolError(() => readJobReply(result({ next: null }), resultRequest), 'malformed_message');
    expectProtocolError(() => readJobReply(result({ job_id: 6 }), resultRequest), 'correlation_mismatch');
    // A job_id is an identifier of a recovery result, so its spelling is checked.
    expect(() => new FrameDecoder().push(rawFrame('{"type":"recovery_result","id":1,"job_id":1.0}'))).toThrow(WorkerProtocolError);
  });

  it('accepts the pending database write of a running job only as engine state of its known shapes', () => {
    const query = request('job_query', { job_id: 7 });
    const deferred = { state: 'deferred', reason: 'contention', uncertain: true };
    expect(readJobReply(job({ write: { state: 'accepted' } }), query).write).toEqual({ state: 'accepted' });
    expect(readJobReply(job({ write: deferred }), query).write).toEqual(deferred);
    for (const extra of [
      { write: { state: 'accepted' }, state: 'queued' },
      { write: deferred, state: 'succeeded' },
      { write: { state: 'committed' } },
      { write: { state: 'deferred', reason: 'contention' } },
      { write: { state: 'deferred', reason: '', uncertain: false } },
      { write: { state: 'accepted', reason: 'contention' } },
      { write: 'accepted' },
    ]) {
      expectProtocolError(() => readJobReply(job(extra), query), 'malformed_message');
    }
  });

  it('checks the spelling of job and engine reply ids on the wire', () => {
    const jobFrame = (jobId) => rawFrame(`{"type":"job","id":1,"job_id":${jobId},"kind":"k","project":"p",`
      + '"state":"queued","stop_requested":false,"progress":{"completed":0,"total":1}}');
    for (const jobId of ['9007199254740990.5', '1.0', '1e0', '1E2', '-0', '1.5']) {
      expect(() => new FrameDecoder().push(jobFrame(jobId)), jobId).toThrow(WorkerProtocolError);
    }
    expect(new FrameDecoder().push(jobFrame('9007199254740991'))[0].job_id).toBe(Number.MAX_SAFE_INTEGER);
    expect(new FrameDecoder().push(jobFrame('1'))[0].job_id).toBe(1);
    // Out of range or non-numeric spellings decode but fail reply validation.
    const tooLarge = new FrameDecoder().push(jobFrame('9007199254740992'))[0];
    expectProtocolError(() => readJobReply(tooLarge, { type: 'job_query', id: 1, job_id: 9007199254740992 }), 'malformed_message');
    expect(() => new FrameDecoder().push(rawFrame('{"type":"job","id":1.0,"job_id":1}'))).toThrow(WorkerProtocolError);
    expect(new FrameDecoder().push(rawFrame('{"type":"engine","id":2,"admission":"open","settled":true}')))
      .toEqual([{ type: 'engine', id: 2, admission: 'open', settled: true }]);
    // job_id is not an identifier of other message types, so its spelling there is ignored.
    expect(new FrameDecoder().push(rawFrame('{"type":"error","id":1,"code":"c","message":"m","job_id":1.0}'))[0])
      .toMatchObject({ code: 'c' });
    // A nested job_id is not the reply's identifier either.
    expect(new FrameDecoder().push(rawFrame('{"type":"pong","id":1,"x":{"job_id":1.0,"id":2.5}}'))[0].id).toBe(1);
  });
});
