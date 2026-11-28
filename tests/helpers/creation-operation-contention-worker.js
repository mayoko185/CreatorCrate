// Worker for creation-operation ledger contention tests. Each worker owns its
// own SQLite connection, waits on a shared start barrier, then runs one kind
// of ledger primitive over the supplied operations as fast as it can.
import { parentPort, workerData } from 'node:worker_threads';
import Database from 'better-sqlite3';
import { createCreationOperationRepository } from '../../src/data/creation-operation-repository.js';

const { dbPath, action, operations, now, fingerprint, barrier } = workerData;
const db = new Database(dbPath, { timeout: 20000 });
db.pragma('journal_mode = WAL');
db.pragma('busy_timeout = 20000');
const repository = createCreationOperationRepository(db);
const gate = new Int32Array(barrier);

Atomics.add(gate, 1, 1);
Atomics.wait(gate, 0, 0);

const results = [];
for (const identity of operations) {
  try {
    if (action === 'bind') {
      const result = repository.bindPayload({ ...identity, fingerprintVersion: 1, payloadFingerprint: fingerprint, now });
      results.push({ operationId: identity.operationId, status: result.status, bound: result.bound === true });
    } else if (action === 'cleanup') {
      results.push({ removed: repository.deleteExpiredUnadmitted({ now, limit: 500 }) });
    } else if (action === 'commit') {
      const result = repository.recordCommitted({
        ...identity, fingerprintVersion: 1, payloadFingerprint: fingerprint, resultVersion: 1,
        resultRefs: [{ kind: 'note', id: 1 }], now,
      });
      results.push({ operationId: identity.operationId, status: result.status, transitioned: result.transitioned });
    } else if (action === 'close') {
      const result = repository.close({ ...identity, expectedState: 'accepted', outcomeCode: 'CLOSED_BY_OWNER', now });
      results.push({ operationId: identity.operationId, status: result.status, transitioned: result.transitioned });
    }
  } catch (error) {
    results.push({ operationId: identity.operationId, error: String(error?.code || error?.message) });
  }
}
db.close();
parentPort.postMessage(results);
