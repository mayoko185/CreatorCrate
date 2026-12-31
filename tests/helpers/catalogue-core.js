/**
 * Catalogue reads of a test's database, answered by CreatorCrate Core itself.
 *
 * Core reads a database file, and a test's database may be private to its
 * process (`:memory:`), so each read is served by a real worker over an exact
 * copy of the database as it is when the read is asked for. The copy, and the
 * worker over it, are used again until the database changes. Nothing of what
 * a read means is reimplemented here: the requests, pages and records are the
 * worker's own.
 *
 * A copy cannot show how a read behaves beside a writer of the same file. A
 * test of that asks for its own file to be read (`readLive`), as the
 * application's is.
 */
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { bundledWorkerPath, startNativeWorker } from '../../src/native/worker-supervisor.js';
import { nativeJobChannel } from '../../src/native/job-delivery.js';
import { createCatalogueReads } from '../../src/native/catalogue-client.js';
import { CATALOGUE_REQUESTS, NOTIFICATION_READ, SCAN_READ, WorkerErrorResponse } from '../../src/native/worker-protocol.js';

// Taken once, so a test that watches or replaces what `fs` offers sees only the
// application's use of it.
const { mkdirSync, mkdtempSync, rmSync, writeFileSync } = fs;

const RETRIEVALS = new Set(['read_query', 'read_page', 'read_release']);
// Names this helper's own statements for tests that count the application's.
const OWN = '/* catalogue-core */';
let own = false;
export const isCoreStatement = (sql) => own || sql.includes(OWN);
/** Runs `fn`, all of whose statements are the stand-in's own. */
export function asCore(fn) {
  own = true;
  try {
    return fn();
  } finally {
    own = false;
  }
}
const GENERATION_SQL = `SELECT value FROM app_meta WHERE key = 'creation_operation_generation' ${OWN}`;
// Bytes 18 and 19 of a SQLite file: 2 is WAL, which the worker requires.
const FORMAT_VERSION_OFFSET = 18;

const live = new Set();
const readInPlace = new WeakSet();

/** Has the catalogue reads of `db`, a WAL database file, served from that very file from now on. */
export function readLive(db) {
  if (db.pragma('journal_mode', { simple: true }) !== 'wal') throw new TypeError('only a WAL database file is read in place');
  readInPlace.add(db);
}

function endAll() {
  for (const { child, directory } of live) {
    child?.kill('SIGKILL');
    rmSync(directory, { recursive: true, force: true });
  }
  live.clear();
}
process.once('exit', endAll);
// The test runner ends its processes so, without an exit of their own.
process.once('SIGTERM', () => { endAll(); process.exit(143); });

const observers = new Set();

/**
 * Runs `fn` and gives, with its `result`, every catalogue read it caused, in
 * order: `{ type, read, query, kinds, head }`, `kinds` counting the records
 * delivered of each kind (the numbers in persistence/browsing.rs, `tag`) and
 * `head` the values of its head record. What was
 * delivered is all a view can have taken from the database. `onRead` is given
 * each as it ends, before anything that follows it is read.
 */
export async function observeCatalogueReads(fn, onRead = null) {
  const reads = [];
  const observer = (read) => { reads.push(read); onRead?.(read); };
  observers.add(observer);
  try {
    return { result: await fn(), reads };
  } finally {
    observers.delete(observer);
  }
}

/** The type of request a catalogue read is asked for or retrieved with. */
export function isCatalogueRequest(type) {
  return CATALOGUE_REQUESTS.has(type) || type === NOTIFICATION_READ || type === SCAN_READ || RETRIEVALS.has(type);
}

// What changes whenever the database's content or schema does, by any connection.
function versionOf(db) {
  if (readInPlace.has(db)) return 'live';
  const changes = db.prepare(`SELECT total_changes() ${OWN}`).pluck().get();
  return [changes, db.pragma('data_version', { simple: true }), db.pragma('schema_version', { simple: true })].join(':');
}

// Every web request reads the settings, so a test that changes anything else
// between its requests would start a worker for each of them: those reads keep
// theirs until something they answer from changed.
const SETTINGS_SQL = `SELECT json_array(
  (SELECT json_group_array(key || '=' || value) FROM app_meta WHERE key LIKE 'page_defaults%' OR key LIKE 'images.%' AND key <> 'images.project_rebuild.v1'
    OR key IN ('creation_operation_generation', 'display.clock_format', 'notes.revision_retention_count', 'nsfw_filter.enabled',
      'open_locally.windows_projects_path', 'asset_browser.default_category', 'preview.default_category',
      'releases.description_signatures', 'social_prep.enabled', 'social_prep.platforms', 'auto_scan.last_completed_at',
      'auto_scan.next_scheduled_at')),
  (SELECT json_group_array(json_array(project_id, page_key, option_key, value)) FROM project_page_defaults),
  (SELECT json_group_array(json_array(project_id, page_key, active_scope)) FROM project_page_default_scopes),
  (SELECT json_group_array(json_array(project_id, default_category_mode, default_category_id)) FROM project_asset_browser_preferences),
  (SELECT json_group_array(json_array(id, display_name, directory_slug, display_order, enabled, updated_at)) FROM asset_category_defaults)) ${OWN}`;
const LANES = {
  every: versionOf,
  settings: (db) => db.prepare(SETTINGS_SQL).pluck().get(),
};
// A file read in place admits one worker, which then serves both.
const laneOf = (db, type, { read }) => (
  type === 'catalogue_settings' && read === 'application' && !readInPlace.has(db) ? 'settings' : 'every'
);

// `changing` starts the production composition, whose jobs change the copy;
// `projectsRoot` is the application's own, for a job or a read of its files.
async function startOver(db, { changing = false, projectsRoot = null } = {}) {
  const directory = mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-test-catalogue-'));
  const entry = { directory, child: null, worker: null, file: null };
  live.add(entry);
  const roots = Object.fromEntries(['input', 'workspace', 'projects', 'native'].map((name) => {
    const root = path.join(directory, name);
    mkdirSync(root);
    return [name, root];
  }));
  const inPlace = readInPlace.has(db);
  const file = inPlace ? path.resolve(db.name) : path.join(directory, 'app.db');
  entry.file = file;
  if (!inPlace) {
    const bytes = db.serialize();
    bytes[FORMAT_VERSION_OFFSET] = 2;
    bytes[FORMAT_VERSION_OFFSET + 1] = 2;
    writeFileSync(file, bytes);
  }
  // A read that looks at the projects themselves needs the application's own.
  if (!changing && projectsRoot !== null) roots.projects = projectsRoot;
  // A database that is changed stays bound to the workspace in its projects
  // root, so one changed in place keeps that root, beside it.
  if (inPlace && changing) {
    roots.projects = path.join(path.dirname(file), 'core-projects');
    mkdirSync(roots.projects, { recursive: true });
  }
  if (changing && projectsRoot !== null) {
    roots.projects = projectsRoot;
    // The workspace there belongs to this copy, which is used once.
    if (!inPlace) entry.workspace = path.join(projectsRoot, '.creatorcrate-native');
  }
  const source = { path: file, generation: db.prepare(GENERATION_SQL).pluck().get() };
  entry.worker = await startNativeWorker({
    executable: bundledWorkerPath(),
    ...(changing ? { production: { database: source, projectsRoot: roots.projects } } : {
      qualifyJobs: {
        inputRoot: roots.input,
        workspaceRoot: roots.workspace,
        database: source,
        recovery: { projectsRoot: roots.projects, nativeRoot: roots.native, rootLabel: 'projects' },
      },
    }),
    hooks: {
      // A test process ends without waiting for the workers it used.
      spawned(child) {
        entry.child = child;
        child.unref();
        for (const stream of [child.stdin, child.stdout, child.stderr]) stream?.unref?.();
      },
    },
  });
  return entry;
}

async function end(entry) {
  try {
    await entry.worker?.close();
  } finally {
    live.delete(entry);
    rmSync(entry.directory, { recursive: true, force: true });
    if (entry.workspace) rmSync(entry.workspace, { recursive: true, force: true });
  }
}

/** A worker over `db` or a copy of it: `{ worker, file, inPlace, end }` (catalogue-changes-core.js). */
export async function startCoreOver(db, options) {
  // Core changes a file only while no other worker has it open.
  if (options?.changing && readInPlace.has(db)) {
    const reading = cores.get(db);
    cores.delete(db);
    await reading?.close();
  }
  const entry = await startOver(db, options);
  return { worker: entry.worker, file: entry.file, inPlace: readInPlace.has(db), end: () => end(entry) };
}

const cores = new Map();

// Ends the workers over databases their tests have closed.
function endClosed() {
  for (const [db, core] of cores) {
    if (db.open) continue;
    cores.delete(db);
    core.close();
  }
}

// The one Core of `db`: `current()` gives the worker over the database as it
// is now, replacing one over an earlier state once its reads are released.
function coreOf(db, projectsRoot = null) {
  const known = cores.get(db);
  if (known) {
    known.projectsRoot ??= projectsRoot;
    return known;
  }
  endClosed();
  const serving = { every: null, settings: null };
  const core = {
    projectsRoot,
    current(lane) {
      const version = LANES[lane](db);
      const earlier = serving[lane];
      if (earlier?.version !== version) {
        serving[lane] = { version, held: 0, retired: false, started: startOver(db, { projectsRoot: core.projectsRoot }) };
        if (earlier) core.retire(earlier);
      }
      return serving[lane];
    },
    retire(session) {
      session.retired = true;
      if (session.held === 0 && !session.ended) {
        session.ended = true;
        session.started.then(end, () => {});
      }
    },
    release(session) {
      session.held -= 1;
      if (session.retired) core.retire(session);
    },
    async close() {
      await Promise.all(Object.values(serving).map(async (session) => {
        if (!session || session.ended) return;
        session.ended = true;
        await session.started.then(end, () => {});
      }));
    },
  };
  cores.set(db, core);
  return core;
}

/**
 * Serves the catalogue requests of a stand-in connection against
 * `database()`, under read numbers and owners of its own, so reads begun
 * before and after a change never share one. With `projectsRoot` they find the
 * projects of the application there.
 */
export function createCatalogueCore(database, { projectsRoot = null } = {}) {
  const reads = new Map();
  let next = 0;
  return {
    async jobRequest(type, { authority, authority_owner: _owner, ...fields }, { consume = (reply) => reply } = {}) {
      if (!RETRIEVALS.has(type)) {
        const db = database();
        const core = coreOf(db, projectsRoot);
        const session = core.current(laneOf(db, type, fields));
        session.held += 1;
        try {
          const { worker } = await session.started;
          return await worker.jobRequest(type, fields, {
            consume(reply) {
              next += 1;
              const observed = {
                type, read: fields.read, query: fields.query, kinds: {}, head: null,
              };
              for (const observer of observers) observer(observed);
              reads.set(next, {
                core, session, worker, readId: reply.read_id, owner: reply.owner, observed,
              });
              return consume({ ...reply, read_id: next });
            },
          });
        } catch (err) {
          core.release(session);
          throw err;
        }
      }
      const read = reads.get(fields.read_id);
      if (!read) throw new Error(`no catalogue read ${fields.read_id} is held`);
      try {
        return await read.worker.jobRequest(type, { ...fields, read_id: read.readId }, {
          owner: read.owner,
          consume(reply) {
            for (const [kind, ...values] of reply.records ?? []) {
              read.observed.kinds[kind] = (read.observed.kinds[kind] ?? 0) + 1;
              if (kind === 1) read.observed.head = values;
            }
            return consume({ ...reply, read_id: fields.read_id });
          },
        });
      } finally {
        if (type === 'read_release') {
          reads.delete(fields.read_id);
          read.core.release(read.session);
        }
      }
    },
  };
}

/** Ends the worker over `db`, for a test that then closes or removes its file. */
export async function closeCatalogueCore(db) {
  await cores.get(db)?.close();
  cores.delete(db);
}

/** The production catalogue client over a real worker of `db`, for tests of what composes it. */
export function catalogueReadsOf(db) {
  return createCatalogueReads({ channel: () => channelOver(createCatalogueCore(() => db)) });
}

/** `connection`, whose catalogue reads `database()` answers through Core. */
export function servingCatalogue(connection, database) {
  const core = createCatalogueCore(database);
  return Object.setPrototypeOf({
    jobs: true, correlated: true, session: '1', exited: new Promise(() => {}), fence() {},
    async jobRequest(type, fields, options = {}) {
      if (!isCatalogueRequest(type)) throw new WorkerErrorResponse({ code: 'capability_unavailable', message: `the test connection does not serve ${type}`, id: null });
      options.onWrite?.();
      return core.jobRequest(type, fields, options);
    },
  }, connection);
}

/** A job channel whose connection is answered by `core.jobRequest`. */
export function channelOver(core) {
  return nativeJobChannel({
    state: 'ready', jobs: true, recovery: true, correlated: true, session: '1', exited: new Promise(() => {}), fence() {},
    async jobRequest(type, fields, options = {}) {
      options.onWrite?.();
      return core.jobRequest(type, fields, options);
    },
  });
}
