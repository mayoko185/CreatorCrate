/**
 * The generated-image rebuild worker together with the decisions CreatorCrate
 * Core makes about its queue in production: a changed image policy, and a
 * rebuild a user asks for. They are recorded here in this process, so that a
 * test can place them between two steps of the worker.
 *
 * That they are the decisions Core makes is checked against Core itself, by
 * application-settings-service.test.js.
 */
import { randomUUID } from 'node:crypto';
import { createGeneratedImageRebuildService } from '../../src/services/generated-image-rebuild-service.js';
import { projectImageRebuildScope } from '../../src/services/project-image-policy.js';

const EXAMPLES = [
  { extension: 'png', source_animated: 0 },
  { extension: 'gif', source_animated: 1 },
  { extension: 'webp', source_animated: 0 },
  { extension: 'kra', source_animated: 0 },
];

export function rebuildQueue(repository) {
  const record = (mode, previousPolicy, targetPolicy, reconcileAll = false) => {
    const { total, upperBound } = repository.bounds();
    repository.save({
      version: 1, runId: randomUUID(), mode, phase: 'queued', previousPolicy, targetPolicy,
      reconcileAll, cursor: 0, upperBound, total,
      attempted: 0, succeeded: 0, failed: 0, skipped: 0, failures: [],
    });
  };
  return {
    /** Records what a policy changed from `previous` to `target` needs; tells whether that is anything. */
    queueAutomatic(previous, target) {
      const prior = repository.get();
      const active = prior && (prior.phase === 'queued' || prior.phase === 'running');
      const unfinished = active || Boolean(prior && prior.mode === 'automatic' && prior.phase === 'failed' && prior.cursor < prior.upperBound);
      if (!unfinished && !EXAMPLES.some((asset) => projectImageRebuildScope(previous, target, asset).needsRebuild)) return false;
      record(
        'automatic',
        unfinished && prior.mode === 'automatic' ? prior.previousPolicy : previous,
        target,
        Boolean(unfinished && (prior.phase !== 'queued' || prior.reconcileAll || prior.cursor > 0 || prior.started === true)),
      );
      return true;
    },
    queueManual: (policy) => record('manual', null, policy),
  };
}

/** The worker over `deps`, which its queue is filled through as well. */
export function createQueuedRebuildService(deps) {
  const queue = rebuildQueue(deps.repository);
  return {
    ...createGeneratedImageRebuildService(deps),
    readStatus: () => deps.repository.get(),
    queueAutomatic: queue.queueAutomatic,
    queueManual: () => queue.queueManual(deps.imageSettings.getPolicy()),
  };
}
