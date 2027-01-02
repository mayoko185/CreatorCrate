/**
 * The record of the generated-image rebuild for tests without a running
 * CreatorCrate Core: where it is stored (`rebuildRecords`), what Core does with
 * it for the worker (`rebuildSteps`), and the decisions Core makes about its
 * queue for a user: a changed image policy, and a rebuild asked for. They are
 * recorded here in this process, so that a test can place them between two
 * steps of the worker.
 *
 * That they are what Core does is checked against Core itself, by
 * application-settings-service.test.js and
 * generated-image-publication-client.test.js.
 */
import { randomUUID } from 'node:crypto';
import { createAppMetaRepository } from './app-meta.js';
import { parseGeneratedImageRebuildRecord } from '../../src/services/generated-image-rebuild-record.js';
import { createGeneratedImageRebuildService } from '../../src/services/generated-image-rebuild-service.js';
import { projectImageRebuildScope } from '../../src/services/project-image-policy.js';
import {
  PROJECT_IMAGE_SETTINGS, createProjectImageSettingsService, validateProjectImageSetting,
} from '../../src/services/project-image-settings-service.js';

export const GENERATED_IMAGE_REBUILD_KEY = 'images.project_rebuild.v1';
const IMAGES_PAGE = 32;
const ACTIVE = new Set(['queued', 'running']);
const PHASES = new Set([...ACTIVE, 'completed', 'completed_with_failures', 'failed']);

/** Assets (`a`) whose extension and recorded type both have previews. */
export const PREVIEWABLE_ASSET_SQL = `(LOWER(a.extension) = 'png' AND LOWER(a.mime_type) = 'image/png'
    OR LOWER(a.extension) IN ('jpg', 'jpeg') AND LOWER(a.mime_type) = 'image/jpeg'
    OR LOWER(a.extension) = 'webp' AND LOWER(a.mime_type) = 'image/webp'
    OR LOWER(a.extension) = 'gif' AND LOWER(a.mime_type) = 'image/gif'
    OR LOWER(a.extension) IN ('kra', 'krz') AND LOWER(a.mime_type) = 'application/x-krita')`;
const ELIGIBLE = `a.is_present = 1 AND p.project_dir IS NOT NULL AND p.project_dir <> ''
  AND (${PREVIEWABLE_ASSET_SQL} OR LOWER(a.extension) IN ('cbz', 'cbr', 'cb7'))`;

/** The stored record and the assets a rebuild visits, of `db`. */
export function rebuildRecords(db) {
  const meta = createAppMetaRepository(db);
  return {
    get: () => parseGeneratedImageRebuildRecord(meta.getValue(GENERATED_IMAGE_REBUILD_KEY)),
    save(record) { meta.setValue(GENERATED_IMAGE_REBUILD_KEY, JSON.stringify(record)); },
    bounds: () => db.prepare(`SELECT COUNT(*) AS total, COALESCE(MAX(a.id), 0) AS upperBound
      FROM assets a JOIN projects p ON p.id = a.project_id WHERE ${ELIGIBLE}`).get(),
    page: (cursor, upperBound, limit = IMAGES_PAGE) => db.prepare(`SELECT a.id, a.project_id, a.extension, a.source_animated, a.is_present,
        a.relative_path, a.size_bytes, a.modified_at
      FROM assets a JOIN projects p ON p.id = a.project_id
      WHERE ${ELIGIBLE} AND a.id > ? AND a.id <= ? ORDER BY a.id ASC LIMIT ?`).all(cursor, upperBound, limit),
  };
}

/** The image policy in effect in `db`, and a way to change it alone. */
export const imagePolicyOf = (db) => createProjectImageSettingsService({ settings: createAppMetaRepository(db) }).getPolicy();
export function setImagePolicy(db, policy) {
  const meta = createAppMetaRepository(db);
  for (const [name, { key }] of Object.entries(PROJECT_IMAGE_SETTINGS)) {
    const [, group, field] = name.match(/^(thumbnail|preview)(.*)$/);
    meta.setValue(key, String(policy[group][field[0].toLowerCase() + field.slice(1)]));
  }
}

const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

function validPolicy(policy) {
  return Object.keys(PROJECT_IMAGE_SETTINGS).every((name) => {
    const [, group, field] = name.match(/^(thumbnail|preview)(.*)$/);
    const value = policy?.[group]?.[field[0].toLowerCase() + field.slice(1)];
    try { return validateProjectImageSetting(name, value) === value; } catch { return false; }
  });
}

const count = (value) => Number.isSafeInteger(value) && value >= 0;
const trusted = (record) => typeof record.runId === 'string' && record.runId.length > 0
  && ['automatic', 'manual'].includes(record.mode) && PHASES.has(record.phase) && validPolicy(record.targetPolicy)
  && (record.previousPolicy === null || validPolicy(record.previousPolicy)) && typeof record.reconcileAll === 'boolean'
  && ['cursor', 'upperBound', 'total', 'attempted', 'succeeded', 'failed', 'skipped'].every((field) => count(record[field]))
  && record.cursor <= record.upperBound && Array.isArray(record.failures) && record.failures.length <= 8;

/** A failure of the record itself, as one of Core's transactions has it. */
export class NoRecord extends Error {}

/** What Core does with the record of `store` under the policy `policyOf` tells. */
export function rebuildSteps(store, policyOf) {
  // The record, or null for none; one that cannot be trusted throws NoRecord.
  function recorded() {
    let record;
    try { record = store.get(); } catch (error) {
      if (error.message === 'Invalid generated-image rebuild record.') throw new NoRecord(error.message);
      throw error;
    }
    if (record && !trusted(record)) throw new NoRecord('Invalid generated-image rebuild record.');
    return record;
  }
  const orNone = (read) => { try { return read(); } catch (error) { if (error instanceof NoRecord) return undefined; throw error; } };

  function queue(mode, previousPolicy, targetPolicy, reconcileAll, more = {}) {
    const { total, upperBound } = store.bounds();
    store.save({
      version: 1, runId: randomUUID(), mode, phase: 'queued', previousPolicy, targetPolicy,
      reconcileAll, cursor: 0, upperBound, total,
      attempted: 0, succeeded: 0, failed: 0, skipped: 0, failures: [], ...more,
    });
  }

  function advance(runId, phase, change) {
    const record = recorded();
    if (record?.runId !== runId || record.phase !== phase || !same(record.targetPolicy, policyOf())) return { written: false };
    store.save(change(record));
    return { written: true };
  }

  return {
    queue,
    standing() {
      const record = recorded();
      return { rebuild: record && JSON.stringify(record), policy_current: Boolean(record) && same(record.targetPolicy, policyOf()) };
    },
    recover(restartAutomatic) {
      const record = orNone(recorded);
      const policy = policyOf();
      if (record === undefined) { queue('automatic', null, policy, true); return { written: true }; }
      if (!record || !(ACTIVE.has(record.phase) || record.phase === 'failed')) return { written: false };
      if (!same(policy, record.targetPolicy)) { queue('automatic', record.targetPolicy, policy, true); return { written: true }; }
      const { runnerError, ...rest } = record;
      if (record.phase !== 'failed' && record.mode === 'automatic' && restartAutomatic) {
        store.save({ ...rest, phase: 'queued', cursor: 0, ...store.bounds(), attempted: 0, succeeded: 0, failed: 0, skipped: 0, failures: [] });
      } else {
        store.save({ ...rest, phase: 'queued' });
      }
      return { written: true };
    },
    claim: (runId) => advance(runId, 'queued', (record) => ({ ...record, phase: 'running', started: true })),
    checkpoint: (runId, standing) => advance(runId, 'running', (record) => {
      const counters = ['cursor', 'attempted', 'succeeded', 'failed', 'skipped'];
      if (standing.cursor > record.upperBound || counters.some((name) => standing[name] < record[name])
        || standing.attempted !== standing.succeeded + standing.failed || !same(record.failures, standing.failures.slice(0, record.failures.length))) {
        throw new Error('the checkpoint does not follow from the rebuild\'s last one');
      }
      return { ...record, ...standing };
    }),
    finish: (runId) => advance(runId, 'running', (record) => ({ ...record, phase: record.failed ? 'completed_with_failures' : 'completed' })),
    fail(runId, runnerError) {
      const record = recorded();
      if (record?.runId !== runId || !ACTIVE.has(record.phase)) return { written: false };
      store.save({ ...record, phase: 'failed', runnerError });
      return { written: true };
    },
    repair() {
      const record = orNone(recorded);
      const active = record && ACTIVE.has(record.phase) ? record : null;
      const policy = policyOf();
      if (active && same(active.targetPolicy, policy) && active.phase === 'queued' && active.cursor === 0 && !active.started
        && (active.mode === 'manual' || active.reason === 'publication-repair')) return 'covered';
      if (active?.mode === 'manual') return 'deferred';
      queue('automatic', active ? active.previousPolicy : policy, policy, true, { reason: 'publication-repair' });
      return 'queued';
    },
  };
}

const EXAMPLES = [
  { extension: 'png', source_animated: 0 },
  { extension: 'gif', source_animated: 1 },
  { extension: 'webp', source_animated: 0 },
  { extension: 'kra', source_animated: 0 },
];

/** What a user's decisions record in `store`. */
export function rebuildQueue(store) {
  const { queue } = rebuildSteps(store, () => null);
  return {
    /** Records what a policy changed from `previous` to `target` needs; tells whether that is anything. */
    queueAutomatic(previous, target) {
      const prior = store.get();
      const active = prior && ACTIVE.has(prior.phase);
      const unfinished = active || Boolean(prior && prior.mode === 'automatic' && prior.phase === 'failed' && prior.cursor < prior.upperBound);
      if (!unfinished && !EXAMPLES.some((asset) => projectImageRebuildScope(previous, target, asset).needsRebuild)) return false;
      queue(
        'automatic',
        unfinished && prior.mode === 'automatic' ? prior.previousPolicy : previous,
        target,
        Boolean(unfinished && (prior.phase !== 'queued' || prior.reconcileAll || prior.cursor > 0 || prior.started === true)),
      );
      return true;
    },
    queueManual: (policy) => queue('manual', null, policy, false),
  };
}

/** The worker over `deps`, whose queue is filled in `store` as well. */
export function createQueuedRebuildService({ store, ...deps }) {
  const queue = rebuildQueue(store);
  return {
    ...createGeneratedImageRebuildService(deps),
    readStatus: () => store.get(),
    queueAutomatic: queue.queueAutomatic,
    queueManual: () => queue.queueManual(deps.imageSettings.getPolicy()),
  };
}
