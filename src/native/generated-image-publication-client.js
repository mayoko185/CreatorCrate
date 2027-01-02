/**
 * The index of generated images as CreatorCrate Core keeps it: a thin client
 * of its closed set of operations and nothing else
 * (native/creatorcrate-native/src/publications.rs). Core alone reads and
 * writes the committed publications, their derivatives and the intents of
 * their writers, and the two records of the work on them: how far the index
 * can be trusted (its lifecycle) and the rebuild. There is no other
 * implementation to fall back to.
 *
 * Images are made for a page, a rebuild and a recovery alike, and a
 * thumbnail's address is asked for without evidence of a state change. So this
 * work is a class of its own, whatever request it runs beside: it carries no
 * authority, takes none, and nothing a request must be authorized for can be
 * asked for through it. The client is given to the preview service, the
 * publication lifecycle and the rebuild alone, and to no router: that a user
 * wants every image made again is an action of its own
 * (src/native/catalogue-changes.js).
 *
 * Every operation names the database generation this client was made for, and
 * Core refuses it in another one, so a graph that outlived a Restore can
 * neither read nor change the index of the database that replaced its own.
 *
 * Each change is one transaction of Core's. It may take as long as Core's
 * write owner does, so none is asked for inside a transaction of this process.
 * A change whose commit is not known is `uncertain` and is never repeated.
 */
import {
  InvalidGeneratedImagePublicationError, normalizeGeneratedImagePublication, normalizePublicationIntent,
} from '../services/generated-image-publication.js';
import { parseGeneratedImageRebuildRecord } from '../services/generated-image-rebuild-record.js';
import { nativeJobChannel, overloaded } from './job-delivery.js';
import { GENERATION_CHANGED, PUBLICATION_READ, WorkerErrorResponse } from './worker-protocol.js';

const POLL_MS = 3;
// Reads in flight at once: half of what Core serves, so a page of thumbnails
// never keeps the application's other reads waiting. The rest wait here.
const READS_IN_FLIGHT = 4;
// How long a read nothing had room for is asked again, and how often.
const PATIENCE_MS = 10_000;
const RETRY_MS = 50;
// The writes remembered for `unchangedSince`: whoever asks about an earlier
// moment than the oldest of them is told that the publication may have changed.
const REMEMBERED_WRITES = 4096;
const INVALID = 'publication_invalid';
const RECORD_INVALID = 'publication_record_invalid';
const SOURCE_PROTECTED = 'NATIVE_PATH_PENDING';

/**
 * An operation that did not do what it was asked, by a `reason`: `protected`
 * (a native operation has not settled the source, `code` NATIVE_PATH_PENDING),
 * `gone` (not an asset of that project), `stale` (another database
 * generation), `invalid` (what is stored is no record, until the next start
 * replaces it), `busy` and `unavailable` (nothing was done; it may be asked
 * again), `failed` (certainly nothing) or `uncertain`.
 */
export class GeneratedImageIndexError extends Error {
  constructor(reason, { cause, detail = null } = {}) {
    super(reason === 'protected' ? 'A native operation has not settled this source yet.'
      : `The index of generated images did not complete an operation (${reason}${detail === null ? '' : `: ${detail}`}).`,
    cause === undefined ? undefined : { cause });
    this.name = 'GeneratedImageIndexError';
    this.reason = reason;
    if (reason === 'protected') this.code = SOURCE_PROTECTED;
  }
}

function failure(err) {
  if (err instanceof GeneratedImageIndexError || err instanceof InvalidGeneratedImagePublicationError) return err;
  if (overloaded(err)) return new GeneratedImageIndexError('busy', { cause: err });
  if (err instanceof WorkerErrorResponse) {
    if (err.code === INVALID) return new InvalidGeneratedImagePublicationError(err.message);
    if (err.code === GENERATION_CHANGED) return new GeneratedImageIndexError('stale', { cause: err });
    if (err.code === RECORD_INVALID) return new GeneratedImageIndexError('invalid', { cause: err });
    if (err.code === 'malformed_message') return new GeneratedImageIndexError('failed', { cause: err, detail: err.message });
  }
  return new GeneratedImageIndexError(err?.code === 'interrupted' ? 'uncertain' : 'unavailable', {
    cause: err, detail: err instanceof WorkerErrorResponse ? err.message : null,
  });
}

const snapshotOf = (told) => normalizeGeneratedImagePublication({
  projectId: told.project_id,
  assetId: told.asset_id,
  directoryName: told.directory_name,
  revision: told.revision,
  generatedAt: told.generated_at,
  cacheSchemaVersion: told.cache_schema_version,
  derivativeConfigVersion: told.derivative_config_version,
  sourceRelativePath: told.source_relative_path,
  sourceSizeBytes: told.source_size_bytes,
  sourceMtime: told.source_mtime,
  sourceGeneration: told.source_generation,
  sourceInputFingerprint: told.source_input_fingerprint,
  policyFingerprint: told.policy_fingerprint,
  animated: told.animated,
  frameCount: told.frame_count,
  sourcePreviewQuality: told.source_preview_quality,
  generationIdentityVersion: told.generation_identity_version,
  derivatives: Object.fromEntries(Object.entries(told.derivatives).map(([kind, derivative]) => [kind, {
    format: derivative.format, width: derivative.width, height: derivative.height,
    sizeBytes: derivative.size_bytes, generationIdentity: derivative.generation_identity,
  }])),
});

const snapshotFields = (publication) => ({
  project_id: publication.projectId,
  asset_id: publication.assetId,
  directory_name: publication.directoryName,
  revision: publication.revision,
  generated_at: publication.generatedAt,
  cache_schema_version: publication.cacheSchemaVersion,
  derivative_config_version: publication.derivativeConfigVersion,
  source_relative_path: publication.sourceRelativePath,
  source_size_bytes: publication.sourceSizeBytes,
  source_mtime: publication.sourceMtime,
  source_generation: publication.sourceGeneration,
  source_input_fingerprint: publication.sourceInputFingerprint,
  policy_fingerprint: publication.policyFingerprint,
  animated: publication.animated,
  frame_count: publication.frameCount,
  source_preview_quality: publication.sourcePreviewQuality,
  generation_identity_version: publication.generationIdentityVersion,
  derivatives: Object.fromEntries(Object.entries(publication.derivatives).map(([kind, derivative]) => [kind, {
    format: derivative.format, width: derivative.width, height: derivative.height,
    size_bytes: derivative.sizeBytes, generation_identity: derivative.generationIdentity,
  }])),
});

const intentOf = (told) => (told === null ? null : {
  projectId: told.project_id,
  assetId: told.asset_id,
  intentId: told.intent_id,
  candidateDirectoryName: told.candidate_directory_name,
  stagingDirectoryName: told.staging_directory_name,
  expectedRevision: told.expected_revision,
  previousDirectoryName: told.previous_directory_name,
  createdAt: told.created_at,
});

/**
 * @param {object} opts
 * @param {string} opts.generation - of the database this graph serves
 * @param {object} [opts.connection] - the hosted worker connection
 * @param {() => object} [opts.channel] - its job channel (for tests)
 */
export function createGeneratedImagePublicationClient({ connection = null, generation, channel: given = null } = {}) {
  if (!connection && !given) throw new TypeError('createGeneratedImagePublicationClient requires the hosted worker connection.');
  if (typeof generation !== 'string') throw new TypeError('createGeneratedImagePublicationClient requires the generation of its database.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));
  const waiting = [];
  let reading = 0;
  // Asset ID → what this process last made its publication, oldest first.
  const writes = new Map();
  let writeCount = 0;
  let forgotten = 0;
  // Once complete, the index of a database stays so.
  let complete = false;

  async function inTurn(work) {
    if (reading < READS_IN_FLIGHT) reading += 1;
    else await new Promise((resolve) => { waiting.push(resolve); });
    try {
      return await work();
    } finally {
      const next = waiting.shift();
      if (next) next();
      else reading -= 1;
    }
  }

  const read = (operation, fields = {}) => inTurn(async () => {
    const until = performance.now() + PATIENCE_MS;
    for (;;) {
      try {
        return await channelOf().read(PUBLICATION_READ, { operation, generation, ...fields }, { pollMs: POLL_MS });
      } catch (err) {
        if (!overloaded(err) || performance.now() >= until) throw failure(err);
      }
      await new Promise((resolve) => { setTimeout(resolve, RETRY_MS); });
    }
  });

  async function change(operation, fields) {
    let told;
    try {
      told = await channelOf().changePublication({ operation, generation, ...fields });
    } catch (err) {
      throw failure(err);
    }
    if (told?.outcome === 'committed') return told.applied;
    if (told?.outcome === 'refused') {
      if (told.refusal === SOURCE_PROTECTED) throw new GeneratedImageIndexError('protected');
      if (told.refusal === GENERATION_CHANGED) throw new GeneratedImageIndexError('stale');
      if (told.refusal === 'asset_gone') throw new GeneratedImageIndexError('gone');
      if (told.refusal === INVALID) throw new InvalidGeneratedImagePublicationError(told.message);
    }
    if (told?.outcome === 'refused' || told?.outcome === 'failed') {
      throw new GeneratedImageIndexError('failed', { detail: told.failure ?? told.refusal ?? null });
    }
    throw new GeneratedImageIndexError('uncertain', { detail: told?.failure ?? null });
  }

  // `directoryName` is null where what became of the publication is not known.
  function wrote(assetId, directoryName) {
    writeCount += 1;
    writes.delete(assetId);
    writes.set(assetId, { at: writeCount, directoryName });
    if (writes.size > REMEMBERED_WRITES) {
      const [oldest, { at }] = writes.entries().next().value;
      writes.delete(oldest);
      forgotten = at;
    }
  }

  async function publish(operation, fields, { assetId, directoryName }, published) {
    let applied;
    try {
      applied = await change(operation, fields);
    } catch (err) {
      if (err.reason === 'uncertain') wrote(assetId, null);
      throw err;
    }
    if (published(applied)) wrote(assetId, directoryName);
    return applied;
  }

  const subject = (projectId, assetId) => ({ project_id: projectId, asset_id: assetId });
  const between = (cursor, upperBound) => ({ cursor, upper_bound: upperBound });

  // The lifecycle record a stored text is, or null for none.
  function lifecycleOf(text) {
    if (text === null) return null;
    const record = JSON.parse(text);
    if (record.phase === 'completed') complete = true;
    return record;
  }
  const readLifecycle = async () => lifecycleOf((await read('lifecycle')).lifecycle);

  return Object.freeze({
    /**
     * The complete committed publication of an asset, or null. An unresolved
     * intent does not affect it.
     * @throws {InvalidGeneratedImagePublicationError} what is stored is none
     */
    async findPublication(projectId, assetId) {
      const { publication } = await read('publication', subject(projectId, assetId));
      return publication === null ? null : snapshotOf(publication);
    },

    /** The asset's unresolved intent, or null. */
    findIntent: async (projectId, assetId) => intentOf((await read('intent', subject(projectId, assetId))).intent),

    /** Every unresolved intent, oldest first. */
    async listIntents() {
      const all = [];
      for (let after = {}; ;) {
        // eslint-disable-next-line no-await-in-loop
        const { intents, more } = await read('intents', after);
        all.push(...intents.map(intentOf));
        if (!more) return all;
        const last = all.at(-1);
        after = { after_created_at: last.createdAt, after_asset_id: last.assetId };
      }
    },

    /**
     * Whether a native operation has not settled the asset's file yet. Only
     * the writes below decide by it, each in its own transaction; this spares
     * work they would refuse.
     */
    isSourceProtected: async (projectId, assetId) => (await read('protected', subject(projectId, assetId))).protected,

    /**
     * Records the one unresolved candidate of an asset. Resolves with the
     * intent and its new `intentId`, or with null, changing nothing, while
     * another intent has the asset.
     * @throws {GeneratedImageIndexError} `protected` or `gone` among others
     */
    async acquireIntent(input) {
      const intent = normalizePublicationIntent(input);
      const { intent: acquired } = await change('acquire_intent', { intent: {
        ...subject(intent.projectId, intent.assetId),
        candidate_directory_name: intent.candidateDirectoryName,
        staging_directory_name: intent.stagingDirectoryName,
        expected_revision: intent.expectedRevision,
        previous_directory_name: intent.previousDirectoryName,
      } });
      return intentOf(acquired);
    },

    /** Removes an intent that is still owned by `intentId`; resolves with whether it was. */
    clearIntent: async (projectId, assetId, intentId) => (
      await change('clear_intent', { ...subject(projectId, assetId), intent_id: intentId })).cleared,

    /**
     * Gives up the candidate of an intent that is still owned by `intentId`:
     * removes the intent and records the repair that needs, at once or not at
     * all. Resolves with whether it was still owned. With `unlessProtected`,
     * the path the candidate was made from, it is kept (`protected`) while a
     * native operation protects that.
     */
    async abandonIntent(projectId, assetId, intentId, { unlessProtected = null } = {}) {
      return (await change('abandon_intent', {
        ...subject(projectId, assetId), intent_id: intentId,
        ...(unlessProtected === null ? {} : { unless_protected: unlessProtected }),
      })).abandoned;
    },

    /**
     * Commits `publication` as the asset's and resolves the intent that
     * announced it, at once or not at all. Resolves with false, nothing
     * written, where `intentId` no longer has the asset.
     * @throws {InvalidGeneratedImagePublicationError} not what the intent announced
     */
    async finalizePublication(intentId, publication) {
      if (typeof intentId !== 'string' || intentId === '') {
        throw new InvalidGeneratedImagePublicationError('intentId must be a non-empty string.');
      }
      const snapshot = normalizeGeneratedImagePublication(publication);
      const fields = { intent_id: intentId, publication: snapshotFields(snapshot) };
      return (await publish('finalize', fields, snapshot, ({ finalized }) => finalized)).finalized;
    },

    /**
     * How far the index can be trusted: `{ mode, phase, cursor, upperBound,
     * repairRequired, counts }`, or null before the first start.
     * @throws {GeneratedImageIndexError} `invalid` among others
     */
    readLifecycle,

    /**
     * Whether an asset without a publication has none: false, or a failure,
     * while it may only not have been imported yet.
     */
    isIndexComplete: async () => complete || (await readLifecycle())?.phase === 'completed',

    /** The lifecycle record, made where there is none and replaced where it is not one. */
    initializeLifecycle: async () => lifecycleOf((await change('initialize_lifecycle', {})).lifecycle),

    /** The next assets (`id`, `project_id`) of the import, at most 32. */
    importPage: async (cursor, upperBound) => (await read('import_page', between(cursor, upperBound))).images,

    /**
     * Decides one asset of the one-time import of an older cache and goes on
     * to it. With `publication`, what was found for it, that becomes its
     * publication in the same transaction, unless it has one, an intent has
     * the asset, or its source is protected, which decides it otherwise.
     * Resolves with the lifecycle record then, or with null, nothing written,
     * where the import is beyond the asset or over.
     */
    async importAsset(assetId, outcome, publication = null) {
      if (publication === null) return lifecycleOf((await change('import', { asset_id: assetId, outcome })).lifecycle);
      const snapshot = normalizeGeneratedImagePublication(publication);
      const fields = { asset_id: assetId, outcome, publication: snapshotFields(snapshot) };
      return lifecycleOf((await publish('import', fields, snapshot, ({ decided }) => decided === 'imported')).lifecycle);
    },

    /** Ends the import if no asset is left to it; resolves with the lifecycle record. */
    completeImport: async () => lifecycleOf((await change('complete_import', {})).lifecycle),

    /** Records that some asset needs its publication repaired. */
    requireRepair: async () => { await change('require_repair', {}); },

    /**
     * Answers a recorded repair need with a rebuild, once the index is
     * complete; the need and the rebuild change together. Resolves with null
     * where there is none to answer, `queued` (a new rebuild of everything),
     * `covered` (one that is still to start does it) or `deferred`: a started
     * rebuild that a user asked for ends first, and the need stays.
     */
    admitRepair: async () => (await change('admit_repair', {})).admission,

    /**
     * The recorded rebuild, or null, and whether its policy is the one in
     * effect, both of one moment.
     * @throws {GeneratedImageIndexError} `invalid` among others
     */
    async readRebuild() {
      const { rebuild, policy_current: policyCurrent } = await read('rebuild');
      return { record: rebuild === null ? null : parseGeneratedImageRebuildRecord(rebuild), policyCurrent };
    },

    /** The next assets a rebuild visits; none once there are no more. */
    rebuildPage: async (cursor, upperBound) => (await read('rebuild_page', between(cursor, upperBound))).images,

    /**
     * Takes up the rebuild an earlier graph left: queued again, from its
     * beginning for an automatic one unless `restartAutomatic` is false, and
     * replaced where it is no record or of another policy than the one in
     * effect.
     */
    recoverRebuild: async ({ restartAutomatic = true } = {}) => { await change('recover_rebuild', { restart_automatic: restartAutomatic }); },

    // Each step of a run resolves with whether it was written: false where
    // another run has replaced it, or another policy is in effect.

    /** Starts the queued run `runId`. */
    claimRebuild: async (runId) => (await change('claim_rebuild', { run_id: runId })).written,

    /** Records where the running run of `record` stands. */
    checkpointRebuild: async (record) => (await change('checkpoint_rebuild', {
      run_id: record.runId, cursor: record.cursor, attempted: record.attempted, succeeded: record.succeeded,
      failed: record.failed, skipped: record.skipped,
      failures: record.failures.map(({ assetId, message }) => ({ asset_id: assetId, message })),
    })).written,

    /** Ends the running run `runId`, which is done with every asset. */
    finishRebuild: async (runId) => (await change('end_rebuild', { run_id: runId })).written,

    /** Records that the run `runId` was given up, and why. */
    failRebuild: async (runId, error) => (await change('end_rebuild', { run_id: runId, error })).written,

    /**
     * A moment to ask `unchangedSince` about, taken before a publication is
     * read.
     */
    moment: () => writeCount,

    /**
     * Whether `publication`, read after `moment`, is still the one this
     * process knows the asset to have: answered at once, for a last check that
     * may not wait. Only this process publishes. What else ends a publication
     * ends its asset or the whole graph, which such a caller checks as well.
     */
    unchangedSince(moment, { assetId, directoryName }) {
      if (moment < forgotten) return false;
      const last = writes.get(assetId);
      return last === undefined || last.at <= moment || last.directoryName === directoryName;
    },
  });
}
