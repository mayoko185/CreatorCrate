// ID-06.1 — worker for real-SQLite contention tests of the production
// standard Release creation adapter. Each worker owns an independent
// connection and its own orchestrator with createReleaseCreationAdapters(),
// coordinates only through a SharedArrayBuffer barrier (no timing), and
// reports its dispositions.
//
// gate (Int32Array): [0] arrived count  [1] release flag
import { parentPort, workerData } from 'node:worker_threads';
import Database from 'better-sqlite3';
import { createCreationOperationRepository } from '../../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator } from '../../src/services/creation-operation-orchestrator.js';
import { createReleaseCreationAdapters } from '../../src/services/release-creation-operations.js';

const { dbPath, pepper, now, ownerKey, operationType, scope, ticket, input, mode, parties, barrier } = workerData;
const gate = new Int32Array(barrier);
const db = new Database(dbPath, { timeout: 20000 });
db.pragma('journal_mode = WAL');
db.pragma('busy_timeout = 20000');
db.pragma('foreign_keys = ON');

const repository = createCreationOperationRepository(db);
const service = createCreationOperationService({ installationSecret: pepper, repository, now: () => now });
const orchestrator = createCreationOperationOrchestrator({ db, repository, service, adapters: createReleaseCreationAdapters() });
const request = { ticket, ownerKey, operationType, scope, input, context: { auth: { enabled: true, authenticated: true, username: 'admin' } } };
const strip = (d) => ({
  disposition: d.disposition, replayed: d.replayed, newlyBound: d.newlyBound,
  resultId: d.result?.result?.id ?? null, resultState: d.result?.state ?? null,
});

function arriveAndWait() {
  if (Atomics.add(gate, 0, 1) + 1 === parties) {
    Atomics.store(gate, 1, 1);
    Atomics.notify(gate, 1);
  } else {
    Atomics.wait(gate, 1, 0);
  }
}

const out = {};
try {
  if (mode === 'admit-barrier-complete') {
    // Every delivery is admitted (all observe `accepted`) before any executes.
    const admitted = orchestrator.admit(request);
    out.admitted = { disposition: admitted.disposition, newlyBound: admitted.newlyBound };
    arriveAndWait();
    out.completed = admitted.disposition === 'admitted' ? strip(orchestrator.complete(admitted.admission)) : strip(admitted);
  } else if (mode === 'deliver-barrier') {
    arriveAndWait();
    out.completed = strip(orchestrator.deliver(request));
  }
} catch (error) {
  out.error = String(error?.code || error?.message);
}
db.close();
parentPort.postMessage({ done: out });
