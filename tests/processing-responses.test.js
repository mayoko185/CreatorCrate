import { describe, expect, it } from 'vitest';
import {
  RESPONSE_METADATA_BYTES, createResponseLedger, jsonBound, statusResponseBytes,
} from '../src/routes/processing-responses.js';

const serialized = (value) => JSON.stringify(value);
const bytesOf = (value) => Buffer.byteLength(serialized(value), 'utf8');

// Every UTF-16 unit there is, by itself and beside each kind of neighbour that
// changes how it is escaped or encoded.
const EVERY_UNIT = Array.from({ length: 0x10000 }, (_, unit) => String.fromCharCode(unit));

// A small seeded generator, so a failure is found again.
function random(seed) {
  let state = seed >>> 0;
  return () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}

describe('the bound of a status response', () => {
  it('covers every UTF-16 unit alone, before and after a surrogate', () => {
    const wrong = [];
    for (const unit of EVERY_UNIT) {
      for (const text of [unit, `\ud83d${unit}`, `${unit}\ude00`]) {
        if (bytesOf(text) > jsonBound(text)) wrong.push(serialized(text));
      }
    }
    expect(wrong).toEqual([]);
  });

  it.each([
    ['Japanese', 'ページ一覧・書庫の作成に失敗しました'],
    ['Chinese', '归档已存在，无法替换'],
    ['Greek and Cyrillic', 'Αρχείο Сбой записи архива'],
    ['emoji and other pairs', '📚🖼️👩‍👩‍👧𝄞𠮷'],
    ['combining marks', 'e\u0301\u0327 \u202e\u2028\u2029'],
    ['lone surrogates', '\ud800\ud800x\udfff\udc00'],
    ['controls', Array.from({ length: 0x20 }, (_, unit) => String.fromCharCode(unit)).join('')],
    ['quotes and backslashes', '"\\"\\\\"C:\\projects\\"'],
  ])('covers a whole status of %s', (_name, text) => {
    const body = {
      id: '00000000-0000-4000-8000-000000000000',
      state: 'failed',
      progress: { completed: 3, total: 7 },
      error: { code: 'PROCESSING_FAILED', message: text.repeat(40) },
      report: {
        state: 'published', detail: 'available',
        summary: { operation: text, [text]: [text, { [text]: text }], counts: { published: Number.MAX_SAFE_INTEGER } },
      },
    };
    expect(bytesOf(body)).toBeLessThanOrEqual(jsonBound(body));
  });

  it('covers random statuses of every kind of character', () => {
    const next = random(20270101);
    const ranges = [[0, 0x20], [0x20, 0x7f], [0x80, 0x7ff], [0x3040, 0x9fff], [0xd800, 0xdfff], [0xe000, 0xffff]];
    const text = () => Array.from({ length: Math.floor(next() * 24) }, () => {
      const [from, to] = ranges[Math.floor(next() * ranges.length)];
      return String.fromCharCode(from + Math.floor(next() * (to - from)));
    }).join('');
    const number = () => (next() - 0.5) * 10 ** Math.floor(next() * 600 - 300);
    const value = (depth) => {
      const kind = Math.floor(next() * (depth > 3 ? 4 : 6));
      if (kind === 0) return text();
      if (kind === 1) return number();
      if (kind === 2) return next() < 0.5;
      if (kind === 3) return null;
      const length = Math.floor(next() * 4);
      if (kind === 4) return Array.from({ length }, () => value(depth + 1));
      return Object.fromEntries(Array.from({ length }, () => [text(), value(depth + 1)]));
    };
    for (let round = 0; round < 20_000; round += 1) {
      const body = value(0);
      expect(bytesOf(body) <= jsonBound(body), serialized(body)).toBe(true);
    }
  });

  it('covers the longest text of a number', () => {
    const longest = -0.0000012345678901234567;
    expect(serialized(longest)).toHaveLength(25);
    expect(serialized(-Number.MAX_VALUE)).toHaveLength(24);
    const next = random(7);
    const numbers = [longest, -Number.MAX_VALUE, -Number.MIN_VALUE, -5e-324, -2.2250738585072014e-308,
      Number.MIN_SAFE_INTEGER, -0, NaN, -Infinity, -123456789012345680000];
    for (let round = 0; round < 50_000; round += 1) numbers.push(-next() * 10 ** Math.floor(next() * 46 - 23));
    for (const number of numbers) {
      expect(bytesOf(number), String(number)).toBeLessThanOrEqual(jsonBound(number));
    }
  });

  it('charges the three copies that may be alive at once, for a body that is not Latin-1', () => {
    // No body holds more UTF-16 units than bytes, nor a unit more than two
    // bytes, so two strings of it and its bytes are at most 5 times its size.
    for (const text of ['plain', 'é'.repeat(50), '書庫'.repeat(50), '📚'.repeat(50), `${'a'.repeat(999)}書`]) {
      const body = { message: text };
      const units = serialized(body).length;
      expect(units).toBeLessThanOrEqual(bytesOf(body));
      const alive = 2 * units + 2 * units + bytesOf(body);
      expect(alive + RESPONSE_METADATA_BYTES).toBeLessThanOrEqual(statusResponseBytes(bytesOf(body)));
    }
    // Reached where one character that is not Latin-1 widens a body of ASCII:
    // 4 times the size would not cover it.
    const widened = { message: `${'a'.repeat(100_000)}書` };
    const alive = 4 * serialized(widened).length + bytesOf(widened);
    expect(alive).toBeGreaterThan(4 * bytesOf(widened));
    expect(alive).toBeLessThanOrEqual(5 * bytesOf(widened));
  });

  it('admits a status by that charge and refuses what does not fit beside another', () => {
    const body = { message: '失敗'.repeat(100) };
    const charge = statusResponseBytes(jsonBound(body));
    const ledger = createResponseLedger({ bytes: 2 * charge - 1 });
    const first = ledger.admitStatus(jsonBound(body));
    expect(first.bytes).toBe(charge);
    expect(ledger.admitStatus(jsonBound(body))).toBeNull();
    first.release();
    first.release();
    expect(ledger.usage).toEqual({ readers: 0, bytes: 0, responses: 0 });
    expect(ledger.admitStatus(jsonBound(body))).not.toBeNull();
  });
});
