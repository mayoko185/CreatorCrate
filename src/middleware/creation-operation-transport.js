/**
 * ID-02 — creation-operation ticket transport.
 *
 * A ticket travels in exactly one of two places, or both with equal values:
 *   - the `Idempotency-Key` request header (enhanced fetch requests; the bare
 *     ticket or an RFC 8941 sf-string `"…"` of it), or
 *   - the `_creationOperation` field of the request body (native forms:
 *     URL-encoded, JSON, or a multipart parser's collected field map).
 *
 * Extraction is pure: it never verifies, admits or logs the value. The ticket
 * is operation metadata, not domain input — `separateCreationTransport`
 * removes it (and `_csrf`) before a domain canonicalizes its intent, so a
 * fresh CSRF token on a retry never changes the fingerprint and closed JSON
 * schemas can be validated on the domain fields alone.
 *
 * Multipart contract (later packages): a multipart route keeps its existing
 * admission and upload-lifetime ordering; once its parser has collected the
 * text fields (repeated names as arrays), it passes that field map as `body`.
 */
import { MAX_CREATION_TICKET_LENGTH } from '../services/creation-operation-service.js';

export const CREATION_TICKET_HEADER = 'idempotency-key';
export const CREATION_TICKET_FIELD = '_creationOperation';
export const CREATION_REPLAYED_HEADER = 'Idempotency-Replayed';

const TICKET_CHARS = /^[A-Za-z0-9._-]+$/;

function headerValues(req) {
  const distinct = req.headersDistinct?.[CREATION_TICKET_HEADER];
  if (Array.isArray(distinct)) return distinct;
  const value = req.headers?.[CREATION_TICKET_HEADER];
  if (value === undefined) return [];
  return Array.isArray(value) ? value : [value];
}

function normalizeValue(raw, { allowQuoted }) {
  if (typeof raw !== 'string') return { error: 'CREATION_KEY_UNSUPPORTED' };
  let value = raw;
  if (allowQuoted) {
    value = value.trim();
    if (value.length >= 2 && value.startsWith('"') && value.endsWith('"')) value = value.slice(1, -1);
  }
  if (value.length > MAX_CREATION_TICKET_LENGTH) return { error: 'CREATION_KEY_TOO_LARGE' };
  if (value.length === 0 || !TICKET_CHARS.test(value)) return { error: 'CREATION_KEY_MALFORMED' };
  return { value };
}

/**
 * @param {import('express').Request} req
 * @param {{ body?: object }} [options] - defaults to req.body
 * @returns {{ present: false } | { present: true, ticket: string, source: 'header'|'field'|'both' }
 *   | { present: true, error: string }}
 */
export function extractCreationTicket(req, { body = req.body } = {}) {
  const fromHeaders = headerValues(req);
  let header = null;
  if (fromHeaders.length > 1) return { present: true, error: 'CREATION_KEY_DUPLICATED' };
  if (fromHeaders.length === 1) {
    const raw = fromHeaders[0];
    if (typeof raw === 'string' && raw.length > MAX_CREATION_TICKET_LENGTH + 2) return { present: true, error: 'CREATION_KEY_TOO_LARGE' };
    const parsed = normalizeValue(raw, { allowQuoted: true });
    if (parsed.error) return { present: true, error: parsed.error };
    header = parsed.value;
  }

  let field = null;
  if (body !== null && typeof body === 'object' && Object.prototype.hasOwnProperty.call(body, CREATION_TICKET_FIELD)) {
    const raw = body[CREATION_TICKET_FIELD];
    if (Array.isArray(raw)) return { present: true, error: 'CREATION_KEY_DUPLICATED' };
    const parsed = normalizeValue(raw, { allowQuoted: false });
    if (parsed.error) return { present: true, error: parsed.error };
    field = parsed.value;
  }

  if (header === null && field === null) return { present: false };
  if (header !== null && field !== null) {
    if (header !== field) return { present: true, error: 'CREATION_KEY_CONFLICT' };
    return { present: true, ticket: header, source: 'both' };
  }
  return header !== null ? { present: true, ticket: header, source: 'header' } : { present: true, ticket: field, source: 'field' };
}

/**
 * The domain's own fields: a shallow copy of `body` without the creation
 * ticket field or the CSRF token. Non-object bodies are returned unchanged.
 */
export function separateCreationTransport(body) {
  if (body === null || typeof body !== 'object' || Array.isArray(body)) return body;
  const { [CREATION_TICKET_FIELD]: _ticket, _csrf, ...domain } = body;
  return domain;
}
