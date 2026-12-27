const LEVELS = Object.freeze(['debug', 'info', 'warn', 'error', 'fatal']);
const KINDS = new Set(['activity', 'diagnostic']);
const LEVEL_RANK = new Map(LEVELS.map((level, index) => [level, index]));
const DAY_MS = 24 * 60 * 60 * 1000;
const MAX_CONTEXT_DEPTH = 4;
const MAX_CONTEXT_ENTRIES = 100;
// More text than any context Core stores: its JSON has at least as many bytes.
const MAX_CONTEXT_LENGTH = 16_384;
const MAX_STRING_LENGTH = 2_000;
const SENSITIVE_KEY = /(?:authorization|cookie|credential|csrf|password|secret|session|token|watermark|(?:^|[_-])(?:request|body|headers?|options?)(?:[_-]|$)|(?:request|body|headers?|options?)(?:body|payload|data|headers?|options?)$)/i;
const SENSITIVE_TEXT = /(?:\b(?:proxy-)?authorization\s*:\s*(?:bearer|basic|digest)\s+\S+|\b(?:bearer|basic)\s+[A-Za-z0-9._~+/=-]{4,}|\b(?:api[ _-]?key|access[ _-]?token|refresh[ _-]?token|session(?:[ _-]?id)?|password|secret|credential)\b(?:\s*[:=]\s*|\s+[\"'(\[<]\s*)\S+|\b(?:cookie|set-cookie)\s*:\s*[^;\r\n]+)/i;
const GENERIC_SECRET_TEXT = /\b(?:token|csrf|auth(?:orization)?)\b\s*[:=]\s*\S+/i;
const STACK_SHAPED_TEXT = /^[^\S\r\n]*(?:[A-Za-z_$][\w$]*(?:Error|Exception)|Error|Exception)\b[^\r\n]*(?:\r?\n[^\S\r\n]*at\s+[^\r\n]+)+/i;
const ABSOLUTE_PATH = /(?:^|[\s"'`([{<=,:;])(?:[A-Za-z]:[\\/]|\\\\|\/(?!\/))/;

// The most operations at once: each holds what one request to Core holds, and
// nothing waits for one to end.
const MAX_OUTSTANDING = 4;
// How often one kind of failure is told on the console.
const REPORT_INTERVAL_MS = 60_000;

function isSafeWatermarkId(key, value) {
  return key === 'watermarkId'
    && typeof value === 'number'
    && Number.isSafeInteger(value)
    && value > 0;
}

export const APPLICATION_LOG_LEVELS = LEVELS;

function safeText(value, maximumLength = MAX_STRING_LENGTH) {
  if (typeof value !== 'string') return null;
  if (STACK_SHAPED_TEXT.test(value)) return '[redacted stack trace]';
  const normalized = value.replace(/[\u0000-\u001F\u007F]/g, ' ').trim();
  if (!normalized) return null;
  if (SENSITIVE_TEXT.test(normalized) || GENERIC_SECRET_TEXT.test(normalized)) return '[redacted secret]';
  if (ABSOLUTE_PATH.test(normalized)) return '[redacted path]';
  // Half of a surrogate pair has no form in the UTF-8 Core stores.
  return normalized.slice(0, maximumLength).toWellFormed();
}

function safeError(value) {
  if (!value || typeof value !== 'object') return undefined;
  const name = safeText(typeof value.name === 'string' ? value.name : 'Error', 128) || 'Error';
  const message = safeText(typeof value.message === 'string' ? value.message : String(value), MAX_STRING_LENGTH)
    || 'Unknown error';
  const error = { name, message };
  if (typeof value.code === 'string' || typeof value.code === 'number') {
    error.code = safeText(String(value.code), 128) || undefined;
  }
  return error;
}

class OversizedContextError extends Error {
  reason = 'oversized';
}

function counted(text, state) {
  state.length += text.length;
  if (state.length > MAX_CONTEXT_LENGTH) throw new OversizedContextError('The context is larger than any that is stored.');
  return text;
}

function sanitizeValue(value, depth, state) {
  if (state.entries >= MAX_CONTEXT_ENTRIES || depth > MAX_CONTEXT_DEPTH) return '[truncated]';
  if (value === null || typeof value === 'boolean') return value;
  if (typeof value === 'number') return Number.isFinite(value) ? value : '[invalid number]';
  if (typeof value === 'string') return counted(safeText(value) || '', state);
  if (value instanceof Error) {
    const error = safeError(value);
    counted(error.message, state);
    return error;
  }
  if (Array.isArray(value)) {
    const output = [];
    for (const item of value) {
      if (state.entries >= MAX_CONTEXT_ENTRIES) {
        output.push('[truncated]');
        break;
      }
      state.entries += 1;
      output.push(sanitizeValue(item, depth + 1, state));
    }
    return output;
  }
  if (!value || typeof value !== 'object' || Object.getPrototypeOf(value) !== Object.prototype) {
    return '[unsupported value]';
  }

  const output = {};
  for (const [key, entry] of Object.entries(value)) {
    if (state.entries >= MAX_CONTEXT_ENTRIES) {
      output.truncated = '[truncated]';
      break;
    }
    state.entries += 1;
    const safeKey = safeText(key, 128);
    if (!safeKey) continue;
    counted(safeKey, state);
    output[safeKey] = SENSITIVE_KEY.test(safeKey) && !isSafeWatermarkId(safeKey, entry)
      ? '[redacted]'
      : sanitizeValue(entry, depth + 1, state);
  }
  return output;
}

function sanitizeContext(value) {
  if (value === undefined) return {};
  if (!value || typeof value !== 'object' || Array.isArray(value)) return { value: '[invalid context]' };
  return sanitizeValue(value, 0, { entries: 0, length: 0 });
}

// Whether `input` is of a level and kind there are. Copies nothing.
function isRecord(input) {
  return Boolean(input) && typeof input === 'object' && !Array.isArray(input) && LEVEL_RANK.has(input.level) && KINDS.has(input.kind);
}

// The bounded projection of `input` that is sent, or null for one that says
// nothing. Core checks and redacts what it receives again
// (native/creatorcrate-native/src/persistence/logs.rs); what is redacted here
// never leaves this process.
function projected(input) {
  const subsystem = safeText(input.subsystem, 64);
  const event = safeText(input.event, 128);
  const message = safeText(input.message, 4_096);
  if (!subsystem || !event || !message) return null;
  const projectId = input.projectId === undefined || input.projectId === null ? null : input.projectId;
  if (projectId !== null && (!Number.isSafeInteger(projectId) || projectId <= 0)) return null;
  return {
    level: input.level,
    kind: input.kind,
    subsystem,
    event,
    message,
    projectId,
    correlationId: input.correlationId === undefined || input.correlationId === null
      ? null
      : safeText(input.correlationId, 128),
    context: sanitizeContext(input.context),
    ...(input.error ? { error: safeError(input.error) } : {}),
  };
}

/**
 * The application's log, for the life of the process. Each event becomes one
 * append of CreatorCrate Core (native/logging-client.js), which alone
 * validates, redacts, writes and keeps it. The logger projects an event to a
 * small record, decides whether there is room for it, and otherwise drops it.
 *
 * **It never waits and never fails its caller.** At most four operations are
 * under way at once and none is queued: an event beyond them, or one Core has
 * no room for, is dropped. What is dropped is told on the console, by why and
 * how many, and never through this logger.
 *
 * **Bound to a database.** Everything is asked for one database generation
 * (`bind`), and Core refuses it in another. An event observed under one
 * generation is never appended to the next: what is under way keeps its own,
 * and a deferred event takes the binding it was observed under with it
 * (`captured`). The retention's daily attempt belongs to the binding, so a
 * graph rebuilt over the same database shares it and a restored one begins
 * its own.
 *
 * @param {object} opts
 * @param {object|null} [opts.client] - `createLoggingClient`'s
 * @param {boolean} [opts.persistDebug] - Core is told this by the deployment
 *   itself; here it spares it records it would refuse
 */
export function createApplicationLogger({ client = null, persistDebug = false, console: consoleSink = console, now = Date.now } = {}) {
  let binding = null;
  let paused = 0;
  let clearing = 0;
  // Each operation under way, as a promise that never rejects.
  const outstanding = new Set();
  // What was dropped since it was last told, and when that was, by reason.
  const dropped = new Map();
  let telling = null;

  function tell({ everything = false } = {}) {
    telling = null;
    const at = Date.now();
    for (const [reason, told] of dropped) {
      if (told.count === 0 || (!everything && told.at !== null && at - told.at < REPORT_INTERVAL_MS)) continue;
      const records = told.count === 1 ? '1 operation was' : `${told.count} operations were`;
      Object.assign(told, { count: 0, at });
      try {
        consoleSink?.error?.(`[CreatorCrate] Application log: ${records} not persisted (${reason}).`);
      } catch {
        // Logging must never affect the primary caller, even with a broken console.
      }
    }
  }

  // Counted now and told once this turn's other events were, so that a burst
  // is one line.
  function drop(reason) {
    const told = dropped.get(reason) ?? { count: 0, at: null };
    told.count += 1;
    dropped.set(reason, told);
    telling ??= setImmediate(tell).unref();
  }

  // Why nothing can be asked for `target` now, or null. `held` is the owner of
  // the maintenance that pauses everything else.
  function refusal(target, held) {
    if (!client || target === null) return 'unavailable';
    if (target !== binding) return 'stale';
    if (paused > 0 && !held) return 'maintenance';
    if (clearing > 0) return 'clearing';
    return outstanding.size >= MAX_OUTSTANDING ? 'saturated' : null;
  }

  // Asks for one operation; resolves with whether it was done.
  function begin(operation, prefix = '') {
    let asked;
    try {
      asked = Promise.resolve(operation());
    } catch (err) {
      asked = Promise.reject(err);
    }
    const settled = asked.then(() => true, (err) => {
      drop(`${prefix}${typeof err?.reason === 'string' ? err.reason : 'failed'}`);
      return false;
    }).then((done) => {
      outstanding.delete(settled);
      return done;
    });
    outstanding.add(settled);
    return settled;
  }

  // The append `input` becomes, or null for one that is not asked for.
  function observe(input, target, held = false) {
    try {
      if (!isRecord(input) || LEVEL_RANK.get(input.level) < LEVEL_RANK.get(persistDebug ? 'debug' : 'info')) return null;
      const refused = refusal(target, held);
      if (refused !== null) {
        drop(refused);
        return null;
      }
      const record = projected(input);
      if (record === null) return null;
      const occurredAtMs = now();
      return begin(() => client.append(target.generation, { ...record, occurredAtMs }));
    } catch (err) {
      drop(err instanceof OversizedContextError ? err.reason : 'invalid');
      return null;
    }
  }

  function prune() {
    const target = binding;
    const nowMs = now();
    if (refusal(target, false) !== null) return false;
    if (target.pruneAttemptedAtMs !== null && nowMs - target.pruneAttemptedAtMs < DAY_MS) return false;
    target.pruneAttemptedAtMs = nowMs;
    begin(() => client.prune(target.generation), 'retention ');
    return true;
  }

  // The logging methods for whichever binding `targetOf` gives.
  function methods(targetOf) {
    const log = (input) => {
      const asked = observe(input, targetOf());
      if (asked === null) return false;
      asked.then((done) => { if (done) prune(); });
      return true;
    };
    const at = (level) => (input) => log({ ...input, level });
    return {
      /** Asks for an event to be appended; whether it was asked for. Returns at once. */
      log,
      debug: at('debug'),
      info: at('info'),
      warn: at('warn'),
      error: at('error'),
      fatal: at('fatal'),
      /** Likewise, resolving with whether the event was committed. Never rejects. */
      record: async (input) => (await observe(input, targetOf())) ?? false,
    };
  }

  async function settle() {
    while (outstanding.size > 0) await Promise.all(outstanding);
  }

  return Object.freeze({
    ...methods(() => binding),

    /**
     * The same methods for the database served now: once another is, they
     * append nothing. For an event that is told later than it is observed.
     */
    captured() {
      const target = binding;
      return Object.freeze(methods(() => target));
    },

    /**
     * Serves the database of `generation`, or with null none, from now on.
     * The binding of the generation already served is kept. Returns what
     * takes this back, for a database that turns out not to be served.
     */
    bind(generation) {
      const previous = binding;
      if (previous?.generation !== generation) binding = generation === null ? null : { generation, pruneAttemptedAtMs: null };
      const made = binding;
      return () => { if (binding === made) binding = previous; };
    },

    /** Attempts the fixed retention, at most once a day for one binding; whether it was attempted. */
    prune,

    /**
     * Drops every event until `release()`, for a database about to be
     * replaced; what was asked for before ends by itself (`waitForIdle`).
     * `record` is its owner's alone: one event, acknowledged, of the
     * database then served.
     */
    pauseForMaintenance() {
      paused += 1;
      let holding = true;
      return Object.freeze({
        waitForIdle: settle,
        record: async (input) => (holding ? await observe({ ...input, level: 'info' }, binding, true) : null) ?? false,
        release() {
          if (!holding) return;
          holding = false;
          paused -= 1;
          prune();
        },
      });
    },

    /**
     * Runs `clear`, which removes every record, once every event asked for
     * before is appended or given up, so that none of them follows it. An
     * event meanwhile is dropped: it could not be told from one of those.
     */
    async clearing(clear) {
      clearing += 1;
      try {
        await settle();
        return await clear();
      } finally {
        clearing -= 1;
      }
    },

    /** Resolves once nothing is under way, everything dropped having been told. */
    async waitForIdle() {
      await settle();
      tell({ everything: true });
    },
  });
}
