// Cross-process registration receipt qualification, run by
// `bash tests/native-qualification/sqlite-qualify.sh registration` inside a
// disposable container of the production `runtime` image as its runtime user:
//
//   node /probe/registration-qualify.mjs
//
// The real native Store (separate worker processes, restarted between steps)
// issues and settles registration rounds; the outgoing Node.js receipt
// transaction, which the application no longer has, registers them from the
// mounted historical reference through an existing domain transaction
// (assetRepository.applyAssetWatermarks registering standalone archive
// artifacts), in one disposable migrated database. Nothing here is reachable
// from the production application.
//
// Prints one [PASS]/[FAIL] line per check and ends with
// "REGISTRATION QUALIFICATION RESULT PASS" only when every check passed.
import { spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import readline from 'node:readline';
import { openDatabase, closeDatabase } from '/app/src/db.js';
import { databaseGeneration as readCreationGeneration } from '/app/src/db.js';
// The outgoing Restore's rotation, from the mounted historical reference.
import { rotateCreationGenerationForRestore } from '/app/reference/src/data/creation-operation-repository.js';
import { createProjectRepository } from './project-records.mjs';
import { createAssetRepository } from '/app/reference/src/data/asset-repository.js';
import { createRegistrationReceipts } from '/app/reference/src/native/registration-receipts.js';
import { bundledWorkerPath } from '/app/src/native/worker-supervisor.js';
import { initializeApplicationDatabase } from './core-database.mjs';

const Database = createRequire('/app/package.json')('better-sqlite3');

const ROOT = '/tmp/cc-registration-qualification';
const DB_PATH = path.join(ROOT, 'creatorcrate.db');
const WORKER = bundledWorkerPath();
const MIGRATIONS = '/app/migrations';
const FRAME_LIMIT = 64 * 1024;

let failures = 0;
function check(name, ok, detail = '') {
  if (!ok) failures += 1;
  console.log(`[${ok ? 'PASS' : 'FAIL'}] ${name}${detail ? ` (${detail})` : ''}`);
}
const opId = () => crypto.randomBytes(16).toString('hex');
const count = (db, sql, ...args) => db.prepare(sql).pluck().get(...args);

// The native effect adapter: one generation-guarded Store transaction per
// command, one JSON line per answer. Each start is a new worker process, so
// closing one and starting another is a worker restart.
function startWorker(generation) {
  const child = spawn(WORKER, ['--qualify-effects', DB_PATH, generation], { stdio: ['pipe', 'pipe', 'inherit'] });
  const lines = readline.createInterface({ input: child.stdout });
  const waiting = [];
  const queued = [];
  lines.on('line', (line) => {
    const value = JSON.parse(line);
    if (waiting.length) waiting.shift()(value); else queued.push(value);
  });
  const next = () => (queued.length ? Promise.resolve(queued.shift())
    : new Promise((resolve) => { waiting.push(resolve); }));
  const exited = new Promise((resolve) => { child.on('exit', (code) => resolve(code)); });
  return {
    opened: next(),
    send(command) { child.stdin.write(`${command}\n`); return next(); },
    async close() { child.stdin.end(); const closed = await next(); return { closed: closed.closed, code: await exited }; },
  };
}

const toRequest = (r) => ({ operationId: r.operation_id, generation: r.generation, round: r.round, permitToken: r.permit_token });

async function main() {
  fs.mkdirSync(ROOT);
  initializeApplicationDatabase(WORKER, DB_PATH, { migrations: MIGRATIONS });
  let db = openDatabase(DB_PATH);
  const generation = readCreationGeneration(db);
  const projectId = createProjectRepository(db).create({
    title: 'Registration', slug: 'registration', description: '', notes: '', status: 'planned', projectType: 'images',
  }).id;
  const assets = createAssetRepository(db);
  const receipts = createRegistrationReceipts(db);
  let domainCalls = 0;
  const registerArchives = ({ operation, items }) => {
    domainCalls += 1;
    const artifactOutputs = items.map((item) => ({ relativePath: item.path, ...JSON.parse(item.context) }));
    const result = assets.applyAssetWatermarks(operation.projectId, { artifactOutputs });
    return { artifacts: result.artifactOutputs.map((row) => row.relative_path) };
  };
  const artifact = (n) => ({
    kind: 'archive-cbz', generatedBy: 'archives', generatedMode: 'standalone',
    sha256: crypto.createHash('sha256').update(String(n)).digest('hex'), sizeBytes: 100 + n,
  });
  const seed = (worker, id, states, prefix) => worker.send(`seed ${id} ${projectId} ${JSON.stringify({
    context: JSON.stringify({ batch: prefix }),
    items: states.map((state, n) => ({ state, path: `Final/${prefix}-${n}.cbz`, context: JSON.stringify(artifact(`${prefix}${n}`)) })),
  })}`);
  const attempt = (request, register = registerArchives) => {
    try { return receipts.registerOnce(request, register); } catch (err) { return { error: err.code, retryable: err.retryable, domainCode: err.domainCode }; }
  };
  const artifacts = (prefix) => count(db, 'SELECT count(*) FROM generated_artifacts WHERE relative_path LIKE ?', `Final/${prefix}-%`);
  const receiptRows = (id) => count(db, 'SELECT count(*) FROM native_registration_receipts WHERE operation_id = ?', id);
  console.log(`node better-sqlite3 SQLite ${count(db, 'SELECT sqlite_version()')}; generation ${generation}`);

  console.log('== partial batch, committed transaction, lost reply, worker restart');
  let worker = startWorker(generation);
  const opened = await worker.opened;
  check('native Store opens the database for its generation', opened.opened === true, `SQLite ${opened.sqlite}`);
  const batch = opId();
  check('worker records an operation with applied, uncertain, refused and unstarted effects',
    (await seed(worker, batch, ['applied', 'applied', 'uncertain', 'not_applied', 'planned'], 'a')).ok === true);
  const issued = await worker.send(`issue ${batch}`);
  const round1 = issued.request;
  const shown = await worker.send(`show ${batch}`);
  check('round 1 holds exactly the applied effects despite the uncertain one',
    round1?.round === 1 && JSON.stringify(shown.items.map((i) => i.registered_round)) === '[1,1,null,null,null]', JSON.stringify(shown.items));
  const requestBytes = Buffer.byteLength(JSON.stringify({ type: 'registration', id: 2 ** 53 - 1, ...round1 }));
  check('the registration request is bounded independently of the round size', requestBytes < 512 && requestBytes + 4 <= FRAME_LIMIT, `${requestBytes} bytes`);
  const committed = attempt(toRequest(round1));
  check('Node registers the round and its receipt in one transaction', committed.replayed === false && artifacts('a') === 2
    && receiptRows(batch) === 1, JSON.stringify(committed.reply));
  // The reply is lost: the worker restarts without having been told anything.
  const closed = await worker.close();
  check('the worker closes its database before exiting', closed.closed === true && closed.code === 0);
  worker = startWorker(generation);
  await worker.opened;
  const pending = await worker.send('registering');
  check('after the restart the same round is reconstructed unchanged',
    pending.requests?.length === 1 && JSON.stringify(pending.requests[0]) === JSON.stringify(round1));
  const settled = await worker.send(`settle ${batch} 1 executing`);
  check('the worker settles the round from the committed receipt',
    settled.settlement === 'committed' && JSON.parse(settled.reply).artifacts.length === 2);
  const replay = attempt(toRequest(round1));
  check('an exact duplicate request replays the receipt without registering again',
    replay.replayed === true && domainCalls === 1 && artifacts('a') === 2 && JSON.stringify(replay.reply) === JSON.stringify(committed.reply));
  // Recording a plan protects nothing; only its admission does. Every item
  // that holds an outcome keeps the protection recorded with it, and the plan
  // nothing ever admitted keeps having none.
  const settledState = await worker.send(`show ${batch}`);
  const standing = (state) => state.items.map((i) => [i.ordinal, i.state, i.pending]);
  const consequential = [[0, 'applied', true], [1, 'applied', true], [2, 'uncertain', true], [3, 'not_applied', true]];
  check('settlement keeps every recorded outcome and its pending protection',
    settledState.phase === 'executing' && JSON.stringify(standing(settledState).slice(0, 4)) === JSON.stringify(consequential),
    JSON.stringify(standing(settledState)));
  check('the plan never admitted stays planned and unprotected, before the round and after it',
    settledState.items.length === 5 && [shown, settledState].every((state) => (
      JSON.stringify(standing(state)[4]) === '[4,"planned",false]' && state.items[4].registered_round === null)));
  check('settling the round changed no item\'s state or protection',
    JSON.stringify(standing(settledState)) === JSON.stringify(standing(shown)));

  console.log('== a later round for an effect that became eligible');
  await worker.send(`resolve ${batch} 2 applied`);
  const round2 = (await worker.send(`issue ${batch}`)).request;
  const shown2 = await worker.send(`show ${batch}`);
  check('round 2 holds only the newly applied effect',
    round2?.round === 2 && round2.permit_token !== round1.permit_token
    && JSON.stringify(shown2.items.map((i) => i.registered_round)) === '[1,1,2,null,null]');
  check('a request with the previous round\'s permit is refused',
    attempt({ ...toRequest(round2), permitToken: round1.permit_token }).error === 'PERMIT_MISMATCH');
  const second = attempt(toRequest(round2));
  check('round 2 registers without registering round 1 again',
    second.replayed === false && artifacts('a') === 3 && receiptRows(batch) === 2 && JSON.stringify(second.reply.artifacts) === '["Final/a-2.cbz"]');
  check('the worker settles round 2', (await worker.send(`settle ${batch} 2 cleanup`)).settlement === 'committed');

  console.log('== transaction rolled back before commit, then retried after a restart');
  const busyOp = opId();
  await seed(worker, busyOp, ['applied', 'applied'], 'b');
  const busyRound = (await worker.send(`issue ${busyOp}`)).request;
  // A real competing writer holds the write lock past the busy timeout.
  const blocker = new Database(DB_PATH);
  blocker.exec('BEGIN IMMEDIATE');
  const busy = attempt(toRequest(busyRound));
  blocker.exec('ROLLBACK');
  blocker.close();
  check('a transaction that could not commit is retryable and left nothing',
    busy.error === 'REGISTRATION_FAILED' && busy.retryable === true && artifacts('b') === 0 && receiptRows(busyOp) === 0, JSON.stringify(busy));
  check('without a receipt the worker leaves the round open',
    (await worker.send(`settle ${busyOp} 1 executing`)).settlement === 'uncommitted');
  await worker.close();
  worker = startWorker(generation);
  await worker.opened;
  const reissued = (await worker.send('registering')).requests.find((r) => r.operation_id === busyOp);
  check('after a restart before any receipt the round and permit are unchanged', JSON.stringify(reissued) === JSON.stringify(busyRound));
  const retried = attempt(toRequest(reissued));
  check('the same round commits on retry', retried.replayed === false && artifacts('b') === 2);
  check('and settles', (await worker.send(`settle ${busyOp} 1 cleanup`)).settlement === 'committed');

  console.log('== definite domain refusal');
  const refusedOp = opId();
  await seed(worker, refusedOp, ['applied', 'applied'], 'c');
  const refusedRound = (await worker.send(`issue ${refusedOp}`)).request;
  db.prepare(`INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
    VALUES (?, 'Final/c-1.cbz', 'archive-cbz', 'archives', ?, 1)`).run(projectId, 'f'.repeat(64));
  const refused = attempt(toRequest(refusedRound));
  check('a domain refusal commits neither business rows nor a receipt',
    refused.error === 'REGISTRATION_REFUSED' && refused.domainCode === 'DESTINATION_CONFLICT' && artifacts('c') === 1 && receiptRows(refusedOp) === 0);
  const attention = await worker.send(`settle ${refusedOp} 1 executing refused`);
  const refusedState = await worker.send(`show ${refusedOp}`);
  check('the worker keeps the applied effects and waits in attention',
    attention.settlement === 'uncommitted' && refusedState.phase === 'attention'
    && refusedState.items.every((i) => i.state === 'applied' && i.pending && i.registered_round === 1));
  check('no further round is issued past the unconfirmed one', (await worker.send(`issue ${refusedOp}`)).error === 'conflict');
  check('a late request for the refused round is refused', attempt(toRequest(refusedRound)).error === 'NOT_REGISTERING');

  console.log('== database generation rotated by a Restore');
  const staleOp = opId();
  await seed(worker, staleOp, ['applied'], 'd');
  const staleRound = (await worker.send(`issue ${staleOp}`)).request;
  const { generation: rotated } = rotateCreationGenerationForRestore(db, { randomBytes: crypto.randomBytes });
  check('the old request cannot register against the new generation',
    attempt(toRequest(staleRound)).error === 'STALE_GENERATION' && artifacts('d') === 0);
  check('nor can a request restamped with the new generation',
    attempt({ ...toRequest(staleRound), generation: rotated }).error === 'STALE_GENERATION');
  check('the old-generation worker can no longer issue or settle',
    (await worker.send(`settle ${staleOp} 1 executing`)).error === 'generation_mismatch');
  await worker.close();
  worker = startWorker(rotated);
  await worker.opened;
  check('a new-generation worker offers no round of the old generation',
    (await worker.send('registering')).requests?.length === 0);
  check('nor settles one, even with a committed receipt',
    (await worker.send(`settle ${batch} 1 executing`)).error === 'conflict');
  const last = await worker.close();
  check('the final worker closes its database', last.closed === true && last.code === 0);

  check('each committed round has exactly one receipt and no duplicate business rows',
    count(db, 'SELECT count(*) FROM native_registration_receipts') === 3
    && count(db, 'SELECT count(*) FROM generated_artifacts') === 6);
  check('the database passes the integrity check', db.pragma('integrity_check', { simple: true }) === 'ok');
  closeDatabase(db);
  db = null;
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
console.log(`REGISTRATION QUALIFICATION RESULT ${failures === 0 ? 'PASS' : 'FAIL'}`);
process.exitCode = failures === 0 ? 0 : 1;
