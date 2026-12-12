// Isolated manual acceptance of native Recovery Details and native Archive,
// run by `bash tests/native-qualification/recovery-acceptance.sh start` inside
// a disposable container of the production `runtime` image as its runtime
// user:
//
//   node /probe/recovery-acceptance.mjs /schema/effects.sql
//
// On a fresh data directory (the run's ext4 image) it creates a disposable
// database with the candidate native schema and a few representative
// projects, each holding the legacy processing recovery records an earlier
// version would have left (see FIXTURE below), adopts them with the real
// native transfer and seeds one independent native hold, plus one project of
// images to archive. It then serves the ordinary application, built by the
// ordinary application context, with one addition: the acceptance
// composition over one worker session of the production composition (every
// job gated). Its native recovery client and native processing client share
// the application's project coordination, ownership verification, pending-path
// reader, registration receipts and scanner, so Recovery Details presents
// native recovery and the processing routes submit to the worker: Archive
// natively, Conversion and Workflow Prompt as legacy-body jobs; Watermark and
// Rename are not offered. Ordinary startup (src/server.js) never composes it.
//
// Setup also runs the automatic part of an upgrade where the brief calls for
// it: the recovery pass of the "Upgraded history" project, so its adopted
// Workflow Prompt records are already settled history, and of the "Storage
// unavailable" project before its folder is moved away. Prints one line
// "RECOVERY ACCEPTANCE READY" once it serves requests.
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import readline from 'node:readline';
import { spawn } from 'node:child_process';
import { createRequire } from 'node:module';
import { createConfig } from '/app/src/config.js';
import { openDatabase, closeDatabase, runMigrations } from '/app/src/db.js';
import { ensurePreviewRoot } from '/app/src/storage/path-manager.js';
import { ensureAuthEnablement } from '/app/src/auth/auth-state.js';
import { createApplicationContext } from '/app/src/app-context.js';
import { createApplicationRequestHandler, loadProductionAssetManifest } from '/app/src/server.js';
import { resolveAssetMode } from '/app/src/app.js';
import { BackupError, createBackupService } from '/app/src/services/backup-service.js';
import { readCreationGeneration } from '/app/src/data/creation-operation-repository.js';
import { createProjectRepository } from '/app/src/data/project-repository.js';
import { createProjectDirectoryOwnershipRepository } from '/app/src/data/project-directory-ownership-repository.js';
import { createProjectDirectoryOwnershipVerifier } from '/app/src/services/project-directory-ownership.js';
import { createProjectOwnershipMarker, generateProjectOwnershipToken } from '/app/src/storage/project-ownership-marker.js';
import { formatProjectDirName } from '/app/src/storage/project-storage.js';
import { createNativePendingPaths } from '/app/src/native/pending-paths.js';
import { createNativeProcessingClient } from '/app/src/native/processing-client.js';
import { createNativeRecovery } from '/app/src/native/recovery.js';
import { attemptRegistration, createRegistrationReceipts } from '/app/src/native/registration-receipts.js';
import { bundledWorkerPath, startNativeWorker } from '/app/src/native/worker-supervisor.js';

const [candidateSql] = process.argv.slice(2);
const config = createConfig();
const DATA = path.dirname(config.appDataRoot);
// Where the "Storage unavailable" project's folder is moved: outside the
// projects root, so its recorded location no longer answers.
const OFFLINE = path.join(DATA, 'offline');
const WORKER = bundledWorkerPath();
// The production composition's root label.
const ROOT_LABEL = 'projects';
const BEFORE = '2026-11-20T10:00:00.000Z';
const FROZEN_AT = '2026-11-30T00:00:00.000Z';
const WATERMARK = '.creatorcrate-watermark-staging';
const CONVERT = '.creatorcrate-convert-staging';
const PROMPTS = '.creatorcrate-workflow-prompts-staging';
const staged = (token, name) => `${token.toString(16).padStart(2, '0').repeat(8)}.${name}`;
const json = (value) => JSON.stringify(value);
// The application's own image library, resolved from the application.
const sharp = createRequire('/app/package.json')('sharp');

// ─── Fixture: legacy records as the Node.js writers leave them ──────────

let tiny;
async function image(dir, relative, color) {
  tiny ??= {};
  tiny[color] ??= await sharp({ create: { width: 16, height: 16, channels: 3, background: color } }).png().toBuffer();
  file(dir, relative, tiny[color]);
}

function file(dir, relative, content) {
  const target = path.join(dir, ...relative.split('/'));
  fs.mkdirSync(path.dirname(target), { recursive: true });
  fs.writeFileSync(target, content);
}

function createProject(db, title, slug) {
  const projects = createProjectRepository(db);
  let project = projects.create({ title, slug, description: '', notes: '', status: 'planned', projectType: 'images' });
  const dirName = formatProjectDirName(project.id, project.slug);
  const dir = path.join(config.projectsRoot, dirName);
  fs.mkdirSync(dir);
  project = projects.setProjectDir(project.id, dirName);
  const ownership = createProjectDirectoryOwnershipRepository(db);
  const token = generateProjectOwnershipToken();
  ownership.createPending(project.id, token);
  createProjectOwnershipMarker(dir, token);
  ownership.markBound(project.id, token);
  return { id: project.id, title, dir, dirName };
}

function group(db, project, operation, checkpoint = null) {
  const id = crypto.randomUUID();
  db.prepare(`INSERT INTO processing_recovery_mutation_groups
      (group_id, project_id, operation, run_id, item_key, checkpoint, checkpoint_at, created_at, updated_at)
    VALUES (?, ?, ?, ?, 'asset:1', ?, ?, ?, ?)`)
    .run(id, project.id, operation, crypto.randomUUID(), checkpoint, checkpoint ? BEFORE : null, BEFORE, BEFORE);
  return id;
}

/**
 * An evidence row. `identity` is `of` (the file now at the artifact path, as
 * CreatorCrate would have recorded the copy it created), `foreign` (an
 * identity no file here has) or `none`.
 */
function evidence(db, project, groupId, {
  role, reason, artifact, source = null, destination = null, size = null, identity = 'none', lifecycle, observation = 'unchecked',
}) {
  let dev = null;
  let ino = null;
  if (identity === 'of') {
    const stats = fs.statSync(path.join(project.dir, ...artifact.split('/')), { bigint: true });
    dev = String(stats.dev);
    ino = String(stats.ino);
  } else if (identity === 'foreign') {
    dev = '2049';
    ino = '918273';
  }
  db.prepare(`INSERT INTO processing_recovery_evidence
      (evidence_id, project_id, mutation_group_id, asset_id, artifact_role, retention_reason, artifact_path,
       source_path, destination_path, identity_dev, identity_ino, identity_birthtime_ns, expected_size,
       expected_sha256, lifecycle, observation, observed_at, created_at, updated_at)
    VALUES (?, ?, ?, NULL, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, ?, ?, ?, ?, ?)`)
    .run(crypto.randomUUID(), project.id, groupId, role, reason, artifact, source, destination, dev, ino,
      size, size === null ? null : 'a'.repeat(64), lifecycle, observation,
      observation === 'unchecked' ? null : BEFORE, BEFORE, BEFORE);
}

// The historical Workflow Prompt pattern of the production backup: a stage
// output and an original backup, both dispensable and already missing, kept
// by a manual scan, with no gate and no checkpoint.
function workflowPromptHistory(db, project, token) {
  const id = group(db, project, 'workflow-prompt');
  for (const [role, name] of [['stage-output', '0.png'], ['original-backup', '0.original']]) {
    evidence(db, project, id, {
      role, reason: 'manual-scan-artifact-missing', artifact: `${PROMPTS}/${staged(token, name)}`,
      source: 'art/prompted.png', destination: 'art/prompted.png', size: 3, identity: 'foreign',
      lifecycle: 'dispensable', observation: 'missing',
    });
  }
}

// A recovery-critical original that could not be put back, its source name now free.
function unrestoredOriginal(db, project, token, source) {
  const id = group(db, project, 'watermark', 'unlink');
  const original = `${WATERMARK}/${staged(token, '0.original')}`;
  file(project.dir, original, 'original bytes');
  file(project.dir, `${source.replace(/\.png$/, '')}-watermarked.png`, 'watermarked output');
  evidence(db, project, id, {
    role: 'staged-original', reason: 'watermark-source-restoration-failed', artifact: original,
    source, size: 14, identity: 'of', lifecycle: 'recovery-critical', observation: 'present',
  });
  evidence(db, project, id, {
    role: 'published-output', reason: 'watermark-committed', artifact: `${source.replace(/\.png$/, '')}-watermarked.png`,
    source, destination: `${source.replace(/\.png$/, '')}-watermarked.png`, identity: 'of',
    lifecycle: 'dispensable', observation: 'present',
  });
}

async function seed(db) {
  const projects = {};

  // A. Upgraded history: settles as legacy_resolved once the copies are
  // confirmed absent (setup runs that pass).
  const a = createProject(db, 'A · Upgraded history', 'a-upgraded-history');
  await image(a.dir, 'art/cover.png', '#4a7bd0');
  workflowPromptHistory(db, a, 0x11);
  projects.history = a;

  // B. Ordinary cleanup: a verified dispensable copy Check again removes,
  // and one whose size no longer matches, which stays as leftover residue.
  const b = createProject(db, 'B · Ordinary cleanup', 'b-ordinary-cleanup');
  await image(b.dir, 'art/b.png', '#3a9d5d');
  const clean = group(db, b, 'watermark');
  const removable = `${WATERMARK}/${staged(0x21, '0.output')}`;
  file(b.dir, removable, 'out');
  evidence(db, b, clean, {
    role: 'stage-output', reason: 'watermark-committed', artifact: removable, source: 'art/b.png', destination: 'art/b.png',
    size: 3, identity: 'of', lifecycle: 'dispensable', observation: 'present',
  });
  const residue = group(db, b, 'watermark');
  const resized = `${WATERMARK}/${staged(0x22, '0.output')}`;
  file(b.dir, resized, 'longer than recorded');
  evidence(db, b, residue, {
    role: 'stage-output', reason: 'watermark-cleanup-residue', artifact: resized, source: 'art/b.png', destination: 'art/b.png',
    size: 3, identity: 'of', lifecycle: 'dispensable', observation: 'unchecked',
  });
  projects.cleanup = b;

  // C. Unresolved: a destination conflict (the backed-up archive's place is
  // occupied again) and recovery-critical data confirmed missing.
  const c = createProject(db, 'C · Unresolved recovery', 'c-unresolved');
  const conflict = group(db, c, 'archive', 'replace');
  const backup = `${WATERMARK}/${staged(0x31, 'archive-0.destination')}`;
  const stage = `${WATERMARK}/${staged(0x31, 'archive-0.cbz')}`;
  file(c.dir, backup, 'old book');
  file(c.dir, stage, 'new bo');
  file(c.dir, 'out/book.cbz', 'someone else\'s book');
  evidence(db, c, conflict, {
    role: 'destination-backup', reason: 'archive-restoration-failed', artifact: backup,
    source: 'out/book.cbz', destination: 'out/book.cbz', size: 8, identity: 'of', lifecycle: 'recovery-critical', observation: 'present',
  });
  evidence(db, c, conflict, {
    role: 'archive-stage', reason: 'archive-publication-pending', artifact: stage,
    destination: 'out/book.cbz', size: 6, identity: 'of', lifecycle: 'intent',
  });
  const missing = group(db, c, 'convert');
  await image(c.dir, 'art/e.webp', '#b35c3c');
  evidence(db, c, missing, {
    role: 'original-backup', reason: 'conversion-publication-pending', artifact: `${CONVERT}/${staged(0x32, '0.source')}`,
    source: 'art/e.png', destination: 'art/e.webp', size: 4, identity: 'foreign', lifecycle: 'intent',
  });
  evidence(db, c, missing, {
    role: 'mystery', reason: 'conversion-publication-pending', artifact: 'elsewhere/f.png', lifecycle: 'intent',
  });
  projects.unresolved = c;

  // D. Reconciliation: an original Check again puts back, whose public
  // paths then await a rescan, one of them also held by an independent
  // native operation; and a checkpoint naming no validated path, which
  // restricts processing until the project's current files are accepted.
  const d = createProject(db, 'D · Reconciliation', 'd-reconciliation');
  await image(d.dir, 'art/other.png', '#7a4ab0');
  unrestoredOriginal(db, d, 0x41, 'art/d.png');
  const unvalidated = group(db, d, 'workflow-prompt', 'replace');
  await image(d.dir, 'art/x.png', '#c0a030');
  evidence(db, d, unvalidated, {
    role: 'mystery', reason: 'publication-pending', artifact: 'art/x.png', source: 'art/x.png', lifecycle: 'intent',
  });
  projects.reconciliation = d;

  // E. Targeted disposal: a verified recovery-critical candidate, and two
  // copies whose occupant is not the recorded file.
  const e = createProject(db, 'E · Recovery copies', 'e-recovery-copies');
  await image(e.dir, 'art/a.png', '#2f8f9d');
  const copies = group(db, e, 'watermark');
  const names = ['0.output', '1.output', '2.output'].map((name) => `${WATERMARK}/${staged(0x50, name)}`);
  names.forEach((name) => file(e.dir, name, 'abc'));
  for (const [index, target, reason, lifecycle, identity] of [
    [0, 'art/a.png', 'watermark-public-created-unclaimed', 'recovery-critical', 'of'],
    [1, 'art/b.png', 'watermark-publication-pending', 'intent', 'foreign'],
    [2, 'art/c.png', 'watermark-public-created-unclaimed', 'recovery-critical', 'foreign'],
  ]) {
    evidence(db, e, copies, {
      role: 'stage-output', reason, artifact: names[index], source: target, destination: target,
      size: 3, identity, lifecycle, observation: 'present',
    });
  }
  projects.copies = e;

  // F. Archived: history Check again may settle while only observing, and
  // an original that may not be put back while archived.
  const f = createProject(db, 'F · Archived', 'f-archived');
  await image(f.dir, 'art/f.png', '#8d8d8d');
  workflowPromptHistory(db, f, 0x61);
  unrestoredOriginal(db, f, 0x62, 'art/g.png');
  projects.archived = f;

  // F. Storage unavailable: settled history (setup runs its pass) and an
  // original awaiting recovery, then the folder moves away.
  const u = createProject(db, 'F · Storage unavailable', 'f-storage-unavailable');
  await image(u.dir, 'art/u.png', '#5d5d9d');
  workflowPromptHistory(db, u, 0x71);
  unrestoredOriginal(db, u, 0x72, 'art/v.png');
  projects.offline = u;
  return projects;
}

// The native effect adapter (`--qualify-effects`), as recovery-qualify.mjs
// drives it: one generation-guarded Store transaction per command.
async function effects(dbPath, generation, commands) {
  const child = spawn(WORKER, ['--qualify-effects', dbPath, generation], { stdio: ['pipe', 'pipe', 'inherit'] });
  const lines = readline.createInterface({ input: child.stdout });
  const replies = [];
  const done = new Promise((resolve) => { child.on('exit', resolve); });
  lines.on('line', (line) => replies.push(JSON.parse(line)));
  for (const command of commands) child.stdin.write(`${command}\n`);
  child.stdin.end();
  const code = await done;
  // The first line reports the opened store, the last its closure.
  const answers = replies.slice(1, 1 + commands.length);
  if (code !== 0 || answers.length !== commands.length || answers.some((answer) => answer.ok !== true)) {
    throw new Error(`the native effect adapter failed (${code}): ${json(replies)}`);
  }
  return answers;
}

// ─── Composition ─────────────────────────────────────────────────────────

/**
 * The acceptance composition `createApp` takes as
 * `nativeRecoveryComposition`: the pending-path reader its scanner and asset
 * processing use, the one native recovery client and the one native
 * processing client of the graph, both attempting registration rounds through
 * the graph's receipts and domain registration. The worker session belongs to
 * this database and generation, so a graph rebuilt for another database
 * (Restore) or a second graph (an authentication change) is refused rather
 * than given clients of its own.
 */
function acceptanceComposition(db, worker, generation) {
  let registration = null;
  const verifierFor = ({ projectDirectoryOwnershipRepository, projectsRoot }) => createProjectDirectoryOwnershipVerifier({
    ownershipRepository: projectDirectoryOwnershipRepository, projectsRoot,
  });
  const ownGraph = (graphDb, built) => {
    if (graphDb !== db || built) {
      throw new Error('The acceptance composition serves one application graph of its own database.');
    }
  };
  const registrationFor = ({ register }) => {
    if (!registration) {
      const receipts = createRegistrationReceipts(db);
      registration = (gate) => attemptRegistration(receipts, gate, register);
    }
    return registration;
  };
  const composition = {
    recovery: null,
    processing: null,
    pendingPaths: createNativePendingPaths(db, { rootLabel: ROOT_LABEL }),
    createRecovery(collaborators) {
      ownGraph(collaborators.db, composition.recovery);
      composition.recovery = createNativeRecovery({
        worker,
        generation,
        projects: collaborators.projects,
        projectOperationCoordinator: collaborators.projectOperationCoordinator,
        ownershipVerifier: verifierFor(collaborators),
        scanner: collaborators.scanner,
        pendingPaths: composition.pendingPaths,
        registration: registrationFor(collaborators),
      });
      return composition.recovery;
    },
    createProcessing(collaborators) {
      ownGraph(collaborators.db, composition.processing);
      composition.processing = createNativeProcessingClient({
        worker,
        projects: collaborators.projects,
        projectOperationCoordinator: collaborators.projectOperationCoordinator,
        ownershipVerifier: verifierFor(collaborators),
        registration: registrationFor(collaborators),
        applicationLogger: collaborators.applicationLogger,
      });
      return composition.processing;
    },
  };
  return composition;
}

// A project of images to archive, created as the application creates one
// (its default categories included), with a few images in its Final category folder.
async function archiveProject(projectService) {
  const created = projectService.create({
    title: 'G · Archive', description: '', notes: '', status: 'tbd', priority: 'normal',
    plannedDate: null, publishedDate: null, patreonUrl: null,
  });
  const dir = path.join(config.projectsRoot, created.project_dir);
  const colors = ['#c94f4f', '#d99a3e', '#5f9e4f', '#3f7fbf', '#7f5fbf', '#bf5f9f'];
  for (const [index, color] of colors.entries()) {
    const bytes = await sharp({ create: { width: 640, height: 480, channels: 3, background: color } }).png().toBuffer();
    file(dir, `final/page-${String(index + 1).padStart(2, '0')}.png`, bytes);
  }
  return { id: created.id, title: created.title, dir, dirName: created.project_dir };
}

async function main() {
  for (const dir of [config.appDataRoot, config.projectsRoot, OFFLINE]) {
    fs.mkdirSync(dir, { recursive: true });
  }
  ensurePreviewRoot(config.previewRoot);
  const fresh = !fs.existsSync(config.databasePath);
  const db = openDatabase(config.databasePath);
  const migrationsDir = '/app/migrations';
  runMigrations(db, migrationsDir);
  let projects = null;
  const production = (generation) => ({
    database: { path: config.databasePath, generation }, projectsRoot: config.projectsRoot,
  });
  if (fresh) {
    db.exec(fs.readFileSync(candidateSql, 'utf8'));
    // The production composition binds its reserved workspace only for a
    // database without native operations, so one session binds it before the
    // legacy transfer and the seeded hold create any; later sessions reopen it
    // by its token.
    const binding = await startNativeWorker({ executable: WORKER, production: production(readCreationGeneration(db)) });
    await binding.close();
    projects = await seed(db);
    const original = readCreationGeneration(db);
    const [transfer] = await effects(config.databasePath, original, [`transfer ${ROOT_LABEL} ${FROZEN_AT}`]);
    console.log(`adopted ${transfer.adopted.length} legacy records: ${transfer.adopted.map((a) => a.disposition).join(', ')}`);
    const hold = crypto.randomBytes(16).toString('hex');
    await effects(config.databasePath, original, [
      `seed ${hold} ${projects.reconciliation.id} ${json({ items: [{ state: 'planned', path: 'art/d-watermarked.png' }] })}`,
    ]);
  }
  const generation = readCreationGeneration(db);
  // The production composition, with its reserved workspace beneath the projects root.
  const worker = await startNativeWorker({ executable: WORKER, requestTimeoutMs: 120_000, production: production(generation) });
  void worker.exited.then((exit) => console.log(`native worker exited: ${json(exit)}`));
  const composition = acceptanceComposition(db, worker, generation);

  // Restore checks only the legacy processing queue, which stays empty here
  // while the native worker holds this database: it is refused before it
  // touches the database, and the route keeps its failure handling.
  const backupService = {
    ...createBackupService({
      appDataRoot: config.appDataRoot, databasePath: config.databasePath, migrationsDir, retentionCount: config.backupRetentionCount,
    }),
    restoreBackup: async () => {
      throw new BackupError('Restore is unavailable in the native acceptance environment.');
    },
  };

  const { enabled, csrfPepper } = ensureAuthEnablement(config.appDataRoot);
  if (enabled) throw new Error('The recovery acceptance environment runs with authentication disabled.');
  const appContext = createApplicationContext({
    appName: config.appName,
    projectsRoot: config.projectsRoot,
    previewRoot: config.previewRoot,
    appOpts: {
      appDataRoot: config.appDataRoot,
      managedAssetRoot: config.managedAssetRoot,
      databasePath: config.databasePath,
      migrationsDir,
      backupService,
      backupRetentionCount: config.backupRetentionCount,
      maintenanceState: { active: false },
      authConfig: null,
      authSettings: config.auth,
      authState: { csrfPepper },
      assetManifest: config.nodeEnv === 'production' ? loadProductionAssetManifest() : undefined,
      assetMode: resolveAssetMode(config.nodeEnv),
      nativeRecoveryComposition: composition,
    },
  }, db);

  if (projects) {
    const { assetScanner, projectService } = appContext.app.locals;
    for (const project of Object.values(projects)) assetScanner.scanProjectAssets(project.id);
    // The automatic pass an upgrade runs, where the scenarios start from its result.
    for (const project of [projects.history, projects.offline]) {
      const checked = await composition.recovery.checkAgain(project.id);
      console.log(`setup pass of ${project.title}: ${json(checked.result)}`);
    }
    fs.renameSync(projects.offline.dir, path.join(OFFLINE, projects.offline.dirName));
    projectService.archive(projects.archived.id);
    projects.archive = await archiveProject(projectService);
    assetScanner.scanProjectAssets(projects.archive.id);
    for (const project of Object.values(projects)) console.log(`project ${project.id}: ${project.title}`);
  }

  const server = http.createServer(createApplicationRequestHandler(appContext));
  server.listen(config.port, () => console.log(`RECOVERY ACCEPTANCE READY port ${config.port}`));
  // Connected shutdown within one budget: queued jobs are cancelled and
  // running ones stopped, each settling, until the worker's deadline; its
  // report says whether the retirement completed and the exit was confirmed.
  const shutdown = async () => {
    server.close();
    const report = await composition.processing.shutdown().catch((error) => ({ complete: false, error: String(error) }));
    console.log(`native retirement: ${json(report)}`);
    closeDatabase(appContext.db);
    process.exit(report.complete ? 0 : 1);
  };
  process.on('SIGTERM', shutdown);
  process.on('SIGINT', shutdown);
}

main().catch((error) => {
  console.error(`recovery acceptance failed: ${error?.stack ?? error}`);
  if (error?.diagnostics !== undefined) console.error(`worker diagnostics: ${json(error.diagnostics)}`);
  if (error?.exit !== undefined) console.error(`worker exit: ${json(error.exit)}`);
  // A worker left open would keep the process, and its container, alive.
  process.exit(1);
});
