/**
 * The application's log in a test's database, for tests of what is logged and
 * not of how: the records stored there, and a logger whose events are stored
 * at once by a stand-in of CreatorCrate Core.
 *
 * The stand-in stores what the application's own logger sends and decides
 * nothing: what Core validates, redacts, refuses, keeps and clears is tested
 * there (native/creatorcrate-native/src/persistence/logs/tests.rs,
 * observations/tests.rs) and over a real worker
 * (application-log-core.test.js).
 */
import { createApplicationLogger } from '../../src/services/application-logger.js';

const COLUMNS = 'id, occurred_at_ms, level, kind, subsystem, event, message, project_id, correlation_id, context_json';

/** The records stored in `db`, read and written directly. */
export function applicationLogsOf(db) {
  const where = (filters) => {
    const named = ['level', 'kind', 'subsystem', 'event'].filter((name) => filters[name] !== undefined);
    return [named.length === 0 ? '' : `WHERE ${named.map((name) => `${name} = ?`).join(' AND ')}`, named.map((name) => filters[name])];
  };
  return {
    insert: ({
      occurredAtMs = 1_000, level = 'info', kind = 'activity', subsystem = 'test', event = 'test.event', message = 'Test message.',
      projectId = null, correlationId = null, context = {},
    } = {}) => db.prepare(`INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, project_id, correlation_id, context_json)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING ${COLUMNS}`)
      .get(occurredAtMs, level, kind, subsystem, event, message, projectId, correlationId, JSON.stringify(context)),
    /** Newest first. */
    findPage(filters = {}) {
      const [condition, values] = where(filters);
      return db.prepare(`SELECT ${COLUMNS} FROM application_logs ${condition} ORDER BY occurred_at_ms DESC, id DESC`).all(...values);
    },
    count(filters = {}) {
      const [condition, values] = where(filters);
      return db.prepare(`SELECT COUNT(*) FROM application_logs ${condition}`).pluck().get(...values);
    },
    clear: () => db.prepare('DELETE FROM application_logs').run().changes,
  };
}

/** What Core would store of a record the logging client is given: its error is part of its context. */
export const asStored = ({ error, context, ...record }) => ({ ...record, context: { ...context, ...(error ? { error } : {}) } });

/** A stand-in of `createLoggingClient` that gives each record to `insert` at once. */
export const loggingClientTo = (insert, { prune = () => 0 } = {}) => ({
  append: async (_generation, record) => { insert(asStored(record)); },
  prune: async (generation) => prune(generation),
});

/**
 * The application's logger with every event given to `insert` before the
 * logging call returns. Each event is a logger's first, so that a test that
 * causes many in one turn sees them all; how many a logger has under way at
 * once is application-logger.test.js's to test.
 */
export function loggerTo(insert, options = {}) {
  const one = () => {
    const logger = createApplicationLogger({ client: loggingClientTo(insert), console: { error() {} }, ...options });
    logger.bind('test');
    return logger;
  };
  const methods = {};
  for (const name of ['log', 'debug', 'info', 'warn', 'error', 'fatal', 'record']) methods[name] = (input) => one()[name](input);
  return { ...methods, captured: () => methods };
}

/** Likewise, stored in `db`. */
export const loggerOver = (db, options) => loggerTo((record) => applicationLogsOf(db).insert(record), options);
