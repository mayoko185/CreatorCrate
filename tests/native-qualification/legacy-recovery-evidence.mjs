#!/usr/bin/env node
// Read-only collection of the minimum evidence needed to classify one
// project's legacy processing Recovery Report (WP 4.5).
//
//   node tests/native-qualification/legacy-recovery-evidence.mjs \
//     --db <disposable copy of a managed backup> --project <id> [--project-dir <dir>]
//
// The database must be a disposable copy of a managed backup
// (APP_DATA_ROOT/backups), which is one self-contained file in rollback
// journal mode. It must be a regular file that is neither a symbolic link
// nor hard-linked to another name, since either could be the live database.
// Its canonical location decides everything else: a -wal, -shm or -journal
// sidecar beside it (or beside the supplied name) is refused, because
// whether a sidecar belongs to the same consistent snapshot cannot be told
// from here, and a file whose header declares the WAL format is refused
// before SQLite opens it. The live database, and anything under this
// checkout's data directory, is refused. The copy is opened read-only, is
// never repaired or converted, and only the requested project's records are
// read.
//
// With --project-dir, the directory must be the project's own bound
// directory, proven by its ownership marker, and not itself a link. Each
// legacy staging root beneath it is listed only if it is a real directory
// contained in it: a link or other entry in its place is reported and never
// followed, a missing one is reported absent and storage that does not
// answer is reported unavailable, never empty. Entries are listed with lstat
// (name, type, size); nothing is opened, followed, read or changed. For an
// entry an evidence row names, the recorded identity and size are compared
// with what is there: `match`, `mismatch`, or `unknown` when either side is
// unrecorded or unreliable (inode zero, a recorded zero birth time, or a
// birth time that cannot be read now).
// No raw identity value, token, file content or media is output.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import Database from 'better-sqlite3';
import { verifyProjectOwnershipMarker } from '../../src/storage/project-ownership-marker.js';

const STAGING = [
  '.creatorcrate-watermark-staging',
  '.creatorcrate-convert-staging',
  '.creatorcrate-workflow-prompts-staging',
];
const CHECKOUT_DATA = path.join(fileURLToPath(new URL('../../', import.meta.url)), 'data');

function refuse(message) {
  console.error(`refused: ${message}`);
  process.exit(2);
}

function argument(name) {
  const index = process.argv.indexOf(`--${name}`);
  return index > 0 ? process.argv[index + 1] : undefined;
}

function within(parent, child) {
  const relative = path.relative(parent, child);
  return (
    relative === '' ||
    (relative !== '..' && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative))
  );
}

function realOrNull(target) {
  try {
    return fs.realpathSync.native(target);
  } catch {
    return null;
  }
}

// The data directory is compared at both its lexical and its canonical
// location, since a junction or link there would otherwise let its backing
// path through; it is resolved, never read. When it does not exist only the
// lexical location applies.
function inCheckoutData(target) {
  const protectedDirs = [CHECKOUT_DATA, realOrNull(CHECKOUT_DATA)].filter(Boolean);
  const candidates = [path.resolve(target), realOrNull(target) ?? path.resolve(target)];
  return protectedDirs.some((dir) => candidates.some((candidate) => within(dir, candidate)));
}

const dbPath = argument('db');
const projectId = Number(argument('project'));
const projectDir = argument('project-dir');
if (!dbPath || !Number.isSafeInteger(projectId) || projectId < 1) {
  refuse('usage: --db <disposable backup copy> --project <id> [--project-dir <dir>]');
}
if (inCheckoutData(dbPath) || (projectDir && inCheckoutData(projectDir))) {
  refuse("this checkout's data directory is never read; use a disposable copy elsewhere");
}

let supplied;
try {
  supplied = fs.lstatSync(dbPath, { bigint: true });
} catch (err) {
  refuse(`the database copy cannot be examined (${err.code ?? 'unknown'})`);
}
if (supplied.isSymbolicLink()) refuse('the database copy is a link; supply the backup copy itself');
const canonicalDb = realOrNull(dbPath);
if (canonicalDb === null) refuse('the database copy cannot be resolved');
const canonical = fs.lstatSync(canonicalDb, { bigint: true });
if (!canonical.isFile() || !sameObject(supplied, canonical)) refuse('the database copy is not a regular file');
if (canonical.nlink !== 1n) refuse('the database copy has another name; copy a managed backup file on its own');
for (const suffix of ['-wal', '-shm', '-journal']) {
  if (fs.existsSync(`${canonicalDb}${suffix}`) || fs.existsSync(`${dbPath}${suffix}`)) {
    refuse(`${suffix} sidecar beside the copy; copy a managed backup file on its own`);
  }
}

// SQLite header bytes 18 and 19 are the file-format write and read
// versions: 1 for a rollback journal, 2 for WAL. Read before SQLite opens
// the file, so a WAL database is never opened (which could create sidecars).
const header = Buffer.alloc(100);
const fd = fs.openSync(canonicalDb, 'r');
let headerBytes;
try {
  headerBytes = fs.readSync(fd, header, 0, header.length, 0);
} finally {
  fs.closeSync(fd);
}
if (headerBytes !== header.length || header.toString('latin1', 0, 16) !== 'SQLite format 3\0') {
  refuse('the database copy is not an SQLite database');
}
if (header[18] !== 1 || header[19] !== 1) {
  refuse('the database copy is in WAL format; a managed backup is a rollback-journal copy');
}

const db = new Database(canonicalDb, { readonly: true, fileMustExist: true });
const tables = new Set(db.prepare("SELECT name FROM sqlite_schema WHERE type = 'table'").pluck().all());
const project = db.prepare('SELECT id, status, archived_at, project_dir FROM projects WHERE id = ?').get(projectId);
if (!project) refuse(`project ${projectId} is not in this database`);

function gateOf() {
  const value = db.prepare('SELECT value FROM app_meta WHERE key = ?')
    .pluck().get(`processing.recovery_required.v1.project.${projectId}`);
  if (value === undefined) return null;
  try {
    const parsed = JSON.parse(value);
    return { since: typeof parsed.since === 'string' ? parsed.since : null, held: parsed.hold != null };
  } catch {
    return { malformed: true };
  }
}

const groups = tables.has('processing_recovery_mutation_groups')
  ? db.prepare(`SELECT group_id, operation, item_key, checkpoint, checkpoint_at, created_at, updated_at
      FROM processing_recovery_mutation_groups WHERE project_id = ? ORDER BY created_at, group_id`).all(projectId)
  : null;
const evidenceRows = tables.has('processing_recovery_evidence')
  ? db.prepare(`SELECT evidence_id, mutation_group_id, asset_id, artifact_role, retention_reason, artifact_path,
        source_path, destination_path, identity_dev, identity_ino, identity_birthtime_ns, expected_size,
        expected_sha256 IS NOT NULL AS sha256_recorded, lifecycle, observation, observed_at, created_at, updated_at
      FROM processing_recovery_evidence WHERE project_id = ? ORDER BY created_at, evidence_id`).all(projectId)
  : [];
const ownership = tables.has('project_directory_ownership')
  ? db.prepare('SELECT token, state FROM project_directory_ownership WHERE project_id = ?').get(projectId)
  : undefined;
const latestMigration = tables.has('schema_migrations')
  ? db.prepare('SELECT filename FROM schema_migrations ORDER BY filename DESC LIMIT 1').pluck().get()
  : null;
const gate = gateOf();
db.close();
const afterRead = fs.lstatSync(canonicalDb, { bigint: true });
if (!sameObject(canonical, afterRead) || afterRead.size !== canonical.size || afterRead.mtimeNs !== canonical.mtimeNs) {
  refuse('the database copy changed while it was read');
}

function decimal(text, bits) {
  if (typeof text !== 'string' || !/^(0|[1-9][0-9]*)$/.test(text)) return null;
  const value = BigInt(text);
  return value < (1n << BigInt(bits)) ? value : null;
}

/**
 * The recorded identity as the writers define it (`owned-file.js`, and Rust
 * `Identity::exact`), or null when it identifies nothing: unrecorded or
 * malformed, inode zero, or a recorded zero birth time. A birth time that
 * was never recorded is optional (`birth` undefined).
 */
function recordedIdentity(row) {
  const dev = decimal(row.identity_dev, 64);
  const ino = decimal(row.identity_ino, 64);
  const birth = row.identity_birthtime_ns == null ? undefined : decimal(row.identity_birthtime_ns, 128);
  if (dev === null || !ino || birth === null || birth === 0n) return null;
  return { dev, ino, birth };
}

const evidence = evidenceRows.map(({ identity_dev: dev, identity_ino: ino, identity_birthtime_ns: birth, ...row }) => ({
  ...row,
  identity_recorded: dev != null && ino != null,
  identity_known: recordedIdentity({ identity_dev: dev, identity_ino: ino, identity_birthtime_ns: birth }) !== null,
  birthtime_recorded: birth != null && birth !== '0',
}));

/** The recorded identity and size compared with what an lstat found. */
function compare(row, stats) {
  const regular = stats.isFile();
  const size = !regular || row.expected_size == null ? 'unknown'
    : BigInt(row.expected_size) === stats.size ? 'match' : 'mismatch';
  let identity = 'unknown';
  const recorded = recordedIdentity(row);
  if (regular && recorded !== null && stats.ino !== 0n) {
    if (stats.dev !== recorded.dev || stats.ino !== recorded.ino) {
      identity = 'mismatch';
    } else if (recorded.birth === undefined) {
      identity = 'match';
    } else if (stats.birthtimeNs > 0n) {
      identity = stats.birthtimeNs === recorded.birth ? 'match' : 'mismatch';
    }
  }
  return { evidence_id: row.evidence_id, identity, size };
}

function typeOf(stats) {
  if (stats.isSymbolicLink()) return 'symlink';
  if (stats.isFile()) return 'file';
  if (stats.isDirectory()) return 'directory';
  return 'other';
}

function sameObject(a, b) {
  return a.dev === b.dev && a.ino === b.ino && a.isDirectory() === b.isDirectory();
}

function listStaging(realProject, name) {
  const directory = path.join(realProject, name);
  let before;
  try {
    before = fs.lstatSync(directory, { bigint: true });
  } catch (err) {
    return err.code === 'ENOENT' ? { status: 'absent' } : { status: 'unavailable', error: err.code ?? 'unknown' };
  }
  if (before.isSymbolicLink()) return { status: 'refused', reason: 'link' };
  if (!before.isDirectory()) return { status: 'refused', reason: 'not-directory' };
  const real = realOrNull(directory);
  if (real === null) return { status: 'unavailable', error: 'unresolvable' };
  if (path.relative(realProject, real) !== name) return { status: 'refused', reason: 'not-contained' };
  let names;
  try {
    names = fs.readdirSync(directory).sort();
  } catch (err) {
    return { status: 'unavailable', error: err.code ?? 'unknown' };
  }
  let after;
  try {
    after = fs.lstatSync(directory, { bigint: true });
  } catch (err) {
    return { status: 'unavailable', error: err.code ?? 'unknown' };
  }
  if (after.isSymbolicLink() || !sameObject(before, after)) return { status: 'refused', reason: 'changed-during-listing' };
  const entries = names.map((entry) => {
    let stats;
    try {
      stats = fs.lstatSync(path.join(directory, entry), { bigint: true });
    } catch (err) {
      return { name: entry, type: err.code === 'ENOENT' ? 'absent' : 'unavailable' };
    }
    const named = evidenceRows.filter((row) => row.artifact_path === `${name}/${entry}`);
    return {
      name: entry,
      type: typeOf(stats),
      size: stats.isFile() ? Number(stats.size) : null,
      evidence: named.map((row) => compare(row, stats)),
    };
  });
  return { status: 'listed', entries };
}

function collectStaging() {
  let stats;
  try {
    stats = fs.lstatSync(projectDir);
  } catch (err) {
    return { directory: { status: err.code === 'ENOENT' ? 'absent' : 'unavailable', error: err.code ?? null } };
  }
  if (stats.isSymbolicLink() || !stats.isDirectory()) {
    return { directory: { status: 'refused', reason: stats.isSymbolicLink() ? 'link' : 'not-directory' } };
  }
  if (!ownership || ownership.state !== 'bound') {
    return { directory: { status: 'refused', reason: 'project-not-bound' } };
  }
  let marker;
  try {
    marker = verifyProjectOwnershipMarker(projectDir, ownership.token);
  } catch {
    marker = { status: 'malformed', reason: 'recorded-token' };
  }
  if (marker.status !== 'match') {
    return { directory: { status: 'refused', reason: `marker-${marker.status}` } };
  }
  const realProject = realOrNull(projectDir);
  if (realProject === null) return { directory: { status: 'unavailable', error: 'unresolvable' } };
  const staging = {};
  for (const name of STAGING) staging[name] = listStaging(realProject, name);
  return {
    directory: { status: 'verified', nameMatchesRecord: path.basename(realProject) === project.project_dir },
    staging,
  };
}

const output = {
  project: { id: project.id, archived: Boolean(project.archived_at) || project.status === 'archived' },
  latestMigration,
  gate,
  groups,
  evidence,
  ...(projectDir ? collectStaging() : { directory: null, staging: null }),
};
console.log(JSON.stringify(output, null, 2));
