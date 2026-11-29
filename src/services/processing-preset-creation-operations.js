/**
 * ID-07.2e — production Save as preset creation adapter for the shared
 * idempotent creation foundation (creation-operation-orchestrator.js,
 * ID-01..ID-03).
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
 *                              three dialogs (ID-07.3, see the section
 *                              below). Same scopes.
 *
 * Seeding, Rename, Update, Delete and Export are NOT creation types. Both
 * types require a key: the scripted dialogs send one through the shared
 * controller, and an unkeyed request is answered 428 CREATION_KEY_REQUIRED
 * before any domain work.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding): the processing type,
 * the exact submitted display name (no trim, no case folding: the domain's
 * trim applies to what it stores) and the submitted configuration as its
 * key-sorted JSON text (JSON member order is not part of the intent; every
 * value, including numbers and array order, is). The processing type must be
 * the one the ticket's scope names. Refused before admission
 * (`input-invalid`, ticket unused): anything but the three fields (and the
 * ignored `watermarkId`, see below), a
 * missing, repeated or non-text name or type, a configuration that is not a
 * plain JSON object, and the route's own structural refusals (a forbidden
 * prototype key or a filesystem path key anywhere in the configuration).
 * Excluded: transport (CSRF, ticket) and a top-level `watermarkId`. Save as
 * preset has always accepted that field and never bound it (a preset's
 * Watermark is runtime-only), so it is accepted with any value and is not
 * part of the intent.
 *
 * Execution: `create` runs the existing Save as preset rule
 * (createProcessingPresetRecord) over a preset repository built on the
 * transaction-scoped write handle of that one call (never the app-graph
 * service), so the preset row, its stable result identity (migration 058)
 * and the committed receipt commit in the orchestrator's completion
 * transaction together. Configuration validation and normalization and the
 * NOCASE per-type name uniqueness are the existing domain rules; their
 * refusal becomes a definitive rejected receipt with nothing written (a
 * genuine naming conflict is `PRESET_NAME_TAKEN`, distinct from a replayed
 * success). Any other error rolls the whole transaction back and the
 * operation stays retryable. Activity logging stays at the route's delivery
 * boundary (first confirmed commit only).
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import {
  createProcessingPresetCreationIdentityRecorder,
  createProcessingPresetCreationResultReader,
} from '../data/processing-preset-creation-identity.js';
import { createProcessingPresetRepository } from '../data/processing-preset-repository.js';
import {
  createProcessingPresetImportBatchReader,
  createProcessingPresetImportBatchRecorder,
} from '../data/processing-preset-import-batches.js';
import {
  createProcessingPresetRecord,
  importProcessingPresetBundleRecords,
  presentProcessingPresetRecord,
  PROCESSING_PRESET_OPERATION_TYPES,
  ProcessingPresetServiceError,
} from './processing-preset-service.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const PROCESSING_PRESET_CREATE_OPERATION = 'processing.preset.create';
/** Result reference kind: `{ kind, id: processing_presets.id, key: operation id }`. */
export const PROCESSING_PRESET_RESULT_KIND = 'processing_preset';
export const PROCESSING_PRESET_IMPORT_OPERATION = 'processing.preset.import';
/**
 * Result reference kind of a keyed bundle import: exactly one reference per
 * import whatever the bundle size (`{ kind, id:
 * processing_preset_import_batches.id, key: operation id }`).
 */
export const PROCESSING_PRESET_IMPORT_RESULT_KIND = 'processing_preset_import';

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

/** The existing name-conflict message (the domain's PRESET_NAME_CONFLICT). */
export const PRESET_NAME_TAKEN_MESSAGE = 'A preset with that operation type and display name already exists.';

/** Versioned by name: a released code never changes meaning. */
export const PROCESSING_PRESET_CREATION_REFUSALS = Object.freeze({
  PRESET_INVALID: 'The preset was not saved because its name or settings were not accepted.',
  PRESET_NAME_TAKEN: 'The preset was not saved because a preset with this name already exists.',
});

const MALFORMED_MESSAGE = 'The submission is malformed.';
// The processing routes' own structural refusals (routes/processing.js).
const DANGEROUS_KEYS = new Set(['__proto__', 'prototype', 'constructor']);
const FORBIDDEN_PATH_KEYS = new Set(['watermarkPath', 'scaleMapPath', 'projectRoot']);

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(fields) {
  return new CreationInputError(MALFORMED_MESSAGE, fields ? { fields } : undefined);
}

function isPlainObject(value) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}

function assertSafeConfig(value) {
  if (Array.isArray(value)) {
    value.forEach(assertSafeConfig);
    return;
  }
  if (value !== null && typeof value === 'object') {
    if (!isPlainObject(value)) throw malformed({ config: 'Preset settings must contain only plain JSON objects and arrays.' });
    for (const [key, item] of Object.entries(value)) {
      if (DANGEROUS_KEYS.has(key)) throw malformed({ config: 'Preset settings contain a forbidden key.' });
      if (FORBIDDEN_PATH_KEYS.has(key)) throw malformed({ config: `${key} is not accepted by processing routes.` });
      assertSafeConfig(item);
    }
    return;
  }
  if (typeof value === 'number' && !Number.isFinite(value)) throw malformed({ config: 'Preset settings are not valid JSON.' });
  if (value === undefined || typeof value === 'function' || typeof value === 'symbol' || typeof value === 'bigint') {
    throw malformed({ config: 'Preset settings are not valid JSON.' });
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

function requireText(input, field, label) {
  if (!Object.hasOwn(input, field)) throw malformed({ [field]: `${label} is required.` });
  const value = input[field];
  if (typeof value !== 'string') throw malformed({ [field]: `${label} must be a single text value.` });
  if (!value.isWellFormed()) throw malformed({ [field]: `${label} contains invalid characters.` });
  return value;
}

const PRESET_FIELDS = new Set(['operationType', 'displayName', 'config', 'watermarkId']);

function canonicalizePreset(input, { scope } = {}) {
  if (!isPlainObject(input)) throw malformed();
  if (Object.keys(input).some((key) => !PRESET_FIELDS.has(key))) throw malformed();
  const operationType = requireText(input, 'operationType', 'Processing type');
  // The ticket names one processing type's catalogue; a body for another
  // type is not this operation's intent.
  if (operationType !== operationTypeOfScope(scope)) {
    throw malformed({ operationType: 'The preset belongs to a different processing type.' });
  }
  const displayName = requireText(input, 'displayName', 'Preset name');
  if (!Object.hasOwn(input, 'config') || !isPlainObject(input.config)) {
    throw malformed({ config: 'Preset settings must be a JSON object.' });
  }
  assertSafeConfig(input.config);
  const configText = sortedJson(input.config);
  return {
    intent: { operationType, displayName, config: JSON.parse(configText) },
    fingerprintFields: [['operationType', operationType], ['displayName', displayName], ['config', configText]],
  };
}

// ─── Execution over the transaction-scoped handle ──────────────────────────

function createPreset({ db, intent, operationId }) {
  let preset;
  try {
    preset = createProcessingPresetRecord(createProcessingPresetRepository(db), {
      operationType: intent.operationType,
      displayName: intent.displayName,
      // An owned copy: the admitted intent is frozen and the domain
      // normalizers are free to build on what they are given.
      config: JSON.parse(JSON.stringify(intent.config)),
    });
  } catch (error) {
    if (error instanceof ProcessingPresetServiceError) {
      if (error.code === 'PRESET_NAME_CONFLICT') {
        throw new CreationRefusal('PRESET_NAME_TAKEN', {
          fields: { displayName: PRESET_NAME_TAKEN_MESSAGE },
          message: PROCESSING_PRESET_CREATION_REFUSALS.PRESET_NAME_TAKEN,
        });
      }
      const field = error.code === 'INVALID_PRESET_NAME' ? 'displayName' : 'config';
      throw new CreationRefusal('PRESET_INVALID', {
        fields: { [field]: error.message || PROCESSING_PRESET_CREATION_REFUSALS.PRESET_INVALID },
        message: error.message || PROCESSING_PRESET_CREATION_REFUSALS.PRESET_INVALID,
      });
    }
    // Anything else is not a definitive refusal: the whole transaction rolls
    // back and the accepted operation stays retryable.
    throw error;
  }
  createProcessingPresetCreationIdentityRecorder(db).record(preset.id, operationId);
  return { resultRefs: [{ kind: PROCESSING_PRESET_RESULT_KIND, id: preset.id, key: operationId }] };
}

// A committed receipt resolves to its preset only while the identity row
// pairs the referenced id with the receipt's own operation id. A deleted
// preset (its row cascaded away), or another one under a reused id or name,
// is the original result being deleted.
function resolvePresetResult({ db, resultRefs }) {
  const ref = Array.isArray(resultRefs)
    ? resultRefs.find((candidate) => candidate?.kind === PROCESSING_PRESET_RESULT_KIND) : null;
  if (!ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') return { state: 'unauthorized' };
  const record = createProcessingPresetCreationResultReader(db).findCreatedPreset(ref.id, ref.key);
  if (!record) return { state: 'deleted' };
  try {
    return { state: 'available', result: presentProcessingPresetRecord(record) };
  } catch (error) {
    if (!(error instanceof ProcessingPresetServiceError)) throw error;
    // A stored configuration the current release cannot read is still the
    // created preset; it is listed as invalid exactly like the preset list.
    return {
      state: 'available',
      result: {
        id: record.id, operationType: record.operation_type, displayName: record.display_name,
        systemKey: record.system_key, invalid: true,
      },
    };
  }
}

// ─── ID-07.3 — bundle import ───────────────────────────────────────────────
//
// Canonical intent: the processing type (it must be the ticket scope's) and
// the whole submitted bundle as its key-sorted JSON text (member order is
// presentation; every value, including preset order, is intent). Refused
// before admission (`input-invalid`, ticket unused): a body that is not a
// plain JSON object, any field but the bundle's four (`creatorcrate`,
// `version`, `operationType`, `presets`), a missing, repeated or non-text
// type, a type other than the scope's, and a forbidden prototype key or a
// non-JSON value anywhere. Everything else (marker, supported versions,
// entry shape, names, portable configuration) is the existing bundle rule,
// run inside the operation: its refusal is the definitive rejected receipt
// PRESET_BUNDLE_INVALID with nothing written.
//
// Execution runs the existing import rule (importProcessingPresetBundleRecords:
// validation, normalization, collision renaming, bundle order) over a
// repository built on the transaction-scoped write handle, then records one
// batch (migration 059) holding the summary and every imported preset in
// bundle order. Presets, batch and receipt commit together; any other error
// rolls everything back and the operation stays retryable. An empty bundle
// is still one batch. The receipt holds the single batch reference, so a
// bundle of any size fits the receipt's eight-reference limit.
//
// A replay answers the original summary (`imported`, `renamed`) and the
// batch's presets that still exist, in bundle order: a deleted member is
// left out (its row cascaded away) and an unrelated preset that reuses its id
// or name is never listed in its place.

export const PROCESSING_PRESET_IMPORT_REFUSALS = Object.freeze({
  PRESET_BUNDLE_INVALID: 'The presets were not imported because the preset bundle was not accepted.',
});

const BUNDLE_FIELDS = new Set(['creatorcrate', 'version', 'operationType', 'presets']);

function assertJsonValue(value) {
  if (Array.isArray(value)) {
    value.forEach(assertJsonValue);
    return;
  }
  if (value !== null && typeof value === 'object') {
    if (!isPlainObject(value)) throw malformed({ presets: 'The preset bundle must contain only plain JSON objects and arrays.' });
    for (const [key, item] of Object.entries(value)) {
      if (DANGEROUS_KEYS.has(key)) throw malformed({ presets: 'The preset bundle contains a forbidden key.' });
      assertJsonValue(item);
    }
    return;
  }
  if (typeof value === 'number' && !Number.isFinite(value)) throw malformed({ presets: 'The preset bundle is not valid JSON.' });
  if (value === undefined || typeof value === 'function' || typeof value === 'symbol' || typeof value === 'bigint') {
    throw malformed({ presets: 'The preset bundle is not valid JSON.' });
  }
}

function canonicalizeImport(input, { scope } = {}) {
  if (!isPlainObject(input)) throw malformed();
  if (Object.keys(input).some((key) => !BUNDLE_FIELDS.has(key))) throw malformed();
  const operationType = requireText(input, 'operationType', 'Processing type');
  if (operationType !== operationTypeOfScope(scope)) {
    throw malformed({ operationType: 'The preset bundle belongs to a different processing type.' });
  }
  assertJsonValue(input);
  const bundleText = sortedJson(input);
  return {
    intent: { operationType, bundle: JSON.parse(bundleText) },
    fingerprintFields: [['operationType', operationType], ['bundle', bundleText]],
  };
}

function importBundle({ db, intent, operationId }) {
  let summary;
  try {
    // An owned copy: the admitted intent is frozen.
    summary = importProcessingPresetBundleRecords(
      createProcessingPresetRepository(db), JSON.parse(JSON.stringify(intent.bundle)),
    );
  } catch (error) {
    if (error instanceof ProcessingPresetServiceError && error.code !== 'PRESET_IMPORT_UNAVAILABLE') {
      const message = error.message || PROCESSING_PRESET_IMPORT_REFUSALS.PRESET_BUNDLE_INVALID;
      throw new CreationRefusal('PRESET_BUNDLE_INVALID', { fields: { presets: message }, message });
    }
    throw error;
  }
  const batchId = createProcessingPresetImportBatchRecorder(db).record({
    operationId,
    operationType: intent.operationType,
    presetIds: summary.presets.map((preset) => preset.id),
    renamed: summary.renamed,
  });
  return { resultRefs: [{ kind: PROCESSING_PRESET_IMPORT_RESULT_KIND, id: batchId, key: operationId }] };
}

function presentStoredPreset(record) {
  try {
    return presentProcessingPresetRecord(record);
  } catch (error) {
    if (!(error instanceof ProcessingPresetServiceError)) throw error;
    return {
      id: record.id, operationType: record.operation_type, displayName: record.display_name,
      systemKey: record.system_key, invalid: true,
    };
  }
}

function resolveImportResult({ db, resultRefs }) {
  const ref = Array.isArray(resultRefs)
    ? resultRefs.find((candidate) => candidate?.kind === PROCESSING_PRESET_IMPORT_RESULT_KIND) : null;
  if (!ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') return { state: 'unauthorized' };
  const found = createProcessingPresetImportBatchReader(db).findBatch(ref.id, ref.key);
  if (!found) return { state: 'deleted' };
  return {
    state: 'available',
    result: {
      operationType: found.batch.operation_type,
      imported: found.batch.imported_count,
      renamed: found.batch.renamed_count,
      presets: found.presets.map(presentStoredPreset),
    },
  };
}

/** The production processing preset creation adapters (Save as preset, Import presets). */
export function createProcessingPresetCreationAdapters() {
  return [defineCreationAdapter({
    operationType: PROCESSING_PRESET_IMPORT_OPERATION,
    label: 'Import presets',
    execution: 'database',
    keyEnforcement: 'required',
    refusalCodes: Object.keys(PROCESSING_PRESET_IMPORT_REFUSALS),
    parseScope(raw) {
      return operationTypeOfScope(raw) ? raw : null;
    },
    authorizeScope({ scope }) {
      return operationTypeOfScope(scope) !== null;
    },
    canonicalize: canonicalizeImport,
    create: importBundle,
    resolveResult: resolveImportResult,
    describeRefusal(code) {
      return PROCESSING_PRESET_IMPORT_REFUSALS[code] ? { message: PROCESSING_PRESET_IMPORT_REFUSALS[code] } : null;
    },
    describeScope({ scope }) {
      return LABELS[operationTypeOfScope(scope)] || 'Processing presets';
    },
  }), defineCreationAdapter({
    operationType: PROCESSING_PRESET_CREATE_OPERATION,
    label: 'Save as preset',
    execution: 'database',
    keyEnforcement: 'required',
    refusalCodes: Object.keys(PROCESSING_PRESET_CREATION_REFUSALS),
    parseScope(raw) {
      return operationTypeOfScope(raw) ? raw : null;
    },
    // Issuance is open: preset catalogues are installation-wide.
    authorizeScope({ scope }) {
      return operationTypeOfScope(scope) !== null;
    },
    canonicalize: canonicalizePreset,
    create: createPreset,
    resolveResult: resolvePresetResult,
    describeRefusal(code) {
      return PROCESSING_PRESET_CREATION_REFUSALS[code] ? { message: PROCESSING_PRESET_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ scope }) {
      return LABELS[operationTypeOfScope(scope)] || 'Processing presets';
    },
  })];
}
