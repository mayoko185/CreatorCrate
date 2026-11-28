// ID-02 — creation-operation ticket transport extraction (pure).
import { describe, it, expect } from 'vitest';
import {
  CREATION_TICKET_FIELD,
  extractCreationTicket,
  separateCreationTransport,
} from '../src/middleware/creation-operation-transport.js';
import { MAX_CREATION_TICKET_LENGTH } from '../src/services/creation-operation-service.js';

const T = 'cco1.eyJhIjoxfQ.c2ln';
const req = (headers = [], body = undefined) => ({
  headersDistinct: headers.length ? { 'idempotency-key': headers } : {},
  headers: headers.length ? { 'idempotency-key': headers.join(', ') } : {},
  body,
});

describe('creation ticket transport', () => {
  it('reads the header (bare or sf-string) and the native field', () => {
    expect(extractCreationTicket(req([T]))).toEqual({ present: true, ticket: T, source: 'header' });
    expect(extractCreationTicket(req([`"${T}"`]))).toEqual({ present: true, ticket: T, source: 'header' });
    expect(extractCreationTicket(req([], { [CREATION_TICKET_FIELD]: T, title: 'x' }))).toEqual({ present: true, ticket: T, source: 'field' });
    expect(extractCreationTicket(req([T], { [CREATION_TICKET_FIELD]: T }))).toEqual({ present: true, ticket: T, source: 'both' });
    expect(extractCreationTicket(req([], { title: 'x' }))).toEqual({ present: false });
    expect(extractCreationTicket(req([], undefined))).toEqual({ present: false });
  });

  it('works with a multipart parser field map (repeated names collected as arrays)', () => {
    expect(extractCreationTicket(req(), { body: { [CREATION_TICKET_FIELD]: T } })).toMatchObject({ ticket: T });
    expect(extractCreationTicket(req(), { body: { [CREATION_TICKET_FIELD]: [T, T] } })).toMatchObject({ error: 'CREATION_KEY_DUPLICATED' });
  });

  it('refuses duplicates, conflicts, unsupported types, oversized and malformed values', () => {
    expect(extractCreationTicket(req([T, T]))).toEqual({ present: true, error: 'CREATION_KEY_DUPLICATED' });
    expect(extractCreationTicket(req([], { [CREATION_TICKET_FIELD]: [T, T] })).error).toBe('CREATION_KEY_DUPLICATED');
    expect(extractCreationTicket(req([T], { [CREATION_TICKET_FIELD]: `${T}x` })).error).toBe('CREATION_KEY_CONFLICT');
    expect(extractCreationTicket(req([], { [CREATION_TICKET_FIELD]: { a: T } })).error).toBe('CREATION_KEY_UNSUPPORTED');
    expect(extractCreationTicket(req([], { [CREATION_TICKET_FIELD]: 7 })).error).toBe('CREATION_KEY_UNSUPPORTED');
    expect(extractCreationTicket(req(['a'.repeat(MAX_CREATION_TICKET_LENGTH + 1)])).error).toBe('CREATION_KEY_TOO_LARGE');
    expect(extractCreationTicket(req([], { [CREATION_TICKET_FIELD]: 'a'.repeat(MAX_CREATION_TICKET_LENGTH + 1) })).error).toBe('CREATION_KEY_TOO_LARGE');
    expect(extractCreationTicket(req(['a b'])).error).toBe('CREATION_KEY_MALFORMED');
    expect(extractCreationTicket(req([`${T}, ${T}`])).error).toBe('CREATION_KEY_MALFORMED');
    expect(extractCreationTicket(req([''])).error).toBe('CREATION_KEY_MALFORMED');
    expect(extractCreationTicket(req([], { [CREATION_TICKET_FIELD]: '' })).error).toBe('CREATION_KEY_MALFORMED');
  });

  it('keeps operation metadata and CSRF outside domain input', () => {
    const body = { [CREATION_TICKET_FIELD]: T, _csrf: 'token', title: 'x', parts: ['a'] };
    expect(separateCreationTransport(body)).toEqual({ title: 'x', parts: ['a'] });
    expect(body._csrf).toBe('token');
    expect(separateCreationTransport(null)).toBe(null);
  });
});
