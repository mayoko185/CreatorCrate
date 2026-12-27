import { describe, expect, it } from 'vitest';
import { BookValidationError } from '../src/services/book-service.js';
import {
  BookHierarchyValidationError, parseBookHierarchyPayload,
} from '../src/services/book-hierarchy.js';

const page = (id) => ({ type: 'page', id });
const chapter = (id, pages = []) => ({ type: 'chapter', id, pages });
const CURRENT = [page(25), chapter(18, [62]), page(19), chapter(12, [51, 44]), chapter(22)];
const payload = (target = CURRENT, expected = CURRENT) => ({ version: 1, expected, target });
const parse = (value) => parseBookHierarchyPayload(JSON.stringify(value));

describe('Book hierarchy payload', () => {
  it('accepts version 1, exact order, typed IDs, and empty Chapters', () => {
    expect(parse(payload())).toEqual(payload());
    expect(parse(payload([chapter(12), page(12)], []))).toEqual(payload([chapter(12), page(12)], []));
  });

  it.each(['{', '', 'undefined'])('rejects malformed JSON %j', (value) => {
    expect(() => parseBookHierarchyPayload(value)).toThrow(BookValidationError);
  });

  it.each([undefined, null, [], [JSON.stringify(payload()), JSON.stringify(payload())], payload()])(
    'requires a single string, not %j', (value) => {
      expect(() => parseBookHierarchyPayload(value)).toThrow(BookHierarchyValidationError);
    },
  );

  it.each([
    null, [], 1, 'text', {}, { expected: [], target: [] },
    { version: 2, expected: [], target: [] }, { version: '1', expected: [], target: [] },
    { version: 1, target: [] }, { version: 1, expected: [] },
    { version: 1, expected: null, target: [] }, { version: 1, expected: [], target: {} },
    { ...payload(), book_id: 20 },
  ])('rejects invalid envelope %j', (value) => {
    expect(() => parse(value)).toThrow(BookHierarchyValidationError);
  });

  const badShapes = [
    ['duplicate root Page', [page(19), page(19)]],
    ['Page at root and in Chapter', [page(19), chapter(12, [19])]],
    ['Page in two Chapters', [chapter(12, [19]), chapter(18, [19])]],
    ['Page twice in Chapter', [chapter(12, [19, 19])]],
    ['duplicate Chapter', [chapter(12), chapter(12)]],
    ['root Page with children', [{ ...page(19), pages: [] }]],
    ['nested Chapter', [chapter(12, [chapter(18)])]],
    ['nested Page object', [chapter(12, [page(19)])]],
    ['missing Chapter pages', [{ type: 'chapter', id: 12 }]],
    ['invalid pages type', [chapter(12, {})]],
    ['unknown type', [{ type: 'book', id: 1 }]],
    ['missing type', [{ id: 1 }]],
    ['null node', [null]],
    ['array node', [[]]],
    ['primitive node', [19]],
    ['ownership field', [{ ...page(19), book_id: 20 }]],
    ['presentation field', [{ ...chapter(12), title: 'Extra' }]],
  ];
  it.each(badShapes)('rejects %s in expected and target', (_name, shape) => {
    expect(() => parse(payload(shape))).toThrow(BookHierarchyValidationError);
    expect(() => parse(payload([], shape))).toThrow(BookHierarchyValidationError);
  });

  it.each([0, -1, 1.5, Number.MAX_SAFE_INTEGER + 1, '19', '019', null, true])(
    'rejects noncanonical ID %j in every position', (id) => {
      for (const shape of [[page(id)], [chapter(id)], [chapter(12, [id])]]) {
        expect(() => parse(payload(shape))).toThrow(BookHierarchyValidationError);
      }
    },
  );

  it('accepts the maximum safe integer', () => {
    expect(parse(payload([page(Number.MAX_SAFE_INTEGER)], []))).toEqual(payload([page(Number.MAX_SAFE_INTEGER)], []));
  });
});
