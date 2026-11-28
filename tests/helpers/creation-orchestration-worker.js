// ID-02 — worker for real-SQLite contention tests of creation orchestration.
// Each worker owns an independent connection and orchestrator, coordinates
// only through a SharedArrayBuffer (no timing), and reports dispositions.
//
// gate (Int32Array):
//   [0] admitted count     [1] all-admitted flag
//   [2] holder-inside flag [3] holder-release flag
import { parentPort, workerData } from 'node:worker_threads';
import Database from 'better-sqlite3';
import { createCreationOperationRepository } from '../../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator } from '../../src/services/creation-operation-orchestrator.js';
import { createWidgetAdapter, WIDGET_TYPE } from './creation-fixture-domain.js';

const { dbPath, pepper, now, ownerKey, scope, ticket, input, mode, parties, busyTimeout = 20000, barrier } = workerData;
const gate = new Int32Array(barrier);
const db = new Database(dbPath, { timeout: busyTimeout });
db.pragma('journal_mode = WAL');
db.pragma(`busy_timeout = ${busyTimeout}`);
db.pragma('foreign_keys = ON');

const hooks = {};
if (mode === 'hold-in-transaction') {
  // Signal from inside the domain transaction (writer lock held), then wait.
  hooks.afterParent = () => {
    Atomics.store(gate, 2, 1);
    Atomics.notify(gate, 2);
    Atomics.wait(gate, 3, 0);
  };
}
const repository = createCreationOperationRepository(db);
const service = createCreationOperationService({ installationSecret: pepper, repository, now: () => now });
const orchestrator = createCreationOperationOrchestrator({ db, repository, service, adapters: [createWidgetAdapter(hooks)] });
const request = { ticket, ownerKey, operationType: WIDGET_TYPE, scope, input };
const strip = (d) => ({ disposition: d.disposition, replayed: d.replayed, state: d.state, retryable: d.retryable, result: d.result ?? null, newlyBound: d.newlyBound });

const out = {};
try {
  if (mode === 'admit-barrier-complete') {
    // Every delivery is admitted (observes `accepted`) before any executes.
    const admitted = orchestrator.admit(request);
    out.admitted = strip(admitted);
    if (Atomics.add(gate, 0, 1) + 1 === parties) {
      Atomics.store(gate, 1, 1);
      Atomics.notify(gate, 1);
    } else {
      Atomics.wait(gate, 1, 0);
    }
    out.completed = admitted.disposition === 'admitted' ? strip(orchestrator.complete(admitted.admission)) : null;
  } else if (mode === 'hold-in-transaction') {
    out.completed = strip(orchestrator.deliver(request));
  } else if (mode === 'close-after-holder') {
    Atomics.wait(gate, 2, 0); // the holder is inside its domain transaction
    parentPort.postMessage({ closing: true });
    out.closed = strip(orchestrator.close({ ticket, ownerKey }));
  } else if (mode === 'deliver') {
    parentPort.postMessage({ starting: true });
    out.completed = strip(orchestrator.deliver(request));
  } else if (mode === 'admit-wait-complete') {
    const admitted = orchestrator.admit(request);
    out.admitted = strip(admitted);
    parentPort.postMessage({ admitted: true });
    Atomics.wait(gate, 1, 0);
    out.completed = strip(orchestrator.complete(admitted.admission));
    parentPort.postMessage({ firstCompletion: out.completed });
    Atomics.wait(gate, 3, 0);
    out.retried = strip(orchestrator.complete(admitted.admission));
  }
} catch (error) {
  out.error = String(error?.code || error?.message);
}
db.close();
parentPort.postMessage({ done: out });
