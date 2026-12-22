#!/usr/bin/env node
// Local Linux entrypoint of `pnpm start` and `pnpm dev`. It resolves the
// configuration CreatorCrate Core needs, checks what can be checked before
// anything is owned, and then replaces this process with Core
// (`creatorcrate-native-worker --serve`), which owns the installation and
// launches the Node.js web frontend. The replacement keeps the process ID,
// the terminal and the standard streams, so signals and the exit status are
// Core's own: nothing here supervises, retries or falls back. The Docker
// image runs the same Core command directly and does not use this script.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { VITE_ENTRY_KEY, createAssetManifest } from '../src/asset-manifest.js';
import { ConfigError, createConfig } from '../src/config.js';
import { NATIVE_CHANNEL_VARIABLE, NATIVE_GENERATION_VARIABLE, bundledWorkerPath } from '../src/native/worker-supervisor.js';

const REPOSITORY_ROOT = fileURLToPath(new URL('../', import.meta.url));

// The command chooses the environment, so a NODE_ENV left in .env cannot make
// `pnpm start` serve development assets or the reverse.
export const START_MODES = Object.freeze({ start: 'production', dev: 'development' });

const PATH_VARIABLES = ['APP_DATA_ROOT', 'DATABASE_PATH', 'PROJECTS_ROOT'];
const BUILD_INFO_TIMEOUT_MS = 10_000;

export class StartError extends Error {
  constructor(message, { status = 1 } = {}) {
    super(message);
    this.name = 'StartError';
    this.status = status;
  }
}

/**
 * The Core command and environment for `mode`, from the environment `env`.
 * Relative locations resolve against the working directory, which `main` sets
 * to the repository. Throws `StartError`; reads and changes nothing.
 */
export function resolveStart(mode, env, {
  platform = process.platform, arch = process.arch, root = REPOSITORY_ROOT, node = process.execPath,
} = {}) {
  if (!Object.hasOwn(START_MODES, mode ?? '')) {
    throw new StartError('usage: node scripts/start.js start|dev', { status: 2 });
  }
  if (platform !== 'linux' || arch !== 'x64') {
    throw new StartError(
      `CreatorCrate Core runs on Linux AMD64 (this is ${platform} ${arch}). `
      + 'Use Docker here: docker compose up -d. See docs/native/DEPLOYMENT.md.',
    );
  }
  // Core alone names these for the frontend it launches.
  for (const name of [NATIVE_CHANNEL_VARIABLE, NATIVE_GENERATION_VARIABLE]) {
    if (env[name] !== undefined) throw new StartError(`${name} is set by CreatorCrate Core only; remove it from the environment.`);
  }
  // On Linux such a value is a relative name, which would create a new
  // installation in an unintended directory.
  for (const name of PATH_VARIABLES) {
    if (/^(?:[A-Za-z]:[\\/]|\\\\)/.test(env[name] ?? '')) throw new StartError(`${name} is a Windows path; CreatorCrate Core needs a Linux path.`);
  }
  let config;
  try {
    config = createConfig({ ...env, NODE_ENV: START_MODES[mode] });
  } catch (err) {
    if (err instanceof ConfigError) throw new StartError(`Configuration error: ${err.message}`);
    throw err;
  }
  const core = bundledWorkerPath(platform);
  return {
    config,
    core,
    args: [
      core, '--serve', node,
      path.join(root, 'src', 'server.js'),
      path.join(root, 'src', 'native', 'codec-adapter.js'),
      path.join(root, 'migrations'),
    ],
    env: {
      ...env,
      NODE_ENV: config.nodeEnv,
      APP_DATA_ROOT: config.appDataRoot,
      DATABASE_PATH: config.databasePath,
      PROJECTS_ROOT: config.projectsRoot,
      // Core accepts only the canonical forms of these.
      SESSION_TTL_HOURS: String(config.auth.sessionTtlHours),
      BACKUP_RETENTION_COUNT: String(config.backupRetentionCount),
    },
  };
}

/** Refuses a Core executable that is absent or cannot run here. */
export function checkCore(core, { run = spawnSync } = {}) {
  let stat;
  try {
    stat = fs.statSync(core);
    fs.accessSync(core, fs.constants.X_OK);
  } catch (err) {
    throw new StartError(
      `CreatorCrate Core is required and is not usable at ${core} (${err.code}). `
      + 'Install the matching executable as described in docs/native/DEPLOYMENT.md (Direct installation).',
    );
  }
  if (!stat.isFile()) throw new StartError(`CreatorCrate Core at ${core} is not a regular file.`);
  // A failed process replacement aborts Node.js, so an executable of another
  // platform or a damaged one is found here instead.
  const info = run(core, ['--build-info'], { timeout: BUILD_INFO_TIMEOUT_MS, stdio: 'ignore' });
  if (info.error || info.status !== 0) {
    throw new StartError(`CreatorCrate Core at ${core} cannot run here (${info.error?.code ?? info.signal ?? `exit status ${info.status}`}).`);
  }
}

/** Refuses locations and build output Core or its frontend would fail on. */
export function checkFiles({ config, args }, { loadManifest = createAssetManifest } = {}) {
  let projects;
  try {
    projects = fs.statSync(config.projectsRoot);
  } catch (err) {
    throw new StartError(`PROJECTS_ROOT "${config.projectsRoot}" is not accessible (${err.code}). Create or mount it first.`);
  }
  if (!projects.isDirectory()) throw new StartError(`PROJECTS_ROOT "${config.projectsRoot}" is not a directory.`);
  for (const file of args.slice(3)) {
    if (!fs.existsSync(file)) throw new StartError(`Incomplete CreatorCrate installation: ${file} is missing.`);
  }
  if (config.nodeEnv === 'production') {
    try {
      loadManifest({ requiredEntries: [VITE_ENTRY_KEY] });
    } catch (err) {
      throw new StartError(`Production assets are not usable: ${err.message}`);
    }
  }
}

// Native packages installed on another platform resolve but do not load.
async function checkDependencies(nodeEnv) {
  try {
    const { default: Database } = await import('better-sqlite3');
    new Database(':memory:').close();
    await import('sharp');
    if (nodeEnv === 'development') import.meta.resolve('vite');
  } catch (err) {
    throw new StartError(`Dependencies are missing or were installed for another platform; run pnpm install here. (${String(err.message).split('\n')[0]})`);
  }
}

async function loadEnvironmentFile() {
  let dotenv;
  try {
    ({ default: dotenv } = await import('dotenv'));
  } catch {
    throw new StartError('Dependencies are missing; run pnpm install.');
  }
  // Variables already in the environment take precedence.
  dotenv.config({ path: path.join(REPOSITORY_ROOT, '.env'), quiet: true });
}

async function main() {
  process.chdir(REPOSITORY_ROOT);
  await loadEnvironmentFile();
  const start = resolveStart(process.argv.length === 3 ? process.argv[2] : undefined, process.env);
  checkCore(start.core);
  checkFiles(start);
  await checkDependencies(start.config.nodeEnv);
  // Nothing may be written to stdout or stderr before this point on success:
  // Node.js would make a shared stream nonblocking for Core.
  process.execve(start.core, start.args, start.env);
}

if (process.argv[1] && import.meta.url === pathToFileURL(fs.realpathSync(process.argv[1])).href) {
  main().catch((err) => {
    console.error(err instanceof StartError ? `CreatorCrate did not start: ${err.message}` : err);
    process.exit(err instanceof StartError ? err.status : 1);
  });
}
