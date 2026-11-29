#!/usr/bin/env node
// Explicit native worker qualification: resolves the worker, starts it under
// the supervisor, validates the handshake, exchanges qualification pings, shuts
// it down and confirms the process exited. Run by hand only; nothing in server
// startup, routes or jobs invokes it. It lives under src/ because the Docker
// runtime image ships src/ (and not scripts/), so the packaged worker can be
// qualified in place:
//
//   node src/native/qualify-worker.js [--worker <path>]
//
// Exit status: 0 qualified, 1 qualification failed, 2 usage error.

import { realpathSync } from 'node:fs';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { bundledWorkerPath, startNativeWorker } from './worker-supervisor.js';

const PINGS = ['qualification', '', 'unicode ✓ ünïcödé'];
const USAGE = 'usage: node src/native/qualify-worker.js [--worker <path>]';

function parseArgs(argv) {
  if (argv.length === 0) return { worker: undefined };
  if (argv.length === 2 && argv[0] === '--worker' && argv[1] !== '') return { worker: argv[1] };
  return null;
}

// The 'exit' event is the proof of termination; this probe only confirms that
// the PID is no longer signalable (ESRCH) as supplementary evidence.
function pidGone(pid) {
  try {
    process.kill(pid, 0);
    return false;
  } catch (err) {
    return err.code === 'ESRCH';
  }
}

function printDiagnostics(log, diagnostics) {
  if (!diagnostics) return;
  const truncated = diagnostics.stderrTruncated ? ', truncated to the most recent bytes' : '';
  log(`worker stderr (${diagnostics.stderrBytes} bytes${truncated}):`);
  for (const line of diagnostics.stderr.split('\n').filter(Boolean)) log(`  | ${line}`);
}

export async function qualifyWorker({ worker, log = console.log } = {}) {
  log(`executable: ${worker ?? `${bundledWorkerPath()} (bundled)`}`);
  let connection;
  try {
    connection = await startNativeWorker({ executable: worker });
    const { identity } = connection;
    log(`started: pid ${connection.pid}, executable ${connection.executable}`);
    log(`handshake: protocol ${identity.protocol}, ${identity.name} ${identity.version}, target ${identity.target}, profile ${identity.profile}`);
    for (const payload of PINGS) {
      const reply = await connection.ping(payload);
      if (reply.payload !== payload) throw new Error(`ping ${reply.id} echoed a different payload`);
      log(`ping ${reply.id}: echoed ${Buffer.byteLength(payload)} bytes in ${reply.roundTripMs.toFixed(1)} ms`);
    }
    const exit = await connection.close();
    log(`shutdown: exit status ${exit.code}, signal ${exit.signal ?? 'none'}, escalation ${exit.escalation}`);
    const gone = pidGone(exit.pid);
    log(`termination: exit event received for pid ${exit.pid}; pid signalable afterwards: ${gone ? 'no (ESRCH)' : 'yes'}`);
    printDiagnostics(log, connection.diagnostics());
    if (exit.code !== 0 || exit.signal !== null || exit.escalation !== 'none') {
      throw new Error('the worker did not exit cleanly at end of input');
    }
    if (!gone) throw new Error(`pid ${exit.pid} is still signalable after its exit event`);
    log('RESULT: PASS');
    return true;
  } catch (err) {
    log(`error: ${err.code ? `${err.code}: ` : ''}${err.message}`);
    if (err.cause?.message) log(`cause: ${err.cause.message}`);
    if (err.exit) log(`worker exit: status ${err.exit.code}, signal ${err.exit.signal ?? 'none'}, escalation ${err.exit.escalation}`);
    printDiagnostics(log, err.diagnostics ?? connection?.diagnostics());
    if (connection) {
      try {
        const exit = await connection.close();
        log(`shutdown after failure: exit status ${exit.code}, signal ${exit.signal ?? 'none'}, escalation ${exit.escalation}`);
      } catch (closeError) {
        log(`shutdown after failure: ${closeError.message}`);
      }
    }
    log('RESULT: FAIL');
    return false;
  }
}

// Node loads the main module from its real path, so a symlinked invocation
// path must be resolved before comparing; importing the module runs nothing.
function invokedAsMain() {
  if (!process.argv[1]) return false;
  try {
    return realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return false;
  }
}

if (invokedAsMain()) {
  const args = parseArgs(process.argv.slice(2));
  if (!args) {
    console.error(USAGE);
    process.exitCode = 2;
  } else {
    process.exitCode = (await qualifyWorker(args)) ? 0 : 1;
  }
}
