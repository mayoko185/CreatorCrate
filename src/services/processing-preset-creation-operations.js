/**
 * ID-07.2e — production Save as preset and Import presets creation adapters
 * for the shared idempotent creation foundation
 * (creation-operation-orchestrator.js, ID-01..ID-03).
 *
 *   processing.preset.create   POST /processing/presets — Save as preset in
 *                              the Convert, Workflow Prompt and Watermark
 *                              processing dialogs. Scope:
 *                              `processing-presets:<operationType>` (one
 *                              installation-wide preset catalogue per
 *                              processing type: `convert`, `workflow-prompt`,
 *                              `watermark`).
 *
 *   processing.preset.import   POST /processing/presets/import — Import
 *                              presets (a portable preset bundle) in the same
 *                              three dialogs. Same scopes.
 *
 * The system presets, Rename, Update, Delete and Export are NOT creation
 * types. Both types require a key: the scripted dialogs send one through the
 * shared controller, and an unkeyed request is answered 428
 * CREATION_KEY_REQUIRED before any domain work.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding). Of a preset: the
 * processing type, the exact submitted display name (no trim, no case
 * folding: the domain's trim applies to what it stores) and the submitted
 * configuration as its key-sorted JSON text (JSON member order is not part of
 * the intent; every value, including numbers and array order, is). Of an
 * import: the processing type and the whole bundle likewise. The processing
 * type must be the one the ticket's scope names. Refused before admission
 * (`input-invalid`, ticket unused): any other field, a missing, repeated or
 * non-text name or type, a configuration or bundle that is not a plain JSON
 * object, a forbidden prototype key anywhere, in a configuration a filesystem
 * path key anywhere, and one nested deeper or written longer than Core takes.
 * Excluded: transport (CSRF, ticket) and a preset's top-level `watermarkId`.
 * Save as preset has always accepted that field and never bound it (a
 * preset's Watermark is runtime-only), so it is accepted with any value and
 * is not part of the intent.
 *
 * Both are created by CreatorCrate Core (`completion` and `ledger` 'native'):
 * its admission and completion transactions write the presets, their stable
 * result identity (migrations 058 and 059) and the receipt, and it alone reads
 * that ledger afterwards. It receives the exact text the fingerprint is of.
 * Bundle versions, validation, normalization, the NOCASE per-type name
 * uniqueness and an import's ` (n)` names are its decisions; a refusal is a
 * definitive rejected receipt with nothing else written (a genuine naming
 * conflict is `PRESET_NAME_TAKEN`, distinct from a replayed success). An
 * import is one batch, whatever the bundle's size.
 *
 * A receipt tells which preset or batch it is of, never settings, which have
 * no small bound: `readNativeResults` reads them. A replayed import answers
 * its original counts and those of its presets that still exist, in bundle
 * order. Activity logging stays at the route's delivery boundary (first
 * confirmed commit only).
 */
import { presentProcessingPreset, PROCESSING_PRESET_OPERATION_TYPES } from './processing-preset-service.js';
import { CreationInputError, defineCreationAdapter } from './creation-operation-orchestrator.js';

export const PROCESSING_PRESET_CREATE_OPERATION = 'processing.preset.create';
export const PROCESSING_PRESET_IMPORT_OPERATION = 'processing.preset.import';

const SCOPE_PREFIX = 'processing-presets:';
const OPERATION_TYPES = new Set(Object.values(PROCESSING_PRESET_OPERATION_TYPES));
const LABELS = Object.freeze({
  convert: 'Convert presets',
  'workflow-prompt': 'Workflow Prompt presets',
  watermark: 'Watermark presets',
});

/** The creation scope of one processing type's preset catalogue. */
export function processingPresetCreationScope(operationType) {
  return `${SCOPE_PREFIX}${operationType}`;
}

function operationTypeOfScope(scope) {
  if (typeof scope !== 'string' || !scope.startsWith(SCOPE_PREFIX)) return null;
  const operationType = scope.slice(SCOPE_PREFIX.length);
  return OPERATION_TYPES.has(operationType) ? operationType : null;
}

/** Versioned by name: a released code never changes meaning. */
export const PROCESSING_PRESET_CREATION_REFUSALS = Object.freeze({
  PRESET_INVALID: 'The preset was not saved because its name or settings were not accepted.',
  PRESET_NAME_TAKEN: 'The preset was not saved because a preset with this name already exists.',
});

export const PROCESSING_PRESET_IMPORT_REFUSALS = Object.freeze({
  PRESET_BUNDLE_INVALID: 'The presets were not imported because the preset bundle was not accepted.',
});

const MALFORMED_MESSAGE = 'The submission is malformed.';
// The processing routes' own structural refusals (routes/processing.js).
const DANGEROUS_KEYS = new Set(['__proto__', 'prototype', 'constructor']);
const FORBIDDEN_PATH_KEYS = new Set(['watermarkPath', 'scaleMapPath', 'projectRoot']);
// The deepest nesting Core reads (`presets::text::DEPTH`).
const MAX_DEPTH = 64;
// The longest canonical text the request's native authority can fingerprint
// and bind within its own fixed memory. No request reaches it but one whose
// numbers are written far longer than they were submitted (`1e20`).
const MAX_TEXT_BYTES = 192 * 1024;

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(fields) {
  return new CreationInputError(MALFORMED_MESSAGE, fields ? { fields } : undefined);
}

function isPlainObject(value) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}

// Refuses, under `field`, what cannot be part of the document `label` names; `is`
// and `contains` are its verbs.
function assertDocument(value, rules, depth = 1) {
  const {
    field, label, is, contains, paths,
  } = rules;
  const refuse = (message) => malformed({ [field]: message });
  if (value !== null && typeof value === 'object') {
    if (depth > MAX_DEPTH) throw refuse(`${label} ${is} nested too deeply.`);
    if (Array.isArray(value)) {
      for (const item of value) assertDocument(item, rules, depth + 1);
      return;
    }
    if (!isPlainObject(value)) throw refuse(`${label} must contain only plain JSON objects and arrays.`);
    for (const [key, item] of Object.entries(value)) {
      if (DANGEROUS_KEYS.has(key)) throw refuse(`${label} ${contains} a forbidden key.`);
      if (paths && FORBIDDEN_PATH_KEYS.has(key)) throw refuse(`${key} is not accepted by processing routes.`);
      assertDocument(item, rules, depth + 1);
    }
    return;
  }
  if (typeof value === 'number' ? !Number.isFinite(value) : value !== null && !['string', 'boolean'].includes(typeof value)) {
    throw refuse(`${label} ${is} not valid JSON.`);
  }
}

// Key-sorted JSON text: member order is presentation, every value is intent.
function sortedJson(value) {
  if (Array.isArray(value)) return `[${value.map(sortedJson).join(',')}]`;
  if (value && typeof value === 'object') {
    return `{${Object.keys(value).sort().map((key) => `${JSON.stringify(key)}:${sortedJson(value[key])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}

function documentText(value, rules) {
  assertDocument(value, rules);
  const text = sortedJson(value);
  if (Buffer.byteLength(text) > MAX_TEXT_BYTES) throw malformed({ [rules.field]: `${rules.label} ${rules.is} too large.` });
  return text;
}

function requireText(input, field, label) {
  if (!Object.hasOwn(input, field)) throw malformed({ [field]: `${label} is required.` });
  const value = input[field];
  if (typeof value !== 'string') throw malformed({ [field]: `${label} must be a single text value.` });
  if (!value.isWellFormed()) throw malformed({ [field]: `${label} contains invalid characters.` });
  return value;
}

// The submission's processing type. The ticket names one type's catalogue; a
// body for another type is not this operation's intent.
function requireOperationType(input, fields, scope, label) {
  if (!isPlainObject(input)) throw malformed();
  if (Object.keys(input).some((key) => !fields.has(key))) throw malformed();
  const operationType = requireText(input, 'operationType', 'Processing type');
  if (operationType !== operationTypeOfScope(scope)) {
    throw malformed({ operationType: `The ${label} belongs to a different processing type.` });
  }
  return operationType;
}

const PRESET_FIELDS = new Set(['operationType', 'displayName', 'config', 'watermarkId']);
const PRESET_SETTINGS = Object.freeze({ field: 'config', label: 'Preset settings', is: 'are', contains: 'contain', paths: true });

function canonicalizePreset(input, { scope } = {}) {
  const operationType = requireOperationType(input, PRESET_FIELDS, scope, 'preset');
  const displayName = requireText(input, 'displayName', 'Preset name');
  if (!Object.hasOwn(input, 'config') || !isPlainObject(input.config)) {
    throw malformed({ config: 'Preset settings must be a JSON object.' });
  }
  const config = documentText(input.config, PRESET_SETTINGS);
  return {
    intent: { operationType, displayName, config },
    fingerprintFields: [['operationType', operationType], ['displayName', displayName], ['config', config]],
  };
}

const BUNDLE_FIELDS = new Set(['creatorcrate', 'version', 'operationType', 'presets']);
// A path key in a bundle is the bundle rule's to refuse, by a receipt.
const BUNDLE = Object.freeze({ field: 'presets', label: 'The preset bundle', is: 'is', contains: 'contains', paths: false });

function canonicalizeImport(input, { scope } = {}) {
  const operationType = requireOperationType(input, BUNDLE_FIELDS, scope, 'preset bundle');
  const bundle = documentText(input, BUNDLE);
  return {
    intent: { operationType, bundle },
    fingerprintFields: [['operationType', operationType], ['bundle', bundle]],
  };
}

// ─── Adapters ──────────────────────────────────────────────────────────────

function presetAdapter({ refusals, readNativeResults, ...adapter }) {
  return defineCreationAdapter({
    execution: 'database',
    keyEnforcement: 'required',
    refusalCodes: Object.keys(refusals),
    parseScope(raw) {
      return operationTypeOfScope(raw) ? raw : null;
    },
    // Issuance is open: preset catalogues are installation-wide.
    authorizeScope({ scope }) {
      return operationTypeOfScope(scope) !== null;
    },
    completion: 'native',
    ledger: 'native',
    readNativeResults,
    describeRefusal(code) {
      return refusals[code] ? { message: refusals[code] } : null;
    },
    describeScope({ scope }) {
      return LABELS[operationTypeOfScope(scope)] || 'Processing presets';
    },
    ...adapter,
  });
}

/**
 * The production processing preset creation adapters (Save as preset, Import presets).
 * @param {object} deps
 * @param {object} deps.reads - Core's processing reads (catalogue-client.js)
 */
export function createProcessingPresetCreationAdapters({ reads } = {}) {
  if (typeof reads?.createdPresets !== 'function') {
    throw new TypeError('createProcessingPresetCreationAdapters requires the Core processing reads.');
  }
  // The operations whose result still exists, each as `present` makes it.
  const resultsOf = (present) => async (operationIds) => new Map(
    [...await reads.createdPresets(operationIds)]
      .map(([operationId, created]) => [operationId, present(created)])
      .filter(([, result]) => result !== undefined),
  );
  return [
    presetAdapter({
      operationType: PROCESSING_PRESET_IMPORT_OPERATION,
      label: 'Import presets',
      refusals: PROCESSING_PRESET_IMPORT_REFUSALS,
      canonicalize: canonicalizeImport,
      presentNativeResult: ({ entity }) => ({
        operationType: entity.operation_type, imported: entity.imported, renamed: entity.renamed,
      }),
      readNativeResults: resultsOf(({ batch, presets }) => batch && {
        operationType: batch.operation_type,
        imported: batch.imported,
        renamed: batch.renamed,
        presets: presets.map(presentProcessingPreset),
      }),
    }),
    presetAdapter({
      operationType: PROCESSING_PRESET_CREATE_OPERATION,
      label: 'Save as preset',
      refusals: PROCESSING_PRESET_CREATION_REFUSALS,
      canonicalize: canonicalizePreset,
      presentNativeResult: ({ entity }) => ({
        id: entity.id, operationType: entity.operation_type, displayName: entity.display_name,
      }),
      readNativeResults: resultsOf(({ presets: [preset] }) => preset && presentProcessingPreset(preset)),
    }),
  ];
}
