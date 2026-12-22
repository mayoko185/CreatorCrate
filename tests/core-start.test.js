// The one operational startup contract: `pnpm start` and `pnpm dev` become
// CreatorCrate Core with a resolved configuration, and the web process
// refuses to start without Core before it touches the installation. Actual
// Core execution is qualified on Linux (tests/native-qualification).
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import { StartError, checkCore, checkFiles, resolveStart } from '../scripts/start.js';

const ROOT = fileURLToPath(new URL('../', import.meta.url));
const LINUX = { platform: 'linux', arch: 'x64', root: '/srv/creator crate', node: '/usr/local/bin/node' };
const roots = [];
function tempRoot() {
  const dir = fs.mkdtempSync(path.join(process.env.TEMP || os.tmpdir(), 'cc-core-start-'));
  roots.push(dir);
  return dir;
}
afterEach(() => {
  for (const dir of roots.splice(0)) fs.rmSync(dir, { recursive: true, force: true });
});

describe('resolving the Core command', () => {
  it('runs Core in Docker\'s argument order with absolute paths', () => {
    const start = resolveStart('start', {}, LINUX);
    const at = (...parts) => path.join(LINUX.root, ...parts);
    expect(start.args).toEqual([
      start.core, '--serve', '/usr/local/bin/node',
      at('src', 'server.js'), at('src', 'native', 'codec-adapter.js'), at('migrations'),
    ]);
    expect(start.core).toBe(path.join(ROOT, 'native', 'bin', 'creatorcrate-native-worker'));
  });

  it('lets the command choose the environment', () => {
    expect(resolveStart('start', { NODE_ENV: 'development' }, LINUX).env.NODE_ENV).toBe('production');
    expect(resolveStart('dev', { NODE_ENV: 'production' }, LINUX).env.NODE_ENV).toBe('development');
  });

  it('gives Core absolute locations and canonical settings, and keeps everything else', () => {
    const { env } = resolveStart('start', {
      APP_DATA_ROOT: './data/app', PROJECTS_ROOT: 'data/projects', DATABASE_PATH: '', SESSION_TTL_HOURS: '12.0',
      BACKUP_RETENTION_COUNT: '', PORT: '4000', RELEASE_NOTIFICATIONS_NTFY_TOPIC: 'topic',
    }, LINUX);
    expect(env).toMatchObject({
      APP_DATA_ROOT: path.resolve('data/app'),
      PROJECTS_ROOT: path.resolve('data/projects'),
      DATABASE_PATH: path.resolve('data/app/creatorcrate.db'),
      SESSION_TTL_HOURS: '12',
      BACKUP_RETENTION_COUNT: '10',
      PORT: '4000',
      RELEASE_NOTIFICATIONS_NTFY_TOPIC: 'topic',
    });
    expect(resolveStart('start', { BACKUP_RETENTION_COUNT: '0' }, LINUX).env.BACKUP_RETENTION_COUNT).toBe('0');
  });

  it('refuses an unknown command, another platform and an unusable configuration', () => {
    const refusal = (...args) => {
      try { resolveStart(...args); } catch (err) { expect(err).toBeInstanceOf(StartError); return err; }
      throw new Error('not refused');
    };
    for (const mode of [undefined, 'serve', 'toString']) expect(refusal(mode, {}, LINUX).status).toBe(2);
    expect(refusal('start', {}, { ...LINUX, platform: 'win32' }).message).toMatch(/Linux AMD64.*Docker/);
    expect(refusal('start', {}, { ...LINUX, arch: 'arm64' }).message).toMatch(/Linux AMD64/);
    expect(refusal('start', { PORT: 'x' }, LINUX).message).toMatch(/^Configuration error: Invalid PORT/);
    expect(refusal('start', { APP_DATA_ROOT: 'C:\\data\\app' }, LINUX).message).toMatch(/APP_DATA_ROOT is a Windows path/);
    expect(refusal('start', { PROJECTS_ROOT: '\\\\nas\\art' }, LINUX).message).toMatch(/PROJECTS_ROOT is a Windows path/);
    for (const name of ['CREATORCRATE_NATIVE_CHANNEL_FD', 'CREATORCRATE_NATIVE_GENERATION']) {
      expect(refusal('start', { [name]: '' }, LINUX).message).toContain(name);
    }
  });
});

describe('checks before anything is owned', () => {
  it('refuses an absent, irregular or unrunnable Core', () => {
    const dir = tempRoot();
    const file = path.join(dir, 'core');
    expect(() => checkCore(file)).toThrow(/CreatorCrate Core is required.*ENOENT/);
    expect(() => checkCore(dir)).toThrow(/not a regular file/);
    fs.writeFileSync(file, '', { mode: 0o755 });
    expect(() => checkCore(file, { run: () => ({ error: Object.assign(new Error('x'), { code: 'ENOEXEC' }) }) })).toThrow(/cannot run here \(ENOEXEC\)/);
    expect(() => checkCore(file, { run: () => ({ status: 1 }) })).toThrow(/exit status 1/);
    expect(() => checkCore(file, { run: () => ({ status: 0 }) })).not.toThrow();
  });

  it('refuses unusable project storage, an incomplete installation and unbuilt production assets', () => {
    const dir = tempRoot();
    const file = path.join(dir, 'file');
    fs.writeFileSync(file, '');
    const start = (config, files = [file]) => ({ config: { projectsRoot: dir, nodeEnv: 'development', ...config }, args: ['', '', '', ...files] });
    const loadManifest = () => { throw new Error('manifest is missing. Run pnpm build'); };
    expect(() => checkFiles(start({ projectsRoot: path.join(dir, 'absent') }))).toThrow(/PROJECTS_ROOT.*ENOENT/);
    expect(() => checkFiles(start({ projectsRoot: file }))).toThrow(/not a directory/);
    expect(() => checkFiles(start({}, [path.join(dir, 'server.js')]))).toThrow(/Incomplete CreatorCrate installation/);
    expect(() => checkFiles(start({ nodeEnv: 'production' }), { loadManifest })).toThrow(/Run pnpm build/);
    expect(() => checkFiles(start({}), { loadManifest })).not.toThrow();
    expect(fs.readdirSync(dir)).toEqual(['file']);
  });
});

describe('starting the web process without Core', () => {
  // Every start leaves an installation without the channel exactly as it was.
  function direct(channel) {
    const dir = tempRoot();
    const appData = path.join(dir, 'app');
    const projects = path.join(dir, 'projects');
    fs.mkdirSync(appData);
    fs.mkdirSync(projects);
    const env = {
      ...process.env, NODE_ENV: 'production', PORT: '39999', APP_DATA_ROOT: appData, PROJECTS_ROOT: projects,
      DATABASE_PATH: path.join(appData, 'creatorcrate.db'),
    };
    delete env.CREATORCRATE_NATIVE_CHANNEL_FD;
    if (channel !== undefined) env.CREATORCRATE_NATIVE_CHANNEL_FD = channel;
    const result = spawnSync(process.execPath, ['src/server.js'], { cwd: ROOT, env, encoding: 'utf8', timeout: 30_000 });
    return { ...result, left: [...fs.readdirSync(appData), ...fs.readdirSync(projects)] };
  }

  it.each([
    ['no channel', undefined, /CreatorCrate Core is required/],
    ['an empty channel', '', /does not name a channel descriptor/],
    ['a malformed channel', '4x', /does not name a channel descriptor/],
    ['a standard stream as the channel', '2', /not a channel descriptor/],
    ['a descriptor that is not open', '987', /Native host error/],
  ])('refuses %s before anything is written', (_name, channel, message) => {
    const { status, stderr, stdout, left } = direct(channel);
    expect(stderr).toMatch(message);
    expect(status).toBe(1);
    expect(stdout).not.toMatch(/listening/);
    expect(left).toEqual([]);
  }, 60_000);
});

it('offers no package command that starts the web process or an outgoing operator tool', () => {
  const { scripts } = JSON.parse(fs.readFileSync(path.join(ROOT, 'package.json'), 'utf8'));
  expect(scripts.start).toBe('node scripts/start.js start');
  expect(scripts.dev).toBe('node scripts/start.js dev');
  expect(Object.keys(scripts).filter((name) => name.startsWith('auth:'))).toEqual([]);
  expect(Object.values(scripts).filter((command) => command.includes('server.js'))).toEqual([]);
});
