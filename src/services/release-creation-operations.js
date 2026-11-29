/**
 * ID-06.1 / ID-06.2 — production Release creation adapters for the shared
 * idempotent creation foundation (creation-operation-orchestrator.js,
 * ID-01..ID-03).
 *
 *   releases.release.create   POST /releases, standard flow — the New Release
 *                             dialogs of the Dashboard and Releases pages and
 *                             the standalone New Release form (/releases/new,
 *                             reached from Project Detail).
 *                             Scope: `releases`. Those forms choose the
 *                             Project inside the form, so the Project is part
 *                             of the submitted intent, never of the scope.
 *
 *   releases.selected-assets-release.create
 *                             POST /releases, `releaseCreateFlow=selected-assets`
 *                             (ID-06.2) — the Project Assets New Release
 *                             dialog and the Releases handoff dialog the
 *                             307 preparation (POST /projects/:id/assets/
 *                             create-release → POST /releases?new=assets)
 *                             opens. Scope: `project:<id>`. The intent is the
 *                             standard one plus the ordered attachment
 *                             payload (see canonicalSelectedAssetIds).
 *
 *   releases.category-release.create
 *                             POST /projects/:projectId/asset-categories/
 *                             :categoryId/create-release (ID-06.3) — a
 *                             Release from the category's present assets.
 *                             Scope: `project:<projectId>:category:<categoryId>`
 *                             (both ids come from the route path). Key
 *                             enforcement `required`: the route has no
 *                             rendered or scripted caller, so no supported
 *                             unkeyed consumer exists.
 *
 * The standard type refuses a keyed request of selected-asset shape before
 * admission; category-based creation (ID-06.3) is neither type. Key
 * enforcement stays `optional` for the two POST /releases types, because the
 * remaining callers share the route and still send no key; an unkeyed request
 * runs the existing route code.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding): the Project id, the
 * exact title, Description and Notes strings, the effective schedule, the
 * Release link and the platform selection, each exactly as the domain will
 * create it. Documented equivalences (the domain treats them identically):
 * omitted title / Description / Notes = '' (the domain reads a missing value
 * as empty); an empty or omitted date, time or link = none (`|| null`);
 * "No set release date" selected = no date and no time, whatever stale
 * date/time fields were sent (the route has always ignored them then); an
 * omitted platform selection (`selectedPlatformsPresent` absent: platforms
 * are not touched) is NOT the same as an explicitly empty one (present, none
 * selected) — both are fingerprinted distinctly. Platforms keep their
 * submitted order and duplicates (the domain refuses duplicates), so no two
 * submissions with different outcomes share an identity. Transport (CSRF,
 * ticket), `returnTo`, the retained-schedule draft fields, `publishedDate`
 * (always none on creation) and `expectedPatreonUrl` (update-only) are
 * excluded.
 *
 * Execution: `create` builds the existing Release service and repositories
 * over the transaction-scoped write handle of that one call (never the
 * app-graph `releaseService`), so the Release row, its platform selection and
 * its stable result identity (release_creation_operations) commit in the
 * orchestrator's completion transaction together with the committed receipt.
 * Current eligibility (Project exists, Project not archived, every field
 * valid) is re-checked there; a refusal becomes a definitive rejected receipt
 * with nothing written. Activity logging stays at the route's delivery
 * boundary (first confirmed commit only).
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import { createAppMetaRepository } from '../data/app-meta-repository.js';
import { createProjectRepository } from '../data/project-repository.js';
import {
  createReleaseCreationIdentityRecorder,
  createReleaseCreationResultReader,
} from '../data/release-creation-identity.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';
import { AssetCategoryNotFoundError } from './asset-category-service.js';
import { isProjectArchived } from './project-state.js';
import { AssetNotFoundError, createReleaseService, ReleaseValidationError } from './release-service.js';
import { createSocialPrepSettingsService } from './social-prep-settings-service.js';

export const RELEASE_CREATE_OPERATION = 'releases.release.create';
/** The one scope of standard Release creation (the Project is in the intent). */
export const RELEASE_CREATE_SCOPE = 'releases';
/** Result reference kind: `{ kind: 'release', id: releases.id, key: operation id }`. */
export const RELEASE_RESULT_KIND = 'release';

/**
 * ID-06.2 — Release creation from selected Project Assets (POST /releases,
 * `releaseCreateFlow=selected-assets`). Scope `project:<id>`: the selection
 * belongs to one Project's assets page, so the Project is the target, and the
 * submitted Project must be that one.
 */
export const RELEASE_SELECTED_ASSETS_CREATE_OPERATION = 'releases.selected-assets-release.create';

const SELECTED_ASSETS_SCOPE = /^project:([1-9][0-9]*)$/;

/** The creation scope of a selected-asset Release in Project `projectId`. */
export function releaseSelectedAssetsCreationScope(projectId) {
  return `project:${projectId}`;
}

function parseSelectedAssetsScope(raw) {
  if (typeof raw !== 'string') return null;
  const match = SELECTED_ASSETS_SCOPE.exec(raw);
  if (!match) return null;
  const id = Number(match[1]);
  return Number.isSafeInteger(id) ? id : null;
}

/**
 * ID-06.3 — Release creation from one Project asset category. The route names
 * the Project and the category, so both are the target: scope
 * `project:<projectId>:category:<categoryId>`.
 */
export const RELEASE_CATEGORY_CREATE_OPERATION = 'releases.category-release.create';

const CATEGORY_SCOPE = /^project:([1-9][0-9]*):category:([1-9][0-9]*)$/;

/** The creation scope of a Release from category `categoryId` of Project `projectId`. */
export function releaseCategoryCreationScope(projectId, categoryId) {
  return `project:${projectId}:category:${categoryId}`;
}

function parseCategoryScope(raw) {
  if (typeof raw !== 'string') return null;
  const match = CATEGORY_SCOPE.exec(raw);
  if (!match) return null;
  const projectId = Number(match[1]);
  const categoryId = Number(match[2]);
  if (!Number.isSafeInteger(projectId) || !Number.isSafeInteger(categoryId)) return null;
  return { projectId, categoryId };
}

/** Versioned by name: a released code never changes meaning. */
export const RELEASE_CATEGORY_CREATION_REFUSALS = Object.freeze({
  PROJECT_NOT_FOUND: 'The release was not created because its project is no longer available.',
  PROJECT_ARCHIVED: 'The release was not created because its project is archived.',
  CATEGORY_NOT_FOUND: 'The release was not created because its asset category is no longer available in this project.',
  RELEASE_INVALID: 'The release was not created because some of its values were not accepted.',
});

/** Versioned by name: a released code never changes meaning. */
export const RELEASE_SELECTED_ASSETS_CREATION_REFUSALS = Object.freeze({
  RELEASE_INVALID: 'The release was not created because some of its values were not accepted.',
  PROJECT_NOT_FOUND: 'The release was not created because its project is no longer available.',
  PROJECT_ARCHIVED: 'The release was not created because its project is archived.',
  ASSET_SELECTION_INVALID: 'The release was not created because its selected assets are no longer available in this project.',
});

/** Versioned by name: a released code never changes meaning. */
export const RELEASE_CREATION_REFUSALS = Object.freeze({
  RELEASE_INVALID: 'The release was not created because some of its values were not accepted.',
  PROJECT_NOT_FOUND: 'The release was not created because its project is no longer available.',
  PROJECT_ARCHIVED: 'The release was not created because its project is archived.',
});

// The messages the existing route and service show for these refusals.
const PROJECT_REQUIRED_MESSAGE = 'Project is required.';
const PROJECT_NOT_FOUND_MESSAGE = 'Project not found.';
const PROJECT_ARCHIVED_MESSAGE = 'Cannot create release for archived project.';
const INVALID_FLOW_MESSAGE = 'Invalid release creation flow.';
const INVALID_PLATFORMS_MESSAGE = 'Invalid platform selection.';
const FIX_FIELDS_MESSAGE = 'Fix the highlighted fields and try again.';
const NO_SET_RELEASE_DATE_VALUE = '1';
const SELECTED_ASSETS_FLOW = 'selected-assets';
// The messages the existing selected-asset route and service show.
const INVALID_SELECTION_FORMAT_MESSAGE = 'Invalid asset selection format.';
const INVALID_ASSET_IDS_MESSAGE = 'Asset IDs must be positive integers.';

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(field, message) {
  return new CreationInputError('The submission is malformed.', { fields: { [field]: message } });
}

function domainFields(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) {
    throw new CreationInputError('The submission is malformed.');
  }
  return input;
}

// One exact optional text value: absent → undefined. A repeated field (array),
// a parser-built object or a non-string is ambiguous and refused rather than
// coerced; ill-formed UTF-16 (a lone surrogate) is refused because it cannot
// be stored or fingerprinted without silently becoming another string.
function optionalText(fields, name, message = `${name} must be a single text value.`) {
  if (!Object.hasOwn(fields, name)) return undefined;
  const value = fields[name];
  if (typeof value !== 'string') throw malformed(name, message);
  if (!value.isWellFormed()) throw malformed(name, `${name} contains invalid characters.`);
  return value;
}

// The existing parser (parseStrictInt): a canonical positive integer, after
// trimming surrounding whitespace.
function canonicalProjectId(fields) {
  const raw = optionalText(fields, 'projectId', PROJECT_REQUIRED_MESSAGE);
  const text = raw === undefined ? '' : raw.trim();
  const id = /^[1-9][0-9]*$/.test(text) ? Number(text) : null;
  if (id === null || !Number.isSafeInteger(id) || String(id) !== text) {
    throw malformed('projectId', PROJECT_REQUIRED_MESSAGE);
  }
  return id;
}

function canonicalSchedule(fields) {
  // "No set release date" wins over any stale date/time fields (route rule).
  const noSet = optionalText(fields, 'noSetReleaseDate');
  if (noSet === NO_SET_RELEASE_DATE_VALUE) return { noSetReleaseDate: true, plannedDate: null, plannedTime: null };
  const plannedDate = optionalText(fields, 'plannedDate') || null;
  const plannedTime = optionalText(fields, 'plannedTime') || null;
  return { noSetReleaseDate: false, plannedDate, plannedTime };
}

// `selectedPlatformsPresent` distinguishes an explicitly empty selection
// (present, nothing checked) from an omitted one (absent: platforms are not
// touched). Values keep their submitted order and duplicates.
function canonicalPlatforms(fields) {
  if (!Object.hasOwn(fields, 'selectedPlatformsPresent')) return null;
  if (fields.selectedPlatformsPresent !== '1') throw malformed('selectedPlatforms', INVALID_PLATFORMS_MESSAGE);
  if (!Object.hasOwn(fields, 'selectedPlatforms')) return [];
  const raw = fields.selectedPlatforms;
  const values = Array.isArray(raw) ? raw : [raw];
  if (values.some((value) => typeof value !== 'string' || !value.isWellFormed())) {
    throw malformed('selectedPlatforms', 'Select valid configured platforms.');
  }
  return [...values];
}

// The Release fields both creation families submit (release-form-fields.njk),
// canonicalized identically: the Project id, title, Description, Notes, the
// effective schedule, the link and the platform selection.
function canonicalReleaseFields(fields) {
  const projectId = canonicalProjectId(fields);
  const title = optionalText(fields, 'title') ?? '';
  const description = optionalText(fields, 'description') ?? '';
  const notes = optionalText(fields, 'notes') ?? '';
  const schedule = canonicalSchedule(fields);
  const patreonUrl = optionalText(fields, 'patreonUrl') || null;
  const selectedPlatforms = canonicalPlatforms(fields);
  return {
    intent: {
      projectId,
      title,
      description,
      notes,
      plannedDate: schedule.plannedDate,
      plannedTime: schedule.plannedTime,
      patreonUrl,
      selectedPlatforms,
    },
    fingerprintFields: [
      ['projectId', projectId],
      ['title', title],
      ['description', description],
      ['notes', notes],
      ['noSetReleaseDate', schedule.noSetReleaseDate],
      ['plannedDate', schedule.plannedDate],
      ['plannedTime', schedule.plannedTime],
      ['patreonUrl', patreonUrl],
      ['platformsPresent', selectedPlatforms !== null],
      ['platforms', { list: selectedPlatforms ?? [] }],
    ],
  };
}

function canonicalizeRelease(input) {
  const fields = domainFields(input);
  // Selected-asset creation shares the route but is another operation family.
  if (Object.hasOwn(fields, 'releaseCreateFlow') || Object.hasOwn(fields, 'selectedAssetIds')) {
    throw malformed('general', INVALID_FLOW_MESSAGE);
  }
  return canonicalReleaseFields(fields);
}

// ID-06.2 — the ordered attachment payload. The submitted ids exactly as the
// domain reads them (validateAndNormalizeSelectedAssetIds): each a canonical
// positive integer, kept in first-occurrence order, a repeated id dropped
// where it repeats (the domain attaches it once, at its first position). A
// different order is a different Release (attachment order is the Release's
// manual order), so the list is fingerprinted in that order. A parser-built
// object, a non-string or a non-canonical id is refused rather than coerced.
function canonicalSelectedAssetIds(fields) {
  if (!Object.hasOwn(fields, 'selectedAssetIds')) return [];
  const raw = fields.selectedAssetIds;
  if (raw === '') return [];
  const values = Array.isArray(raw) ? raw : [raw];
  const ids = [];
  const seen = new Set();
  for (const value of values) {
    if (typeof value !== 'string') throw malformed('assetIds', INVALID_SELECTION_FORMAT_MESSAGE);
    const id = /^[1-9][0-9]*$/.test(value) ? Number(value) : null;
    if (id === null || !Number.isSafeInteger(id)) throw malformed('assetIds', INVALID_ASSET_IDS_MESSAGE);
    if (seen.has(id)) continue;
    seen.add(id);
    ids.push(id);
  }
  return ids;
}

function canonicalizeSelectedAssetsRelease(input, { scope }) {
  const fields = domainFields(input);
  const scopeProjectId = parseSelectedAssetsScope(scope);
  if (scopeProjectId === null) throw new CreationInputError('The creation target is invalid.');
  if (fields.releaseCreateFlow !== SELECTED_ASSETS_FLOW) throw malformed('general', INVALID_FLOW_MESSAGE);
  const release = canonicalReleaseFields(fields);
  // The Project is the scope's (the page the selection was made on).
  if (release.intent.projectId !== scopeProjectId) throw malformed('projectId', INVALID_FLOW_MESSAGE);
  const assetIds = canonicalSelectedAssetIds(fields);
  return {
    intent: { ...release.intent, assetIds },
    fingerprintFields: [
      ...release.fingerprintFields,
      // Fingerprint lists hold strings: each id in its canonical decimal form.
      ['assetIds', { list: assetIds.map(String) }],
    ],
  };
}

// ID-06.3 — the category route submits no domain fields: its whole intent is
// the target the path names. The existing route has always ignored the body,
// so any submitted field is ignored here too and never fingerprinted. Title
// (the category display name), schedule (now, browser-local) and the
// attachment set (the category's present assets in browser order) are
// derived at execution and stored in the committed graph; a replay returns
// that graph, never a recomputation.
function canonicalizeCategoryRelease(input, { scope }) {
  domainFields(input);
  const target = parseCategoryScope(scope);
  if (target === null) throw new CreationInputError('The creation target is invalid.');
  return {
    intent: { projectId: target.projectId, categoryId: target.categoryId },
    fingerprintFields: [
      ['projectId', target.projectId],
      ['categoryId', target.categoryId],
    ],
  };
}

// ─── Execution over the transaction-scoped handle ──────────────────────────

/**
 * The existing Release service, constructed over one scoped handle for one
 * execution, with the configured platforms read through the same handle. No
 * logger (activity is recorded at the delivery boundary after the first
 * confirmed commit) and no notification hook (creation schedules nothing).
 */
function scopedReleaseService(db) {
  const appMetaRepository = createAppMetaRepository(db);
  return createReleaseService({
    db,
    socialPrepSettingsService: createSocialPrepSettingsService({ appMetaRepository }),
  });
}

function refusalFor(error) {
  if (error instanceof ReleaseValidationError) {
    const fields = error.errors && typeof error.errors === 'object' ? { ...error.errors } : {};
    return new CreationRefusal('RELEASE_INVALID', { fields, message: fields.general || FIX_FIELDS_MESSAGE });
  }
  // Anything else is not a definitive refusal: the whole transaction rolls
  // back and the accepted operation stays retryable.
  return error;
}

function createRelease({ db, intent, operationId }) {
  // Eligibility is decided now, inside the completion transaction: the
  // Project may have been archived or deleted since the form was opened.
  const project = createProjectRepository(db).findById(intent.projectId);
  if (!project) {
    throw new CreationRefusal('PROJECT_NOT_FOUND', { fields: { projectId: PROJECT_NOT_FOUND_MESSAGE }, message: FIX_FIELDS_MESSAGE });
  }
  if (isProjectArchived(project)) {
    throw new CreationRefusal('PROJECT_ARCHIVED', { fields: { projectId: PROJECT_ARCHIVED_MESSAGE }, message: FIX_FIELDS_MESSAGE });
  }
  let release;
  try {
    release = scopedReleaseService(db).createRelease(project.id, {
      title: intent.title,
      description: intent.description,
      notes: intent.notes,
      plannedDate: intent.plannedDate,
      plannedTime: intent.plannedTime,
      publishedDate: null,
      patreonUrl: intent.patreonUrl,
      ...(intent.selectedPlatforms === null ? {} : { selectedPlatforms: [...intent.selectedPlatforms] }),
    });
  } catch (error) {
    throw refusalFor(error);
  }
  createReleaseCreationIdentityRecorder(db).record(release.id, operationId);
  return { resultRefs: [{ kind: RELEASE_RESULT_KIND, id: release.id, key: operationId }] };
}

// ID-06.2: the existing selected-asset creation (createReleaseWithSelectedAssets)
// over the same scoped handle: the asset checks (each asset exists, belongs
// to the Project and is present) run here, inside the completion transaction,
// and the Release, its ordered attachment rows, its platform selection and
// its identity row commit together with the receipt, or not at all.
function selectedAssetsRefusalFor(error) {
  if (error instanceof AssetNotFoundError) {
    return new CreationRefusal('ASSET_SELECTION_INVALID', { fields: { assets: error.message }, message: error.message });
  }
  if (error instanceof ReleaseValidationError) {
    const fields = error.errors && typeof error.errors === 'object' ? { ...error.errors } : {};
    const selection = fields.assetIds || fields.assets;
    if (selection) return new CreationRefusal('ASSET_SELECTION_INVALID', { fields, message: fields.general || selection });
  }
  return refusalFor(error);
}

function createSelectedAssetsRelease({ db, intent, operationId }) {
  const project = createProjectRepository(db).findById(intent.projectId);
  if (!project) {
    throw new CreationRefusal('PROJECT_NOT_FOUND', { fields: { projectId: PROJECT_NOT_FOUND_MESSAGE }, message: FIX_FIELDS_MESSAGE });
  }
  if (isProjectArchived(project)) {
    throw new CreationRefusal('PROJECT_ARCHIVED', { fields: { projectId: PROJECT_ARCHIVED_MESSAGE }, message: FIX_FIELDS_MESSAGE });
  }
  let release;
  try {
    release = scopedReleaseService(db).createReleaseWithSelectedAssets(project.id, {
      title: intent.title,
      description: intent.description,
      notes: intent.notes,
      plannedDate: intent.plannedDate,
      plannedTime: intent.plannedTime,
      publishedDate: null,
      patreonUrl: intent.patreonUrl,
      ...(intent.selectedPlatforms === null ? {} : { selectedPlatforms: [...intent.selectedPlatforms] }),
    }, [...intent.assetIds]);
  } catch (error) {
    throw selectedAssetsRefusalFor(error);
  }
  createReleaseCreationIdentityRecorder(db).record(release.id, operationId);
  return { resultRefs: [{ kind: RELEASE_RESULT_KIND, id: release.id, key: operationId }] };
}

// ID-06.3: the existing category creation (createReleaseFromCategory) over the
// same scoped handle: the category lookup, the present-only, browser-ordered
// membership read, the Release row and its attachment rows run inside the
// completion transaction and commit with the identity row and the receipt,
// or not at all. The archived check the existing route made before the
// service is decided here, at execution.
function createCategoryRelease({ db, intent, operationId }) {
  const project = createProjectRepository(db).findById(intent.projectId);
  if (!project) throw new CreationRefusal('PROJECT_NOT_FOUND', { message: PROJECT_NOT_FOUND_MESSAGE });
  if (isProjectArchived(project)) throw new CreationRefusal('PROJECT_ARCHIVED', { message: PROJECT_ARCHIVED_MESSAGE });
  let release;
  try {
    release = scopedReleaseService(db).createReleaseFromCategory(project.id, intent.categoryId);
  } catch (error) {
    if (error instanceof AssetCategoryNotFoundError) {
      throw new CreationRefusal('CATEGORY_NOT_FOUND', { message: 'Asset category not found.' });
    }
    throw refusalFor(error);
  }
  createReleaseCreationIdentityRecorder(db).record(release.id, operationId);
  return { resultRefs: [{ kind: RELEASE_RESULT_KIND, id: release.id, key: operationId }] };
}

// ─── Read hooks (read-only scoped handles) ─────────────────────────────────

// A committed receipt resolves to its Release only while
// release_creation_operations pairs the referenced id with the receipt's own
// operation id. Releases have no per-resource visibility beyond the
// authenticated (or visitor) owner the ledger already enforces, so an
// existing result is viewable — also after it or its Project was archived.
function resolveReleaseResult({ db, resultRefs: refs }) {
  const ref = Array.isArray(refs) ? refs.find((candidate) => candidate?.kind === RELEASE_RESULT_KIND) : null;
  if (!ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') return { state: 'unauthorized' };
  const release = createReleaseCreationResultReader(db).findCreatedRelease(ref.id, ref.key);
  if (!release) return { state: 'deleted' };
  return {
    state: 'available',
    result: {
      id: release.id,
      projectId: release.project_id,
      title: release.title,
      url: `/releases/${release.id}`,
    },
  };
}

// ID-06.2: the same identity rule, with the Manage Release Assets location
// the selected-asset flow opens and the Release's current attachment count
// (on the first delivery, exactly the attachments the operation created).
function resolveSelectedAssetsReleaseResult({ db, resultRefs: refs }) {
  const ref = Array.isArray(refs) ? refs.find((candidate) => candidate?.kind === RELEASE_RESULT_KIND) : null;
  if (!ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') return { state: 'unauthorized' };
  const reader = createReleaseCreationResultReader(db);
  const release = reader.findCreatedRelease(ref.id, ref.key);
  if (!release) return { state: 'deleted' };
  return {
    state: 'available',
    result: {
      id: release.id,
      projectId: release.project_id,
      title: release.title,
      url: `/releases/${release.id}`,
      manageAssetsUrl: `/releases/${release.id}/assets`,
      assetCount: reader.countReleaseAssets(release.id),
    },
  };
}

/** The production Release creation adapters (standard, then selected-asset). */
export function createReleaseCreationAdapters() {
  const release = defineCreationAdapter({
    operationType: RELEASE_CREATE_OPERATION,
    label: 'New Release',
    execution: 'database',
    // ID-06.1: the unkeyed selected-asset callers of ID-06.2 still share
    // POST /releases (category creation, ID-06.3, is its own route), so an unkeyed
    // request keeps the existing route code. Mandatory keys are a later
    // cutover once every caller of the route family sends one.
    keyEnforcement: 'optional',
    refusalCodes: Object.keys(RELEASE_CREATION_REFUSALS),
    parseScope(raw) {
      return raw === RELEASE_CREATE_SCOPE ? RELEASE_CREATE_SCOPE : null;
    },
    // The Project is chosen inside the form and checked at execution.
    authorizeScope({ scope }) {
      return scope === RELEASE_CREATE_SCOPE;
    },
    canonicalize: canonicalizeRelease,
    create: createRelease,
    resolveResult: resolveReleaseResult,
    resultLocation(result) {
      return typeof result?.url === 'string' ? result.url : null;
    },
    describeRefusal(code) {
      return RELEASE_CREATION_REFUSALS[code] ? { message: RELEASE_CREATION_REFUSALS[code] } : null;
    },
    describeScope() {
      return 'Releases';
    },
  });
  const selectedAssets = defineCreationAdapter({
    operationType: RELEASE_SELECTED_ASSETS_CREATE_OPERATION,
    label: 'New Release from selected assets',
    execution: 'database',
    // Shares POST /releases with the callers that still send no key.
    keyEnforcement: 'optional',
    refusalCodes: Object.keys(RELEASE_SELECTED_ASSETS_CREATION_REFUSALS),
    parseScope(raw) {
      const projectId = parseSelectedAssetsScope(raw);
      return projectId === null ? null : releaseSelectedAssetsCreationScope(projectId);
    },
    // Issuance requires the Project to exist now; eligibility (archived,
    // asset availability) is decided at execution. Status, recovery and
    // listing stay available for the owner's history after it is gone.
    authorizeScope({ db, scope, purpose }) {
      const projectId = parseSelectedAssetsScope(scope);
      if (projectId === null) return false;
      if (purpose !== 'issue') return true;
      return Boolean(db.prepare('SELECT 1 FROM projects WHERE id = ?').get(projectId));
    },
    canonicalize: canonicalizeSelectedAssetsRelease,
    create: createSelectedAssetsRelease,
    resolveResult: resolveSelectedAssetsReleaseResult,
    // Where the existing native submission redirects: Manage Release Assets.
    resultLocation(result) {
      return typeof result?.manageAssetsUrl === 'string' ? result.manageAssetsUrl : null;
    },
    describeRefusal(code) {
      return RELEASE_SELECTED_ASSETS_CREATION_REFUSALS[code] ? { message: RELEASE_SELECTED_ASSETS_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ db, scope }) {
      const projectId = parseSelectedAssetsScope(scope);
      if (projectId === null) return null;
      const project = db.prepare('SELECT title FROM projects WHERE id = ?').get(projectId);
      return project ? `Releases of Project “${project.title}”` : null;
    },
  });
  const category = defineCreationAdapter({
    operationType: RELEASE_CATEGORY_CREATE_OPERATION,
    label: 'New Release from asset category',
    execution: 'database',
    // ID-06.3: no rendered or scripted caller of the route exists (category
    // management does not offer it), so every submission must carry a key;
    // an unkeyed one is answered 428 after the route's existing validation.
    keyEnforcement: 'required',
    refusalCodes: Object.keys(RELEASE_CATEGORY_CREATION_REFUSALS),
    parseScope(raw) {
      const target = parseCategoryScope(raw);
      return target === null ? null : releaseCategoryCreationScope(target.projectId, target.categoryId);
    },
    // Issuance requires the category to exist in that Project now;
    // eligibility (archived, category still present) is decided at
    // execution. Status, recovery and listing stay available afterwards.
    authorizeScope({ db, scope, purpose }) {
      const target = parseCategoryScope(scope);
      if (target === null) return false;
      if (purpose !== 'issue') return true;
      return Boolean(db.prepare('SELECT 1 FROM project_asset_categories WHERE id = ? AND project_id = ?')
        .get(target.categoryId, target.projectId));
    },
    canonicalize: canonicalizeCategoryRelease,
    create: createCategoryRelease,
    // Same identity rule and Manage Release Assets location as ID-06.2.
    resolveResult: resolveSelectedAssetsReleaseResult,
    resultLocation(result) {
      return typeof result?.manageAssetsUrl === 'string' ? result.manageAssetsUrl : null;
    },
    describeRefusal(code) {
      return RELEASE_CATEGORY_CREATION_REFUSALS[code] ? { message: RELEASE_CATEGORY_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ db, scope }) {
      const target = parseCategoryScope(scope);
      if (target === null) return null;
      const row = db.prepare(`SELECT c.display_name AS category, p.title AS project
        FROM project_asset_categories c JOIN projects p ON p.id = c.project_id
        WHERE c.id = ? AND c.project_id = ?`).get(target.categoryId, target.projectId);
      return row ? `Releases from category “${row.category}” of Project “${row.project}”` : null;
    },
  });
  return [release, selectedAssets, category];
}
