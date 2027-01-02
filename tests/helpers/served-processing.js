/**
 * A real worker over `db` and the projects in `projectsRoot`, and the
 * application's own composition of recovery and processing over it, for a test
 * application whose other requests a stand-in answers.
 */
import { databaseGeneration } from '../../src/db.js';
import { createConnectedRecovery } from '../../src/native/connected-recovery.js';
import { CODEC_ADAPTER, bundledWorkerPath, startNativeWorker } from '../../src/native/worker-supervisor.js';

export async function servedProcessing(db, projectsRoot) {
  const worker = await startNativeWorker({
    executable: bundledWorkerPath(),
    requestTimeoutMs: 60_000,
    production: {
      database: { path: db.name, generation: databaseGeneration(db) }, projectsRoot, codec: { node: process.execPath, adapter: CODEC_ADAPTER },
    },
  });
  return { composition: createConnectedRecovery({ connection: worker, db }), close: () => worker.close() };
}
