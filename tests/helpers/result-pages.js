// Builds schema-1 result pages in the exact compact layout the worker writes
// (protocol/cursor.rs), for client-side verification of the shared result
// consumer. Apparatus only: the worker's own pages are verified connected.

const BEGIN = '0.0.0.0.0.0.0.0:0';

// A segment `[member, indices, kind, ...values]` as the worker encodes it.
export function segmentText([member, indices, kind, ...values]) {
  const parts = [JSON.stringify(member), `[${indices.join(',')}]`, JSON.stringify(kind)];
  for (const value of values) parts.push(value === null ? 'null' : JSON.stringify(value));
  return `[${parts.join(',')}]`;
}

/**
 * One page payload. `segments` are arrays as segmentText takes them, or raw
 * segment text; `next` a position or null.
 */
export function pagePayload({
  id, jobId, session, job = String(jobId), sequence = 0, start = BEGIN, segments, next = null,
}) {
  const body = segments.map((segment) => (typeof segment === 'string' ? segment : segmentText(segment))).join(',');
  const text = `{"type":"result_page","id":${id},"job_id":${jobId},"result":{"session":"${session}","job":"${job}"},`
    + `"schema":1,"sequence":"${sequence}","start":"${start}","segments":[${body}],`
    + `"next":${next === null ? 'null' : `"${next}"`},"complete":${next === null}}`;
  return Buffer.from(text, 'utf8');
}

/** A position with `index` at its first level and `offset`. */
export function position(index, offset = 0, second = 0) {
  return `${index}.${second}.0.0.0.0.0.0:${offset}`;
}

/** The segments of a result that is its terminal state alone. */
export function stateOnly(state = 'succeeded') {
  return [['state', [], 'k', state], ['failure', [], 'n'], ['payload', [], 'n']];
}

export { BEGIN };
