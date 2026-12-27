/**
 * Production Release creation adapters for the shared idempotent creation
 * foundation (creation-operation-orchestrator.js).
 *
 *   releases.release.create   POST /releases, standard flow: the New Release
 *                             dialogs of the Dashboard and Releases pages and
 *                             the standalone New Release form (/releases/new).
 *                             Scope: `releases`. Those forms choose the
 *                             Project inside the form, so the Project is part
 *                             of the submitted intent, never of the scope.
 *
 *   releases.selected-assets-release.create
 *                             POST /releases, `releaseCreateFlow=selected-assets`:
 *                             the Project Assets New Release dialog and the
 *                             Releases handoff dialog the 307 preparation
 *                             (POST /projects/:id/assets/create-release → POST
 *                             /releases?new=assets) opens. Scope:
 *                             `project:<id>`. The intent is the standard one
 *                             plus the ordered attachment payload (see
 *                             canonicalSelectedAssetIds).
 *
 *   releases.category-release.create
 *                             POST /projects/:projectId/asset-categories/
 *                             :categoryId/create-release: a Release from the
 *                             category's present assets. Scope:
 *                             `project:<projectId>:category:<categoryId>`
 *                             (both ids come from the route path).
 *
 * The standard type refuses a keyed request of selected-asset shape before
 * admission. All three types require a key: an unkeyed request is answered
 * 428 CREATION_KEY_REQUIRED and creates or admits nothing. The selected-asset
 * 307 preparation is not a creation and needs no key.
 *
 * Canonical intent (fingerprint, typed encoding): the Project id, the
 * exact title, Description and Notes strings, the effective schedule, the
 * Release link and the platform selection, each exactly as the domain will
 * create it. Documented equivalences (the domain treats them identically):
 * omitted title / Description / Notes = '' (the domain reads a missing value
 * as empty); an empty or omitted date, time or link = none; "No set release
 * date" selected = no date and no time, whatever stale date/time fields were
 * sent; an omitted platform selection (`selectedPlatformsPresent` absent:
 * platforms are not touched) is NOT the same as an explicitly empty one
 * (present, none selected), and both are fingerprinted distinctly. Platforms
 * keep their submitted order and duplicates (the domain refuses duplicates),
 * so no two submissions with different outcomes share an identity. Transport
 * (CSRF, ticket), `returnTo`, the retained-schedule draft fields,
 * `publishedDate` (always none on creation) and `expectedPatreonUrl`
 * (update-only) are excluded.
 *
 * The Release is created by CreatorCrate Core (`completion` and `ledger`
 * 'native'): its admission and completion transactions write the Release,
 * its attachments in their order, its platforms, its stable result identity
 * and the receipt, and it alone reads that ledger afterwards. Whether the
 * Project, its category and its assets are still eligible and every field is
 * accepted are its decisions; a refusal is a definitive rejected receipt with
 * nothing else written. Activity logging stays at the route's delivery
 * boundary (first confirmed commit only).
 */
import { formatLocalDate, formatLocalTime } from '../util/date.js';
import { CreationInputError, defineCreationAdapter } from './creation-operation-orchestrator.js';

export const RELEASE_CREATE_OPERATION = 'releases.release.create';
/** The one scope of standard Release creation (the Project is in the intent). */
export const RELEASE_CREATE_SCOPE = 'releases';
/**
 * Release creation from selected Project Assets (POST /releases,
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
 * Release creation from one Project asset category. The route names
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
const INVALID_FLOW_MESSAGE = 'Invalid release creation flow.';
const INVALID_PLATFORMS_MESSAGE = 'Invalid platform selection.';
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
      projectId, title, description, notes, ...schedule, patreonUrl, platforms: selectedPlatforms,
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

// The ordered attachment payload. The submitted ids exactly as the
// domain reads them: each a canonical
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

// The category route submits no domain fields: its whole intent is
// the target the path names. The existing route has always ignored the body,
// so any submitted field is ignored here too and never fingerprinted. Title
// (the category display name) and the attachment set (the category's present
// assets in browser order) are derived at execution; the schedule is this
// delivery's local time, which is this process's to tell and never decides
// identity. A replay returns the committed Release, never a recomputation.
function canonicalizeCategoryRelease(input, { scope }) {
  domainFields(input);
  const target = parseCategoryScope(scope);
  if (target === null) throw new CreationInputError('The creation target is invalid.');
  const now = new Date();
  return {
    intent: { delivery: { plannedDate: formatLocalDate(now), plannedTime: formatLocalTime(now) } },
    fingerprintFields: [
      ['projectId', target.projectId],
      ['categoryId', target.categoryId],
    ],
  };
}

// A Release as its creation answers with it.
const presented = ({ entity }) => ({
  id: entity.id, projectId: entity.project_id, title: entity.title, url: `/releases/${entity.id}`,
});

// With its attachments: the Manage Release Assets location its flow opens and
// how many it has now (on the first delivery, exactly those it was created with).
const presentedWithAssets = ({ entity }) => ({
  ...presented({ entity }), manageAssetsUrl: `/releases/${entity.id}/assets`, assetCount: entity.asset_count,
});

const describedBy = (refusals) => (code) => (refusals[code] ? { message: refusals[code] } : null);

/**
 * The production Release creation adapters (standard, selected-asset, then
 * category). `reads` are the catalogue's (catalogue-client.js), for what a
 * scope is named after. Core issues a ticket only while its Project, and its
 * category, exist; status, recovery and listing stay available for the
 * owner's history after that.
 */
export function createReleaseCreationAdapters({ reads }) {
  const shared = {
    execution: 'database',
    completion: 'native',
    ledger: 'native',
    keyEnforcement: 'required',
  };
  const withAssets = {
    ...shared,
    presentNativeResult: presentedWithAssets,
    // Where the existing native submission redirects: Manage Release Assets.
    resultLocation: ({ manageAssetsUrl }) => manageAssetsUrl,
  };
  return [
    defineCreationAdapter({
      ...shared,
      operationType: RELEASE_CREATE_OPERATION,
      label: 'New Release',
      refusalCodes: Object.keys(RELEASE_CREATION_REFUSALS),
      parseScope: (raw) => (raw === RELEASE_CREATE_SCOPE ? RELEASE_CREATE_SCOPE : null),
      // The Project is chosen inside the form and checked at execution.
      authorizeScope: ({ scope }) => scope === RELEASE_CREATE_SCOPE,
      canonicalize: canonicalizeRelease,
      presentNativeResult: presented,
      resultLocation: ({ url }) => url,
      describeRefusal: describedBy(RELEASE_CREATION_REFUSALS),
      describeScope: () => 'Releases',
    }),
    defineCreationAdapter({
      ...withAssets,
      operationType: RELEASE_SELECTED_ASSETS_CREATE_OPERATION,
      label: 'New Release from selected assets',
      refusalCodes: Object.keys(RELEASE_SELECTED_ASSETS_CREATION_REFUSALS),
      parseScope(raw) {
        const projectId = parseSelectedAssetsScope(raw);
        return projectId === null ? null : releaseSelectedAssetsCreationScope(projectId);
      },
      authorizeScope: ({ scope }) => parseSelectedAssetsScope(scope) !== null,
      canonicalize: canonicalizeSelectedAssetsRelease,
      describeRefusal: describedBy(RELEASE_SELECTED_ASSETS_CREATION_REFUSALS),
      async describeScope({ scope }) {
        const project = await reads.projects.find(parseSelectedAssetsScope(scope));
        return project ? `Releases of Project “${project.title}”` : null;
      },
    }),
    defineCreationAdapter({
      ...withAssets,
      operationType: RELEASE_CATEGORY_CREATE_OPERATION,
      label: 'New Release from asset category',
      refusalCodes: Object.keys(RELEASE_CATEGORY_CREATION_REFUSALS),
      parseScope(raw) {
        const target = parseCategoryScope(raw);
        return target === null ? null : releaseCategoryCreationScope(target.projectId, target.categoryId);
      },
      authorizeScope: ({ scope }) => parseCategoryScope(scope) !== null,
      canonicalize: canonicalizeCategoryRelease,
      describeRefusal: describedBy(RELEASE_CATEGORY_CREATION_REFUSALS),
      async describeScope({ scope }) {
        const target = parseCategoryScope(scope);
        if (target === null) return null;
        const context = await reads.assets.context(target.projectId);
        const category = context?.categories.find(({ id }) => id === target.categoryId);
        return category ? `Releases from category “${category.display_name}” of Project “${context.project.title}”` : null;
      },
    }),
  ];
}
