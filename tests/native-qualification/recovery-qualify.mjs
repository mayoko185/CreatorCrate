// Cross-process native recovery qualification, run by
// `bash tests/native-qualification/sqlite-qualify.sh recovery` inside a
// disposable container of the production `runtime` image as its runtime user:
//
//   node /probe/recovery-qualify.mjs
//
// One disposable migrated database holds a legacy Watermark mutation group
// adopted by the real native transfer and then made historical by a Restore's
// generation rotation, and an independent current native hold on one of its
// paths: an admitted effect whose outcome is uncertain. A project of its own
// holds a plan that was never admitted, which protects nothing and which the
// pass settles. The real worker's recovery composition, the thin Node.js recovery
// client, the existing pending-path validation and the real asset scanner then
// carry "Accept current situation" through the private protocol: records-only
// projection and obligations, confirmation binding and stale refusal, the
// historical request validated in Node.js and settled natively, the
// independent hold preserved, archived restrictions enforced at dispatch, and
// the worker's database connection closed. It also shows the project
// authority of a job (a foreign ownership marker refused; no project
// coordination taken or waited for, so neither a recovery job nor other work
// of the project holds up the other), one session of the database at a time,
// and a connection lost during a job (reported only once the killed worker's
// exit is confirmed, the durable holds kept, a new session established only
// then). Nothing here is reachable from the production application.
//
// Prints one [PASS]/[FAIL] line per check and ends with
// "RECOVERY QUALIFICATION RESULT PASS" only when every check passed.
import { spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { openDatabase, closeDatabase } from '/app/src/db.js';
import { readCreationGeneration } from '/app/src/data/creation-operation-repository.js';
// The outgoing Restore's rotation, from the mounted historical reference.
import { rotateCreationGenerationForRestore } from '/app/reference/src/data/creation-operation-repository.js';
import { createProjectRepository } from '/app/src/data/project-repository.js';
import { createAssetRepository } from '/app/src/data/asset-repository.js';
import { createAssetCategoryRepository } from '/app/src/data/asset-category-repository.js';
import { createAssetBrowserPreferenceRepository } from '/app/src/data/asset-browser-preference-repository.js';
import { createAppMetaRepository } from '/app/src/data/app-meta-repository.js';
import { createProjectPageDefaultRepository } from '/app/src/data/project-page-default-repository.js';
import { createProjectDirectoryOwnershipRepository } from '/app/src/data/project-directory-ownership-repository.js';
import { createProjectPrimaryImageRepository } from '/app/src/data/project-primary-image-repository.js';
import { createAssetCategoryService } from '/app/src/services/asset-category-service.js';
import { createProjectService } from '/app/src/services/project-service.js';
import { createProjectOptionCatalogueService } from '/app/src/services/project-option-catalogue-service.js';
import { createPreviewCategorySettingsService } from '/app/src/services/preview-category-settings-service.js';
import { createAssetScanner } from '/app/src/services/asset-scanner.js';
import { createProjectOperationCoordinator } from '/app/src/services/project-operation-coordinator.js';
import { createProjectDirectoryOwnershipVerifier } from '/app/src/services/project-directory-ownership.js';
import { createProjectOwnershipMarker, generateProjectOwnershipToken } from '/app/src/storage/project-ownership-marker.js';
import { formatProjectDirName } from '/app/src/storage/project-storage.js';
import { createNativePendingPaths } from '/app/src/native/pending-paths.js';
import { createNativeRecovery } from '/app/src/native/recovery.js';
import { WorkerErrorResponse } from '/app/src/native/worker-protocol.js';
import { bundledWorkerPath, startNativeWorker } from '/app/src/native/worker-supervisor.js';
import { initializeApplicationDatabase } from './core-database.mjs';

const ROOT = '/tmp/cc-recovery-qualification';
const DB_PATH = path.join(ROOT, 'creatorcrate.db');
const PROJECTS = path.join(ROOT, 'projects');
const NATIVE = path.join(ROOT, 'native');
const WORKER = bundledWorkerPath();
const ROOT_LABEL = 'projects';
const BEFORE = '2026-11-20T10:00:00.000Z';
const FROZEN_AT = '2026-11-30T00:00:00.000Z';

let failures = 0;
function check(name, ok, detail = '') {
  if (!ok) failures += 1;
  console.log(`[${ok ? 'PASS' : 'FAIL'}] ${name}${detail ? ` (${detail})` : ''}`);
}
const json = (value) => JSON.stringify(value);

// The native effect adapter (`--qualify-effects`), as registration-qualify.mjs
// drives it: one generation-guarded Store transaction per command.
function effects(generation) {
  const child = spawn(WORKER, ['--qualify-effects', DB_PATH, generation], { stdio: ['pipe', 'pipe', 'inherit'] });
  const lines = readline.createInterface({ input: child.stdout });
  const waiting = [];
  const queued = [];
  lines.on('line', (line) => {
    const value = JSON.parse(line);
    if (waiting.length) waiting.shift()(value); else queued.push(value);
  });
  const next = () => (queued.length ? Promise.resolve(queued.shift()) : new Promise((resolve) => { waiting.push(resolve); }));
  const exited = new Promise((resolve) => { child.on('exit', (code) => resolve(code)); });
  return {
    opened: next(),
    send(command) { child.stdin.write(`${command}\n`); return next(); },
    async close() { child.stdin.end(); const closed = await next(); return { closed: closed.closed, code: await exited }; },
  };
}

function rejectionOf(promise) {
  return promise.then(() => null, (err) => err);
}

async function main() {
  for (const dir of [ROOT, PROJECTS, NATIVE, path.join(ROOT, 'in'), path.join(ROOT, 'work')]) fs.mkdirSync(dir);
  initializeApplicationDatabase(WORKER, DB_PATH);
  const db = openDatabase(DB_PATH);
  const original = readCreationGeneration(db);
  const projects = createProjectRepository(db);
  const assets = createAssetRepository(db);
  let project = projects.create({
    title: 'Recovery', slug: 'recovery', description: '', notes: '', status: 'planned', projectType: 'images',
  });
  const dirName = formatProjectDirName(project.id, project.slug);
  const projectDir = path.join(PROJECTS, dirName);
  fs.mkdirSync(projectDir);
  project = projects.setProjectDir(project.id, dirName);
  const ownership = createProjectDirectoryOwnershipRepository(db);
  const token = generateProjectOwnershipToken();
  ownership.createPending(project.id, token);
  createProjectOwnershipMarker(projectDir, token);
  ownership.markBound(project.id, token);
  for (const file of ['out/a-wm.png', 'shared.png']) {
    fs.mkdirSync(path.dirname(path.join(projectDir, file)), { recursive: true });
    fs.writeFileSync(path.join(projectDir, file), 'bytes');
  }

  console.log('== a legacy Watermark group adopted, then made historical by a Restore');
  // As the legacy writers leave it: the project's gate, a checkpointed group
  // and the public tracking of its two published outputs.
  const group = crypto.randomUUID();
  db.prepare('INSERT INTO app_meta (key, value) VALUES (?, ?)')
    .run(`processing.recovery_required.v1.project.${project.id}`, json({ version: 1, since: BEFORE }));
  db.prepare(`INSERT INTO processing_recovery_mutation_groups
      (group_id, project_id, operation, run_id, item_key, checkpoint, checkpoint_at, created_at, updated_at)
    VALUES (?, ?, 'watermark', ?, 'asset:1', 'replace', ?, ?, ?)`).run(group, project.id, crypto.randomUUID(), BEFORE, BEFORE, BEFORE);
  for (const output of ['out/a-wm.png', 'shared.png']) {
    db.prepare(`INSERT INTO processing_recovery_evidence
        (evidence_id, project_id, mutation_group_id, asset_id, artifact_role, retention_reason, artifact_path,
         source_path, destination_path, lifecycle, observation, created_at, updated_at)
      VALUES (?, ?, ?, NULL, 'published-output', 'watermark-publication-pending', ?, 'art/a.png', ?, 'intent',
        'unchecked', ?, ?)`).run(crypto.randomUUID(), project.id, group, output, output, BEFORE, BEFORE);
  }
  let adapter = effects(original);
  await adapter.opened;
  const transfer = await adapter.send(`transfer ${ROOT_LABEL} ${FROZEN_AT}`);
  const legacyOp = group.replaceAll('-', '');
  check('the native transfer adopts the group as one active legacy operation',
    transfer.ok === true && transfer.adopted.some((a) => a.operation_id === legacyOp && a.disposition === 'active'), json(transfer.adopted));
  await adapter.close();
  const { generation } = rotateCreationGenerationForRestore(db, { randomBytes: crypto.randomBytes });
  const stamped = () => db.prepare('SELECT generation FROM native_operations WHERE operation_id = ?').pluck().get(legacyOp);
  check('the Restore rotated the database generation and left the adopted record historical',
    generation !== original && stamped() === original);
  // An independent native operation of the current generation also protects
  // shared.png: an effect that was admitted and issued, its outcome unknown.
  // In a project of its own, an operation whose only item is a plan that was
  // never admitted.
  let unadmitted = projects.create({
    title: 'Unadmitted', slug: 'unadmitted', description: '', notes: '', status: 'planned', projectType: 'images',
  });
  const unadmittedDir = formatProjectDirName(unadmitted.id, unadmitted.slug);
  fs.mkdirSync(path.join(PROJECTS, unadmittedDir));
  unadmitted = projects.setProjectDir(unadmitted.id, unadmittedDir);
  const unadmittedToken = generateProjectOwnershipToken();
  ownership.createPending(unadmitted.id, unadmittedToken);
  createProjectOwnershipMarker(path.join(PROJECTS, unadmittedDir), unadmittedToken);
  ownership.markBound(unadmitted.id, unadmittedToken);
  adapter = effects(generation);
  await adapter.opened;
  const nativeOp = crypto.randomBytes(16).toString('hex');
  const planOp = crypto.randomBytes(16).toString('hex');
  const seeded = await adapter.send(`seed ${nativeOp} ${project.id} ${json({ items: [{ state: 'uncertain', path: 'shared.png' }] })}`);
  const plannedOnly = await adapter.send(`seed ${planOp} ${unadmitted.id} ${json({ items: [{ state: 'planned', path: 'plan.png' }] })}`);
  await adapter.close();
  const pending = (op) => db.prepare('SELECT ordinal, state, pending FROM native_operation_items WHERE operation_id = ? ORDER BY ordinal').all(op);
  check('an independent current native hold is recorded on shared.png',
    seeded.ok === true && json(pending(nativeOp)) === '[{"ordinal":0,"state":"uncertain","pending":1}]', json(pending(nativeOp)));
  check('a plan never admitted is recorded without protection',
    plannedOnly.ok === true && json(pending(planOp)) === '[{"ordinal":0,"state":"planned","pending":0}]', json(pending(planOp)));
  // The transfer orders a group's items itself; ordinals are read, not assumed.
  const ordinal = Object.fromEntries(db.prepare('SELECT path, ordinal FROM native_operation_items WHERE operation_id = ?')
    .all(legacyOp).map((row) => [row.path, row.ordinal]));
  const byPath = (op, path) => pending(op).find((item) => item.ordinal === ordinal[path]);
  const sorted = (list, key) => [...list].sort((a, b) => (key(a) < key(b) ? -1 : 1));
  const operation = (op) => db.prepare('SELECT phase, outcome, generation, acknowledged_at FROM native_operations WHERE operation_id = ?').get(op);
  const roots = { inputRoot: path.join(ROOT, 'in'), workspaceRoot: path.join(ROOT, 'work') };
  const database = { path: DB_PATH, generation };

  console.log('== without the recovery composition, recovery stays unsupported');
  const plain = await startNativeWorker({ executable: WORKER, qualifyJobs: { ...roots, database } });
  const unsupported = await rejectionOf(plain.jobRequest('job_submit', { submission: 1, job: {
    kind: 'recovery', project: String(project.id), scope: { project_id: project.id, directory: dirName, archived: false }, action: 'check',
  } }));
  check('a database job session grants only jobs, over correlated transport, and the worker refuses the recovery job kind',
    plain.recovery === false && json(plain.identity.capabilities) === '["jobs","correlated"]'
    && unsupported instanceof WorkerErrorResponse && unsupported.code === 'unsupported_job', unsupported?.code);
  const withheld = await rejectionOf(plain.jobRequest('recovery_view', {}));
  check('and no records-only recovery request is sent', withheld?.code === 'capability_unavailable');
  check('that session exits after closing its database', (await plain.close()).code === 0);

  console.log('== the recovery composition');
  const recoverySession = (options = {}) => startNativeWorker({
    executable: WORKER,
    requestTimeoutMs: 30_000,
    qualifyJobs: { ...roots, database, recovery: { projectsRoot: PROJECTS, nativeRoot: NATIVE, rootLabel: ROOT_LABEL } },
    ...options,
  });
  const granted = (session) => session.recovery === true
    && json(session.identity.capabilities) === '["jobs","recovery","correlated"]';
  let worker = await recoverySession();
  check('the worker grants jobs and recovery over correlated transport', granted(worker), json(worker.identity.capabilities));
  const coordinator = createProjectOperationCoordinator();
  const pendingPaths = createNativePendingPaths(db, { rootLabel: ROOT_LABEL });
  const assetCategoryService = createAssetCategoryService(createAssetCategoryRepository(db));
  const appMetaRepository = createAppMetaRepository(db);
  const projectService = createProjectService(db, PROJECTS, {
    assetCategoryService,
    assetBrowserPreferenceRepository: createAssetBrowserPreferenceRepository(db),
    projectOptionCatalogueService: createProjectOptionCatalogueService({
      db, appMetaRepository, projectRepository: projects, projectPageDefaultRepository: createProjectPageDefaultRepository(db),
    }),
  });
  const scanner = createAssetScanner(db, PROJECTS, {
    projectService,
    assetCategoryService,
    projectOperationCoordinator: coordinator,
    previewCategorySettingsService: createPreviewCategorySettingsService({ appMetaRepository, assetCategoryService }),
    projectPrimaryImageRepository: createProjectPrimaryImageRepository(db),
    projectDirectoryOwnershipRepository: ownership,
    nativePendingPaths: pendingPaths,
  });
  const ownershipVerifier = createProjectDirectoryOwnershipVerifier({ ownershipRepository: ownership, projectsRoot: PROJECTS });
  const recoveryOf = (connection) => createNativeRecovery({
    worker: connection, generation, projects, ownershipVerifier, scanner, pendingPaths,
  });
  let recovery = recoveryOf(worker);
  const entry = (page, op) => page.entries.find((e) => e.operation_id === op);

  const first = await recovery.view(project.id);
  const legacyEntry = entry(first, legacyOp);
  check('the records-only projection lists the historical legacy record and the native hold, observing nothing',
    legacyEntry?.other_generation === true && legacyEntry.origin === 'legacy' && entry(first, nativeOp)?.phase === 'executing'
    && first.entries.every((e) => e.storage.state === 'not_observed'), json(first.entries.map((e) => [e.origin, e.actions])));
  check('it offers Accept current situation, not Keep, for the historical record',
    legacyEntry?.actions.includes('accept_current_situation') && !legacyEntry.actions.includes('keep'), json(legacyEntry?.actions));

  const escaping = await rejectionOf(worker.jobRequest('job_submit', { submission: 100, job: {
    kind: 'recovery', project: String(project.id), scope: { project_id: project.id, directory: `../${dirName}`, archived: false }, action: 'check',
  } }));
  const mismatched = await rejectionOf(worker.jobRequest('job_submit', { submission: 101, job: {
    kind: 'recovery', project: 'other', scope: { project_id: project.id, directory: dirName, archived: false }, action: 'check',
  } }));
  check('the worker refuses an escaping directory and a grant other than the scope\'s project before admission',
    escaping?.code === 'malformed_message' && mismatched?.code === 'malformed_message');

  const checked = await recovery.checkAgain(project.id);
  check('Check again settles as a succeeded job with both passes reported',
    checked.state === 'succeeded' && checked.result.status === 'checked' && checked.result.native_pass === 'ran'
    && checked.result.operations === 2, json(checked));
  const enriched = await recovery.view(project.id, { reportsOf: checked.jobId });
  check('the pass\'s observations reach the projection (Report.observed)',
    entry(enriched, legacyOp)?.storage.state === 'answered' && entry(enriched, nativeOp)?.storage.state === 'answered'
    && entry(enriched, nativeOp)?.phase === 'attention', json(enriched.entries.map((e) => e.storage)));

  console.log('== a plan never admitted, in its own project');
  const planView = await recovery.view(unadmitted.id);
  check('its operation is listed before the pass, and no path of its project is protected',
    entry(planView, planOp)?.phase === 'executing' && pendingPaths.conflicts(unadmitted.id, ['plan.png']).length === 0
    && pendingPaths.conflicts(project.id, ['shared.png']).length > 0, json(planView.entries.map((e) => [e.phase, e.actions])));
  const planChecked = await recovery.checkAgain(unadmitted.id);
  check('the pass classifies the plan as not applied and settles its operation, leaving nothing to decide',
    planChecked.state === 'succeeded' && planChecked.result.operations === 1 && planChecked.result.settled === 1
    && json(pending(planOp)) === '[{"ordinal":0,"state":"not_applied","pending":0}]'
    && operation(planOp).phase === 'settled' && operation(planOp).outcome === 'resolved',
    json([planChecked.result, pending(planOp), operation(planOp)]));
  check('while the admitted effect of unknown outcome stays uncertain, protected and unresolved',
    json(pending(nativeOp)) === '[{"ordinal":0,"state":"uncertain","pending":1}]' && operation(nativeOp).phase === 'attention',
    json([pending(nativeOp), operation(nativeOp)]));

  console.log('== project authority of a recovery job');
  let foreign = projects.create({
    title: 'Foreign', slug: 'foreign', description: '', notes: '', status: 'planned', projectType: 'images',
  });
  const foreignDir = formatProjectDirName(foreign.id, foreign.slug);
  fs.mkdirSync(path.join(PROJECTS, foreignDir));
  foreign = projects.setProjectDir(foreign.id, foreignDir);
  const foreignToken = generateProjectOwnershipToken();
  ownership.createPending(foreign.id, foreignToken);
  ownership.markBound(foreign.id, foreignToken);
  // The directory carries another binding's marker.
  createProjectOwnershipMarker(path.join(PROJECTS, foreignDir), generateProjectOwnershipToken());
  const jobsBefore = (await worker.jobRequest('engine_query')).retained;
  const notOwned = await rejectionOf(recovery.checkAgain(foreign.id));
  check('a project whose directory carries another ownership marker is refused before any job is submitted',
    notOwned?.code === 'project_not_owned' && notOwned.cause?.code === 'MARKER_MISMATCH'
    && (await worker.jobRequest('engine_query')).retained === jobsBefore, notOwned?.code);
  const beside = [];
  let recovering = true;
  const running = recovery.checkAgain(project.id).finally(() => { recovering = false; });
  while (recovering) {
    beside.push(coordinator.run(project.id, () => projects.findById(project.id).project_dir));
    await new Promise((resolve) => { setImmediate(resolve); });
  }
  const besideJob = await running;
  check('other coordinated work of the project runs throughout a recovery job, and neither changes the other',
    beside.length > 0 && beside.every((directory) => directory === dirName) && besideJob.state === 'succeeded'
    && besideJob.result.operations === 2 && projects.findById(project.id).archived_at === null
    && fs.existsSync(path.join(projectDir, 'shared.png')), json([beside.length, besideJob.result]));
  let releaseWork;
  const work = coordinator.runAsync(project.id, () => new Promise((resolve) => { releaseWork = resolve; }));
  await new Promise((resolve) => { setImmediate(resolve); });
  const throughWork = await Promise.race([
    recovery.checkAgain(project.id),
    new Promise((resolve) => { setTimeout(() => resolve({ state: 'waited for the coordination' }), 20_000); }),
  ]);
  check('a recovery job settles while other work holds the project\'s coordination',
    throughWork.state === 'succeeded' && coordinator.isActive(project.id), json(throughWork));
  releaseWork();
  await work;

  console.log('== one session of the database at a time');
  const overlapping = await rejectionOf(recoverySession());
  check('a second session of the database is refused while the first has not confirmed its exit',
    overlapping?.code === 'database_unreleased' && granted(worker)
    && (await worker.jobRequest('engine_query')).retained >= 0, overlapping?.code);
  const firstClosed = await worker.close();
  check('the first session closes its database connection and confirms its exit',
    firstClosed.code === 0 && /native database closed/.test(worker.diagnostics().stderr), json(firstClosed));

  console.log('== a connection lost while a recovery job runs');
  let child = null;
  const lossy = await recoverySession({ hooks: { spawned: (spawned) => { child = spawned; } } });
  check('once it has, another session is established', granted(lossy));
  // The connection itself, except that the first question about an admitted
  // job kills the worker, before the job's settlement is seen.
  let severed = null;
  const severing = new Proxy(lossy, {
    get(connection, name) {
      if (name === 'jobRequest') {
        return (type, fields, ...options) => {
          if (type === 'job_query' && severed === null) { severed = fields.job_id; child.kill('SIGKILL'); }
          return connection.jobRequest(type, fields, ...options);
        };
      }
      const value = Reflect.get(connection, name, connection);
      return typeof value === 'function' ? value.bind(connection) : value;
    },
  });
  // Registered before the client's own wait for the exit, so it observes the
  // moment the exit is confirmed, before the client acts on it.
  let atExit = null;
  lossy.exited.then(() => { atExit = { severed, reported: atReport !== null }; });
  let atReport = null;
  const interrupted = await rejectionOf(recoveryOf(severing).checkAgain(project.id).finally(() => {
    atReport = { exit: lossy.exit };
  }));
  await new Promise((resolve) => { setImmediate(resolve); });
  check('the interrupted job is reported unknown only after the killed worker exited',
    interrupted?.code === 'interrupted' && Number.isSafeInteger(interrupted.jobId) && interrupted.jobId === severed
    && atReport?.exit?.signal === 'SIGKILL'
    && atExit?.severed === interrupted.jobId && atExit.reported === false, json({ code: interrupted?.code, atExit, atReport }));
  check('the durable holds survive the interruption',
    byPath(legacyOp, 'shared.png')?.pending === 1 && byPath(legacyOp, 'out/a-wm.png')?.pending === 1
    && pending(nativeOp)[0].pending === 1 && db.pragma('integrity_check', { simple: true }) === 'ok',
    json([pending(legacyOp), pending(nativeOp)]));

  worker = await recoverySession();
  recovery = recoveryOf(worker);
  const resumed = await recovery.checkAgain(project.id);
  check('after the killed worker\'s confirmed exit a new session is established and takes up the same records',
    granted(worker) && resumed.state === 'succeeded' && resumed.result.native_pass === 'ran' && resumed.result.operations === 2
    && resumed.result.in_progress === 0, json(resumed.result));

  console.log('== historical reconciliation only through an explicit acceptance');
  const plainReconcile = await recovery.reconcile(project.id, legacyOp);
  check('a plain reconciliation of the historical record is refused and nothing is scanned',
    plainReconcile.request.refused === true && plainReconcile.scan === null
    && /explicit acceptance/.test(plainReconcile.request.result.reason), plainReconcile.request.result?.reason);
  const obligations = await recovery.obligations(project.id, legacyOp, 'accept');
  check('the acceptance names both protected paths of the historical record',
    json(sorted(obligations.obligations, (o) => o[2]))
      === json([['unreconciled', ordinal['out/a-wm.png'], 'out/a-wm.png'], ['unreconciled', ordinal['shared.png'], 'shared.png']]),
    json(obligations.obligations));
  const forged = await recovery.acceptCurrentSituation(project.id, legacyOp, { obligations: 'f'.repeat(32) });
  check('a confirmation of other obligations is refused before any scan',
    forged.request.refused === true && forged.scan === null && /changed/.test(forged.request.result.reason));

  const partial = await recovery.acceptCurrentSituation(project.id, legacyOp, { obligations: obligations.digest });
  check('the acceptance is scanned with the independent hold kept: shared.png held, out/a-wm.png reconciled',
    json(sorted(partial.scan?.coverage ?? [], (c) => c.path))
      === json([{ path: 'out/a-wm.png', coverage: 'reconciled' }, { path: 'shared.png', coverage: 'held' }]),
    json(partial.scan));
  check('native settlement releases only what the scan covered and accepts nothing',
    partial.settlement?.state === 'succeeded' && partial.settlement.result.released === 1
    && partial.settlement.result.requested === 2 && partial.settlement.result.outcome === null, json(partial.settlement));
  const released = await worker.jobRequest('job_release', { job_id: partial.request.jobId });
  check('the settled request\'s record is still the worker\'s and its release is accepted (idempotent)',
    released.state === 'succeeded' && released.result?.status === 'reconciliation', json(released));
  check('the historical record keeps its generation and the uncovered protection; the other hold stays',
    operation(legacyOp).phase === 'attention' && stamped() === original
    && byPath(legacyOp, 'out/a-wm.png')?.pending === 0 && byPath(legacyOp, 'shared.png')?.pending === 1
    && pending(legacyOp).every((item) => item.state === 'uncertain')
    && pending(nativeOp)[0].pending === 1, json([pending(legacyOp), pending(nativeOp)]));
  check('the catalogue reconciled out/a-wm.png and not the held shared.png',
    assets.findByProjectIdAndPath(project.id, 'out/a-wm.png')?.is_present === 1
    && !assets.findByProjectIdAndPath(project.id, 'shared.png'));
  const stale = await recovery.acceptCurrentSituation(project.id, legacyOp, { obligations: obligations.digest });
  check('the earlier confirmation is now stale and refused', stale.request.refused === true && stale.scan === null);

  const kept = await recovery.keep(project.id, nativeOp);
  check('keeping the independent native operation settles it and releases its hold',
    kept.state === 'succeeded' && kept.result.status === 'kept' && operation(nativeOp).outcome === 'kept'
    && pending(nativeOp)[0].pending === 0);
  const remaining = await recovery.obligations(project.id, legacyOp, 'accept');
  check('the obligations now name only the remaining path, under a new digest',
    json(remaining.obligations) === json([['unreconciled', ordinal['shared.png'], 'shared.png']])
    && remaining.digest !== obligations.digest, json(remaining.obligations));
  const accepted = await recovery.acceptCurrentSituation(project.id, legacyOp, { obligations: remaining.digest });
  check('the confirmed acceptance settles the historical record as accepted_unresolved',
    accepted.settlement?.result.outcome === 'accepted_unresolved' && accepted.settlement.result.released === 1
    && operation(legacyOp).outcome === 'accepted_unresolved', json(accepted.settlement));
  check('never restamped, never recorded as restored, and the catalogue reconciled shared.png',
    stamped() === original && pending(legacyOp).every((item) => item.state === 'uncertain' && item.pending === 0)
    && assets.findByProjectIdAndPath(project.id, 'shared.png')?.is_present === 1);

  console.log('== archived restrictions at dispatch');
  projectService.archive(project.id);
  const archivedCheck = await recovery.checkAgain(project.id);
  check('Check again on the archived project withholds the native pass',
    archivedCheck.state === 'succeeded' && archivedCheck.result.native_pass === 'withheld_archived');
  const archivedDispose = await recovery.dispose(project.id, nativeOp, { ordinal: 0, mode: 'file' });
  check('a disposal on the archived project is refused at dispatch',
    archivedDispose.refused === true && /archived/.test(archivedDispose.result.reason), json(archivedDispose));
  const history = await recovery.view(project.id);
  check('both settled records are resolved notices with only acknowledgement offered',
    history.entries.length === 2 && history.entries.every((e) => e.standing === 'resolved' && json(e.actions) === '["acknowledge"]'));
  const acknowledged = [await recovery.acknowledge(project.id, legacyOp), await recovery.acknowledge(project.id, nativeOp)];
  check('resolved history is acknowledged on the archived project, records only',
    acknowledged.every((a) => a.result?.status === 'acknowledged') && operation(legacyOp).acknowledged_at !== null
    && (await recovery.view(project.id)).entries.length === 0);

  const closed = await worker.close();
  check('the recovery session exits after closing its database connection',
    closed.code === 0 && /native database closed/.test(worker.diagnostics().stderr), json(closed));
  check('the database passes the integrity check', db.pragma('integrity_check', { simple: true }) === 'ok');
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
console.log(`RECOVERY QUALIFICATION RESULT ${failures === 0 ? 'PASS' : 'FAIL'}`);
// A failure can leave a worker connection open, which would keep the process
// (and its container) alive indefinitely.
process.exit(failures === 0 ? 0 : 1);
