// ID-02 — child process for crash/restart verification. It runs part of a
// keyed delivery against its own connection and then terminates abruptly
// (process.exit, no close, no response), as a crashed server would.
//   admit-then-exit          step A commits, process ends before step B
//   exit-inside-transaction  step B dies after partial domain writes
//   exit-after-commit        step B commits, process ends before responding
import Database from 'better-sqlite3';
import { createCreationOperationRepository } from '../../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../../src/services/creation-operation-service.js';
import { createCreationOperationOrchestrator } from '../../src/services/creation-operation-orchestrator.js';
import { createWidgetAdapter, WIDGET_TYPE } from './creation-fixture-domain.js';

process.on('message', ({ dbPath, pepper, now, ownerKey, scope, ticket, input, mode }) => {
  const db = new Database(dbPath, { timeout: 20000 });
  db.pragma('journal_mode = WAL');
  db.pragma('foreign_keys = ON');
  const hooks = {};
  if (mode === 'exit-inside-transaction') {
    hooks.afterPart = ({ position }) => {
      if (position === 0) process.exit(41);
    };
  }
  if (mode === 'exit-after-commit') hooks.afterFirstCommit = () => process.exit(42);
  const repository = createCreationOperationRepository(db);
  const service = createCreationOperationService({ installationSecret: pepper, repository, now: () => now });
  const orchestrator = createCreationOperationOrchestrator({ db, repository, service, adapters: [createWidgetAdapter(hooks)] });
  const request = { ticket, ownerKey, operationType: WIDGET_TYPE, scope, input };
  if (mode === 'admit-then-exit') {
    const admitted = orchestrator.admit(request);
    process.exit(admitted.disposition === 'admitted' ? 40 : 1);
  }
  orchestrator.deliver(request);
  process.exit(2); // unreachable for the crash modes
});
