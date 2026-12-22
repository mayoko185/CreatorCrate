// Mixed-process SQLite qualification, run by sqlite-qualify.sh inside a
// disposable container of the production `runtime` image as its runtime user:
//
//   node /probe/sqlite-qualify.mjs
//
// One disposable database on the container's own filesystem is shared by this
// Node.js process (the application's better-sqlite3) and separate native
// worker processes (the initializer and the real Rust Store). The Node.js Backup
// and Restore are the outgoing ones, from the historical reference mounted at
// /app/reference. Nothing here is reachable from the production application.
//
// Prints one [PASS]/[FAIL] line per check and ends with
// "SQLITE QUALIFICATION RESULT PASS" only when every check passed.
import { spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import readline from 'node:readline';
import { openDatabase, closeDatabase } from '/app/src/db.js';
import { readCreationGeneration } from '/app/src/data/creation-operation-repository.js';
import { createProjectRepository } from '/app/src/data/project-repository.js';
import { createBackupService } from '/app/reference/src/services/backup-service.js';
import { managedUploadTracker } from '/app/reference/src/services/managed-upload-tracker.js';
import { startNativeWorker, bundledWorkerPath } from '/app/src/native/worker-supervisor.js';
import { WorkerErrorResponse } from '/app/src/native/worker-protocol.js';
import { initializeApplicationDatabase } from './core-database.mjs';

// This file is mounted outside /app, so the application's own copy of the
// library is resolved from the application.
const Database = createRequire('/app/package.json')('better-sqlite3');

const ROOT = '/tmp/cc-sqlite-qualification';
const APP_DATA = path.join(ROOT, 'app');
const DB_PATH = path.join(APP_DATA, 'creatorcrate.db');
const INPUT_ROOT = path.join(ROOT, 'in');
const WORK_ROOT = path.join(ROOT, 'work');
const WORKER = bundledWorkerPath();
const MIGRATIONS = '/app/migrations';

let failures = 0;
function check(name, ok, detail = '') {
  if (!ok) failures += 1;
  console.log(`[${ok ? 'PASS' : 'FAIL'}] ${name}${detail ? ` (${detail})` : ''}`);
}
const sleep = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); });
const opId = () => crypto.randomBytes(16).toString('hex');
const count = (db, sql, ...args) => db.prepare(sql).pluck().get(...args);

// The native effect write adapter: one short generation-guarded Store
// transaction per command, answered with one JSON line.
function startWriter(generation) {
  const child = spawn(WORKER, ['--qualify-effects', DB_PATH, generation], { stdio: ['pipe', 'pipe', 'pipe'] });
  const lines = readline.createInterface({ input: child.stdout });
  const waiting = [];
  const queued = [];
  lines.on('line', (line) => {
    const value = JSON.parse(line);
    if (waiting.length) waiting.shift()(value); else queued.push(value);
  });
  const next = () => (queued.length ? Promise.resolve(queued.shift())
    : new Promise((resolve) => { waiting.push(resolve); }));
  const exited = new Promise((resolve) => { child.on('exit', (code, signal) => resolve({ code, signal })); });
  return {
    pid: child.pid,
    opened: next(),
    send(command) { child.stdin.write(`${command}\n`); return next(); },
    async close() { child.stdin.end(); const closed = await next(); return { closed, exit: await exited }; },
    exited,
  };
}

function nativeFds(pid) {
  try {
    return fs.readdirSync(`/proc/${pid}/fd`).map((fd) => {
      try { return fs.readlinkSync(`/proc/${pid}/fd/${fd}`); } catch { return ''; }
    });
  } catch { return null; }
}

function opIntact(db, id, items) {
  return count(db, 'SELECT count(*) FROM native_operations WHERE operation_id = ?', id) === 1
    && count(db, 'SELECT count(*) FROM native_operation_items WHERE operation_id = ?', id) === items;
}

async function main() {
  fs.mkdirSync(ROOT);
  for (const dir of [APP_DATA, INPUT_ROOT, WORK_ROOT]) fs.mkdirSync(dir);

  console.log('== application database');
  initializeApplicationDatabase(WORKER, DB_PATH, { migrations: MIGRATIONS });
  let db = openDatabase(DB_PATH);
  const generation1 = readCreationGeneration(db);
  const projects = () => createProjectRepository(db);
  let projectN = 0;
  const createProject = (description = '') => projects().create({
    title: `Qualification ${++projectN}`, slug: `qualification-${projectN}`, description, notes: '',
    status: 'planned', projectType: 'images',
  });
  console.log(`node better-sqlite3 SQLite ${count(db, 'SELECT sqlite_version()')}; generation ${generation1}`);
  check('database is the migrated application database in WAL mode', db.pragma('journal_mode', { simple: true }) === 'wal');

  console.log('== concurrent Node and native writes');
  const writer = startWriter(generation1);
  const opened = await writer.opened;
  console.log(`native Store SQLite ${opened.sqlite}, pid ${opened.pid}`);
  check('native Store opens the shared database for its generation', opened.opened === true && opened.generation === generation1);
  const ROUNDS = 40;
  const ITEMS = 4;
  const nativeIds = [];
  let nativeVisible = 0;
  let nativeOk = 0;
  const nodeLoop = (async () => {
    for (let i = 0; i < ROUNDS; i += 1) {
      db.transaction(() => { createProject('mixed'); createProject('mixed'); })();
      await sleep(2);
    }
  })();
  const nativeLoop = (async () => {
    for (let i = 0; i < ROUNDS; i += 1) {
      const id = opId();
      const reply = await writer.send(`write ${id} ${ITEMS}`);
      if (reply.ok) { nativeOk += 1; nativeIds.push(id); }
      // Committed in the other process, visible here as soon as it is answered.
      if (opIntact(db, id, ITEMS)) nativeVisible += 1;
    }
  })();
  await Promise.all([nodeLoop, nativeLoop]);
  check('every native write committed while Node wrote concurrently', nativeOk === ROUNDS, `${nativeOk}/${ROUNDS}`);
  check('each native commit was visible to Node with all its items at once', nativeVisible === ROUNDS, `${nativeVisible}/${ROUNDS}`);
  check('every Node domain transaction committed intact', count(db, "SELECT count(*) FROM projects WHERE description = 'mixed'") === 2 * ROUNDS);
  check('native records carry the database generation', count(db, 'SELECT count(*) FROM native_operations WHERE generation = ?', generation1) === ROUNDS);
  const aborted = opId();
  const abort = await writer.send(`abort ${aborted} ${ITEMS}`);
  check('a failed native transaction commits nothing', abort.error === 'conflict'
    && count(db, 'SELECT count(*) FROM native_operations WHERE operation_id = ?', aborted) === 0
    && count(db, 'SELECT count(*) FROM native_operation_items WHERE operation_id = ?', aborted) === 0);

  console.log('== lock contention');
  db.exec('BEGIN IMMEDIATE');
  createProject('held');
  const ordinaryId = opId();
  const ordinary = writer.send(`write ${ordinaryId} 2`);
  await sleep(1000);
  db.exec('COMMIT');
  const ordinaryReply = await ordinary;
  check('ordinary contention: the native write waits for the Node transaction, then commits',
    ordinaryReply.ok === true && ordinaryReply.ms >= 900 && opIntact(db, ordinaryId, 2), `waited ${ordinaryReply.ms} ms`);

  db.exec('BEGIN IMMEDIATE');
  createProject('held-long');
  const refusedId = opId();
  const refused = await writer.send(`write ${refusedId} 2`);
  db.exec('COMMIT');
  check('persistent contention: the native write is refused as busy within its bound',
    refused.ok === false && refused.error === 'busy' && refused.ms >= 4500 && refused.ms < 8000,
    `${refused.error} after ${refused.ms} ms`);
  check('the refused native write left nothing and the Node transaction committed',
    count(db, 'SELECT count(*) FROM native_operations WHERE operation_id = ?', refusedId) === 0
    && count(db, "SELECT count(*) FROM projects WHERE description = 'held-long'") === 1);
  const retried = await writer.send(`write ${refusedId} 2`);
  check('the native connection stays usable after a busy refusal', retried.ok === true && opIntact(db, refusedId, 2));

  console.log('== online Backup during native writes');
  const filler = 'x'.repeat(2048);
  db.transaction(() => { for (let i = 0; i < 2000; i += 1) createProject(filler); })();
  const pages = db.pragma('page_count', { simple: true });
  const backupService = createBackupService({ appDataRoot: APP_DATA, databasePath: DB_PATH, migrationsDir: MIGRATIONS });
  const beforeBackup = count(db, 'SELECT count(*) FROM native_operations');
  let writing = true;
  let duringBackup = 0;
  const backgroundWrites = (async () => {
    while (writing) {
      const reply = await writer.send(`write ${opId()} ${ITEMS}`);
      if (reply.ok) duringBackup += 1;
      await sleep(5);
    }
  })();
  const started = Date.now();
  const backup = await Promise.race([
    backupService.createBackup(db).then((value) => ({ value }), (error) => ({ error })),
    sleep(120_000).then(() => ({ timeout: true })),
  ]);
  writing = false;
  await backgroundWrites;
  const afterBackup = count(db, 'SELECT count(*) FROM native_operations');
  let snapshotOps = null;
  check('ordinary online Backup completes while the native process keeps writing', Boolean(backup.value),
    backup.value ? `${Date.now() - started} ms, ${pages} pages, ${duringBackup} native commits during it`
      : backup.error?.message ?? 'did not complete within 120 s');
  if (backup.value) {
    const snapshot = new Database(path.join(APP_DATA, 'backups', backup.value.filename), { readonly: true, fileMustExist: true });
    try {
      const ops = count(snapshot, 'SELECT count(*) FROM native_operations');
      snapshotOps = ops;
      const partial = count(snapshot, `SELECT count(*) FROM native_operations o
        WHERE (SELECT count(*) FROM native_operation_items i WHERE i.operation_id = o.operation_id) NOT IN (2, ?)`, ITEMS);
      check('the backup is a coherent snapshot: integrity ok, no partial native transaction',
        snapshot.pragma('integrity_check', { simple: true }) === 'ok' && partial === 0
          && ops >= beforeBackup && ops <= afterBackup,
        `${ops} native operations; ${beforeBackup} before and ${afterBackup} after the backup`);
      check('the backup holds the generation it was taken from', readCreationGeneration(snapshot) === generation1);
    } finally {
      snapshot.close();
    }
  }
  const writerClose = await writer.close();
  check('the native write adapter closes its connection and exits', writerClose.closed.closed === true && writerClose.exit.code === 0);

  console.log('== native session quiescence and confirmed closure');
  const session = await startNativeWorker({
    executable: WORKER,
    requestTimeoutMs: 10_000,
    qualifyJobs: { inputRoot: INPUT_ROOT, workspaceRoot: WORK_ROOT, database: { path: DB_PATH, generation: generation1 } },
  });
  const sessionPid = session.pid;
  check('the session holds the native database connection', (nativeFds(sessionPid) ?? []).includes(DB_PATH));
  const drained = await session.jobRequest('engine_drain');
  let admission = null;
  try {
    await session.jobRequest('job_submit', { submission: 1, job: { kind: 'stage_file', project: 'p', input: 'a.bin' } });
  } catch (error) {
    admission = error instanceof WorkerErrorResponse ? error.code : error.message;
  }
  check('draining refuses new native work', drained.admission === 'draining' && admission === 'admission_closed', admission);
  const sessionExit = await session.close();
  const stderr = session.diagnostics().stderr.trimEnd().split('\n');
  check('close() resolves only on the confirmed exit, after settlement and then store closure',
    sessionExit.code === 0 && sessionExit.escalation === 'none'
      && stderr.at(-2)?.endsWith('job engine settled') && stderr.at(-1)?.endsWith('native database closed'),
    `exit ${sessionExit.code}, ${sessionExit.escalation}; ${stderr.slice(-2).join(' / ')}`);
  check('no native process or connection remains after close()', nativeFds(sessionPid) === null);

  console.log('== Restore after native quiescence');
  let owner = managedUploadTracker.tryBeginMaintenance({ db, isCurrent: () => true });
  check('the existing maintenance boundary admits the Restore', Boolean(owner));
  const restored = await backupService.restoreBackup(backup.value.filename, db, owner);
  owner.release();
  check('the live connection was closed by the existing Restore', db.open === false);
  db = restored.db;
  const generation2 = readCreationGeneration(db);
  check('the replacement database has a new generation', generation2 !== generation1);
  check('the replacement holds exactly the snapshot native records',
    count(db, 'SELECT count(*) FROM native_operations') === snapshotOps, `${snapshotOps} of ${afterBackup}`);
  check('historical native records keep their original generation and nothing replays them',
    count(db, 'SELECT count(*) FROM native_operations WHERE generation = ?', generation1) > 0
      && count(db, 'SELECT count(*) FROM native_operations WHERE generation <> ?', generation1) === 0);

  const stale = await startNativeWorker({
    executable: WORKER,
    qualifyJobs: { inputRoot: INPUT_ROOT, workspaceRoot: WORK_ROOT, database: { path: DB_PATH, generation: generation1 } },
  }).then(() => null, (error) => error);
  check('a session for the retired generation never starts against the replacement',
    stale?.code === 'exited_before_handshake' && /cannot open the native database: database generation is not the expected generation/.test(stale.diagnostics?.stderr ?? ''),
    stale ? `${stale.code}, exit ${stale.exit?.code}` : 'it started');
  const fresh = await startNativeWorker({
    executable: WORKER,
    qualifyJobs: { inputRoot: INPUT_ROOT, workspaceRoot: WORK_ROOT, database: { path: DB_PATH, generation: generation2 } },
  });
  const freshExit = await fresh.close();
  check('a new session opens the replacement for its current generation and closes cleanly',
    freshExit.code === 0 && fresh.diagnostics().stderr.trimEnd().endsWith('native database closed'));
  const reopened = startWriter(generation2);
  const reopenedId = opId();
  const reopenedWrite = (await reopened.opened).opened && await reopened.send(`write ${reopenedId} ${ITEMS}`);
  check('native writes after reopening land in the replacement database',
    reopenedWrite?.ok === true && opIntact(db, reopenedId, ITEMS)
      && count(db, 'SELECT generation FROM native_operations WHERE operation_id = ?', reopenedId) === generation2);
  const staleWriter = startWriter(generation1);
  const staleOpen = await staleWriter.opened;
  await staleWriter.exited;
  check('a retired-generation writer is refused before any write', staleOpen.opened === false, staleOpen.detail);

  console.log('== a native connection held across replacement (the ordering the contract forbids)');
  // `reopened` is still open: a Restore now proceeds without closing it.
  owner = managedUploadTracker.tryBeginMaintenance({ db, isCurrent: () => true });
  const second = await backupService.restoreBackup(backup.value.filename, db, owner);
  owner.release();
  db = second.db;
  const generation3 = readCreationGeneration(db);
  const heldId = opId();
  const held = await reopened.send(`write ${heldId} ${ITEMS}`);
  const heldInReplacement = count(db, 'SELECT count(*) FROM native_operations WHERE operation_id = ?', heldId);
  console.log(`held connection write after replacement: ${JSON.stringify(held)}; in the replacement: ${heldInReplacement}`);
  check('a connection held across replacement never writes into the replacement database', heldInReplacement === 0);
  // Evidence, not a requirement: whether SQLite itself refuses the moved file.
  console.log(`held connection outcome: ${held.ok ? 'reported committed, into the retired file' : `${held.error} (extended code ${held.code})`}`);
  const reopenedClose = await reopened.close();
  check('the held connection still closes', reopenedClose.exit.code === 0 || reopenedClose.exit.code === 1,
    JSON.stringify(reopenedClose.closed));
  check('generations rotate on every Restore', new Set([generation1, generation2, generation3]).size === 3);
  check('the final database passes the integrity check', db.pragma('integrity_check', { simple: true }) === 'ok');

  closeDatabase(db);
}

try {
  await main();
} catch (error) {
  failures += 1;
  console.log(`[FAIL] unexpected error: ${error?.stack ?? error}`);
} finally {
  fs.rmSync(ROOT, { recursive: true, force: true });
  console.log(`qualification directory removed: ${!fs.existsSync(ROOT)}`);
}
console.log(`SQLITE QUALIFICATION RESULT ${failures === 0 ? 'PASS' : 'FAIL'}`);
process.exitCode = failures === 0 ? 0 : 1;
