import fs from 'node:fs';
import Database from 'better-sqlite3';

export class DatabaseError extends Error {
  constructor(message, { cause } = {}) {
    super(message, { cause });
    this.name = 'DatabaseError';
  }
}

function migrationFilenames(migrationsDir) {
  return fs.readdirSync(migrationsDir)
    .filter((name) => name.endsWith('.sql'))
    .sort((a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' }));
}

/**
 * SQL name of the deterministic lowercase function that reproduces
 * JavaScript `String.prototype.toLowerCase()` exactly. SQLite's built-in
 * LOWER() folds ASCII only (e.g. it leaves `É` and the Kelvin sign `K`
 * unchanged), so filename searches that must match the JavaScript filter
 * semantics use this function instead.
 */
export const JS_LOWER_SQL_FUNCTION = 'cc_js_lower';

/**
 * SQL name of the function that tells whether two root-relative paths overlap
 * on whole path segments (one is the other, beneath it or above it), names
 * compared as native admission compares them (`Names::Folded` in
 * native/creatorcrate-native/src/durable/admission.rs): folded beyond ASCII,
 * which SQLite's LOWER() is not, since storage that ignores case may be served.
 * The empty path is the whole root; a null path overlaps nothing.
 */
export const PATHS_OVERLAP_SQL_FUNCTION = 'cc_paths_overlap';

function pathKey(value) {
  const normalized = String(value).replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
  // Per character, so that a sigma folds alike wherever it stands in a name.
  return Array.from(normalized, (character) => character.toLowerCase()).join('').replaceAll('ς', 'σ');
}

function pathsOverlap(left, right) {
  if (left === null || right === null) return 0;
  const [a, b] = [pathKey(left), pathKey(right)];
  return Number(a === '' || b === '' || a === b || a.startsWith(`${b}/`) || b.startsWith(`${a}/`));
}

// Connections that already carry the application SQL functions. Keyed weakly
// by connection so closed connections are released; it holds no query state.
const sqlFunctionConnections = new WeakSet();

/**
 * Register the application's deterministic SQL functions on a connection.
 * Idempotent per connection: a second call is a no-op, so repository
 * factories may call it defensively without re-registering a function while
 * statements are active.
 *
 * @param {import('better-sqlite3').Database} db
 * @returns {import('better-sqlite3').Database}
 */
export function registerSqlFunctions(db) {
  if (!db || typeof db.function !== 'function' || sqlFunctionConnections.has(db)) return db;
  db.function(
    JS_LOWER_SQL_FUNCTION,
    { deterministic: true },
    (value) => (value === null || value === undefined ? null : String(value).toLowerCase()),
  );
  db.function(PATHS_OVERLAP_SQL_FUNCTION, { deterministic: true }, pathsOverlap);
  sqlFunctionConnections.add(db);
  return db;
}

// The creation generation migration 049 establishes once per database. It is
// not the permanent logical identity (`application_database_identity`), which
// only the native owner enrolls and reads.
const CREATION_GENERATION_SQL = "SELECT value FROM app_meta WHERE key = 'creation_operation_generation'";
const CANONICAL_GENERATION = /^[0-9a-f]{32}$/;

/** The creation generation of the database open on `db`, or null for one without a readable one. */
export function databaseGeneration(db) {
  try {
    const recorded = db.prepare(CREATION_GENERATION_SQL).pluck().get();
    return CANONICAL_GENERATION.test(recorded) ? recorded : null;
  } catch {
    return null;
  }
}

/**
 * Confirms, reading only, that the database open on `db` is the one whose
 * creation generation is `generation`.
 */
function assertDatabaseGeneration(db, generation) {
  let recorded;
  try {
    recorded = db.prepare(CREATION_GENERATION_SQL).pluck().get();
  } catch (err) {
    throw new DatabaseError('The application database has no readable creation generation; it is not the database the native host initialized.', { cause: err });
  }
  if (recorded !== generation) {
    throw new DatabaseError('The application database is not the database the native host initialized: its creation generation differs.');
  }
}

/**
 * Attaches the application database, which must exist: the native host's
 * initializer is the only authority that creates or migrates it. A missing
 * file is refused, and so is a name SQLite would answer with a new in-memory
 * or temporary database.
 *
 * With `generation` (the hosted frontend's attachment), the database actually
 * opened must be the one the host initialized and verified: its recorded
 * creation generation must equal the host's. It is read on this connection
 * before anything is configured on it, so a missing, substituted or foreign
 * database is refused and closed without being changed, and this connection
 * is the one the frontend keeps. Nothing here creates, repairs or replaces a
 * generation. An exact copy, a restored snapshot or a coordinated external
 * replacement carries the same generation and is not told apart (D11.6).
 */
export function openDatabase(databasePath, { generation = null } = {}) {
  if (generation !== null && (typeof generation !== 'string' || !CANONICAL_GENERATION.test(generation))) {
    throw new DatabaseError('The native host supplied no usable application database generation.');
  }
  let db;
  try {
    db = new Database(databasePath, { fileMustExist: true });
  } catch (err) {
    throw new DatabaseError(`Failed to open database at "${databasePath}".`, { cause: err });
  }
  try {
    if (db.memory) throw new DatabaseError('The application database must be an existing file.');
    if (generation !== null) assertDatabaseGeneration(db, generation);
    db.pragma('journal_mode = WAL');
    db.pragma('foreign_keys = ON');
    registerSqlFunctions(db);
    return db;
  } catch (err) {
    try { db.close(); } catch { /* the refusal below is the outcome */ }
    if (err instanceof DatabaseError) throw err;
    throw new DatabaseError(`Failed to open database at "${databasePath}".`, { cause: err });
  }
}

/**
 * Confirms, without changing anything, that every migration in
 * `migrationsDir` is recorded as applied. A frontend launched by the native
 * host never migrates the application database: the host's native
 * initializer is the composition's only migration authority and runs under
 * installation ownership before the frontend exists. A pending migration
 * here means the frontend and its host disagree, so startup is refused
 * rather than migrating outside that ownership.
 *
 * The ledger is found as the native initializer finds it: SQLite table names
 * are case-insensitive, so any case of `schema_migrations` is the ledger, and
 * a database the host accepted is never refused here for its table name's
 * case. Recorded filenames are still compared exactly.
 */
export function assertMigrationsApplied(db, migrationsDir) {
  const ledger = db
    .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations' COLLATE NOCASE")
    .pluck()
    .get();
  if (!ledger) {
    throw new DatabaseError('The application database has no migration ledger; the native host initializes it before launching the frontend.');
  }
  let recorded;
  try {
    recorded = db.prepare('SELECT filename FROM schema_migrations').pluck().all();
  } catch (err) {
    throw new DatabaseError('The application database\'s migration ledger cannot be read; the native host initializes it before launching the frontend.', { cause: err });
  }
  const completed = new Set(recorded);
  const pending = migrationFilenames(migrationsDir).filter((filename) => !completed.has(filename));
  if (pending.length > 0) {
    const named = pending.slice(0, 5).join(', ');
    const more = pending.length > 5 ? ` and ${pending.length - 5} more` : '';
    throw new DatabaseError(
      `The native host has not applied migration(s) ${named}${more}; a frontend launched by the native host never migrates the application database.`,
    );
  }
}

export function closeDatabase(db) {
  if (db && typeof db.close === 'function') {
    db.close();
  }
}
