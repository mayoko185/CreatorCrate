/**
 * ID-F1 — revocable, transaction-scoped database capabilities for creation
 * adapters.
 *
 * Creation adapters never receive the graph's raw better-sqlite3 connection.
 * Every adapter hook that needs the database is handed a *scoped handle*: a
 * frozen facade over the connection whose every operation first checks a
 * lease owned by the orchestrator. The orchestrator opens the lease
 * immediately before it calls the hook and revokes it synchronously in a
 * `finally` as the hook returns or throws — before control can reach any
 * microtask, timer or I/O continuation the adapter scheduled. From then on
 * the handle, every statement prepared through it, every nested transaction
 * function created from it and every iterator it produced throw
 * CreationExecutionScopeError and touch nothing.
 *
 * Two access levels:
 *
 *   write — only for `create`, only while the orchestration's Transaction B
 *           is open on the connection. Supports prepared statements and
 *           nested (SAVEPOINT) transactions, so existing repositories built
 *           from a connection (`createXRepository(db)`) can be constructed
 *           over the handle and used unchanged inside the execution.
 *   read  — for authorization, result resolution, presentation, close
 *           eligibility and post-commit hooks: only statements SQLite reports
 *           as read-only may be prepared.
 *
 * Neither level exposes the raw connection, `exec`, `pragma`, user functions,
 * backups or a statement's `.database`; transaction-control, PRAGMA, ATTACH,
 * DETACH and VACUUM statements are refused, so a scoped handle cannot end,
 * escape or reconfigure the orchestration's transaction.
 *
 * Trust boundary: this is a capability discipline for trusted, reviewed
 * adapter code, not a sandbox. JavaScript cannot stop an adapter module that
 * independently imports or captures an unrestricted connection (or a
 * repository built on one). The supported adapter contract therefore forbids
 * any domain write that does not go through the handle of the current
 * execution; see ARCHITECTURE.md, "Transaction-scoped adapter access (ID-F1)".
 */

export class CreationExecutionScopeError extends Error {
  constructor(code, message) {
    super(message);
    this.name = 'CreationExecutionScopeError';
    this.code = code;
  }
}

export const CREATION_SCOPE_ACCESS = Object.freeze(['read', 'write']);

const REFUSED_KEYWORDS = new Set([
  'BEGIN', 'COMMIT', 'END', 'ROLLBACK', 'SAVEPOINT', 'RELEASE',
  'ATTACH', 'DETACH', 'PRAGMA', 'VACUUM',
]);

/** First SQL keyword after leading whitespace, comments and empty statements. */
export function leadingSqlKeyword(sql) {
  const source = String(sql);
  let i = 0;
  for (;;) {
    while (i < source.length && (/\s/.test(source[i]) || source[i] === ';')) i += 1;
    if (source.startsWith('--', i)) {
      const end = source.indexOf('\n', i);
      i = end < 0 ? source.length : end + 1;
      continue;
    }
    if (source.startsWith('/*', i)) {
      const end = source.indexOf('*/', i + 2);
      i = end < 0 ? source.length : end + 2;
      continue;
    }
    break;
  }
  return (/^[A-Za-z]+/.exec(source.slice(i))?.[0] ?? '').toUpperCase();
}

function isThenable(value) {
  return value !== null && (typeof value === 'object' || typeof value === 'function') && typeof value.then === 'function';
}

/**
 * Open one lease over `db`. Returns `{ handle, revoke, isActive }`; only the
 * orchestrator holds `revoke`. `label` names the hook in error messages.
 */
export function openCreationDatabaseScope(db, { access, label = 'adapter hook' }) {
  if (!CREATION_SCOPE_ACCESS.includes(access)) throw new TypeError('Unknown creation scope access.');
  const writable = access === 'write';
  let active = true;
  // Write access is bound to the transaction open when the lease was granted.
  if (writable && !db.inTransaction) {
    throw new CreationExecutionScopeError('SCOPE_NO_TRANSACTION', 'Write access requires the execution transaction.');
  }

  function assertUsable() {
    if (!active) {
      throw new CreationExecutionScopeError('SCOPE_REVOKED',
        `Database access of ${label} was used after its execution scope ended.`);
    }
    if (writable && !db.inTransaction) {
      // The transaction this lease was granted for has ended: the lease can
      // never serve a later transaction on the same connection.
      active = false;
      throw new CreationExecutionScopeError('SCOPE_NO_TRANSACTION',
        `Database access of ${label} requires its execution transaction.`);
    }
  }

  function wrapIterator(iterator) {
    const wrapped = {
      next() {
        if (!active) {
          try { iterator.return?.(); } catch { /* releasing a revoked cursor */ }
        }
        assertUsable();
        return iterator.next();
      },
      return(value) {
        return iterator.return ? iterator.return(value) : { done: true, value };
      },
      [Symbol.iterator]() { return wrapped; },
    };
    return Object.freeze(wrapped);
  }

  function wrapStatement(statement) {
    const scoped = {
      get source() { return statement.source; },
      get reader() { return statement.reader; },
      get readonly() { return statement.readonly; },
      run(...args) { assertUsable(); return statement.run(...args); },
      get(...args) { assertUsable(); return statement.get(...args); },
      all(...args) { assertUsable(); return statement.all(...args); },
      iterate(...args) { assertUsable(); return wrapIterator(statement.iterate(...args)); },
      columns() { assertUsable(); return statement.columns(); },
      // Chainable configuration keeps returning the scoped statement, never
      // the raw one (whose `.database` is the unrestricted connection).
      pluck(...args) { assertUsable(); statement.pluck(...args); return scoped; },
      expand(...args) { assertUsable(); statement.expand(...args); return scoped; },
      raw(...args) { assertUsable(); statement.raw(...args); return scoped; },
      safeIntegers(...args) { assertUsable(); statement.safeIntegers(...args); return scoped; },
      bind(...args) { assertUsable(); statement.bind(...args); return scoped; },
    };
    return Object.freeze(scoped);
  }

  function prepare(sql) {
    assertUsable();
    const keyword = leadingSqlKeyword(sql);
    if (REFUSED_KEYWORDS.has(keyword)) {
      throw new CreationExecutionScopeError('SCOPE_STATEMENT_REFUSED',
        `${keyword} statements are not available to ${label}.`);
    }
    const statement = db.prepare(sql);
    if (!writable && !statement.readonly) {
      throw new CreationExecutionScopeError('SCOPE_READ_ONLY', `${label} has read-only database access.`);
    }
    return wrapStatement(statement);
  }

  // Nested transaction functions: inside the orchestration transaction
  // better-sqlite3 runs them as SAVEPOINTs, so a repository's own
  // `db.transaction(fn)` keeps its all-or-nothing meaning without ever ending
  // the outer transaction. The returned function is bound to this lease.
  function transaction(fn) {
    if (typeof fn !== 'function') throw new TypeError('Expected a function.');
    assertUsable();
    function run(...args) {
      assertUsable();
      return db.transaction(function scopedTransaction(...inner) {
        const out = fn.apply(this, inner);
        if (isThenable(out)) {
          throw new CreationExecutionScopeError('SCOPE_ASYNC_TRANSACTION',
            `A transaction function of ${label} must complete synchronously.`);
        }
        return out;
      }).apply(this, args);
    }
    run.deferred = run;
    run.immediate = run;
    run.exclusive = run;
    return Object.freeze(run);
  }

  const handle = Object.freeze({
    get inTransaction() { return active && db.inTransaction; },
    get access() { return access; },
    get active() { return active; },
    prepare,
    transaction,
  });

  return Object.freeze({
    handle,
    isActive: () => active,
    revoke() { active = false; },
  });
}

/** Run `fn(handle)` with a lease that is revoked however `fn` ends. */
export function withCreationDatabaseScope(db, options, fn) {
  const scope = openCreationDatabaseScope(db, options);
  try {
    return fn(scope.handle);
  } finally {
    scope.revoke();
  }
}
