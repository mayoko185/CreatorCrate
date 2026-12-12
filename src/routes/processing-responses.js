// The permanent HTTP reporting resource (EA-10, EA-10A): the status
// responses within the approved status/detail boundary and the native report
// detail responses share RESPONSE_BYTES, at most REPORT_READERS detail
// responses at once. Nothing is admitted beyond it: no response is charged
// less than it can own, and none is admitted because nothing else is charged.
//
// Which responses are inside the boundary is decided by the job's
// presentation contract, never by a response's size (EA-10A): a permanent
// report-bearing job's status in every state, and any job's bounded status
// while it is queued or running. An outgoing job's terminal result
// presentation (the legacy processing results and the deployed native
// Archive and Watermark results) stays outside it until its replacement.
//
// Each admitted response is charged before anything of its body exists:
// - a detail response, before the worker is asked, its largest size: the
//   report object copied once from the worker's frame (at most one frame's
//   payload, 65 536 bytes) inside its 21-byte wrapper, and
//   RESPONSE_METADATA_BYTES for its headers, the parsed envelope and head of
//   the page (each bounded by the frame) and its bookkeeping;
// - a status response, statusResponseBytes of an upper bound of its
//   serialized size computed from the job's fields without serializing them
//   (jsonBound), which covers what is alive at once while it is sent.
// The worker's frame stays charged to the connection's own communication
// until its consumer has copied the page out, before the page is handed on,
// so ownership passes without a gap. A charge ends only once everything that
// owns its bytes has ended: for a detail response, both the native retrieval
// (with the page it produced) and the HTTP response. A request that cannot
// be charged now is answered at once as temporarily overloaded (CAP-01),
// holding nothing; accepted work, its control, its status in the worker and
// its release never depend on this allowance.
//
// This module has no dependencies, so the same code is exercised over a real
// Linux socket's backpressure by the work package's transport check.

export const RESPONSE_BYTES = 2 * 1024 * 1024;
export const REPORT_READERS = 8;
export const RESPONSE_METADATA_BYTES = 8_192;
export const REPORT_WRAPPER = Buffer.from('{"ok":true,"report":');
export const REPORT_PAGE_RESPONSE_BYTES = REPORT_WRAPPER.length + 65_536 + 1 + RESPONSE_METADATA_BYTES;

// The longest JSON text of one number ("-1.7976931348623157e+308").
const NUMBER_TEXT_BYTES = 24;
// How deep a bounded status value may nest; deeper is not a status.
const MAX_DEPTH = 8;

/**
 * An upper bound of the UTF-8 bytes of `JSON.stringify(value)`, computed
 * without serializing or copying it: each UTF-16 unit of a string is at most
 * six bytes once escaped, each number at most its longest text. Only plain
 * JSON values are bounded; anything else is not a bounded status value.
 */
export function jsonBound(value, depth = 0) {
  if (value === null || value === undefined || typeof value === 'boolean') return 5;
  if (typeof value === 'number') return NUMBER_TEXT_BYTES;
  if (typeof value === 'string') return 2 + 6 * value.length;
  if (typeof value !== 'object' || depth >= MAX_DEPTH) {
    throw new TypeError('A bounded status value is plain JSON.');
  }
  if (Array.isArray(value)) {
    let bound = 2;
    for (const item of value) bound += jsonBound(item, depth + 1) + 1;
    return bound;
  }
  const prototype = Object.getPrototypeOf(value);
  if ((prototype !== Object.prototype && prototype !== null) || typeof value.toJSON === 'function') {
    throw new TypeError('A bounded status value is plain JSON.');
  }
  let bound = 2;
  for (const key in value) {
    if (Object.hasOwn(value, key)) bound += 2 + 6 * key.length + 1 + jsonBound(value[key], depth + 1) + 1;
  }
  return bound;
}

/**
 * The charge of a status response whose serialized body is at most `bound`
 * bytes: while it is sent, the serializer's working text and its final
 * string (each at most two bytes per UTF-16 unit, and a body has no more
 * units than bytes) and the UTF-8 Buffer handed to the socket may all be
 * alive, so 4 × bound covers the most alive at once, beside the metadata.
 */
export function statusResponseBytes(bound) {
  return 4 * bound + RESPONSE_METADATA_BYTES;
}

export function createResponseLedger({ bytes = RESPONSE_BYTES, readers = REPORT_READERS } = {}) {
  let detail = 0;
  let charged = 0;
  let responses = 0;
  function permit(amount, reader) {
    detail += reader ? 1 : 0;
    charged += amount;
    responses += 1;
    let released = false;
    return Object.freeze({
      bytes: amount,
      release() {
        if (released) return;
        released = true;
        detail -= reader ? 1 : 0;
        charged -= amount;
        responses -= 1;
      },
    });
  }
  return {
    /** A permit charging one detail response at its largest, or null when none is free. */
    admitDetail() {
      if (detail >= readers || charged + REPORT_PAGE_RESPONSE_BYTES > bytes) return null;
      return permit(REPORT_PAGE_RESPONSE_BYTES, true);
    },
    /**
     * A permit charging a status response whose body is at most `bound`
     * bytes (jsonBound), or null while it does not fit beside what is
     * charged.
     */
    admitStatus(bound) {
      const amount = statusResponseBytes(bound);
      return charged + amount > bytes ? null : permit(amount, false);
    },
    /** What is charged now. Observation only. */
    get usage() {
      return { readers: detail, bytes: charged, responses };
    },
  };
}

/**
 * Releases `permit` exactly once, after every one of `parts` has ended:
 * returns `end(part)`, which ends one part; ending a part twice, or one not
 * named, changes nothing.
 */
export function jointRelease(permit, parts) {
  const open = new Set(parts);
  return (part) => {
    if (open.delete(part) && open.size === 0) permit.release();
  };
}

/** Whether `res` can no longer be written: its connection closed or it already ended. */
export function responseGone(res) {
  return Boolean(res.closed || res.destroyed || res.writableEnded);
}

/**
 * Calls `ended` once the response has ended: finished, closed or failed. A
 * response whose connection already closed (its client went away while its
 * body was being built) emits none of those again: called at once.
 */
export function releaseWhenEnded(res, ended) {
  if (res.closed || res.destroyed) {
    ended();
    return;
  }
  let done = false;
  const once = () => {
    if (done) return;
    done = true;
    ended();
  };
  res.once('finish', once);
  res.once('close', once);
  res.once('error', once);
}
