// The competing writer of write-lock.js. It needs a thread of its own: a
// connection that waits for the lock blocks the thread it waits on, so the
// holder could never commit from there.
import { parentPort, workerData } from 'node:worker_threads';
import Database from 'better-sqlite3';

const { databasePath, holdMs, shared } = workerData;
const gate = new Int32Array(shared);
const db = new Database(databasePath, { fileMustExist: true });

db.exec('BEGIN IMMEDIATE');
db.prepare(`INSERT INTO application_logs (occurred_at_ms, level, kind, subsystem, event, message, context_json)
  VALUES (0, 'info', 'diagnostic', 'runtime', 'test.competing_write', 'A competing write.', '{}')`).run();
parentPort.postMessage('locked');

Atomics.wait(gate, 0, 0);
Atomics.wait(gate, 1, 0, holdMs);
// Set before the commit: whoever obtains the lock afterwards can see it.
Atomics.store(gate, 1, 1);
db.exec('COMMIT');
db.close();
