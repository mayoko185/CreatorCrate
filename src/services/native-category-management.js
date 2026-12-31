/**
 * The categories of an existing project, in the application's terms. CreatorCrate
 * Core manages them: `directories` (native/category-directory-client.js) asks
 * it for what creates or deletes a category's directory, an enabled Add, an
 * enablement and a deletion, and `catalogue`
 * (native/category-catalogue-client.js) for every change of the database alone.
 *
 * Core owns every business decision: validation, the project and category
 * identity, slug uniqueness, ordering and adjacent movement, the enabled
 * state, the preference, the directory, keyed admission and completion, and
 * every physical outcome, registration, compensation and settlement. This
 * module builds the typed request from what the route parsed, awaits Core's
 * retained summary, and translates it into the error classes and notices the
 * routes present. It writes nothing, opens no transaction and has nothing to
 * fall back to.
 *
 * Truthfulness. A decision Core reports committed or definitively refused is
 * presented as such. One known not to have committed (failed, stopped, never
 * run, never admitted) says nothing changed. One whose commit may have applied
 * (`uncertain`, or a delivery lost after the job was authorized) says so and
 * is never repeated here. A directory creation is successful only once its
 * category is registered: a creation whose registration, recording or cleanup
 * is not settled is presented as unfinished, pointing to Recovery Details, and
 * says what became of a folder, its protection and its settlement only as far
 * as the summary's `directory`, `compensation`, `phase` and `transition`
 * establish them. A deletion that neither registered nor settled is presented
 * as unconfirmed, likewise pointing there.
 *
 * Presentation reads (a category's slug to name an enablement's or deletion's
 * exact target, or a replayed creation's) are never evidence of a commit and
 * never decide one; they may only refuse early what Core would refuse too.
 */
import { CatalogueChangeError } from '../native/catalogue-changes.js';
import { ProjectNotFoundError } from './project-service.js';
import { AssetCategoryNotFoundError } from './asset-category-service.js';
import { AssetCategoryValidationError, assertPositiveIntegerId } from './asset-category-validation.js';
import { isProjectArchived } from './project-state.js';
import { refusesAuthority } from '../native/request-authority.js';

export class ProjectArchivedError extends Error {
  constructor(projectId) {
    super(`Project ${projectId} is archived and cannot be modified.`);
    this.name = 'ProjectArchivedError';
    this.status = 409;
  }
}

/** A change Core refused, or did not make: the category and its directory are as they were. */
export class ProjectAssetCategoryError extends Error {
  constructor(message, { code } = {}) {
    super(message);
    this.name = 'ProjectAssetCategoryError';
    this.code = code;
  }
}

/**
 * A native category outcome that is neither a success nor one of the
 * existing refusals: nothing was changed (busy, unavailable), the outcome is
 * unknown, or physical work is unfinished. `notice` names the existing
 * notice registry entry; `outcome` is the bounded native standing an
 * enhanced response carries, null where nothing was changed.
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

const unknownOutcome = (outcome = { outcome: 'unknown' }) => new NativeCategoryOutcomeError({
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

// This process itself still works on the project's files (native/project-hold.js).
const projectBusy = () => new NativeCategoryOutcomeError({
  notice: 'category_project_busy', status: 409, message: 'Another project operation is already in progress.',
});

// A change without an answer (native/retained-operation.js). A refusal of the
// request's own authority stays what it is.
function undecided(error) {
  if (!(error instanceof CatalogueChangeError)) return error;
  if (error.disposition === 'uncertain') return unknownOutcome();
  if (error.busy) return new NativeCategoryOutcomeError({ notice: 'category_native_busy', status: 503, message: error.message });
  if (REJECTED_REQUESTS.has(error.cause?.code)) {
    return new ProjectAssetCategoryError('The category change was not accepted.', { code: NOT_COMMITTED });
  }
  return new NativeCategoryOutcomeError({ notice: 'category_native_unavailable', status: 503, message: error.message });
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

// What of a deletion establishes that nothing of it can still happen: no
// operation was recorded, or the one that was is settled.
const deletionSettled = (summary) => summary.operation_id === null || summary.phase === 'settled';

// Activity logging must never alter a completed category change.
function activityOf(applicationLogger) {
  return (event, projectId, context = {}) => {
    try {
      applicationLogger?.info?.({
        event, kind: 'activity', subsystem: 'assets', message: 'Asset category activity completed.', projectId, context,
      });
    } catch {
      // See above.
    }
  };
}

/**
 * @param {object} deps
 * @param {ReturnType<import('../native/category-catalogue-client.js').createCategoryCatalogueClient>} deps.catalogue
 * @param {ReturnType<import('../native/category-directory-client.js').createCategoryDirectoryClient>} deps.directories
 * @param {{ categories: (projectId: number) => Promise<object|null> }} deps.reads
 *   Core's project reads (catalogue-client.js), presentation only
 * @param {{ refresh: () => Promise<void> }} deps.settings
 *   the request's settings (request-settings.js), read again after every
 *   change Core was asked for, so that nothing the request shows afterwards
 *   is from before it
 * @param {object} [deps.applicationLogger]
 */
export function createNativeCategoryManagement({
  catalogue, directories, reads, settings, applicationLogger = null,
} = {}) {
  if (typeof catalogue?.decide !== 'function' || typeof catalogue?.createDisabled !== 'function') {
    throw new Error('createNativeCategoryManagement requires the category catalogue client.');
  }
  if (typeof directories?.add !== 'function' || typeof directories.enable !== 'function' || typeof directories.remove !== 'function') {
    throw new Error('createNativeCategoryManagement requires the category directory client.');
  }
  if (typeof reads?.categories !== 'function') throw new Error('createNativeCategoryManagement requires the Core project reads.');
  if (typeof settings?.refresh !== 'function') throw new Error('createNativeCategoryManagement requires the request settings.');
  const logActivity = activityOf(applicationLogger);

  // A change that certainly was not asked for has made nothing stale.
  async function answered(ask) {
    let summary;
    try {
      summary = await ask();
    } catch (error) {
      if (error instanceof CatalogueChangeError && error.disposition === 'uncertain') await settings.refresh();
      throw error;
    }
    await settings.refresh();
    return summary;
  }

  async function decide(projectId, operation, members) {
    let summary;
    try {
      summary = await answered(() => catalogue.decide(projectId, operation, members));
    } catch (error) {
      throw undecided(error);
    }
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

  // The project as Core tells it, with its categories.
  async function told(projectId) {
    assertPositiveIntegerId(projectId, 'projectId');
    const found = await reads.categories(projectId);
    if (!found) throw new ProjectNotFoundError(projectId);
    return found;
  }

  // The project a change of a directory is about, with its categories. Where it
  // cannot be read, nothing was asked for.
  async function changeable(projectId) {
    let found;
    try {
      found = await told(projectId);
    } catch (error) {
      if (error instanceof ProjectNotFoundError || error instanceof AssetCategoryValidationError || refusesAuthority(error)) throw error;
      throw new NativeCategoryOutcomeError({ notice: 'category_native_unavailable', status: 503, message: error?.message ?? '' });
    }
    if (isProjectArchived(found.project)) throw new ProjectArchivedError(projectId);
    return found;
  }

  async function targeted(projectId, categoryId) {
    const { project, categories } = await changeable(projectId);
    const category = categories.find((each) => each.id === categoryId);
    if (!category) throw new AssetCategoryNotFoundError(categoryId);
    return { project, slug: category.directory_slug };
  }

  // Asks for one creation of a directory; resolves with its summary once its
  // category is registered.
  async function create(projectId, categoryId, ask) {
    let summary;
    try {
      summary = await answered(ask);
    } catch (error) {
      throw undecided(error);
    }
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
      case 'category_missing': throw new AssetCategoryNotFoundError(categoryId);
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

  const categoriesOf = async (projectId) => {
    try {
      return (await reads.categories(projectId))?.categories ?? null;
    } catch {
      return null;
    }
  };

  // The category a keyed creation made, as its adapter presents it. Core tells
  // no slug: it is the delivered intent's where Core found that intent to be
  // the one the operation was submitted with, and otherwise read.
  async function createdCategory(projectId, { keyed, category }, intent) {
    if (!keyed.result) return null;
    const { state, category_id: id } = keyed.result;
    if (state !== 'available') return { state };
    if (category?.id !== id || category.project_id !== projectId) return { state: 'unavailable' };
    const slug = keyed.disposition === 'committed'
      ? intent.directorySlug
      : (await categoriesOf(projectId))?.find((each) => each.id === id)?.directory_slug ?? null;
    return { state, entity: { ...category, directory_slug: slug } };
  }

  return {
    /** A project's categories, disabled ones included, in their order; an archived project's as well. */
    async list(projectId) {
      return (await told(projectId)).categories;
    },

    /** An enabled Add: Core creates the directory and appends the category. */
    async add(projectId, { displayName, directorySlug }) {
      const { project } = await changeable(projectId);
      const summary = await create(projectId, null, () => directories.add(
        project, { displayName: wellFormed(displayName), slug: wellFormed(directorySlug) }, projectBusy,
      ));
      logActivity('asset_category.created', projectId, { categoryId: summary.category_id, enabled: true });
      return { categoryId: summary.category_id };
    },

    /**
     * Enables a category: Core accepts an existing valid directory or creates
     * a missing one. The activity is recorded only when its own committed
     * transaction changed the state.
     */
    async enable(projectId, categoryId) {
      const { project, slug } = await targeted(projectId, categoryId);
      const summary = await create(projectId, categoryId, () => directories.enable(project, { categoryId, slug }, projectBusy));
      if (summary.changed === true) logActivity('asset_category.enabled', projectId, { categoryId, enabled: true });
      return { changed: summary.changed === true };
    },

    /**
     * Deletes a category no asset refers to, with its directory if that is
     * empty. Core removes the directory only once the deletion committed, and
     * puts it back where that was refused.
     */
    async delete(projectId, categoryId) {
      const { project, slug } = await targeted(projectId, categoryId);
      let summary;
      try {
        summary = await answered(() => directories.remove(project, { categoryId, slug }, projectBusy));
      } catch (error) {
        throw undecided(error);
      }
      if (summary.outcome === 'deleted') {
        logActivity('asset_category.deleted', projectId, { categoryId });
        return;
      }
      if (summary.outcome !== 'refused') {
        if (deletionSettled(summary)) throw new ProjectAssetCategoryError(`Category "${slug}" was not deleted.`, { code: NOT_COMMITTED });
        throw new NativeCategoryOutcomeError({
          notice: 'category_delete_unconfirmed', status: 500, message: 'Whether the category was deleted could not be confirmed.', outcome: standing(summary),
        });
      }
      const refusal = (code, message) => new ProjectAssetCategoryError(message, { code });
      switch (summary.refusal) {
        case 'has_assets': throw refusal('HAS_ASSETS', `Category "${slug}" still has referenced assets. Disable it instead.`);
        case 'not_empty': throw refusal('NOT_EMPTY', `Category directory "${slug}" is not empty. Disable it instead.`);
        case 'in_use': throw refusal('IN_USE', `Category "${slug}" is used by work that has not settled yet.`);
        case 'category_missing': throw new AssetCategoryNotFoundError(categoryId);
        case 'archived': throw new ProjectArchivedError(projectId);
        case 'changed': throw refusal('CONCURRENT_MODIFICATION', `Category directory "${slug}" changed during deletion.`);
        // Refused as it was registered: the row stands and its directory was put back.
        case 'not_registered': throw refusal('NOT_DELETED', `Category "${slug}" could not be deleted. Its directory was kept.`);
        default: throw refusal('PATH_UNSAFE', `Category path "${slug}" cannot be removed.`);
      }
    },

    async rename(projectId, categoryId, displayName) {
      const summary = await decide(projectId, 'rename', { category: categoryId, display_name: wellFormed(displayName) });
      if (summary.changed === true) logActivity('asset_category.renamed', projectId, { categoryId });
      return { changed: summary.changed === true };
    },

    /** Its directory and what is in it stay as they are. */
    async disable(projectId, categoryId) {
      const summary = await decide(projectId, 'disable', { category: categoryId });
      if (summary.changed === true) logActivity('asset_category.disabled', projectId, { categoryId, enabled: false });
      return { changed: summary.changed === true };
    },

    async reorder(projectId, orderedIds) {
      const summary = await decide(projectId, 'reorder', { ordered_category_ids: orderedIds });
      if (summary.changed === true) logActivity('asset_category.reordered', projectId, { categoryCount: summary.count });
      return { changed: summary.changed === true, count: summary.count };
    },

    /** One place `up` or `down`, in the order Core finds as it decides. */
    async move(projectId, categoryId, direction) {
      const summary = await decide(projectId, 'move', { category: categoryId, direction });
      if (summary.changed === true) logActivity('asset_category.reordered', projectId, { categoryCount: summary.count });
      return { changed: summary.changed === true };
    },

    /** Stores `inherit`, `all`, or `category:<id>` of an enabled category of the project. */
    async setProjectPreference(projectId, value) {
      const summary = await decide(projectId, 'preference', { value: wellFormed(value) });
      return { mode: summary.preference?.mode ?? null, categoryId: summary.preference?.category_id ?? null };
    },

    /** Records a first creation once, after the delivery that itself committed it. */
    recordCreated(projectId, { id }) {
      logActivity('asset_category.created', projectId, { categoryId: id, enabled: false });
    },

    /**
     * The native delivery of a verified keyed disabled creation
     * (`orchestrator.completeNatively`'s `deliver`), whose admission and
     * completion transactions are Core's, as the orchestrator's ledger
     * outcome. `ticket` is the request's exact original ticket.
     */
    async createDisabled(projectId, delivered, { ticket }) {
      let summary;
      try {
        summary = await answered(() => catalogue.createDisabled(projectId, delivered, { ticket }));
      } catch (error) {
        if (!(error instanceof CatalogueChangeError)) return { disposition: 'not-run' };
        if (error.disposition === 'uncertain') return { disposition: 'outcome-unknown' };
        return { disposition: error.busy ? 'busy' : 'unavailable' };
      }
      const { keyed } = summary;
      if (!keyed || typeof keyed.disposition !== 'string') return { disposition: 'outcome-unknown' };
      return {
        disposition: keyed.disposition,
        replayed: keyed.replayed === true,
        state: keyed.state ?? null,
        outcomeCode: keyed.outcome_code ?? null,
        fields: keyed.replayed === true ? null : fieldObject(summary.fields),
        result: await createdCategory(projectId, summary, delivered.intent),
      };
    },
  };
}
