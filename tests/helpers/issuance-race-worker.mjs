// WP04A-F3 — one independent SQLite connection racing New Page issuance.
// Opened in its own worker thread (its own better-sqlite3 connection), it
// waits on a shared barrier, then performs one issuance for each listed scope
// through the production orchestrator and Notes adapters: `issue` (the
// enhanced POST /creation-operations path) or `issueExclusive` (the native
// preparation path). Reports each disposition.
import { parentPort, workerData } from 'node:worker_threads';
import { openDatabase, closeDatabase } from '../../src/db.js';
import { createCreationOperationRepository } from '../../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator } from '../../src/services/creation-operation-orchestrator.js';
import { createNoteCreationAdapters, NOTE_PAGE_CREATE_OPERATION } from '../../src/services/note-creation-operations.js';

const { databasePath, pepper, username, scopes, mode, barrier, now } = workerData;
const db = openDatabase(databasePath);
db.pragma('busy_timeout = 5000');
const repository = createCreationOperationRepository(db);
const service = createCreationOperationService({ installationSecret: pepper, repository, now: () => now });
const orchestrator = createCreationOperationOrchestrator({ db, repository, service, adapters: createNoteCreationAdapters() });
const auth = { enabled: true, authenticated: true, username };
const ownerKey = orchestrator.resolveOwnerKey({ auth });
const gate = new Int32Array(barrier);
Atomics.add(gate, 1, 1);
Atomics.wait(gate, 0, 0);
const results = scopes.map((scope) => {
  const call = mode === 'native' ? orchestrator.issueExclusive : orchestrator.issue;
  const answer = call({ ownerKey, operationType: NOTE_PAGE_CREATE_OPERATION, scope, context: { auth } });
  return { scope, disposition: answer.disposition, operationId: answer.operationId ?? null };
});
closeDatabase(db);
parentPort.postMessage(results);
