// Node side of the private native worker protocol, without a worker process.
// Communication with the real compiled worker is covered by
// native-worker-protocol-process.test.js.
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  FrameDecoder, WORKER_PROTOCOL, WorkerErrorResponse, WorkerProtocolError,
  encodeFrame, helloMessage, pingMessage, readHelloReply, readPingReply,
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
    expect(helloMessage()).toEqual({ type: 'hello', protocol: 1 });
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

  it('ignores an unknown id field on a successful hello, as with any unknown field', () => {
    const worker = JSON.stringify(identity);
    const hellos = [
      `{"type":"hello","protocol":1,"worker":${worker}}`,
      `{"type":"hello","protocol":1,"worker":${worker},"id":0.5}`,
      `{"type":"hello","protocol":1,"worker":${worker},"id":1e0}`,
      `{"type":"hello","protocol":1,"worker":${worker},"id":-1,"extra":{"id":2.5},"note":"x"}`,
      `{"type":"hello","protocol":1,"worker":{"extra":[1],"id":0.5,${worker.slice(1)},"unknown":true}`,
    ];
    for (const frame of hellos) {
      const [message] = new FrameDecoder().push(rawFrame(frame));
      expect(readHelloReply(message)).toEqual({ protocol: 1, ...identity });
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
    expect(readHelloReply({ type: 'hello', protocol: 1, worker: identity })).toEqual({ protocol: 1, ...identity });
  });

  it('rejects an incompatible or unidentified worker', () => {
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: 2, worker: identity }), 'incompatible_protocol');
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: '1', worker: identity }), 'incompatible_protocol');
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: 1, worker: { ...identity, name: 'other' } }), 'incompatible_protocol');
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: 1 }), 'malformed_message');
    expectProtocolError(() => readHelloReply({ type: 'hello', protocol: 1, worker: { ...identity, target: '' } }), 'malformed_message');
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
    expectProtocolError(() => readPingReply({ type: 'hello', protocol: 1 }, 4), 'unsupported_message');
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
