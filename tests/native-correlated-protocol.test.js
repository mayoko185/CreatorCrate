// Client-side contracts of the correlated protocol and the shared result
// consumer: one-frame-at-a-time reading, envelope routing without decoding,
// id binding at write, canonical identities, compact status and release
// replies, and every refusal of the schema-1 page validator. The worker's own
// pages are consumed connected (tests/native-qualification/).
import { describe, expect, it } from 'vitest';
import {
  FrameReader, MAX_DECIMAL, decodeMessage, encodeRequestBody, isCanonicalDecimal, readHelloReply, readJobReply,
  requestExpectation, requestFrame, routedId, scanEnvelope,
} from '../src/native/worker-protocol.js';
import { BEGIN, ResultConsumption } from '../src/native/result-consumer.js';
import { pagePayload, position, segmentText, stateOnly } from './helpers/result-pages.js';

const frame = (text) => {
  const body = Buffer.from(text, 'utf8');
  const header = Buffer.alloc(4);
  header.writeUInt32BE(body.length, 0);
  return Buffer.concat([header, body]);
};

describe('frame reading and routing', () => {
  it('yields one complete frame at a time across arbitrary chunk boundaries', () => {
    const stream = Buffer.concat([frame('{"type":"a","id":1}'), frame('{"type":"b","id":2}'), frame('{"type":"c","id":3}')]);
    const reader = new FrameReader();
    const seen = [];
    for (let at = 0; at < stream.length; at += 5) {
      reader.feed(stream.subarray(at, at + 5));
      for (let payload = reader.next(); payload !== null; payload = reader.next()) seen.push(decodeMessage(payload).type);
    }
    expect(seen).toEqual(['a', 'b', 'c']);
    expect(reader.buffered).toBe(0);
    expect(() => reader.end()).not.toThrow();
    const truncated = new FrameReader();
    truncated.feed(stream.subarray(0, 10));
    expect(truncated.next()).toBeNull();
    expect(() => truncated.end()).toThrow(expect.objectContaining({ code: 'truncated_message' }));
    const oversized = new FrameReader();
    const header = Buffer.alloc(4);
    header.writeUInt32BE(65_537, 0);
    oversized.feed(header);
    expect(() => oversized.next()).toThrow(expect.objectContaining({ code: 'message_too_large' }));
  });

  it('routes by the top-level type, id and exchange without decoding nested content', () => {
    const page = pagePayload({ id: 7, jobId: 3, session: '1', segments: stateOnly() });
    expect(scanEnvelope(page)).toEqual({ type: 'result_page', id: '7', exchange: undefined });
    expect(scanEnvelope(Buffer.from('{"code":"x","exchange":12,"id":null,"message":"{\\"id\\":5}","type":"error"}')))
      .toEqual({ type: 'error', id: 'null', exchange: '12' });
    expect(routedId('12')).toBe(12);
    expect(routedId('null')).toBeNull();
    expect(routedId(undefined)).toBeNull();
    for (const source of ['1.0', '1e0', '-1', '"1"', '9007199254740992']) expect(routedId(source)).toBeUndefined();
    for (const text of ['[1]', '{}', '{"type":"a","type":"b"}', '{"id":1}', '{"type":1}', '{"type":"a"} x', '{"type":"a",}']) {
      expect(() => scanEnvelope(Buffer.from(text))).toThrow(expect.objectContaining({ code: 'malformed_message' }));
    }
  });

  it('binds the exchange id as the frame is written, refusing a body no id fits', () => {
    const body = encodeRequestBody('job_cancel', { job_id: 4, owner: '18446744073709551615' });
    const written = requestFrame(body, 2 ** 53 - 1);
    expect(written.readUInt32BE(0)).toBe(written.length - 4);
    expect(decodeMessage(written.subarray(4))).toEqual({ job_id: 4, owner: '18446744073709551615', type: 'job_cancel', id: 2 ** 53 - 1 });
    expect(() => encodeRequestBody('job_proceed', { job_id: 1, data: 'x'.repeat(65_536 - 60) }))
      .toThrow(expect.objectContaining({ code: 'message_too_large' }));
    expect(() => encodeRequestBody('nonsense', {})).toThrow(expect.objectContaining({ code: 'malformed_message' }));
    expect(requestExpectation('job_proceed', 3, { job_id: 1, data: 'é😀', offset: 0 })).toEqual({
      job_id: 1, offset: 0, type: 'job_proceed', id: 3, dataBytes: 6,
    });
  });

  it('keeps full-width identities as exact canonical decimal strings', () => {
    expect(isCanonicalDecimal(MAX_DECIMAL)).toBe(true);
    expect(isCanonicalDecimal('0')).toBe(true);
    for (const text of ['18446744073709551616', '01', '', '-1', '1.0', ' 1', 1]) expect(isCanonicalDecimal(text)).toBe(false);
  });
});

describe('correlated handshake and replies', () => {
  const hello = (extra) => ({
    type: 'hello', protocol: 3,
    worker: { name: 'creatorcrate-native-worker', version: '1', target: 't', profile: 'p' },
    capabilities: ['jobs', 'correlated'], exchanges: { ordinary: 8, bulk: 8, control: 8, retirement: 1 }, session: '5',
    ...extra,
  });
  const requested = { capabilities: ['jobs', 'correlated'] };

  it('accepts only the transport\'s exchange limits and a canonical session', () => {
    expect(readHelloReply(hello(), requested)).toMatchObject({ session: '5', exchanges: { ordinary: 8 } });
    expect(() => readHelloReply(hello({ exchanges: { ordinary: 9, bulk: 8, control: 8, retirement: 1 } }), requested))
      .toThrow(expect.objectContaining({ code: 'incompatible_protocol' }));
    expect(() => readHelloReply(hello({ session: 5 }), requested)).toThrow(expect.objectContaining({ code: 'malformed_message' }));
    expect(() => readHelloReply(hello({ session: '05' }), requested)).toThrow(expect.objectContaining({ code: 'malformed_message' }));
  });

  it('validates compact status and recorded releases exactly', () => {
    const request = { type: 'job_status', id: 4, job_id: 9 };
    const status = (extra) => ({
      type: 'job_status', id: 4, job_id: 9, kind: 'k', project: 'p', state: 'succeeded', stop_requested: false,
      progress: { completed: '18446744073709551615', total: '18446744073709551615' }, result: null, ...extra,
    });
    expect(readJobReply(status(), request).progress.total).toBe(MAX_DECIMAL);
    expect(readJobReply(status({ result: { session: '1', job: '9', state: 'released', how: 'surrendered' } }), request).result.how)
      .toBe('surrendered');
    for (const bad of [
      { progress: { completed: 1, total: 2 } },
      { progress: { completed: '3', total: '2' } },
      { result: { session: '1', job: '8', state: 'available' } },
      { result: { session: '1', job: '9', state: 'released' } },
      { state: 'running', result: { session: '1', job: '9', state: 'available' } },
    ]) {
      expect(() => readJobReply(status(bad), request)).toThrow(expect.objectContaining({ name: 'WorkerProtocolError' }));
    }
    const release = { type: 'result_release', id: 5, job_id: 9, result: { session: '1', job: '9' }, how: 'acknowledged' };
    const released = (extra) => ({ type: 'result_released', id: 5, job_id: 9, how: 'acknowledged', repeated: false, result: { session: '1', job: '9' }, ...extra });
    expect(readJobReply(released(), release)).toMatchObject({ how: 'acknowledged', repeated: false });
    expect(readJobReply(released({ how: 'surrendered', repeated: true }), release)).toMatchObject({ how: 'surrendered' });
    expect(() => readJobReply(released({ how: 'surrendered' }), release)).toThrow();
    expect(() => readJobReply(released({ result: { session: '2', job: '9' } }), release)).toThrow();
    expect(() => readJobReply({ type: 'job', id: 6, job_id: 1, kind: 'k', project: 'p', state: 'queued', stop_requested: false,
      progress: { completed: 0, total: 0 }, owner: '01' }, { type: 'job_submit', id: 6 })).toThrow();
  });
});

describe('the shared schema-1 consumer', () => {
  const RESULT = { session: '1', job: '3' };
  function consume(pages, { jobId = 3 } = {}) {
    const consumption = new ResultConsumption({ jobId, result: RESULT });
    const facts = [];
    const sink = { segment: (fact) => { facts.push(fact); }, page: () => {}, finish: () => {} };
    return (async () => {
      let id = 10;
      for (const page of pages) {
        const request = consumption.nextRequest();
        id += 1;
        const payload = typeof page === 'string' ? Buffer.from(page.replace('$ID', id)) : pagePayload({
          id, jobId, session: RESULT.session, job: RESULT.job, sequence: request.expect.sequence, start: request.expect.start, ...page,
        });
        await consumption.accept(payload, id, request, sink);
      }
      return { facts, consumption };
    })();
  }

  const cleanedOutputs = [
    ['state', [], 'k', 'succeeded'], ['failure', [], 'n'],
    ['payload', [], 'o', 'interrupted'],
    ['kind', [], 'k', 'archive_create'], ['operation', [], 's', 'op'],
    ['outputs', [], 'a', '1'],
    ['outputs', [0], 'o', null],
    ['path', [0], 's', 'out/"q"\\\n😀'], ['state', [0], 'k', 'published'], ['size_bytes', [0], 'u', MAX_DECIMAL],
    ['sha256', [0], 'h', 'a'.repeat(64)], ['reason', [0], 'n'], ['detail', [0], 'n'],
    ['outputs', [0], 'z'],
    ['outputs', [], 'y'],
    ['registered', [], 'n'], ['refusal', [], 'n'], ['phase', [], 'n'], ['failure', [], 'n'], ['unrecorded', [], 'n'],
    ['payload', [], 'z'],
  ];

  // Reads one page of `pages` (by start) as the worker's cursor would number
  // it for what nextRequest asks, into `sink`.
  function reader(consumption, pages) {
    let id = 10;
    return async (sink) => {
      const request = consumption.nextRequest();
      id += 1;
      const page = request.expect.start === BEGIN ? pages[0] : pages[1];
      await consumption.accept(pagePayload({
        id, jobId: 3, session: RESULT.session, job: RESULT.job, sequence: request.expect.sequence, start: request.expect.start, ...page,
      }), id, request, sink);
      return request;
    };
  }
  function restartableSink() {
    const facts = [];
    const events = [];
    return {
      facts,
      events,
      segment: (fact) => { facts.push(fact); },
      page: (boundary) => { events.push([boundary.sequence, boundary.complete]); },
      finish: () => {},
      restart: () => { facts.length = 0; events.push('restart'); },
    };
  }
  const second = position(2, 0, 3);
  const twoPages = () => [{ segments: cleanedOutputs.slice(0, 9), next: second }, { segments: cleanedOutputs.slice(9) }];

  it('lets a requested restart take precedence over a completed traversal, through every restarted page', async () => {
    const consumption = new ResultConsumption({ jobId: 3, result: RESULT });
    const read = reader(consumption, twoPages());
    const sink = restartableSink();
    await read(sink);
    await read(sink);
    expect(consumption.complete).toBe(true);
    expect(consumption.needsPages).toBe(false);
    expect(() => consumption.nextRequest()).toThrow(expect.objectContaining({ code: 'result_complete' }));
    consumption.requestRestart();
    expect(consumption.needsPages).toBe(true);
    // The native cursor's sequence goes on from where it was: 2, never 0 again.
    expect(await read(sink)).toEqual({ fields: { restart: true }, expect: { sequence: 2, start: BEGIN, restart: true } });
    // The restarted first page does not inherit the earlier completion.
    expect(consumption.complete).toBe(false);
    expect(consumption.needsPages).toBe(true);
    expect(consumption.traversal).toBe(1);
    expect(consumption.progress).toMatchObject({ pages: 1, facts: 9, sequence: 3, next: second });
    expect((await read(sink)).expect).toEqual({ sequence: 3, start: second, restart: false });
    expect(consumption.complete).toBe(true);
    expect(consumption.needsPages).toBe(false);
    expect(sink.facts).toHaveLength(cleanedOutputs.length);
    expect(sink.events).toEqual([['0', false], ['1', true], 'restart', ['2', false], ['3', true]]);
  });

  it('withdraws only a restart that cannot have reached the cursor, and keeps local and native sequences in step when one may have', async () => {
    const consumption = new ResultConsumption({ jobId: 3, result: RESULT });
    const read = reader(consumption, twoPages());
    const sink = restartableSink();
    await read(sink);
    await read(sink);
    // Never written, or refused by the worker: withdrawn, nothing changed.
    consumption.requestRestart();
    expect(consumption.restartSent()).toBe(true);
    consumption.restartRefused(true);
    consumption.withdrawRestart();
    expect(consumption.needsPages).toBe(false);
    expect(consumption.traversal).toBe(0);
    // Written and unanswered: the worker's cursor may have started over.
    consumption.requestRestart();
    consumption.restartSent();
    expect(() => consumption.withdrawRestart()).toThrow(expect.objectContaining({ code: 'restart_required' }));
    expect(consumption.nextRequest().expect).toEqual({ sequence: 2, start: BEGIN, restart: true });
    // The restarted page arrives but the destination cannot restart: the
    // cursor moved (sequence 2 was used), the destination kept its facts.
    const failing = restartableSink();
    failing.facts.push('earlier');
    failing.restart = () => { throw new Error('destination cannot restart'); };
    await expect(read(failing)).rejects.toThrow('destination cannot restart');
    expect(failing.facts).toEqual(['earlier']);
    expect(failing.events).toEqual([]);
    expect(() => consumption.withdrawRestart()).toThrow(expect.objectContaining({ code: 'restart_required' }));
    expect(consumption.nextRequest().expect).toEqual({ sequence: 3, start: BEGIN, restart: true });
    // A destination without a replay-safe restart is refused after the
    // cursor moved, and the local sequence still follows it.
    const { restart, ...unsafe } = restartableSink();
    void restart;
    await expect(read(unsafe)).rejects.toMatchObject({ code: 'restart_unsafe' });
    expect(consumption.nextRequest().expect).toEqual({ sequence: 4, start: BEGIN, restart: true });
    // The restart is retried until a destination accepts it.
    const fresh = restartableSink();
    await read(fresh);
    await read(fresh);
    expect(consumption.complete).toBe(true);
    expect(consumption.traversal).toBe(1);
    expect(fresh.facts).toHaveLength(cleanedOutputs.length);
    expect(fresh.events).toEqual(['restart', ['4', false], ['5', true]]);
  });

  it('keeps an earlier possibly sent restart required however later attempts are refused or unsent', async () => {
    const consumption = new ResultConsumption({ jobId: 3, result: RESULT });
    const read = reader(consumption, twoPages());
    const sink = restartableSink();
    await read(sink);
    await read(sink);
    // Attempt A is written and its outcome is unknown.
    consumption.requestRestart();
    expect(consumption.restartSent()).toBe(true);
    // Later attempts find the restart already possibly sent: their definite
    // non-transmission or refusal undoes nothing, however often repeated.
    for (let attempt = 0; attempt < 3; attempt += 1) {
      consumption.requestRestart();
      const marker = consumption.restartSent();
      expect(marker).toBe(false);
      consumption.restartRefused(marker);
      expect(() => consumption.withdrawRestart()).toThrow(expect.objectContaining({ code: 'restart_required' }));
    }
    // An unmarked refusal is never taken as this attempt's.
    consumption.restartRefused();
    expect(() => consumption.withdrawRestart()).toThrow(expect.objectContaining({ code: 'restart_required' }));
    expect(consumption.needsPages).toBe(true);
    expect(consumption.complete).toBe(true);
    expect(consumption.traversal).toBe(0);
    // The native sequence still follows the worker's cursor.
    expect(consumption.nextRequest().expect).toEqual({ sequence: 2, start: BEGIN, restart: true });
    const fresh = restartableSink();
    await read(fresh);
    await read(fresh);
    expect(consumption.traversal).toBe(1);
    expect(fresh.events).toEqual(['restart', ['2', false], ['3', true]]);
  });

  it('delivers every typed fact of a valid nested result, exact at full width and through JSON escapes', async () => {
    const { facts, consumption } = await consume([
      { segments: cleanedOutputs.slice(0, 9), next: position(2, 0, 3) },
      { segments: cleanedOutputs.slice(9) },
    ]);
    expect(consumption.complete).toBe(true);
    expect(facts).toHaveLength(cleanedOutputs.length);
    expect(facts.find((fact) => fact.member === 'path').value).toBe('out/"q"\\\n😀');
    expect(facts.find((fact) => fact.member === 'size_bytes').value).toBe(MAX_DECIMAL);
    expect(facts.find((fact) => fact.member === 'path').indices).toEqual([0]);
  });

  const refusals = {
    'a member out of order': [['failure', [], 'n'], ['state', [], 'k', 'x'], ['payload', [], 'n']],
    'a kind its schema does not have': [['state', [], 's', 'x'], ['failure', [], 'n'], ['payload', [], 'n']],
    'an unknown variant': [['state', [], 'k', 'x'], ['failure', [], 'n'], ['payload', [], 'o', 'other'], ['payload', [], 'z']],
    'a collection shorter than its count': [...cleanedOutputs.slice(0, 6), ['outputs', [], 'y']],
    'indices that are not the element\'s': [...cleanedOutputs.slice(0, 7), ['path', [1], 's', 'p']],
    'a non-canonical decimal': [...cleanedOutputs.slice(0, 9), ['size_bytes', [0], 'u', '01']],
    'an uppercase digest': [...cleanedOutputs.slice(0, 10), ['sha256', [0], 'h', 'A'.repeat(64)]],
    'a text continued at the wrong offset': [['state', [], 'k', 'x'], ['failure', [], 't', '0', '6', 'abc'], ['failure', [], 't', '2', '6', 'def']],
    'a text that exceeds its total': [['state', [], 'k', 'x'], ['failure', [], 't', '0', '2', 'abc']],
    'segments after the end': [...stateOnly(), ['state', [], 'k', 'x']],
  };
  for (const [what, segments] of Object.entries(refusals)) {
    it(`refuses a page with ${what}, delivering nothing of it`, async () => {
      const consumption = new ResultConsumption({ jobId: 3, result: RESULT });
      const facts = [];
      const request = consumption.nextRequest();
      const payload = pagePayload({ id: 1, jobId: 3, session: '1', job: '3', segments, next: segments.length > 3 ? null : position(9) });
      await expect(consumption.accept(payload, 1, request, { segment: (f) => { facts.push(f); }, page() {}, finish() {} }))
        .rejects.toMatchObject({ code: 'result_page_invalid' });
      expect(facts).toEqual([]);
      expect(consumption.progress).toMatchObject({ pages: 0, facts: 0 });
    });
  }

  it('refuses an envelope that names another exchange, job, result, sequence or start, or breaks the compact layout', async () => {
    const valid = pagePayload({ id: 1, jobId: 3, session: '1', job: '3', segments: stateOnly() }).toString();
    const variants = [
      valid.replace('"id":1', '"id":2'),
      valid.replace('"job_id":3', '"job_id":4'),
      valid.replace('"session":"1"', '"session":"2"'),
      valid.replace('"sequence":"0"', '"sequence":"1"'),
      valid.replace(`"start":"${BEGIN}"`, `"start":"${position(1)}"`),
      valid.replace('"schema":1', '"schema":2'),
      valid.replace('"complete":true', '"complete":false'),
      valid.replace('"segments":[', '"segments": ['),
      `${valid} `,
      valid.replace(segmentText(['state', [], 'k', 'succeeded']), '["state",[],"k","\\ud800"]'),
    ];
    for (const text of variants) {
      const consumption = new ResultConsumption({ jobId: 3, result: RESULT });
      await expect(consumption.accept(Buffer.from(text), 1, consumption.nextRequest(), { segment() {}, page() {}, finish() {} }))
        .rejects.toMatchObject({ code: 'result_page_invalid' });
    }
  });
});
