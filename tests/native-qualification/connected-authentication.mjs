// Qualification of the Rust-led deployment (NAA-R11-02-DEP-01 Option T2):
// the release worker's `--serve` entrypoint owns the installation,
// establishes the native authentication authority and launches this script
// as its covered frontend, which connects over the inherited protocol 3
// channel through the permanent supervisor and authentication client
// (src/native/worker-supervisor.js `connectNativeHost`,
// src/native/authentication-client.js). Every check runs across actual
// process boundaries: this driver, the native process and its frontend.
// The installation is prepared by the native test binary's ignored
// `connected::tests::deployment_site` in a disposable directory. Not
// activated by the application.
//
//   CREATORCRATE_AUTH_TEST_BINARY=<test binary> CREATORCRATE_CONNECTED_WORKER=<worker> \
//     node tests/native-qualification/connected-authentication.mjs
//
// Launched by the native process (CREATORCRATE_NATIVE_CHANNEL_FD set), the
// script is the frontend instead and runs CONNECTED_SCENARIO, reporting
// `FRONTEND <json>` lines on its stdout (the native process's).
//
// Driver checks: ordinary startup, readiness, login, resolution and a wrong
// password refused, the frontend's own end and release; a competing
// deployment refused while the first runs; governed stop on SIGTERM; the
// session surviving a restart; the native process killed while a frontend
// descendant holding the ownership survives (exclusion continues until it
// ends); an abnormal frontend exit; a frontend ignoring SIGTERM killed at the
// drain; a frontend that fails before connecting; an installation without
// established authentication refused unchanged with no frontend; and a
// process holding the application database refusing startup.
// Prints bounded JSON lines; exits 0 only when every check passed.
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const load = (p) => import(pathToFileURL(path.join(root, p)).href);
const { NATIVE_CHANNEL_VARIABLE, connectNativeHost } = await load('src/native/worker-supervisor.js');
const { authenticationClient } = await load('src/native/authentication-client.js');
const { WorkerErrorResponse } = await load('src/native/worker-protocol.js');

// The qualification site's operator (authentication/service_tests.rs).
const USERNAME = 'operator.one';
const PASSWORD = 'correct horse battery staple';
const bounded = (value) => JSON.stringify(value ?? null).slice(0, 600);
const delay = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); });

async function outcome(promise) {
  try {
    return await promise;
  } catch (err) {
    return { refused: err instanceof WorkerErrorResponse ? err.code : `${err.name}:${err.code ?? err.message}` };
  }
}

if (process.env[NATIVE_CHANNEL_VARIABLE] !== undefined) {
  try {
    await frontend(process.env.CONNECTED_SCENARIO ?? 'ordinary');
  } catch (err) {
    fs.writeSync(1, `FRONTEND ${JSON.stringify({ fatal: `${err.name}: ${err.code ?? ''} ${err.message}`.slice(0, 400) })}\n`);
    process.exit(1);
  }
} else {
  await driver();
}

// ---------------------------------------------------------------- frontend

async function frontend(scenario) {
  const report = (value) => { fs.writeSync(1, `FRONTEND ${JSON.stringify({ scenario, pid: process.pid, ...value })}\n`); };
  let connection;
  try {
    connection = await connectNativeHost({ startupTimeoutMs: 60_000, requestTimeoutMs: 60_000 });
  } catch (err) {
    report({ connected: false, error: `${err.code}: ${err.message}` });
    process.exit(1);
  }
  const client = authenticationClient(connection);
  const refusals = [];
  let standing;
  for (const until = Date.now() + 30_000; ;) {
    standing = await outcome(client.standing());
    if (standing.refused === undefined || Date.now() > until) break;
    refusals.push(standing.refused);
    await delay(5);
  }
  report({
    connected: true,
    capabilities: connection.identity?.capabilities,
    hosted: connection.hosted,
    refusals: [...new Set(refusals)],
    standing: standing.outcome,
    enabled: standing.enabled,
  });
  const closeAndExit = async (code) => {
    const closed = await outcome(connection.close());
    report({ closed: closed.refused === undefined, detail: closed.refused });
    process.exit(code);
  };
  switch (scenario) {
    case 'ordinary': {
      const login = await outcome(client.login({ username: USERNAME, password: PASSWORD, address: '192.0.2.1' }));
      const resolved = await outcome(client.lookup({ token: login.token }));
      const wrong = await outcome(client.login({ username: USERNAME, password: 'not the password', address: '192.0.2.1' }));
      report({ login: login.outcome, token: login.token, resolved: resolved.outcome, wrong: wrong.outcome ?? wrong.refused });
      await closeAndExit(0);
      break;
    }
    case 'persisted': {
      const token = process.env.CONNECTED_TOKEN;
      const persisted = await outcome(client.lookup({ token }));
      await outcome(client.logout({ token }));
      const gone = await outcome(client.lookup({ token }));
      report({ persisted: persisted.outcome, gone: gone.outcome });
      await closeAndExit(0);
      break;
    }
    case 'hold':
      process.on('SIGTERM', () => { closeAndExit(0); });
      report({ holding: true });
      break;
    case 'descendant': {
      // A descendant given the ownership description (descriptor 3) that
      // outlives this frontend.
      const child = spawn('sleep', ['4'], { stdio: ['ignore', 'ignore', 'ignore', 3] });
      process.on('SIGTERM', () => { closeAndExit(0); });
      report({ holding: true, descendant: child.pid });
      break;
    }
    case 'crash':
      report({ crashing: true });
      process.kill(process.pid, 'SIGKILL');
      break;
    case 'stubborn':
      process.on('SIGTERM', () => { report({ ignored: 'SIGTERM' }); });
      report({ holding: true });
      break;
    default:
      report({ error: `unknown scenario ${scenario}` });
      process.exit(2);
  }
  // Hold the event loop for the scenarios that wait to be stopped.
  setInterval(() => {}, 1 << 30);
}

// ------------------------------------------------------------------ driver

async function driver() {
  const testBinary = process.env.CREATORCRATE_AUTH_TEST_BINARY;
  const worker = process.env.CREATORCRATE_CONNECTED_WORKER;
  if (!testBinary || !worker) {
    console.error('usage: CREATORCRATE_AUTH_TEST_BINARY=<binary> CREATORCRATE_CONNECTED_WORKER=<worker> connected-authentication.mjs');
    process.exit(2);
  }
  let failed = 0;
  function check(name, ok, detail) {
    if (!ok) failed += 1;
    console.log(JSON.stringify({ check: name, ok: Boolean(ok), detail: ok ? undefined : bounded(detail) }));
  }

  const prepared = spawnSync(testBinary, ['connected::tests::deployment_site', '--exact', '--ignored', '--nocapture', '--test-threads', '1'], {
    encoding: 'utf8', timeout: 120_000,
  });
  const described = /DEPLOYMENT_SITE (\{.*\})/.exec(`${prepared.stdout}\n${prepared.stderr}`);
  if (prepared.status !== 0 || !described) {
    console.log(bounded({ prepared: prepared.status, stdout: prepared.stdout?.slice(-1500), stderr: prepared.stderr?.slice(-1500) }));
    process.exit(1);
  }
  const site = JSON.parse(described[1]);
  const script = fileURLToPath(import.meta.url);
  const adapter = path.join(root, 'src/native/codec-adapter.js');
  // The native process's temporary root must not contain the installation
  // (a reserved-path collision it refuses), so it gets a sibling of its own.
  const temporary = path.join(path.dirname(path.dirname(site.root)), 'serve-tmp');
  fs.mkdirSync(temporary, { recursive: true });

  // One deployment: the native entrypoint over `installation`, with this
  // script as its frontend running `scenario`.
  function deploy(scenario, { frontendScript = script, installation = site.root, env = {} } = {}) {
    const child = spawn(worker, ['--serve', process.execPath, frontendScript, adapter, site.migrations], {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: {
        PATH: process.env.PATH, HOME: process.env.HOME, TMPDIR: temporary,
        APP_DATA_ROOT: installation, DATABASE_PATH: site.database, PROJECTS_ROOT: site.projects, SESSION_TTL_HOURS: '24',
        CONNECTED_SCENARIO: scenario, ...env,
      },
    });
    const run = { child, stdout: '', stderr: '', frontend: [] };
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', (chunk) => {
      run.stdout += chunk;
      for (const line of chunk.split('\n')) {
        const match = /^FRONTEND (\{.*\})$/.exec(line);
        if (match) run.frontend.push(JSON.parse(match[1]));
      }
    });
    child.stderr.on('data', (chunk) => { run.stderr += chunk; });
    run.exited = new Promise((resolve) => { child.on('exit', (code, signal) => resolve({ code, signal })); });
    run.started = Date.now();
    run.until = async (predicate, ms = 60_000) => {
      for (const end = Date.now() + ms; Date.now() < end; await delay(10)) {
        const found = run.frontend.find(predicate);
        if (found) return found;
      }
      return null;
    };
    return run;
  }
  const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
  async function gone(pid, ms) {
    for (const end = Date.now() + ms; Date.now() < end; await delay(10)) if (!alive(pid)) return true;
    return !alive(pid);
  }
  const tail = (run) => `${run.stderr.slice(-700)} | stdout: ${run.stdout.slice(-500)}`;

  // 1. Ordinary startup, readiness, authentication and the frontend's own end.
  const first = deploy('ordinary');
  const exit1 = await first.exited;
  const connected = first.frontend.find((line) => line.connected);
  const login = first.frontend.find((line) => line.login);
  check('frontend connected over the inherited channel with authentication', connected?.connected && connected.hosted
    && ['jobs', 'recovery', 'correlated', 'authentication'].every((capability) => connected.capabilities?.includes(capability)), first.frontend);
  check('refused only as unavailable before readiness, then the installed authority answers',
    connected?.refusals?.every((code) => code === 'authentication_unavailable') && connected?.standing === 'standing' && connected?.enabled === true, connected);
  check('login, resolution and a wrong password refused', login?.login === 'session_issued' && login?.resolved === 'session'
    && login?.wrong !== 'session_issued', login);
  check('ownership precedes the frontend; settled and released after its own end', exit1.code === 0
    && first.stderr.indexOf('frontend launched under installation ownership') >= 0
    && first.stderr.includes('authentication was ready') && first.stderr.includes('frontend exited: exit status 0')
    && first.stderr.includes('job engine settled') && first.stderr.includes('installation released'), { exit1, stderr: tail(first) });

  // 2. A competing deployment while the first runs, then governed stop.
  const holding = deploy('hold');
  const held = await holding.until((line) => line.holding);
  const competing = deploy('ordinary');
  const competed = await competing.exited;
  check('a competing deployment is refused before examination, with no frontend', competed.code === 1 && competing.frontend.length === 0
    && competing.stderr.includes('cannot own the installation') && competing.stderr.includes('owned by another holder'), { competed, stderr: tail(competing) });
  holding.child.kill('SIGTERM');
  const stopped = await holding.exited;
  check('governed stop on SIGTERM: frontend asked, settled, released', held && stopped.code === 0
    && holding.stderr.includes('stopping: received signal 15') && holding.stderr.includes('frontend exited: exit status 0')
    && holding.stderr.includes('installation released') && !alive(held.pid), { stopped, stderr: tail(holding) });

  // 3. The session issued by the first deployment survives the restart.
  const third = deploy('persisted', { env: { CONNECTED_TOKEN: login?.token ?? '' } });
  const exit3 = await third.exited;
  const persisted = third.frontend.find((line) => line.persisted);
  check('the earlier session survives the restart and logout ends it', exit3.code === 0
    && persisted?.persisted === 'session' && persisted?.gone === 'no_session', { exit3, persisted, stderr: tail(third) });

  // 4. The native process killed abruptly while a frontend descendant holds
  // the ownership description: exclusion continues until it ends.
  const killed = deploy('descendant');
  const descendant = await killed.until((line) => line.holding);
  killed.child.kill('SIGKILL');
  await killed.exited;
  const frontendGone = descendant ? await gone(descendant.pid, 5_000) : false;
  const during = deploy('ordinary');
  const duringExit = await during.exited;
  const survivor = descendant ? alive(descendant.descendant) : false;
  check('native process killed: its frontend ends (death signal) while exclusion continues with the surviving descendant',
    frontendGone && survivor && duringExit.code === 1 && during.stderr.includes('owned by another holder') && during.frontend.length === 0,
    { frontendGone, survivor, duringExit, stderr: tail(during) });
  const descendantGone = descendant ? await gone(descendant.descendant, 10_000) : false;
  const after = deploy('ordinary');
  const afterExit = await after.exited;
  check('once the descendant has ended, the installation is owned again', descendantGone && afterExit.code === 0
    && after.stderr.includes('installation released'), { descendantGone, afterExit, stderr: tail(after) });

  // 5. An abnormal frontend exit.
  const crash = deploy('crash');
  const crashed = await crash.exited;
  check('an abnormal frontend exit fails the deployment, which still settles and releases', crashed.code === 1
    && crash.stderr.includes('frontend exited: signal 9') && crash.stderr.includes('the frontend ended unexpectedly')
    && crash.stderr.includes('installation released'), { crashed, stderr: tail(crash) });

  // 6. A frontend that ignores SIGTERM is killed at the drain.
  const stubborn = deploy('stubborn');
  await stubborn.until((line) => line.holding);
  const stopping = Date.now();
  stubborn.child.kill('SIGTERM');
  const stubbornExit = await stubborn.exited;
  const took = Date.now() - stopping;
  check('a frontend ignoring SIGTERM is killed at the drain, within the one deadline', stubbornExit.code === 0
    && stubborn.frontend.some((line) => line.ignored) && stubborn.stderr.includes('frontend exited: signal 9')
    && stubborn.stderr.includes('installation released') && took < 9_000, { stubbornExit, took, stderr: tail(stubborn) });

  // 7. A frontend that fails before connecting (its script is missing).
  const missing = deploy('ordinary', { frontendScript: path.join(path.dirname(script), 'missing-frontend.mjs') });
  const missingExit = await missing.exited;
  check('a frontend that fails before connecting fails startup, settled and released', missingExit.code === 1
    && missing.stderr.includes('frontend exited: exit status 1') && missing.stderr.includes('the frontend ended unexpectedly')
    && missing.stderr.includes('installation released'),
  { missingExit, stderr: tail(missing) });

  // 8. An installation without established authentication.
  const empty = path.join(path.dirname(site.root), 'unestablished');
  fs.mkdirSync(empty);
  const absent = deploy('ordinary', { installation: empty });
  const absentExit = await absent.exited;
  check('an installation without authentication is refused unchanged, with no frontend', absentExit.code === 1
    && absent.frontend.length === 0 && absent.stderr.includes("established only by the operator's explicit initialization command")
    && fs.readdirSync(empty).length === 0, { absentExit, stderr: tail(absent) });

  // 9. A process holding the application database (as a surviving or
  // nonparticipating outgoing web process would).
  let sqlite = null;
  try {
    sqlite = await import('node:sqlite');
  } catch {
    sqlite = null;
  }
  if (sqlite) {
    const holder = new sqlite.DatabaseSync(site.database);
    holder.exec('BEGIN');
    holder.prepare('SELECT count(*) FROM sqlite_master').get();
    const blocked = deploy('ordinary');
    const blockedExit = await blocked.exited;
    holder.exec('ROLLBACK');
    holder.close();
    check('a process holding the application database refuses startup before anything opens it', blockedExit.code === 1
      && blocked.frontend.length === 0 && blocked.stderr.includes('another process holds the application database'),
    { blockedExit, stderr: tail(blocked) });
  } else {
    console.log(JSON.stringify({ skipped: 'database holder (node:sqlite unavailable)' }));
  }

  console.log(JSON.stringify({ summary: { failed } }));
  process.exit(failed === 0 ? 0 : 1);
}
