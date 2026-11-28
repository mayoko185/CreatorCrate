// ID-03 — deterministic harness for the shared creation client controller:
// a fake window whose fetch is a queue of request barriers the test answers
// explicitly (no timers), and an in-memory localStorage that can be made
// unavailable, full or corrupt.
import { createCreationIntent } from '../../src/static/client/creation-operation.js';

export function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

export function jsonResponse(status, payload) {
  return { status, ok: status >= 200 && status < 300, json: async () => payload };
}

export function rawResponse(status, text = '<html>Internal Server Error</html>') {
  return { status, ok: false, json: async () => { throw new SyntaxError(`Unexpected token in ${text.slice(0, 5)}`); } };
}

export class MemoryStorage {
  constructor() {
    this.map = new Map();
    this.failWrites = false;
  }
  getItem(key) { return this.map.has(key) ? this.map.get(key) : null; }
  setItem(key, value) {
    if (this.failWrites) {
      const error = new Error('QuotaExceededError');
      error.name = 'QuotaExceededError';
      throw error;
    }
    this.map.set(key, String(value));
  }
  removeItem(key) { this.map.delete(key); }
  clear() { this.map.clear(); }
}

/**
 * @param {{ storage?: 'memory'|'throws'|'missing'|MemoryStorage, fetch?: boolean }} [options]
 */
export function createFakeWindow({ storage = 'memory', fetch = true } = {}) {
  const calls = [];
  const waiters = [];
  const memory = storage instanceof MemoryStorage ? storage : new MemoryStorage();
  const win = {
    FormData: globalThis.FormData,
    URLSearchParams: globalThis.URLSearchParams,
    calls,
    memory,
  };
  if (storage === 'throws') {
    Object.defineProperty(win, 'localStorage', { get() { throw new DOMException('denied', 'SecurityError'); } });
  } else if (storage !== 'missing') {
    win.localStorage = memory;
  }
  win.fetchImpl = (url, init = {}) => {
    const barrier = deferred();
    const call = {
      url, init, method: init.method ?? 'GET', headers: init.headers ?? {}, body: init.body,
      respond: (status, payload) => barrier.resolve(jsonResponse(status, payload)),
      respondRaw: (status) => barrier.resolve(rawResponse(status)),
      reject: (error = new TypeError('Failed to fetch')) => barrier.reject(error),
    };
    calls.push(call);
    waiters.splice(0).forEach((waiter) => waiter());
    return barrier.promise;
  };
  if (fetch) win.fetch = win.fetchImpl;
  /** Resolves once `count` requests have been made (a request barrier). */
  win.untilCalls = (count) => new Promise((resolve) => {
    const check = () => {
      if (calls.length >= count) resolve(calls[count - 1]);
      else waiters.push(check);
    };
    check();
  });
  return win;
}

export const flush = async (rounds = 8) => {
  for (let i = 0; i < rounds; i += 1) await new Promise((resolve) => setImmediate(resolve));
};

export function issuedPayload(operationId, ticket = `cco1.t${operationId}.mac`) {
  return {
    status: 'ok',
    creation: {
      disposition: 'issued', operationId, operationType: 'fixture.widget.create', scope: 'fixture-shelf:1',
      ticket, issuedAt: 1_800_000_000_000, admissionDeadline: 1_800_604_800_000, keyEnforcement: 'optional',
    },
  };
}

export const committedPayload = (operationId, { replayed = false, widgetId = 7, state = 'available' } = {}) => ({
  status: 'ok',
  creation: {
    disposition: 'committed', operationId, replayed,
    result: state === 'available'
      ? { state, result: { widgetId, title: 'T', partCount: 1 }, location: `/fixture/widgets/${widgetId}` }
      : { state },
  },
});

export const dispositionPayload = (disposition, extra = {}) => ({ status: 'error', creation: { disposition, ...extra } });

/** A minimal host whose draft is a list of entries the test mutates. */
export function createHost({ entries = [['title', 'Draft'], ['parts', 'a'], ['parts', 'b']], encoding = 'urlencoded', action = '/fixture/shelves/1/widgets', csrf = 'csrf-1' } = {}) {
  const host = {
    draft: entries.map(([name, value]) => [name, value]),
    csrf,
    created: [],
    rejected: [],
    undispatched: [],
    unresolved: [],
    renders: [],
    refreshResult: { refreshed: true },
    allowCreateAnother: false,
    resets: 0,
    encoding,
    action,
  };
  host.adapter = {
    serialize: () => (host.encoding === 'json'
      ? createCreationIntent({ action: host.action, encoding: 'json', json: host.json })
      : createCreationIntent({ action: host.action, encoding: host.encoding, entries: host.draft })),
    csrfToken: () => host.csrf,
    onCreated: async (payload) => { host.created.push(payload); return host.refreshResult; },
    refresh: async () => host.refreshResult,
    onRejected: (outcome) => host.rejected.push(outcome),
    onUndispatched: (reason) => host.undispatched.push(reason),
    onUnresolved: (state) => host.unresolved.push(state),
    resetDraft: () => { host.resets += 1; host.draft = [['title', ''], ['parts', '']]; },
    render: (view) => host.renders.push(view),
    get allowCreateAnother() { return host.allowCreateAnother; },
  };
  return host;
}
