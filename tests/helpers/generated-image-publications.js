/**
 * The index of generated images for tests without a running CreatorCrate Core:
 * the application's own client (src/native/generated-image-publication-client.js)
 * over a stand-in of Core's side of its channel, which answers from the test's
 * database. The client, its rules and its errors are the real ones; only what
 * crate::publications does with a request is repeated here, and
 * tests/generated-image-publication-client.test.js holds both to the same
 * answers.
 */
import crypto from 'node:crypto';
import { databaseGeneration } from '../../src/db.js';
import { createGeneratedImagePublicationClient } from '../../src/native/generated-image-publication-client.js';
import { createAppMetaRepository } from './app-meta.js';
import { GENERATION_CHANGED, WorkerErrorResponse } from '../../src/native/worker-protocol.js';
import { asCore } from './catalogue-core.js';
import { pendingConflicts } from './pending-paths.js';
import { NoRecord, PREVIEWABLE_ASSET_SQL, imagePolicyOf, rebuildRecords, rebuildSteps } from './rebuild-queue.js';

export const GENERATED_IMAGE_PUBLICATION_LIFECYCLE_KEY = 'images.publication_lifecycle.v1';
const REPAIRED = ['missing', 'malformed', 'unreadable', 'invalid', 'incomplete', 'stale', 'unnormalizable'];
export const BACKFILL_OUTCOMES = ['imported', 'alreadyPublished', 'recoveryPending', 'gone', ...REPAIRED];
const INTENTS_PAGE = 32;
const IMPORT_PAGE = 32;
const KINDS = ['thumbnail', 'preview'];
const DERIVATIVE = ['format', 'width', 'height', 'size_bytes', 'generation_identity'];
const PUBLICATION = [
  'asset_id', 'project_id', 'directory_name', 'revision', 'generated_at', 'cache_schema_version', 'derivative_config_version',
  'source_relative_path', 'source_size_bytes', 'source_mtime', 'source_generation', 'policy_fingerprint', 'animated', 'frame_count',
  'source_preview_quality', 'generation_identity_version', 'source_input_fingerprint',
];

/** The lifecycle record a Restore ('restore') or an untrusted one ('reset') leaves. */
export const regenerationRecord = (mode) => ({
  version: 1, mode, phase: 'completed', cursor: 0, upperBound: 0, repairRequired: true,
  counts: Object.fromEntries(BACKFILL_OUTCOMES.map((outcome) => [outcome, 0])),
});

/** The lifecycle record of `db`, and the steps of it a test sets up or checks itself. */
export function lifecycleRecords(db) {
  const meta = createAppMetaRepository(db);
  const count = (value) => Number.isSafeInteger(value) && value >= 0;
  function get() {
    const raw = meta.getValue(GENERATED_IMAGE_PUBLICATION_LIFECYCLE_KEY);
    if (raw === undefined) return null;
    let record;
    try { record = JSON.parse(raw); } catch { record = null; }
    const trusted = record?.version === 1 && ['upgrade', 'restore', 'reset'].includes(record.mode)
      && ['running', 'completed'].includes(record.phase) && count(record.cursor) && count(record.upperBound)
      && record.cursor <= record.upperBound && typeof record.repairRequired === 'boolean'
      && BACKFILL_OUTCOMES.every((outcome) => count(record.counts?.[outcome])) && (record.mode === 'upgrade' || record.phase === 'completed');
    if (!trusted) throw new NoRecord('Invalid generated-image publication lifecycle record.');
    return record;
  }
  function save(record) {
    meta.setValue(GENERATED_IMAGE_PUBLICATION_LIFECYCLE_KEY, JSON.stringify({ ...record, updatedAt: new Date().toISOString() }));
    return get();
  }
  return {
    get,
    save,
    page: (cursor, upperBound, limit = IMPORT_PAGE) => db.prepare(`SELECT a.id, a.project_id FROM assets a JOIN projects p ON p.id = a.project_id
      WHERE ${PREVIEWABLE_ASSET_SQL} AND a.id > ? AND a.id <= ? ORDER BY a.id ASC LIMIT ?`).all(cursor, upperBound, limit),
    initialize() {
      let record;
      try { record = get(); } catch (error) {
        if (!(error instanceof NoRecord)) throw error;
        return save(regenerationRecord('reset'));
      }
      return record ?? save({
        ...regenerationRecord('upgrade'), phase: 'running', repairRequired: false,
        upperBound: db.prepare(`SELECT COALESCE(MAX(a.id), 0) FROM assets a JOIN projects p ON p.id = a.project_id WHERE ${PREVIEWABLE_ASSET_SQL}`).pluck().get(),
      });
    },
    /** Ends the import whatever is left of it. */
    complete() { const record = get(); return save({ ...record, phase: 'completed', cursor: record.upperBound }); },
    setRepairRequired: (repairRequired) => save({ ...get(), repairRequired }),
  };
}

/**
 * Core's side of the client's channel over `db`, whose projects lie below the
 * root `rootLabel`. A test may give the `rebuilds` store itself, to have one of
 * its accesses fail, and the `policy` in effect.
 */
export function publicationChannel(db, { rootLabel = 'projects', rebuilds = rebuildRecords(db), policy = () => imagePolicyOf(db) } = {}) {
  const lifecycle = lifecycleRecords(db);
  const rebuild = rebuildSteps(rebuilds, policy);
  const stored = (record) => record && JSON.stringify(record);
  const one = (sql, ...args) => db.prepare(sql).get(...args);
  const refusal = (code, message = code) => new WorkerErrorResponse({ code, message, id: null });
  const pathOf = ({ project_id: project, asset_id: asset }) => one('SELECT relative_path FROM assets WHERE project_id = ? AND id = ?', project, asset)?.relative_path;
  const held = (project, paths) => pendingConflicts(db, project, paths, rootLabel).length > 0;
  const INTENT = 'SELECT * FROM generated_image_publication_intents WHERE project_id = ? AND asset_id = ?';

  function told(row) {
    const derivative = (kind) => Object.fromEntries(DERIVATIVE.map((name) => [name, row[`${kind}_${name}`]]));
    return {
      ...Object.fromEntries(PUBLICATION.map((name) => [name, row[name]])),
      animated: row.animated === null ? null : row.animated === 1,
      derivatives: Object.fromEntries(KINDS.map((kind) => [kind, derivative(kind)])),
    };
  }

  const reads = {
    publication({ project_id: project, asset_id: asset }) {
      const columns = KINDS.flatMap((kind) => DERIVATIVE.map((name) => `${kind}.${name} AS ${kind}_${name}`)).join(', ');
      const row = one(`SELECT p.*, ${columns} FROM generated_image_publications p
        JOIN generated_image_derivatives thumbnail ON thumbnail.asset_id = p.asset_id AND thumbnail.kind = 'thumbnail'
        JOIN generated_image_derivatives preview ON preview.asset_id = p.asset_id AND preview.kind = 'preview'
        WHERE p.project_id = ? AND p.asset_id = ?`, project, asset);
      return { publication: row ? told(row) : null };
    },
    intent: ({ project_id: project, asset_id: asset }) => ({ intent: one(INTENT, project, asset) ?? null }),
    intents({ after_created_at: created = null, after_asset_id: asset = null }) {
      const rows = db.prepare(`SELECT * FROM generated_image_publication_intents
        WHERE ? IS NULL OR (created_at, asset_id) > (?, ?) ORDER BY created_at, asset_id LIMIT ?`).all(created, created, asset, INTENTS_PAGE + 1);
      return { intents: rows.slice(0, INTENTS_PAGE), more: rows.length > INTENTS_PAGE };
    },
    protected(subject) {
      const path = pathOf(subject);
      return { protected: path !== undefined && held(subject.project_id, [path]) };
    },
    lifecycle: () => ({ lifecycle: stored(lifecycle.get()) }),
    import_page: ({ cursor, upper_bound: upperBound }) => ({ images: lifecycle.page(cursor, upperBound) }),
    rebuild: () => rebuild.standing(),
    rebuild_page: ({ cursor, upper_bound: upperBound }) => ({ images: rebuilds.page(cursor, upperBound) }),
  };

  // Why nothing is published for the asset now, as `{ refusal }`, or null.
  function withheld(subject, source) {
    const path = pathOf(subject);
    if (path === undefined) return { refusal: 'asset_gone' };
    return held(subject.project_id, [path, source ?? path]) ? { refusal: 'NATIVE_PATH_PENDING' } : null;
  }

  function write(publication) {
    db.prepare(`INSERT INTO generated_image_publications (${PUBLICATION.join(', ')}) VALUES (${PUBLICATION.map(() => '?').join(', ')})
      ON CONFLICT(asset_id) DO UPDATE SET ${PUBLICATION.slice(1).map((name) => `${name} = excluded.${name}`).join(', ')}`)
      .run(...PUBLICATION.map((name) => (typeof publication[name] === 'boolean' ? Number(publication[name]) : publication[name])));
    db.prepare('DELETE FROM generated_image_derivatives WHERE asset_id = ?').run(publication.asset_id);
    for (const kind of KINDS) {
      db.prepare(`INSERT INTO generated_image_derivatives (asset_id, kind, ${DERIVATIVE.join(', ')}) VALUES (?, ?, ?, ?, ?, ?, ?)`)
        .run(publication.asset_id, kind, ...DERIVATIVE.map((name) => publication.derivatives[kind][name]));
    }
  }

  const removeIntent = ({ project_id: project, asset_id: asset }, id) => db.prepare(
    'DELETE FROM generated_image_publication_intents WHERE project_id = ? AND asset_id = ? AND intent_id = ?',
  ).run(project, asset, id).changes === 1;

  const changes = {
    acquire_intent({ intent }) {
      const why = withheld(intent);
      if (why) return why;
      const row = one(`INSERT INTO generated_image_publication_intents
        (asset_id, project_id, intent_id, candidate_directory_name, staging_directory_name, expected_revision, previous_directory_name)
        VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(asset_id) DO NOTHING RETURNING *`, intent.asset_id, intent.project_id, crypto.randomUUID(),
      intent.candidate_directory_name, intent.staging_directory_name, intent.expected_revision, intent.previous_directory_name);
      return { applied: { intent: row ?? null } };
    },
    clear_intent: ({ intent_id: id, ...subject }) => ({ applied: { cleared: removeIntent(subject, id) } }),
    abandon_intent({ intent_id: id, unless_protected: source, ...subject }) {
      if (!one(`${INTENT} AND intent_id = ?`, subject.project_id, subject.asset_id, id)) return { applied: { abandoned: false } };
      const why = source === undefined ? null : withheld(subject, source);
      if (why?.refusal === 'NATIVE_PATH_PENDING') return why;
      if (lifecycle.get()) lifecycle.setRepairRequired(true);
      return { applied: { abandoned: removeIntent(subject, id) } };
    },
    finalize({ intent_id: id, publication }) {
      const intent = one(`${INTENT} AND intent_id = ?`, publication.project_id, publication.asset_id, id);
      if (!intent) return { applied: { finalized: false } };
      const why = withheld(publication, publication.source_relative_path);
      if (why) return why;
      if (intent.candidate_directory_name !== publication.directory_name || intent.expected_revision !== publication.revision) {
        return { refusal: 'publication_invalid', message: 'Publication does not match the candidate recorded by its intent.' };
      }
      write(publication);
      removeIntent(publication, id);
      return { applied: { finalized: true } };
    },
    initialize_lifecycle: () => ({ applied: { lifecycle: stored(lifecycle.initialize()) } }),
    import({ asset_id: asset, outcome, publication }) {
      if (!BACKFILL_OUTCOMES.includes(outcome)) throw new Error('"outcome" must be one of the import');
      const record = lifecycle.get();
      if (record?.mode !== 'upgrade' || record.phase !== 'running' || asset <= record.cursor || asset > record.upperBound) {
        return { applied: { lifecycle: null, decided: null } };
      }
      const decided = publication === undefined ? outcome : install(publication);
      const next = lifecycle.save({
        ...record, cursor: asset, phase: asset === record.upperBound ? 'completed' : 'running',
        repairRequired: record.repairRequired || REPAIRED.includes(decided),
        counts: { ...record.counts, [decided]: record.counts[decided] + 1 },
      });
      return { applied: { lifecycle: stored(next), decided } };
    },
    complete_import() {
      const record = lifecycle.get();
      const over = record?.phase === 'running' && !lifecycle.page(record.cursor, record.upperBound, 1).length;
      return { applied: { lifecycle: stored(over ? lifecycle.complete() : record) } };
    },
    require_repair() {
      if (!lifecycle.get()) return { applied: { recorded: false } };
      lifecycle.setRepairRequired(true);
      return { applied: { recorded: true } };
    },
    admit_repair() {
      const record = lifecycle.get();
      if (record?.phase !== 'completed' || !record.repairRequired) return { applied: { admission: null } };
      const admission = rebuild.repair();
      if (admission !== 'deferred') lifecycle.setRepairRequired(false);
      return { applied: { admission } };
    },
    recover_rebuild: ({ restart_automatic: restart }) => ({ applied: rebuild.recover(restart) }),
    claim_rebuild: ({ run_id: runId }) => ({ applied: rebuild.claim(runId) }),
    checkpoint_rebuild: ({ run_id: runId, submission, failures, ...standing }) => ({
      applied: rebuild.checkpoint(runId, { ...standing, failures: failures.map(({ asset_id: assetId, message }) => ({ assetId, message })) }),
    }),
    end_rebuild: ({ run_id: runId, error }) => ({ applied: error === undefined ? rebuild.finish(runId) : rebuild.fail(runId, error) }),
  };

  // What becomes of a publication found for the import.
  function install(publication) {
    if (pathOf(publication) === undefined) return 'gone';
    if (one('SELECT 1 FROM generated_image_publications WHERE asset_id = ?', publication.asset_id)) return 'alreadyPublished';
    if (one('SELECT 1 FROM generated_image_publication_intents WHERE asset_id = ?', publication.asset_id)) return 'recoveryPending';
    if (withheld(publication, publication.source_relative_path)) return 'stale';
    write(publication);
    return 'imported';
  }

  return {
    async read(type, { operation, generation, ...fields }) {
      return asCore(() => {
        if (generation !== databaseGeneration(db)) throw refusal(GENERATION_CHANGED);
        try {
          return structuredClone(reads[operation](fields));
        } catch (error) {
          throw Object.assign(refusal(error instanceof NoRecord ? 'publication_record_invalid' : 'publication_unavailable', error.message), { cause: error });
        }
      });
    },
    async changePublication({ operation, generation, ...fields }) {
      return asCore(() => {
        if (generation !== databaseGeneration(db)) throw refusal(GENERATION_CHANGED);
        let decided;
        try {
          decided = db.transaction(() => changes[operation](structuredClone(fields))).immediate();
        } catch (err) {
          return { operation, outcome: 'failed', applied: null, refusal: null, message: null, failure: err.message };
        }
        const { applied = null, refusal: refused = null, message = null } = decided;
        return structuredClone({ operation, outcome: refused ? 'refused' : 'committed', applied, refusal: refused, message, failure: null });
      });
    },
  };
}

/** The application's client of the index, answered from `db`. */
export function publicationsOf(db, options) {
  const channel = publicationChannel(db, options);
  return createGeneratedImagePublicationClient({ generation: databaseGeneration(db), channel: () => channel });
}
