/**
 * Web-layer delivery of existing-project category management to the native
 * worker (L3-D1, L3-D2, L3-R1 to L3-R4), in the native composition only.
 *
 * The worker owns every business decision: validation, the project and
 * category identity, slug uniqueness, ordering and adjacent movement, the
 * enabled state, the project browser preference, the category directory,
 * keyed admission and completion, and every physical outcome, registration,
 * compensation and settlement. This module builds the typed request from
 * what the route parsed, awaits the worker's retained summary through the
 * native processing client, and translates it into the error classes and
 * notices the existing routes already present. It writes nothing, opens no
 * transaction and never falls back to the outgoing Node.js category service.
 *
 * Truthfulness. A decision the worker reports committed or definitively
 * refused is presented as such. One known not to have committed (failed,
 * stopped, never run, never admitted) says nothing changed. One whose commit
 * may have applied (`uncertain`, or a delivery lost after the job was
 * authorized) says so and is never repeated here. A directory creation is
 * successful only once its category is registered: a creation whose
 * registration, recording or cleanup is not settled is presented as
 * unfinished, pointing to Recovery Details, and says what became of a folder,
 * its protection and its settlement only as far as the summary's
 * `directory`, `compensation`, `phase` and `transition` establish them.
 *
 * Presentation reads (a category's slug to name an enablement's exact
 * target, a category count for an activity) are never evidence of a commit
 * and never decide one; they may only refuse early what the worker would
 * refuse too.
 */
import { ProjectNotFoundError } from './project-service.js';
import {
  AssetCategoryNotFoundError,
  ProjectArchivedError,
  ProjectAssetCategoryError,
} from './project-asset-category-service.js';
import { AssetCategoryValidationError } from './asset-category-validation.js';
import { isProjectArchived } from './project-state.js';

/**
 * A native category outcome that is neither a success nor one of the
 * existing refusals: nothing was changed (busy, unavailable), the outcome is
 * unknown, or physical work is unfinished. `notice` names the existing
 * notice registry entry; `outcome` is the bounded native standing an
 * enhanced response carries.
 */
export class NativeCategoryOutcomeError extends Error {
  constructor({ notice, status, message, outcome = null }) {
    super(message);
    this.name = 'NativeCategoryOutcomeError';
    this.notice = notice;
    this.status = status;
    this.outcome = outcome;
  }
}

const NOT_COMMITTED = 'NATIVE_NOT_COMMITTED';

// Lone UTF-16 surrogates reach the database as U+FFFD through the existing
// transport (better-sqlite3 encodes strings as UTF-8); the native request is
// JSON the worker decodes as UTF-8, so the same replacement is made here.
// Length and trimming are unchanged: U+FFFD is one code unit, as the lone
// surrogate was, and neither is whitespace.
function wellFormed(value) {
  return typeof value === 'string' ? value.toWellFormed() : '';
}

function fieldObject(fields) {
  if (Array.isArray(fields)) {
    return Object.fromEntries(fields.filter((f) => typeof f?.field === 'string').map((f) => [f.field, String(f.message)]));
  }
  return fields && typeof fields === 'object' ? { ...fields } : {};
}

function standing(summary) {
  if (!summary) return null;
  return {
    outcome: summary.outcome ?? null,
    operationId: summary.operation_id ?? null,
    directory: summary.directory ?? null,
    compensation: summary.compensation ?? null,
    phase: summary.phase ?? null,
    transition: summary.transition ?? null,
    refusal: summary.refusal ?? null,
  };
}

const unknownOutcome = (outcome = null) => new NativeCategoryOutcomeError({
  notice: 'category_outcome_unknown',
  status: 500,
  message: 'The change could not be confirmed.',
  outcome,
});

const unsettledCreation = (outcome) => new NativeCategoryOutcomeError({
  notice: 'category_create_unsettled',
  status: 500,
  message: 'The category folder change has not finished being recorded.',
  outcome,
});

// Worker or client refusals of the request itself, at admission or of its
// delivered specification: deterministic, and nothing was admitted or
// executed, so nothing changed and the worker is not unavailable.
const REJECTED_REQUESTS = new Set([
  'malformed_message', 'unsupported_job', 'invalid_request', 'duplicate_submission', 'coordination_held',
  'gate_mismatch', 'limit_exceeded', 'specification_declared', 'specification_undeclared',
  'specification_out_of_order', 'specification_too_large', 'specification_incomplete',
]);

// A client failure, by whether the job can have run (processing-client
// `deliverCategoryJob`). Only typed codes decide; diagnostic text never does.
function deliveryFailure(error) {
  if (error?.code === 'native_busy') {
    return new NativeCategoryOutcomeError({ notice: 'category_native_busy', status: 503, message: error.message });
  }
  if (error?.code === 'outcome_unknown') return unknownOutcome();
  if (error?.code === 'not_executed' && error.cause?.code === 'project_not_found') {
    return new ProjectNotFoundError(error.cause.message);
  }
  if (REJECTED_REQUESTS.has(error?.code) || (error?.code === 'not_executed' && REJECTED_REQUESTS.has(error.cause?.code))) {
    return new ProjectAssetCategoryError('The category change was not accepted.', { code: NOT_COMMITTED });
  }
  return new NativeCategoryOutcomeError({ notice: 'category_native_unavailable', status: 503, message: error?.message ?? '' });
}

// Whether a creation's physical standing is fully settled: no operation, or
// one settled with nothing left unrecorded, and its directory either
// untouched, existing, or compensated with that compensation recorded.
function physicallySettled(summary) {
  const phaseSettled = summary.phase === null || summary.phase === undefined || summary.phase === 'settled';
  const noTransition = summary.transition === null || summary.transition === undefined;
  const directory = summary.directory ?? null;
  const directorySettled = directory === null || directory === 'existing'
    || (directory === 'compensated' && summary.compensation === 'recorded');
  return phaseSettled && noTransition && directorySettled && summary.unrecorded === undefined;
}

// Refusals that are a conflict with existing state. Every other refusal
// (`not_registered`, `changed`, `invalid`, a missing project or category, a
// code this module does not know, or none) is not answered 409 merely
// because the creation was refused.
const CONFLICT_REFUSALS = new Set(['archived', 'in_use', 'slug_taken', 'exists', 'link', 'wrong_type']);

// Compensation values that establish this operation issued a removal.
const ISSUED_COMPENSATIONS = new Set(['unanswered', 'recorded', 'unrecorded']);

// A creation that registered nothing and is not physically settled. Physical
// standing, business refusal and settlement are separate facts of the
// summary, and each notice claims only what they establish together:
// - `directory` alone reports what became of a folder this operation created
//   (`kept`/`created` remains, `compensated` removed, `uncertain` unknown);
//   any other value, `null` included, establishes neither a created folder
//   nor its absence, so it is presented as unfinished settlement alone.
// - A removal's protection is said to remain only when its recording
//   certainly did not commit (`compensation` and `transition` both
//   `unrecorded`); an uncertain recording may already have released it.
// - An `uncertain` directory is removal-specific only when `compensation`
//   names an issued removal; a settled operation with none issued (the
//   worker's `NotIssued` under a settled end) established no disposition at
//   all and has nothing left to check again.
// A missing project or category here is answered 500 with this notice and
// the native standing rather than 404, which would discard both while the
// operation still needs recovery; settled ones keep their 404.
function unsettledCreationFailure(summary, outcome) {
  const status = summary.outcome === 'refused' && CONFLICT_REFUSALS.has(summary.refusal) ? 409 : 500;
  const directory = summary.directory ?? null;
  const compensation = summary.compensation ?? null;
  const transition = summary.transition ?? null;
  const settled = summary.phase === 'settled' && transition === null && summary.unrecorded === undefined;
  let notice = 'category_create_unfinished';
  if (directory === 'kept' || directory === 'created') notice = 'category_create_refused_unsettled';
  else if (directory === 'compensated') {
    if (compensation === 'unrecorded' && transition === 'unrecorded') notice = 'category_create_removal_unrecorded';
    else if (compensation === 'recorded' && transition !== 'uncertain') notice = 'category_create_removed_unsettled';
    else notice = 'category_create_removed_unconfirmed';
  } else if (directory === 'uncertain') {
    if (settled) notice = 'category_create_folder_unestablished';
    else if (ISSUED_COMPENSATIONS.has(compensation)) notice = 'category_create_removal_uncertain';
  }
  const message = settled
    ? 'The change was not saved, and what became of its folder was not established.'
    : 'The change was not saved, and its operation has not settled.';
  return new NativeCategoryOutcomeError({ notice, status, message, outcome });
}

/**
 * @param {object} deps
 * @param {object} deps.processing - the native processing client
 *   (`manageCategoryCatalogue`, `createCategoryDirectory`)
 * @param {object} deps.projects - project records (`findById`), presentation only
 * @param {object} deps.categories - the category repository, presentation only
 * @param {object} [deps.applicationLogger]
 */
export function createNativeCategoryManagement({ processing, projects, categories, applicationLogger = null } = {}) {
  if (typeof processing?.manageCategoryCatalogue !== 'function' || typeof processing?.createCategoryDirectory !== 'function') {
    throw new Error('createNativeCategoryManagement requires the native processing client.');
  }
  if (!projects || !categories) throw new Error('createNativeCategoryManagement requires its presentation readers.');

  function logActivity(event, projectId, context = {}) {
    try {
      applicationLogger?.info?.({
        event, kind: 'activity', subsystem: 'assets', message: 'Asset category activity completed.', projectId, context,
      });
    } catch {
      // Activity logging must never alter a completed category mutation.
    }
  }

  async function catalogue(projectId, operation, members) {
    let summary;
    try {
      summary = await processing.manageCategoryCatalogue({
        projectId, specification: { project: projectId, operation, ...members },
      });
    } catch (error) {
      throw deliveryFailure(error);
    }
    if (!summary) throw unknownOutcome();
    switch (summary.outcome) {
      case 'committed': return summary;
      case 'refused':
        switch (summary.refusal) {
          case 'project_not_found': throw new ProjectNotFoundError(projectId);
          case 'project_archived': throw new ProjectArchivedError(projectId);
          case 'category_not_found': throw new AssetCategoryNotFoundError(members.category ?? null);
          case 'invalid': throw new AssetCategoryValidationError(fieldObject(summary.fields));
          default: throw new ProjectAssetCategoryError('The category change was refused.', { code: NOT_COMMITTED });
        }
      case 'uncertain': throw unknownOutcome({ outcome: 'uncertain' });
      // `failed` (certainly not committed) and `stopped` (before any attempt).
      default: throw new ProjectAssetCategoryError('The category change was not saved.', { code: NOT_COMMITTED });
    }
  }

  async function create(projectId, target) {
    let summary;
    try {
      summary = await processing.createCategoryDirectory({ projectId, target });
    } catch (error) {
      throw deliveryFailure(error);
    }
    if (!summary) throw unknownOutcome();
    const outcome = standing(summary);
    if (summary.outcome === 'created' || summary.outcome === 'enabled') return summary;
    if (summary.outcome === 'uncertain') {
      throw new NativeCategoryOutcomeError({
        notice: 'category_create_unconfirmed', status: 500, message: 'Whether the change was saved could not be confirmed.', outcome,
      });
    }
    if (summary.outcome === 'unregistered' || summary.outcome === 'unrecorded') throw unsettledCreation(outcome);
    if (!physicallySettled(summary)) throw unsettledCreationFailure(summary, outcome);
    if (summary.outcome !== 'refused') {
      throw new ProjectAssetCategoryError('The category change was not saved.', { code: NOT_COMMITTED });
    }
    switch (summary.refusal) {
      case 'invalid': throw new AssetCategoryValidationError(fieldObject(summary.fields));
      case 'archived': throw new ProjectArchivedError(projectId);
      case 'project_missing': throw new ProjectNotFoundError(projectId);
      case 'category_missing': throw new AssetCategoryNotFoundError(target.categoryId ?? null);
      case 'slug_taken':
        throw new ProjectAssetCategoryError('A category with this directory slug already exists.', { code: 'SLUG_CONFLICT' });
      case 'in_use':
        throw new ProjectAssetCategoryError('The category folder is held by native work that has not settled yet.', {
          code: 'DIRECTORY_IN_USE',
        });
      case 'exists':
      case 'link':
      case 'wrong_type':
        throw new ProjectAssetCategoryError('The category path is occupied by another entry.', { code: 'DESTINATION_OCCUPIED' });
      // Decided before anything was issued: a specification the worker does
      // not accept, or a directory longer than any supported path. Like a
      // `failed` job whose project storage could not be reached first, a
      // definite "not saved", never an unknown outcome.
      case 'malformed':
      case 'unsupported':
      default:
        throw new ProjectAssetCategoryError('The category change was not saved.', { code: NOT_COMMITTED });
    }
  }

  return {
    /** An enabled Add: the worker creates the directory and appends the category. */
    async add(projectId, { displayName, directorySlug }) {
      const summary = await create(projectId, {
        mode: 'add', displayName: wellFormed(displayName), slug: wellFormed(directorySlug),
      });
      logActivity('asset_category.created', projectId, { categoryId: summary.category_id, enabled: true });
      return { categoryId: summary.category_id };
    },

    async rename(projectId, categoryId, displayName) {
      const summary = await catalogue(projectId, 'rename', { category: categoryId, display_name: wellFormed(displayName) });
      if (summary.changed === true) logActivity('asset_category.renamed', projectId, { categoryId });
      return { changed: summary.changed === true };
    },

    /**
     * Enable (the worker accepts an existing valid directory or creates a
     * missing one) or disable (database-only). The activity is recorded only
     * when the worker's own committed transaction changed the state.
     */
    async setEnabled(projectId, categoryId, enabled) {
      if (!enabled) {
        const summary = await catalogue(projectId, 'disable', { category: categoryId });
        if (summary.changed === true) logActivity('asset_category.disabled', projectId, { categoryId, enabled: false });
        return { changed: summary.changed === true };
      }
      // The exact target identity the worker binds and revalidates.
      const category = categories.findProjectCategoryById(projectId, categoryId);
      if (!category) {
        const project = projects.findById(projectId);
        if (project && isProjectArchived(project)) throw new ProjectArchivedError(projectId);
        throw new AssetCategoryNotFoundError(categoryId);
      }
      const summary = await create(projectId, { mode: 'enable', categoryId, slug: category.directory_slug });
      if (summary.changed === true) logActivity('asset_category.enabled', projectId, { categoryId, enabled: true });
      return { changed: summary.changed === true };
    },

    async reorder(projectId, orderedIds) {
      const summary = await catalogue(projectId, 'reorder', { ordered_category_ids: orderedIds });
      if (summary.changed === true) logActivity('asset_category.reordered', projectId, { categoryCount: summary.count });
      return { changed: summary.changed === true, count: summary.count };
    },

    /** The worker's authoritative adjacent move, decided against the order it reads. */
    async move(projectId, categoryId, direction) {
      const summary = await catalogue(projectId, 'move', { category: categoryId, direction });
      if (summary.changed === true) {
        let categoryCount = null;
        try {
          categoryCount = categories.listProjectCategories(projectId).length;
        } catch {
          categoryCount = null;
        }
        logActivity('asset_category.reordered', projectId, { categoryCount });
      }
      return { changed: summary.changed === true };
    },

    async setProjectPreference(projectId, value) {
      const summary = await catalogue(projectId, 'preference', { value: wellFormed(value) });
      return { mode: summary.preference?.mode ?? null, categoryId: summary.preference?.category_id ?? null };
    },

    /**
     * The native delivery of a verified keyed disabled creation
     * (`orchestrator.completeNatively`'s `deliver`): one `create_disabled`
     * catalogue job whose admission and completion transactions the worker
     * owns, resolved as the orchestrator's native ledger outcome. `ticket`
     * is the request's exact original ticket: with the claims' type and scope
     * and the canonical intent it is the creation the request's own native
     * authority must bind when the job's specification is authorized.
     */
    async createDisabled(projectId, { claims, fingerprint, intent }, { ticket } = {}) {
      let summary;
      try {
        summary = await processing.manageCategoryCatalogue({
          projectId,
          creation: {
            ticket,
            operationType: claims.operationType,
            targetScope: claims.targetScope,
            displayName: intent.displayName,
            directorySlug: intent.directorySlug,
          },
          specification: {
            project: projectId,
            operation: 'create_disabled',
            claims: {
              operation_id: claims.operationId,
              generation: claims.generation,
              owner_key: claims.ownerKey,
              operation_type: claims.operationType,
              target_scope: claims.targetScope,
              admission_deadline: claims.admissionDeadline,
              capability: claims.capability,
            },
            fingerprint: { version: fingerprint.version, digest: fingerprint.digest },
            intent: { display_name: intent.displayName, directory_slug: intent.directorySlug },
          },
        });
      } catch (error) {
        if (error?.code === 'native_busy') return { disposition: 'busy' };
        if (error?.code === 'outcome_unknown') return { disposition: 'outcome-unknown' };
        if (error?.code === 'not_executed') return { disposition: 'not-run' };
        return { disposition: 'unavailable' };
      }
      const keyed = summary?.keyed;
      if (!keyed || typeof keyed.disposition !== 'string') return { disposition: 'outcome-unknown' };
      const result = keyed.result
        ? { state: keyed.result.state, id: keyed.result.category_id ?? null, record: summary.category ?? null }
        : null;
      return {
        disposition: keyed.disposition,
        replayed: keyed.replayed === true,
        state: keyed.state ?? null,
        outcomeCode: keyed.outcome_code ?? null,
        fields: keyed.replayed === true ? null : fieldObject(summary.fields),
        result,
      };
    },
  };
}
