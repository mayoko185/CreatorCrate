import {
  enhanceNumberInputs,
  refreshProjectAssetsAfterMutation,
  requestAppConfirmation,
  syncCreatorCrateDropdownFromNative,
} from './creatorcrate.js';
import {
  creatorCrateDropdownSummaryForNativeSelect,
  initializeCreatorCrateDropdown,
} from './client/dropdowns.js';
import { RECOVERY_DETAILS_SYNC_EVENT } from './client/processing-recovery-details.js';
import {
  createCreationIntent,
  creationOperationRegistry,
  renderCreationRecovery,
  runCreationAction,
} from './client/creation-operation.js';
import { collectArchiveOptions, initializeArchiveEditor, resetArchiveEditor, setArchiveEditorFrozen } from './client/archive-dialog.js';
import { NOTES_REORDER_INTERACTIVE_SELECTOR, refreshDedicatedReorder } from './client/dedicated-reorder.js';

/**
 * Processing actions: Rename, Convert, Workflow Prompt Editor, Watermark, and Archives
 * dialogs on /projects/:id/assets, plus the global Watermark/scale-map dialogs they
 * link to. One cohesive enhancement module, following the data-attribute +
 * delegated-event conventions used throughout creatorcrate.js.
 *
 * Dialog open/close/focus/Escape/scroll all come from the existing
 * [data-app-dialog] framework (enhanceAppDialogs) — this module only wires
 * the processing-specific behavior inside each dialog body.
 */

const ROOT_SELECTOR = '[data-processing-root]';
const MANAGE_WATERMARKS_SELECTOR = '[data-processing-manage-watermarks]';
const MANAGE_SCALE_MAP_SELECTOR = '[data-processing-manage-scale-map]';
const ASSET_CHECKBOX_SELECTOR = '.asset-select-checkbox';
const OPERATION_PLAN_PATH = (projectId, operation) => `/projects/${projectId}/assets/processing/${operation}/plan`;
const OPERATION_APPLY_PATH = (projectId, operation) => `/projects/${projectId}/assets/processing/${operation}/apply`;
const PROCESSING_JOB_PATH = (jobId) => `/processing/jobs/${encodeURIComponent(jobId)}`;
const PROCESSING_JOB_POLL_INTERVAL_MS = 1_000;
const AUTO_RESCAN_OPERATIONS = new Set(['rename', 'convert', 'watermark']);
const ACTIVE_PROCESSING_JOB_STATES = new Set(['queued', 'running']);
const TERMINAL_PROCESSING_JOB_STATES = new Set(['succeeded', 'failed', 'cancelled']);
const PROCESSING_RECOVERY_REQUIRED_CODE = 'PROCESSING_RECOVERY_REQUIRED';
const PROCESSING_RECOVERY_REQUIRED_STATUS = 'Manual recovery required. Inspect the project folder, run a manual scan, then run Preview again before applying.';
// Marks the automatic post-Apply refresh so the server never treats it as the
// user's manual scan (which is what clears a processing recovery gate).
const PROCESSING_REFRESH_SCAN_TRIGGER = 'processing-refresh';
const LEGACY_WATERMARK_ARCHIVE_FIELDS = new Set([
  'makeArchives', 'archiveIncludeResized', 'replaceExistingArchives', 'archiveFormat',
  'zipJpgQuality', 'zipWebpQuality', 'setName', 'archivePrefix', 'zipBaseName',
  'makeCbz', 'cbzJpgQuality', 'cbzPrefix', 'cbzFrom',
]);
const PORTABLE_PRESET_MARKER = 'processing-presets';
const PORTABLE_PRESET_VERSION = 1;
// Workflow-prompt bundles move to v2 because rules may carry `enabled: false`;
// releases that predate it reject marked v2 bundles instead of importing a
// disabled rule as enabled. Convert and Watermark stay on v1.
const PORTABLE_WORKFLOW_PRESET_VERSION = 2;
const PORTABLE_PRESET_VERSIONS = Object.freeze({
  convert: Object.freeze({ accepted: [PORTABLE_PRESET_VERSION], current: PORTABLE_PRESET_VERSION }),
  'workflow-prompt': Object.freeze({
    accepted: [PORTABLE_PRESET_VERSION, PORTABLE_WORKFLOW_PRESET_VERSION],
    current: PORTABLE_WORKFLOW_PRESET_VERSION,
  }),
  watermark: Object.freeze({ accepted: [PORTABLE_PRESET_VERSION], current: PORTABLE_PRESET_VERSION }),
});
const PORTABLE_PRESET_TYPES = new Set(['convert', 'workflow-prompt', 'watermark']);
const PORTABLE_PRESET_KEYS = new Set(['creatorcrate', 'version', 'operationType', 'presets']);
const PORTABLE_PRESET_ENTRY_KEYS = new Set(['displayName', 'config']);
const PORTABLE_CONVERT_KEYS = new Set(['format', 'quality', 'originalHandling']);
const PORTABLE_WORKFLOW_KEYS = new Set(['positive', 'negative']);
const PORTABLE_WATERMARK_KEYS = new Set([
  'mode', 'workflow', 'position', 'marginRatio', 'margin', 'marginPercent', 'marginPx', 'opacity',
  'primaryFormat', 'secondaryFormat', 'resizedFormat', 'quality', 'maxDimension', 'deleteSource', 'deleteOriginal', 'scale',
  'watermarkScale', 'scaleBasis', 'windowAspect', 'fixedWatermarkWidthPx', 'fixedWmPx', 'nudgeX',
  'nudgeY', 'nudgeXRatio', 'nudgeXPercent', 'nudgeYRatio', 'nudgeYPercent', 'allowOffCanvas',
  'containment', 'overwrite', 'unresizedSuffix', 'resizedSuffix', 'singleSuffix',
  'suffix', 'socialSuffix', 'suffixUnresized', 'suffixResized', 'outputCategorySlug', 'outputDir', 'outputDirectory', 'trimWatermark', 'watermarkBeforeResize', 'webpLossless', 'jpegBackground', 'makeArchives', 'makeCbz', 'archiveIncludeResized',
  'replaceExistingArchives', 'archiveFormat', 'zipJpgQuality', 'zipWebpQuality', 'setName',
  'archivePrefix', 'zipBaseName', 'cbzPrefix', 'cbzFrom', 'cbzJpgQuality',
]);
const PORTABLE_WATERMARK_BOOLEAN_KEYS = new Set([
  'deleteSource', 'deleteOriginal', 'allowOffCanvas', 'overwrite', 'trimWatermark',
  'watermarkBeforeResize', 'webpLossless', 'makeArchives', 'makeCbz', 'archiveIncludeResized',
  'replaceExistingArchives',
]);
const PORTABLE_WATERMARK_INTEGER_KEYS = new Set([
  'marginPx', 'quality', 'maxDimension', 'fixedWatermarkWidthPx', 'fixedWmPx', 'nudgeX', 'nudgeY',
  'zipJpgQuality', 'zipWebpQuality', 'cbzJpgQuality',
]);
const PORTABLE_WATERMARK_NUMBER_KEYS = new Set([
  'marginRatio', 'margin', 'marginPercent', 'opacity', 'scale', 'watermarkScale', 'windowAspect',
  'nudgeXRatio', 'nudgeXPercent', 'nudgeYRatio', 'nudgeYPercent',
]);
const PORTABLE_WATERMARK_STRING_KEYS = new Set([
  'mode', 'workflow', 'position', 'scaleBasis', 'containment',
  'unresizedSuffix', 'resizedSuffix', 'singleSuffix', 'suffix', 'socialSuffix', 'suffixUnresized', 'suffixResized',
  'outputCategorySlug', 'jpegBackground', 'archiveFormat', 'setName',
  'archivePrefix', 'zipBaseName', 'cbzPrefix', 'cbzFrom',
]);
const PORTABLE_WATERMARK_FORMAT_KEYS = new Set(['primaryFormat', 'secondaryFormat', 'resizedFormat']);
const PORTABLE_FORBIDDEN_KEY_NAMES = new Set([
  '__proto__', 'prototype', 'constructor', 'projectid', 'assetid', 'assetids', 'categoryid', 'scope',
  'directory', 'directories', 'outputdir', 'outputdirectory', 'outputcategoryid', 'recursive', 'watermarkid', 'watermarkassetid',
  'scalemapid', 'scalemap', 'absolutepath', 'path', 'relativepath', 'entries', 'watermarkpath',
  'watermarkfile', 'scalemappath', 'scalemapfile', 'generatedoutput', 'generatedstate',
  'systemkey', 'createdat', 'updatedat', 'configversion', 'operationtype', 'displayname', 'presetid', 'id',
]);

function isBound(element, key) {
  return element?.[`__ccProcessingBound_${key}`] === true;
}

function markBound(element, key) {
  if (element) element[`__ccProcessingBound_${key}`] = true;
}

function liveDocument(scope) {
  if (!scope) return globalThis.document || null;
  if (scope.nodeType === 9) return scope;
  return scope.ownerDocument || globalThis.document || null;
}

// ─── Fetch / envelope handling ──────────────────────────────────────────

class ProcessingRequestError extends Error {
  constructor(message, { field, status, code } = {}) {
    super(message);
    this.name = 'ProcessingRequestError';
    this.field = field;
    this.status = status;
    this.code = code;
  }
}

function isPlainJsonObject(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}

function cloneJson(value) {
  return JSON.parse(JSON.stringify(value));
}

function normalizeWatermarkSuffixAliases(config) {
  const normalized = cloneJson(config);
  const copyLegacySuffix = (canonicalKey, legacyKeys) => {
    if (Object.hasOwn(config, canonicalKey)) return;
    const legacyKey = legacyKeys.find((key) => typeof config[key] === 'string' && config[key].length > 0);
    if (legacyKey) normalized[canonicalKey] = config[legacyKey];
  };
  copyLegacySuffix('unresizedSuffix', ['suffixUnresized', 'singleSuffix', 'suffix', 'socialSuffix']);
  copyLegacySuffix('resizedSuffix', ['suffixResized']);
  ['singleSuffix', 'suffix', 'socialSuffix', 'suffixUnresized', 'suffixResized']
    .forEach((key) => delete normalized[key]);
  if (!Object.hasOwn(config, 'outputCategorySlug')) {
    const legacy = config.outputDir ?? config.outputDirectory;
    if (typeof legacy === 'string' && /^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(legacy)) {
      normalized.outputCategorySlug = legacy;
    }
  }
  delete normalized.outputDir;
  delete normalized.outputDirectory;
  return normalized;
}

function normalizeWatermarkOutputSlots(config) {
  const normalized = cloneJson(config);
  const hasCanonicalSlots = ['primaryFormat', 'secondaryFormat', 'resizedFormat']
    .some((key) => Object.hasOwn(config, key));
  const normalizeSlot = (value) => {
    if (value === undefined || value === null || value === '' || value === 'none') return null;
    const format = String(value).toLowerCase();
    return format === 'jpg' ? 'jpeg' : format;
  };

  if (hasCanonicalSlots) {
    normalized.primaryFormat = normalizeSlot(config.primaryFormat);
    normalized.secondaryFormat = normalizeSlot(config.secondaryFormat);
    normalized.resizedFormat = normalizeSlot(config.resizedFormat);
  } else {
    const primary = normalizeSlot(config.outputFormat ?? config.format ?? 'png');
    const secondary = Array.isArray(config.additionalFormats)
      ? normalizeSlot(config.additionalFormats[0])
      : null;
    const maxDimension = Number.isSafeInteger(config.maxDimension) && config.maxDimension > 0
      ? config.maxDimension
      : null;
    const includeNormal = maxDimension === null || config.alsoUnresized === true;
    normalized.primaryFormat = includeNormal ? primary : null;
    normalized.secondaryFormat = includeNormal ? secondary : null;
    normalized.resizedFormat = maxDimension === null ? null : primary;
  }

  ['outputFormat', 'format', 'alsoUnresized', 'additionalFormats', 'additionalFormatsResized']
    .forEach((key) => delete normalized[key]);
  return normalized;
}

function normalizeWatermarkPresetConfig(config) {
  return normalizeWatermarkOutputSlots(normalizeWatermarkSuffixAliases(config));
}

function portableKeyName(key) {
  return key.replace(/[^a-z0-9]/gi, '').toLowerCase();
}

function assertPortablePlainObject(value, label) {
  if (!isPlainJsonObject(value)) throw new ProcessingRequestError(`${label} must be a JSON object.`);
}

function assertPortableKeys(value, allowed, label) {
  assertPortablePlainObject(value, label);
  for (const key of Object.keys(value)) {
    if (!allowed.has(key)) {
      throw new ProcessingRequestError(`${label} contains an unsupported or runtime-only field.`);
    }
  }
}

function assertNoForbiddenPortableKeys(value, label = 'Preset settings') {
  if (Array.isArray(value)) {
    value.forEach((item) => assertNoForbiddenPortableKeys(item, label));
    return;
  }
  if (!isPlainJsonObject(value)) return;
  for (const [key, item] of Object.entries(value)) {
    if (PORTABLE_FORBIDDEN_KEY_NAMES.has(portableKeyName(key))) {
      throw new ProcessingRequestError(`${label} contains an unsupported or runtime-only field.`);
    }
    assertNoForbiddenPortableKeys(item, label);
  }
}

function assertPortableString(value, label) {
  if (typeof value !== 'string' || /[\x00-\x1f\x7f]/u.test(value)) {
    throw new ProcessingRequestError(`${label} is invalid.`);
  }
}

function normalizePortableWorkflowRules(value, side) {
  if (value === undefined) return [];
  let rules = value;
  if (isPlainJsonObject(value)) {
    assertPortableKeys(value, new Set(['rules']), `${side} workflow rules`);
    rules = value.rules;
  }
  if (!Array.isArray(rules)) throw new ProcessingRequestError(`${side} workflow rules must be an array.`);
  return rules.map((rule, index) => {
    if (!isPlainJsonObject(rule) || typeof rule.type !== 'string') {
      throw new ProcessingRequestError(`${side} rule ${index + 1} is invalid.`);
    }
    // Optional; missing means enabled. Only `enabled: false` is kept so
    // legacy rules round-trip unchanged.
    if (rule.enabled !== undefined && typeof rule.enabled !== 'boolean') {
      throw new ProcessingRequestError(`${side} rule ${index + 1} enabled is invalid.`);
    }
    const disabled = rule.enabled === false ? { enabled: false } : {};
    if (rule.type === 'replace') {
      assertPortableKeys(rule, new Set(['type', 'search', 'replacement', 'enabled']), `${side} rule ${index + 1}`);
      assertPortableString(rule.search, `${side} rule ${index + 1} search`);
      assertPortableString(rule.replacement, `${side} rule ${index + 1} replacement`);
      return { type: 'replace', search: rule.search, replacement: rule.replacement, ...disabled };
    }
    if (!['remove', 'prepend', 'append'].includes(rule.type)) {
      throw new ProcessingRequestError(`${side} rule ${index + 1} has an unsupported type.`);
    }
    assertPortableKeys(rule, new Set(['type', 'text', 'enabled']), `${side} rule ${index + 1}`);
    assertPortableString(rule.text, `${side} rule ${index + 1} text`);
    return { type: rule.type, text: rule.text, ...disabled };
  });
}

function normalizePortableConvertConfig(config) {
  assertPortableKeys(config, PORTABLE_CONVERT_KEYS, 'Convert preset configuration');
  if (!['png', 'jpg', 'jpeg', 'bmp', 'gif', 'webp'].includes(config.format)) {
    throw new ProcessingRequestError('Convert preset format is invalid.');
  }
  if (!['keep', 'move', 'delete'].includes(config.originalHandling)) {
    throw new ProcessingRequestError('Convert preset original handling is invalid.');
  }
  const quality = config.quality === undefined ? 85 : config.quality;
  if (!Number.isInteger(quality) || quality < 1 || quality > 95) {
    throw new ProcessingRequestError('Convert preset quality is invalid.');
  }
  return { ...cloneJson(config), quality };
}

function normalizePortableWorkflowConfig(config) {
  assertPortableKeys(config, PORTABLE_WORKFLOW_KEYS, 'Workflow preset configuration');
  assertNoForbiddenPortableKeys(config, 'Workflow preset configuration');
  return {
    positive: normalizePortableWorkflowRules(config.positive, 'Positive'),
    negative: normalizePortableWorkflowRules(config.negative, 'Negative'),
  };
}

function normalizePortableWatermarkConfig(config) {
  const normalizedConfig = normalizeWatermarkPresetConfig(config);
  assertPortableKeys(normalizedConfig, PORTABLE_WATERMARK_KEYS, 'Watermark preset configuration');
  assertNoForbiddenPortableKeys(normalizedConfig, 'Watermark preset configuration');
  for (const [key, value] of Object.entries(normalizedConfig)) {
    if (PORTABLE_WATERMARK_BOOLEAN_KEYS.has(key)) {
      if (typeof value !== 'boolean') throw new ProcessingRequestError(`Watermark field ${key} is invalid.`);
      continue;
    }
    if (PORTABLE_WATERMARK_INTEGER_KEYS.has(key)) {
      if (key === 'maxDimension' && value === null) continue;
      if (!Number.isSafeInteger(value)) throw new ProcessingRequestError(`Watermark field ${key} is invalid.`);
      continue;
    }
    if (PORTABLE_WATERMARK_NUMBER_KEYS.has(key)) {
      if (typeof value !== 'number' || !Number.isFinite(value)) throw new ProcessingRequestError(`Watermark field ${key} is invalid.`);
      continue;
    }
    if (PORTABLE_WATERMARK_FORMAT_KEYS.has(key)) {
      if (value !== null && !['png', 'jpeg', 'webp'].includes(value)) {
        throw new ProcessingRequestError(`Watermark field ${key} is invalid.`);
      }
      continue;
    }
    if (PORTABLE_WATERMARK_STRING_KEYS.has(key)) {
      assertPortableString(value, `Watermark field ${key}`);
      continue;
    }
    throw new ProcessingRequestError(`Watermark field ${key} is invalid.`);
  }
  if (normalizedConfig.mode !== undefined && !['patreon', 'social', 'custom'].includes(normalizedConfig.mode)) {
    throw new ProcessingRequestError('Watermark mode is invalid.');
  }
  if (normalizedConfig.workflow !== undefined && !['patreon', 'social', 'custom'].includes(normalizedConfig.workflow)) {
    throw new ProcessingRequestError('Watermark workflow is invalid.');
  }
  if (normalizedConfig.position !== undefined && !['br', 'bl', 'tr', 'tl', 'c'].includes(normalizedConfig.position)) {
    throw new ProcessingRequestError('Watermark position is invalid.');
  }
  if (normalizedConfig.scaleBasis !== undefined && !['width', 'height', 'short', 'long', 'geo', 'diagonal', 'window'].includes(normalizedConfig.scaleBasis)) {
    throw new ProcessingRequestError('Watermark scale basis is invalid.');
  }
  if (normalizedConfig.containment !== undefined && !['clamp', 'shrink'].includes(normalizedConfig.containment)) {
    throw new ProcessingRequestError('Watermark containment is invalid.');
  }
  if (normalizedConfig.archiveFormat !== undefined && !['zip', '7z'].includes(normalizedConfig.archiveFormat)) {
    throw new ProcessingRequestError('Watermark archive format is invalid.');
  }
  if (normalizedConfig.cbzFrom !== undefined && !['unresized', 'resized'].includes(normalizedConfig.cbzFrom)) {
    throw new ProcessingRequestError('Watermark CBZ source is invalid.');
  }
  if (normalizedConfig.quality !== undefined && (normalizedConfig.quality < 1 || normalizedConfig.quality > 100)) {
    throw new ProcessingRequestError('Watermark quality is invalid.');
  }
  for (const key of ['zipJpgQuality', 'zipWebpQuality', 'cbzJpgQuality']) {
    if (normalizedConfig[key] !== undefined && (normalizedConfig[key] < 1 || normalizedConfig[key] > 100)) {
      throw new ProcessingRequestError(`Watermark field ${key} is invalid.`);
    }
  }
  for (const key of ['maxDimension', 'fixedWatermarkWidthPx', 'fixedWmPx']) {
    if (normalizedConfig[key] !== undefined && normalizedConfig[key] !== null && normalizedConfig[key] < 0) {
      throw new ProcessingRequestError(`Watermark field ${key} is invalid.`);
    }
  }
  return normalizedConfig;
}

function normalizePortablePresetEntry(value, expectedOperation, index) {
  assertPortableKeys(value, PORTABLE_PRESET_ENTRY_KEYS, `Preset ${index + 1}`);
  assertPortableString(value.displayName, `Preset ${index + 1} display name`);
  const displayName = value.displayName.trim();
  if (!displayName || displayName.length > 200) throw new ProcessingRequestError(`Preset ${index + 1} display name is invalid.`);
  assertNoForbiddenPortableKeys(value.config, `Preset ${index + 1} configuration`);
  let config;
  if (expectedOperation === 'convert') config = normalizePortableConvertConfig(value.config);
  else if (expectedOperation === 'workflow-prompt') config = normalizePortableWorkflowConfig(value.config);
  else config = normalizePortableWatermarkConfig(value.config);
  return { displayName, config };
}

function normalizePortablePresetBundle(value, expectedOperation) {
  assertPortableKeys(value, PORTABLE_PRESET_KEYS, 'Preset bundle');
  if (value.creatorcrate !== PORTABLE_PRESET_MARKER) throw new ProcessingRequestError('This is not a CreatorCrate processing preset bundle.');
  const versions = PORTABLE_PRESET_VERSIONS[value.operationType] || PORTABLE_PRESET_VERSIONS.convert;
  if (!versions.accepted.includes(value.version)) throw new ProcessingRequestError('This processing preset bundle version is unsupported.');
  if (!PORTABLE_PRESET_TYPES.has(value.operationType)) throw new ProcessingRequestError('This preset operation type is unsupported.');
  if (value.operationType !== expectedOperation) throw new ProcessingRequestError('This preset belongs to a different processing dialog.');
  if (!Array.isArray(value.presets)) throw new ProcessingRequestError('Preset bundle presets must be an array.');

  // A normalized bundle is always written at the operation's current version,
  // so a workflow bundle that may carry `enabled: false` is always marked v2.
  return {
    creatorcrate: PORTABLE_PRESET_MARKER,
    version: versions.current,
    operationType: value.operationType,
    presets: value.presets.map((preset, index) => normalizePortablePresetEntry(preset, value.operationType, index)),
  };
}

function portableConfigValue(value) {
  if (Array.isArray(value)) return value.map(portableConfigValue);
  if (!isPlainJsonObject(value)) return value;
  return Object.fromEntries(
    Object.entries(value)
      .filter(([key]) => !PORTABLE_FORBIDDEN_KEY_NAMES.has(portableKeyName(key)))
      .map(([key, item]) => [key, portableConfigValue(item)]),
  );
}

function portableConfigForExport(config, operationType) {
  assertPortablePlainObject(config, 'Saved preset configuration');
  const portableConfig = portableConfigValue(
    operationType === 'watermark' ? normalizeWatermarkPresetConfig(config) : config,
  );
  return operationType === 'watermark'
    ? normalizePortableWatermarkConfig(portableConfig)
    : portableConfig;
}

function createPortablePresetBundle(root) {
  const operationType = root.dataset.processingOperation;
  const savedPresets = Array.from(root.__ccPresets?.values?.() || [])
    .filter((preset) => preset.operationType === operationType);
  if (savedPresets.length === 0) throw new ProcessingRequestError('There are no saved presets to export.');
  const document = {
    creatorcrate: PORTABLE_PRESET_MARKER,
    version: PORTABLE_PRESET_VERSIONS[operationType]?.current ?? PORTABLE_PRESET_VERSION,
    operationType,
    presets: savedPresets.map((preset) => ({
      displayName: preset.displayName,
      config: portableConfigForExport(preset.config, operationType),
    })),
  };
  return normalizePortablePresetBundle(document, operationType);
}

function presetDownloadFilename(operationType) {
  const stem = String(operationType || 'processing-presets')
    .normalize('NFKD')
    .replace(/[\u0300-\u036f]/g, '')
    .replace(/[^a-zA-Z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .toLowerCase() || 'processing-presets';
  return `creatorcrate-${stem}-presets.json`;
}

function downloadPresetBundle(root, document) {
  const doc = liveDocument(root);
  const urlApi = globalThis.URL;
  if (!doc?.createElement || typeof globalThis.Blob !== 'function' || typeof urlApi?.createObjectURL !== 'function') {
    throw new ProcessingRequestError('Preset export is unavailable in this browser.');
  }
  const link = doc.createElement('a');
  const url = urlApi.createObjectURL(new Blob([`${JSON.stringify(document, null, 2)}\n`], { type: 'application/json' }));
  link.href = url;
  link.download = presetDownloadFilename(document.operationType);
  link.setAttribute?.('download', link.download);
  link.hidden = true;
  const parent = doc.body || doc.documentElement || doc;
  parent.append?.(link);
  link.click?.();
  link.remove?.();
  urlApi.revokeObjectURL?.(url);
}

function presetImportSummary(payload) {
  const imported = payload?.imported;
  const renamed = Number.isSafeInteger(payload?.renamed) ? payload.renamed : 0;
  if (!Number.isSafeInteger(imported)) return 'The presets were imported.';
  return `Imported ${imported} presets.${renamed ? ` ${renamed} renamed to avoid name conflicts.` : ''}`;
}

async function importPresetFile(root, file, importSession = null) {
  if (!file || root.__ccPresetBusy || typeof file.text !== 'function') return;
  root.__ccPresetBusy = true;
  showError(root, '');
  try {
    let raw;
    try {
      raw = await file.text();
    } catch {
      throw new ProcessingRequestError('The selected preset bundle file could not be read.');
    }
    let parsed;
    try {
      parsed = JSON.parse(raw);
    } catch {
      throw new ProcessingRequestError('The selected preset bundle file is not valid JSON.');
    }
    const bundle = normalizePortablePresetBundle(parsed, root.dataset.processingOperation);
    // Import requires a creation key, which only the shared controller
    // sends; without it nothing is sent (an unkeyed import is answered 428).
    if (!importSession) throw new ProcessingRequestError(PRESET_IMPORT_UNDISPATCHED.noTransport);
    // The keyed import captures this bundle as its intent synchronously
    // inside submit(); success, refusal and an uncertain outcome (recovery
    // panel) are settled by the import host.
    setStatus(root, '');
    importSession.stage(bundle);
    await importSession.session.submit();
  } catch (error) {
    showError(root, error.message || 'The preset bundle file could not be imported.');
  } finally {
    root.__ccPresetBusy = false;
    const input = root.querySelector('[data-processing-preset-import-input]');
    if (input) input.value = '';
  }
}

async function parseEnvelope(response) {
  let payload = null;
  try {
    payload = await response.json();
  } catch {
    throw new ProcessingRequestError('The server returned an unexpected response. Try again.');
  }
  if (!response.ok || payload?.ok !== true) {
    const message = payload?.error?.message || 'The request could not be completed.';
    throw new ProcessingRequestError(message, {
      field: payload?.error?.field,
      status: response.status,
      code: payload?.error?.code,
    });
  }
  return payload;
}

async function processingFetchJson(url, { method = 'POST', csrf, body } = {}) {
  let response;
  try {
    response = await fetch(url, {
      method,
      credentials: 'same-origin',
      headers: {
        'Content-Type': 'application/json',
        Accept: 'application/json',
        'X-CSRF-Token': csrf || '',
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new ProcessingRequestError('Could not reach the server. Check your connection and try again.');
  }
  return parseEnvelope(response);
}

/**
 * Posts the one automatic post-Apply scan, then starts the WP09A GET refresh.
 * Resolves after the scan with { installation }, a promise of the refresh's
 * { status } ('installed' | 'failed' | 'superseded' | 'unavailable'), so the
 * Apply lifecycle never waits on the GET and only an install reports success.
 */
export async function rescanProjectAssetsAfterApply(root, {
  refreshAssets = refreshProjectAssetsAfterMutation,
  refreshUrl,
} = {}) {
  const projectId = root?.dataset?.projectId;
  if (!projectId) throw new ProcessingRequestError('Could not refresh the asset index.');

  const expectedRefreshUrl = `/projects/${encodeURIComponent(projectId)}/assets`;
  const scanUrl = refreshUrl === expectedRefreshUrl
    ? `${expectedRefreshUrl.slice(0, -'/assets'.length)}/scan`
    : `/projects/${encodeURIComponent(projectId)}/scan`;
  await processingFetchJson(scanUrl, {
    csrf: root.dataset.csrf,
    body: { trigger: PROCESSING_REFRESH_SCAN_TRIGGER },
  });
  const installation = refreshAssets(liveDocument(root));
  if (!installation) throw new ProcessingRequestError('Could not refresh the asset browser.');
  return { installation: Promise.resolve(installation) };
}

// ─── Refresh assets (GET only) ──────────────────────────────────────────

const ASSET_REFRESH_MESSAGES = Object.freeze({
  pending: 'Refreshing assets…',
  installed: 'Assets refreshed.',
  failed: 'Assets could not be refreshed. This result is unchanged. Use Retry to try again.',
  superseded: 'A newer asset view is loading. Assets update when it finishes.',
  unavailable: 'Assets could not be refreshed on this page. Reload the page to see current assets.',
});

function refreshOutcome(refresh) {
  const status = refresh?.status;
  return Object.hasOwn(ASSET_REFRESH_MESSAGES, status) && status !== 'pending' ? status : 'unavailable';
}

function setAssetRefreshFeedback(root, state) {
  const feedback = root.querySelector('[data-processing-refresh-status]');
  if (!feedback) return;
  feedback.textContent = state ? ASSET_REFRESH_MESSAGES[state] : '';
  feedback.hidden = !state;
  if (state) feedback.setAttribute('data-state', state);
  else feedback.removeAttribute('data-state');
}

function setAssetRefreshPending(root, pending) {
  const button = root.querySelector('[data-processing-refresh]');
  if (!button) return;
  button.disabled = pending;
  button.setAttribute('aria-disabled', String(pending));
  if (pending) button.setAttribute('aria-busy', 'true');
  else button.removeAttribute('aria-busy');
}

// After a failure the same button offers Retry, which is the same GET: the
// shared WP09A Retry can sit behind this modal when the dialog has no form.
function setAssetRefreshRetry(root, retry) {
  const button = root.querySelector('[data-processing-refresh]');
  if (!button) return;
  button.textContent = retry ? 'Retry' : 'Refresh assets';
}

function reportAssetRefresh(root, state) {
  setAssetRefreshFeedback(root, state);
  setAssetRefreshRetry(root, state === 'failed');
}

// A new or cleared result owns no earlier refresh report; a GET still in
// flight keeps the button locked until it settles.
function forgetAssetRefreshReport(root) {
  root.__ccAssetRefreshReport = null;
  reportAssetRefresh(root, null);
}

/**
 * The result's Refresh assets: one WP09A GET while pending (repeat clicks
 * join it), never Apply, a job or a scan. Only an installed region reports
 * success; a failed or superseded GET reports success only if a later Retry
 * or newer load installs it (onRecovered).
 */
export function refreshAssetsFromResult(root, { refreshAssets = refreshProjectAssetsAfterMutation } = {}) {
  if (root.__ccAssetRefresh) return root.__ccAssetRefresh.promise;
  const attempt = {};
  root.__ccAssetRefresh = attempt;
  root.__ccAssetRefreshReport = attempt;
  setAssetRefreshPending(root, true);
  reportAssetRefresh(root, 'pending');
  const onRecovered = () => {
    if (root.__ccAssetRefreshReport === attempt) reportAssetRefresh(root, 'installed');
  };
  attempt.promise = Promise.resolve()
    .then(() => refreshAssets(liveDocument(root), { onRecovered }))
    .catch(() => null)
    .then((refresh) => {
      if (root.__ccAssetRefresh === attempt) {
        root.__ccAssetRefresh = null;
        setAssetRefreshPending(root, false);
      }
      if (root.__ccAssetRefreshReport === attempt) reportAssetRefresh(root, refreshOutcome(refresh));
      return refresh || { status: 'unavailable', url: null };
    });
  return attempt.promise;
}

// ─── Scope resolution (read live at Preview/Apply time — never cached) ─

function getSelectedAssetIds(document) {
  return Array.from(document.querySelectorAll(ASSET_CHECKBOX_SELECTOR))
    .filter((checkbox) => checkbox.checked && checkbox.name === 'selectedAssetIds')
    .map((checkbox) => Number(checkbox.value))
    .filter((id) => Number.isSafeInteger(id) && id > 0);
}

function getSelectedRenameAssets(document) {
  return Array.from(document.querySelectorAll(ASSET_CHECKBOX_SELECTOR))
    .filter((checkbox) => checkbox.checked && checkbox.name === 'selectedAssetIds')
    .map((checkbox) => ({
      assetId: Number(checkbox.value),
      basename: checkbox.dataset.assetBasename || '',
      filename: checkbox.dataset.assetFilename || '',
      extension: checkbox.dataset.assetExtension || '',
    }))
    .filter((asset) => Number.isSafeInteger(asset.assetId) && asset.assetId > 0);
}

function populateRenameFields(root) {
  if (root.dataset.processingOperation !== 'rename') return;
  const list = root.querySelector('[data-processing-rename-list]');
  if (!list) return;
  const document = liveDocument(root);
  list.innerHTML = '';
  getSelectedRenameAssets(document).forEach((asset, index) => {
    const item = document.createElement('li');
    item.className = 'processing-plan-item processing-rename-item';
    const label = document.createElement('label');
    const inputId = `processing-rename-basename-${asset.assetId}`;
    label.setAttribute('for', inputId);
    label.textContent = asset.filename || `Asset ${asset.assetId}`;
    const field = document.createElement('span');
    field.className = `asset-card-rename-field${asset.extension ? ' has-extension' : ''}`;
    const input = document.createElement('input');
    input.id = inputId;
    input.type = 'text';
    input.className = 'asset-card-rename-input';
    input.value = asset.basename;
    input.required = true;
    input.maxLength = 255;
    input.autocomplete = 'off';
    input.dataset.processingRenameBasename = '';
    input.dataset.assetId = String(asset.assetId);
    input.setAttribute('aria-label', `New basename for ${asset.filename || `Asset ${asset.assetId}`}`);
    field.append(input);
    if (asset.extension) {
      const extension = document.createElement('span');
      extension.className = 'asset-rename-extension';
      extension.setAttribute('aria-hidden', 'true');
      extension.textContent = `.${asset.extension}`;
      field.append(extension);
    }
    item.append(label, field);
    list.append(item);
    if (index === 0) input.dataset.processingInitialFocus = '';
  });
}

function currentCategoryIdFromUrl(window) {
  const params = new window.URLSearchParams(window.location.search || '');
  const category = params.get('category');
  if (!category || category === 'all' || category === 'uncategorized') return null;
  const id = Number(category);
  return Number.isSafeInteger(id) && id > 0 ? id : null;
}

function getSelectedCategoryId(root) {
  const select = root.querySelector('[data-processing-category-select]');
  if (!select) return null;
  const value = Number(select.value);
  return Number.isSafeInteger(value) && value > 0 ? value : null;
}

function resolveScope(root) {
  const document = liveDocument(root);
  const window = document?.defaultView || globalThis;
  const checked = root.querySelector('[data-processing-scope-option]:checked');
  const type = checked?.value;

  if (type === 'selected') {
    const assetIds = getSelectedAssetIds(document);
    if (assetIds.length === 0) {
      throw new ProcessingRequestError('Select at least one asset in the browser list to use this scope.');
    }
    return { type: 'selected', assetIds };
  }
  if (type === 'category') {
    const categoryId = getSelectedCategoryId(root);
    if (!categoryId) throw new ProcessingRequestError('Select a category to use this scope.');
    return { type: 'category', categoryId };
  }
  if (type === 'project') return { type: 'project' };
  throw new ProcessingRequestError('Choose a scope before continuing.');
}

function syncCategoryPickerState(root) {
  const categorySelect = root.querySelector('[data-processing-category-select]');
  if (!categorySelect) return;
  categorySelect.disabled = false;
}

function applyDefaultScope(root) {
  const document = liveDocument(root);
  const window = document?.defaultView || globalThis;
  const selectedIds = getSelectedAssetIds(document);
  const currentCategoryId = currentCategoryIdFromUrl(window);

  const selectedRadio = root.querySelector('[data-processing-scope-option="selected"]');
  const categoryRadio = root.querySelector('[data-processing-scope-option="category"]');
  const projectRadio = root.querySelector('[data-processing-scope-option="project"]');
  const categorySelect = root.querySelector('[data-processing-category-select]');

  if (selectedIds.length > 0) {
    if (selectedRadio) selectedRadio.checked = true;
  } else if (currentCategoryId) {
    if (categoryRadio) categoryRadio.checked = true;
    if (categorySelect) {
      categorySelect.value = String(currentCategoryId);
      syncCreatorCrateDropdownFromNative(categorySelect);
    }
  } else if (projectRadio) {
    projectRadio.checked = true;
  }

  syncCategoryPickerState(root);
}

function updateScopeDisplay(root) {
  const document = liveDocument(root);
  const window = document?.defaultView || globalThis;
  const selectedIds = getSelectedAssetIds(document);
  const countEl = root.querySelector('[data-processing-selected-count]');
  if (countEl) countEl.textContent = String(selectedIds.length);

  const selectedRadio = root.querySelector('[data-processing-scope-option="selected"]');
  const selectedHint = root.querySelector('[data-processing-selected-hint]');
  if (selectedRadio) selectedRadio.disabled = selectedIds.length === 0;
  if (selectedHint) selectedHint.hidden = selectedIds.length > 0;

  syncCategoryPickerState(root);
}

// ─── Generic field serialization ────────────────────────────────────────

function readFieldValue(el) {
  const type = el.dataset.processingType;
  if (type === 'bool') return el.checked;
  if (type === 'list') {
    return Array.from(el.querySelectorAll('input[type="checkbox"]:checked')).map((cb) => cb.value);
  }
  const raw = el.value;
  if (type === 'int' || type === 'int-or-null') {
    if (raw === '' || raw === null || raw === undefined) return type === 'int-or-null' ? null : undefined;
    const parsed = parseInt(raw, 10);
    return Number.isNaN(parsed) ? undefined : parsed;
  }
  if (type === 'float') {
    if (raw === '') return undefined;
    const parsed = parseFloat(raw);
    return Number.isNaN(parsed) ? undefined : parsed;
  }
  return raw;
}

function collectOptions(root) {
  const options = {};
  root.querySelectorAll('[data-processing-field]').forEach((el) => {
    const field = el.dataset.processingField;
    if (!field) return;
    const type = el.dataset.processingType;
    const omitIfEmpty = el.dataset.processingOmitIfEmpty === 'true';
    const value = readFieldValue(el);
    if (value === undefined) return;
    if (omitIfEmpty && value === '') return;
    if (type === 'list' && value.length === 0) return;
    options[field] = value;
  });
  return options;
}

function validateWatermarkOutputSlots(root) {
  const valueFor = (field) => String(root.querySelector(`[data-processing-field="${field}"]`)?.value || 'none').toLowerCase();
  const primary = valueFor('primaryFormat');
  const secondary = valueFor('secondaryFormat');
  const resized = valueFor('resizedFormat');
  if ([primary, secondary, resized].every((format) => format === 'none' || format === '')) {
    throw new ProcessingRequestError('Choose at least one Watermark output format.');
  }
  if (primary !== 'none' && primary === secondary) {
    throw new ProcessingRequestError('Primary and Secondary formats must differ when both are enabled.');
  }
  if (resized !== 'none') {
    const maxDimension = Number(root.querySelector('[data-processing-field="maxDimension"]')?.value);
    if (!Number.isSafeInteger(maxDimension) || maxDimension <= 0) {
      throw new ProcessingRequestError('Resized format requires a Max dimension.');
    }
  }
}

function processingFormatValues(root, fieldName) {
  const field = root.querySelector(`[data-processing-field="${fieldName}"]`);
  if (!field) return [];
  if (field.dataset.processingType === 'list') {
    return Array.from(field.querySelectorAll('input[type="checkbox"]:checked')).map((checkbox) => checkbox.value);
  }
  return field.value ? [field.value] : [];
}

function formatSettingElement(root, fieldName) {
  const field = root.querySelector(`[data-processing-field="${fieldName}"]`);
  return root.querySelector(`[data-processing-format-setting="${fieldName}"]`)
    || field?.closest?.('.field')
    || field;
}

function setFormatSettingHidden(root, fieldName, hidden) {
  const setting = formatSettingElement(root, fieldName);
  if (!setting) return;
  setting.hidden = hidden;
  if (hidden) setting.setAttribute?.('hidden', '');
  else setting.removeAttribute?.('hidden');
}

export function syncWatermarkFormatSettings(root) {
  if (!root || root.dataset.processingOperation !== 'watermark') return;
  const formats = [
    'primaryFormat', 'secondaryFormat', 'resizedFormat',
  ].flatMap((fieldName) => processingFormatValues(root, fieldName))
    .map((value) => String(value).toLowerCase());
  const hasJpeg = formats.some((format) => format === 'jpg' || format === 'jpeg');
  const hasWebp = formats.includes('webp');
  const webpLossless = root.querySelector('[data-processing-field="webpLossless"]')?.checked === true;
  const hasLossyQuality = hasJpeg || (hasWebp && !webpLossless);
  setFormatSettingHidden(root, 'jpegBackground', !hasJpeg);
  setFormatSettingHidden(root, 'webpLossless', !hasWebp);
  setFormatSettingHidden(root, 'quality', !hasLossyQuality);
}

function dispatchNativeChange(el) {
  const document = liveDocument(el);
  const EventCtor = document?.defaultView?.Event || globalThis.Event;
  el.dispatchEvent(new EventCtor('change', { bubbles: true }));
}

function resetFields(root) {
  root.querySelectorAll('[data-processing-field]').forEach((el) => {
    const type = el.dataset.processingType;
    if (type === 'bool') {
      el.checked = el.hasAttribute('data-processing-default-checked') || Boolean(el.defaultChecked);
      return;
    }
    if (type === 'list') {
      el.querySelectorAll('input[type="checkbox"]').forEach((cb) => { cb.checked = false; });
      return;
    }
    if (el.tagName === 'SELECT') {
      const defaultOption = Array.from(el.options).find((option) => option.defaultSelected);
      el.value = defaultOption ? defaultOption.value : (el.options[0]?.value ?? '');
      // The cc-dropdown is a sibling of its native select and never observes a change
      // dispatched on it, so a programmatic value is mirrored into it explicitly.
      syncCreatorCrateDropdownFromNative(el);
      dispatchNativeChange(el);
      return;
    }
    if (el.type === 'hidden' && el.hasAttribute('data-processing-default-value')) {
      // Assigning a hidden input's value rewrites its value attribute (and
      // defaultValue), so a preset's value would otherwise survive the reset.
      el.value = el.dataset.processingDefaultValue;
      return;
    }
    if (el.hasAttribute('value') && el.type === 'hidden') return; // fixed fields
    el.value = '';
  });
}

function applyOptionsToForm(root, config) {
  resetFields(root);
  root.querySelectorAll('[data-processing-field]').forEach((el) => {
    const field = el.dataset.processingField;
    if (!Object.hasOwn(config || {}, field)) return;
    const type = el.dataset.processingType;
    const value = config[field];
    if (type === 'bool') {
      el.checked = Boolean(value);
    } else if (type === 'list') {
      const set = new Set((value || []).map(String));
      el.querySelectorAll('input[type="checkbox"]').forEach((cb) => { cb.checked = set.has(cb.value); });
    } else if (el.tagName === 'SELECT') {
      const isWatermarkOutputSlot = ['primaryFormat', 'secondaryFormat', 'resizedFormat'].includes(field);
      el.value = isWatermarkOutputSlot && (value === null || value === undefined)
        ? 'none'
        : (value === null || value === undefined ? '' : String(value));
      syncCreatorCrateDropdownFromNative(el);
      dispatchNativeChange(el);
    } else {
      el.value = value === null || value === undefined ? '' : String(value);
    }
  });
  syncWatermarkFormatSettings(root);
}

// ─── Preview / Apply state ──────────────────────────────────────────────

function setBusy(root, busy) {
  root.__ccProcessingBusy = busy;
  if (root.dataset.processingOperation === 'archive') setArchiveEditorFrozen(root, busy);
  root.querySelectorAll('[data-processing-preview], [data-processing-apply]').forEach((button) => {
    if (button.hasAttribute('data-processing-apply') && !root.__ccPreviewValid) return;
    button.disabled = busy;
    button.setAttribute('aria-disabled', String(busy));
  });
  const previewButton = root.querySelector('[data-processing-preview]');
  if (previewButton) previewButton.disabled = busy;
}

function invalidatePreview(root) {
  const hadPreview = root.__ccPreviewValid;
  root.__ccPreviewValid = false;
  if (root.dataset.processingOperation === 'archive') {
    if (hadPreview || root.__ccArchivePreviewAttempt) setStatus(root, 'Archive configuration changed. Run Preview again.');
    root.__ccArchivePreviewRevision = (root.__ccArchivePreviewRevision || 0) + 1;
    root.__ccLastPreviewBody = null;
    const plan = root.querySelector('[data-processing-plan]');
    if (plan) plan.hidden = true;
  }
  clearWatermarkVisualPreview(root);
  const applyButton = root.querySelector('[data-processing-apply]');
  if (applyButton) {
    applyButton.disabled = true;
    applyButton.setAttribute('aria-disabled', 'true');
    applyButton.classList.remove('button-danger');
  }
}

// Recovery Details re-reads its DB-only state (and its entry points) when a
// run may have changed recovery evidence or the gate. Processing itself never
// reads or changes recovery state.
function requestRecoveryDetailsSync(root) {
  const document = liveDocument(root);
  const EventConstructor = document?.defaultView?.CustomEvent || globalThis.CustomEvent;
  if (typeof EventConstructor !== 'function' || typeof document?.dispatchEvent !== 'function') return;
  document.dispatchEvent(new EventConstructor(RECOVERY_DETAILS_SYNC_EVENT));
}

// The server refuses this project until a manual scan, so any earlier Preview
// may no longer describe the filesystem.
function enterProcessingRecoveryRequired(root, message) {
  invalidatePreview(root);
  showError(root, message || PROCESSING_RECOVERY_REQUIRED_STATUS);
  setStatus(root, PROCESSING_RECOVERY_REQUIRED_STATUS);
  requestRecoveryDetailsSync(root);
}

function setStatus(root, message) {
  const status = root.querySelector('[data-processing-status]');
  if (status) status.textContent = message || '';
}

function showError(root, message) {
  const error = root.querySelector('[data-processing-error]');
  if (!error) return;
  if (!message) {
    error.hidden = true;
    return;
  }
  error.hidden = false;
  const text = error.querySelector('[data-processing-error-text]');
  if (text) text.textContent = root.dataset.processingOperation === 'archive'
    ? message.replace(/archives\[(\d+)\]/g, (_, index) => `Archive ${Number(index) + 1}`)
    : message;
}

function clearPlan(root) {
  const plan = root.querySelector('[data-processing-plan]');
  if (plan) plan.hidden = true;
  const result = root.querySelector('[data-processing-result]');
  if (result) result.hidden = true;
  forgetAssetRefreshReport(root);
}

function clearWatermarkVisualPreview(root) {
  if (root.dataset.processingOperation !== 'watermark') return;
  root.__ccWatermarkPreviewRequest = (root.__ccWatermarkPreviewRequest || 0) + 1;
  const url = root.__ccWatermarkPreviewUrl;
  const urlApi = liveDocument(root)?.defaultView?.URL || globalThis.URL;
  if (url && typeof urlApi?.revokeObjectURL === 'function') urlApi.revokeObjectURL(url);
  root.__ccWatermarkPreviewUrl = null;
  const section = root.querySelector('[data-processing-watermark-preview]');
  const imageWrap = root.querySelector('[data-processing-watermark-preview-image-wrap]');
  const image = root.querySelector('[data-processing-watermark-preview-image]');
  const source = root.querySelector('[data-processing-watermark-preview-source]');
  const state = root.querySelector('[data-processing-watermark-preview-state]');
  if (section) section.hidden = true;
  if (imageWrap) imageWrap.hidden = true;
  if (image) image.removeAttribute('src');
  if (source) { source.hidden = true; source.textContent = ''; }
  if (state) state.textContent = '';
}

function showWatermarkPreviewState(root, message) {
  const section = root.querySelector('[data-processing-watermark-preview]');
  const state = root.querySelector('[data-processing-watermark-preview-state]');
  const source = root.querySelector('[data-processing-watermark-preview-source]');
  const imageWrap = root.querySelector('[data-processing-watermark-preview-image-wrap]');
  if (section) section.hidden = false;
  if (state) state.textContent = message;
  if (source) { source.hidden = true; source.textContent = ''; }
  if (imageWrap) imageWrap.hidden = true;
}

function previewHeaderFilename(response) {
  const encoded = response.headers?.get?.('X-CreatorCrate-Preview-Source');
  if (!encoded) return '';
  try { return decodeURIComponent(encoded); } catch { return ''; }
}

async function fetchWatermarkPreviewImage(root, body) {
  let response;
  try {
    response = await fetch(`/projects/${encodeURIComponent(root.dataset.projectId)}/assets/processing/watermark/preview-image`, {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Content-Type': 'application/json',
        Accept: 'image/*, application/json',
        'X-CSRF-Token': root.dataset.csrf || '',
      },
      body: JSON.stringify(body),
    });
  } catch {
    throw new ProcessingRequestError('Could not reach the image preview service. Check your connection and try again.');
  }
  if (response.status === 204) return null;
  if (!response.ok) {
    const payload = await response.json().catch(() => null);
    throw new ProcessingRequestError(payload?.error?.message || 'The image preview could not be rendered.');
  }
  const contentType = response.headers?.get?.('Content-Type') || '';
  if (!contentType.startsWith('image/')) throw new ProcessingRequestError('The image preview service returned an unexpected response.');
  return {
    blob: await response.blob(),
    filename: previewHeaderFilename(response),
    eligibleCount: Number(response.headers?.get?.('X-CreatorCrate-Preview-Eligible-Count')) || 1,
    variant: response.headers?.get?.('X-CreatorCrate-Preview-Variant') || '',
  };
}

async function renderWatermarkPreview(root, body) {
  clearWatermarkVisualPreview(root);
  const request = root.__ccWatermarkPreviewRequest;
  let preview;
  try {
    preview = await fetchWatermarkPreviewImage(root, body);
  } catch (error) {
    if (root.__ccWatermarkPreviewRequest === request) {
      showWatermarkPreviewState(root, error.message || 'The image preview could not be rendered.');
    }
    return false;
  }
  if (root.__ccWatermarkPreviewRequest !== request) return false;
  if (!preview) {
    showWatermarkPreviewState(root, 'No previewable image is available for this scope.');
    return true;
  }
  const urlApi = liveDocument(root)?.defaultView?.URL || globalThis.URL;
  if (typeof urlApi?.createObjectURL !== 'function') {
    showWatermarkPreviewState(root, 'Image preview is unavailable in this browser.');
    return false;
  }
  const url = urlApi.createObjectURL(preview.blob);
  if (root.__ccWatermarkPreviewRequest !== request) {
    urlApi.revokeObjectURL?.(url);
    return false;
  }
  root.__ccWatermarkPreviewUrl = url;
  const section = root.querySelector('[data-processing-watermark-preview]');
  const state = root.querySelector('[data-processing-watermark-preview-state]');
  const source = root.querySelector('[data-processing-watermark-preview-source]');
  const imageWrap = root.querySelector('[data-processing-watermark-preview-image-wrap]');
  const image = root.querySelector('[data-processing-watermark-preview-image]');
  if (section) section.hidden = false;
  if (state) state.textContent = '';
  if (source) {
    const firstOfMany = preview.eligibleCount > 1 ? ` Previewing the first eligible asset of ${preview.eligibleCount}.` : '';
    source.textContent = `Previewing ${preview.filename || 'selected image'}.${firstOfMany}${preview.variant ? ` Variant: ${preview.variant}.` : ''}`;
    source.hidden = false;
  }
  if (image) {
    image.addEventListener?.('error', () => {
      if (root.__ccWatermarkPreviewUrl !== url) return;
      urlApi.revokeObjectURL?.(url);
      root.__ccWatermarkPreviewUrl = null;
      image.removeAttribute('src');
      showWatermarkPreviewState(root, 'The image preview could not be displayed.');
    }, { once: true });
    image.src = url;
  }
  if (imageWrap) imageWrap.hidden = false;
  return true;
}

// ─── Plan rendering ──────────────────────────────────────────────────────

const COUNT_LABELS = {
  total: 'Total', eligible: 'Eligible', changed: 'Changed', unchanged: 'Unchanged',
  skipped: 'Skipped', conflicts: 'Conflicts', destructive: 'Destructive',
};
const MAX_RENDERED_ITEMS = 500;

function renderPlanCounts(root, counts) {
  const dl = root.querySelector('[data-processing-plan-counts]');
  if (!dl || !counts) return;
  dl.innerHTML = '';
  Object.entries(COUNT_LABELS).forEach(([key, label]) => {
    const value = counts[key];
    if (typeof value !== 'number' || (value === 0 && key !== 'total' && key !== 'eligible')) return;
    const dt = document.createElement('dt');
    dt.textContent = label;
    const dd = document.createElement('dd');
    dd.textContent = String(value);
    dl.append(dt, dd);
  });
}

function renderDestructiveWarning(root, counts) {
  const warning = root.querySelector('[data-processing-plan-destructive]');
  const applyButton = root.querySelector('[data-processing-apply]');
  const destructive = counts?.destructive || 0;
  if (warning) {
    warning.hidden = destructive === 0;
    warning.textContent = destructive > 0
      ? `This plan includes ${destructive} destructive action${destructive === 1 ? '' : 's'} (such as deleting originals or watermark sources). Review before applying.`
      : '';
  }
  if (applyButton) applyButton.classList.toggle('button-danger', destructive > 0);
}

function planItemLine(item) {
  const parts = [];
  const destination = item.plannedDestination;
  if (typeof destination === 'string' && destination) {
    parts.push(`→ ${destination}`);
  } else if (destination && typeof destination === 'object' && destination.operation === 'archive') {
    const formats = Array.isArray(destination.formats)
      ? destination.formats.map((format) => String(format).toUpperCase()).join('/')
      : 'archive';
    parts.push(`→ ${formats} archive outputs${destination.cbz ? ' + CBZ' : ''}`);
  } else if (destination && typeof destination === 'object' && destination.action === 'rename-in-place') {
    parts.push(`→ ${destination.relativePath || destination.filename || 'renamed file'}`);
  }
  const sourceActionType = item.sourceAction?.type;
  if (sourceActionType && sourceActionType !== 'keep') parts.push(`(${sourceActionType} source)`);
  return parts.join(' ');
}

function renderPlanItems(root, items) {
  const list = root.querySelector('[data-processing-plan-items]');
  if (!list) return;
  list.innerHTML = '';
  if (!Array.isArray(items) || items.length === 0) return;
  const document = liveDocument(root);
  const shown = items.slice(0, MAX_RENDERED_ITEMS);
  shown.forEach((item) => {
    const li = document.createElement('li');
    li.className = `processing-plan-item processing-plan-item--${item.status || 'unknown'}`;
    if (item.destructive) li.classList.add('processing-plan-item--destructive');
    const name = document.createElement('span');
    name.className = 'processing-plan-item-name';
    name.textContent = item.relativePath || item.filename || `Asset ${item.assetId ?? ''}`;
    const status = document.createElement('span');
    status.className = 'processing-plan-item-status';
    status.textContent = item.status || '';
    li.append(name, status);
    const detail = planItemLine(item);
    if (detail) {
      const detailEl = document.createElement('span');
      detailEl.className = 'processing-plan-item-detail';
      detailEl.textContent = detail;
      li.append(detailEl);
    }
    if (item.reason) {
      const reason = document.createElement('span');
      reason.className = 'processing-plan-item-reason';
      reason.textContent = item.reason;
      li.append(reason);
    }
    list.append(li);
  });
  if (items.length > MAX_RENDERED_ITEMS) {
    const more = document.createElement('li');
    more.className = 'processing-plan-item-more';
    more.textContent = `…and ${items.length - MAX_RENDERED_ITEMS} more.`;
    list.append(more);
  }
}

function renderPlan(root, plan) {
  const planEl = root.querySelector('[data-processing-plan]');
  if (!planEl) return false;
  planEl.hidden = false;
  renderPlanCounts(root, plan.counts);
  renderDestructiveWarning(root, plan.counts);
  renderPlanItems(root, plan.items);
  if (plan?.operation === 'archive') renderArchivePlanDetails(root, plan);
  else renderPlanOperationBlockers(root, plan?.operationBlockers);
  return planItemsCanApply(plan) && archivePlanCanApply(plan);
}

// Operations without an archive details panel (for example Watermark with
// archive output) list their operation blockers after the planned items.
function renderPlanOperationBlockers(root, blockers) {
  const list = root.querySelector('[data-processing-plan-items]');
  if (!list || !Array.isArray(blockers) || blockers.length === 0) return;
  const document = liveDocument(root);
  blockers.forEach((blocker) => {
    const li = document.createElement('li');
    li.className = 'processing-plan-item processing-plan-item--conflict';
    const target = blocker?.relativePath ? ` (${basename(blocker.relativePath)})` : '';
    li.textContent = `Blocker: ${blocker?.reason || blocker?.code || 'This plan cannot be applied.'}${target}`;
    list.append(li);
  });
}

// Mirrors the server's apply gate (assertApplyablePlan in routes/processing.js):
// any blocking item, or an item skipped because the operation does not support
// its source type (for example a video under an image-only operation), makes
// the plan non-applyable, so Apply stays disabled instead of submitting a
// request the server will reject.
const NON_APPLYABLE_PLAN_ITEM_STATUSES = new Set(['unsupported', 'error', 'conflict', 'blocked']);

function planItemsCanApply(plan) {
  const items = Array.isArray(plan?.items) ? plan.items : [];
  const blockers = Array.isArray(plan?.operationBlockers) ? plan.operationBlockers : [];
  return blockers.length === 0 && !items.some((item) => NON_APPLYABLE_PLAN_ITEM_STATUSES.has(item?.status)
    || (item?.status === 'skipped' && item?.operationEligibility === 'unsupported'));
}

// ─── Result rendering ────────────────────────────────────────────────────

function resultLine(label, value) {
  return typeof value === 'number' && value > 0 ? `${label}: ${value}` : null;
}

function basename(relativePath) {
  if (typeof relativePath !== 'string') return '';
  return relativePath.split('/').pop();
}

function renderConvertResult(body, result) {
  const p = document.createElement('p');
  p.textContent = `Converted ${result.convertedCount} of ${result.requestedCount} asset${result.requestedCount === 1 ? '' : 's'} to ${String(result.format || '').toUpperCase()}.`;
  body.append(p);
}

function renderWorkflowResult(body, result) {
  [
    resultLine('Changed', result.changedCount),
    resultLine('Unchanged', result.unchangedCount),
    resultLine('No workflow metadata', result.noWorkflowAssetIds?.length),
    resultLine('No prompt change', result.noChangeAssetIds?.length),
  ].filter(Boolean).forEach((line) => {
    const p = document.createElement('p');
    p.textContent = line;
    body.append(p);
  });
}

// How a generated output (an image or an archive) that was not written and
// registered ended; a status absent here, or no status, is a written output.
const GENERATED_OUTPUT_STATUS_TEXT = Object.freeze({
  'registration-pending': ' Written; its registration is pending.',
  uncertain: ' Outcome uncertain; check Recovery Details.',
  failed: ' Not written; it could not be published.',
  'not-written': ' Not written.',
  'not-attempted': ' Not attempted.',
});

function watermarkSourceOutputs(source) {
  return (Array.isArray(source?.variants) ? source.variants : [])
    .flatMap((variant) => (Array.isArray(variant?.outputs) ? variant.outputs : []));
}

function renderWatermarkResult(body, result) {
  const document = body.ownerDocument || globalThis.document;
  const sources = Array.isArray(result.sourceResults) ? result.sourceResults : [];
  // generatedCount counts output images, several per source asset. A source is watermarked
  // when at least one of its outputs was written and every other was written or skipped as
  // existing; a source with an unfinished output is listed below instead.
  const watermarked = sources.filter((source) => {
    const statuses = watermarkSourceOutputs(source).map((output) => output?.status);
    return statuses.includes('written')
      && statuses.every((status) => status === 'written' || status === 'skipped-existing');
  }).length;
  const requested = Number(result.requestedCount) || 0;
  const p = document.createElement('p');
  p.textContent = `Watermarked ${watermarked} of ${requested} asset${requested === 1 ? '' : 's'}.`;
  body.append(p);
  const generated = Number(result.generatedCount) || 0;
  if (generated > 0) {
    const created = document.createElement('p');
    created.textContent = `${generated} output image${generated === 1 ? '' : 's'} created.`;
    body.append(created);
  }
  if (result.deletedSourceAssetIds?.length) {
    const del = document.createElement('p');
    del.textContent = `Deleted ${result.deletedSourceAssetIds.length} source file${result.deletedSourceAssetIds.length === 1 ? '' : 's'}.`;
    body.append(del);
  }
  const outputs = sources.flatMap(watermarkSourceOutputs);
  const skipped = outputs.filter((output) => output?.status === 'skipped-existing').length;
  if (skipped > 0) {
    const line = document.createElement('p');
    line.textContent = `Skipped ${skipped} existing output${skipped === 1 ? '' : 's'}.`;
    body.append(line);
  }
  // An incomplete result also lists each planned output that was not written and registered.
  const unfinished = outputs.filter((output) => GENERATED_OUTPUT_STATUS_TEXT[output?.status]);
  if (unfinished.length > 0) {
    const list = document.createElement('ul');
    unfinished.forEach((output) => {
      const li = document.createElement('li');
      li.textContent = `${output.relativePath}:${GENERATED_OUTPUT_STATUS_TEXT[output.status]}`;
      li.dataset.outputStatus = output.status;
      list.append(li);
    });
    body.append(list);
  }
}

function renderRenameResult(body, result) {
  const changedCount = Number(result.changedCount) || 0;
  const requestedCount = Number(result.requestedCount) || 0;
  const document = body.ownerDocument || globalThis.document;
  const p = document.createElement('p');
  p.textContent = `Renamed ${changedCount} of ${requestedCount} file${requestedCount === 1 ? '' : 's'}.`;
  body.append(p);
}

function archiveContainerLabel(archive) {
  const format = String(archive.containerFormat || archive.format || '').toUpperCase();
  if (archive.imageFormat) return `${String(archive.format || format).toUpperCase()} (${format} container)`;
  return archive.kind === 'archive-cbz' ? `CBZ (${format || 'ZIP'} container)` : (format || 'archive');
}

function archiveImageLabel(archive) {
  const imageFormat = archive.imageFormat || (archive.kind === 'archive-webp' ? 'webp'
    : archive.kind === 'archive-png' ? 'png' : 'jpeg');
  if (imageFormat === 'png') return 'PNG';
  if (imageFormat === 'webp' && archive.lossless) return 'WebP lossless';
  return `${imageFormat === 'webp' ? 'WebP lossy' : 'JPEG'}, quality ${archive.quality ?? 'default'}`;
}

const ARCHIVE_OWNERSHIP_MESSAGES = {
  'replace-disabled': 'Enable Replace existing archives to replace this CreatorCrate output.',
  foreign: 'An existing file is not a CreatorCrate archive. Choose a different name.',
  'invalid-provenance': 'Replacement ownership could not be verified. Inspect the existing output or choose a different name.',
  'externally-replaced': 'The existing output has changed outside CreatorCrate. Inspect it or choose a different name.',
  'creatorcrate-owned-replace': 'The existing CreatorCrate archive will be replaced.',
};

function renderArchivePlanDetails(root, plan) {
  const details = root.querySelector('[data-processing-archive-plan-details]');
  if (!details) return;
  const document = liveDocument(root);
  details.innerHTML = '';

  const summary = document.createElement('p');
  summary.className = 'help-text';
  summary.textContent = `Eligible source assets: ${Number(plan.sourceCount) || 0}. Planned entries: ${Number(plan.entryCount) || 0}.`;
  details.append(summary);

  const archives = Array.isArray(plan.archives) ? plan.archives : [];
  if (archives.length > 0) {
    const heading = document.createElement('h3');
    heading.textContent = 'Planned archives';
    details.append(heading);
    const list = document.createElement('ul');
    list.className = 'processing-plan-items';
    archives.forEach((archive, index) => {
      const li = document.createElement('li');
      li.className = `processing-plan-item processing-plan-item--${archive.status || 'unknown'}`;
      const status = archive.status || 'unknown';
      const entryLabel = archive.entryCount === 1 ? 'entry' : 'entries';
      li.textContent = `Archive ${(archive.configurationIndex ?? index) + 1}: ${archive.relativePath} — ${archiveContainerLabel(archive)}, ${archiveImageLabel(archive)}, ${archive.entryCount ?? 0} ${entryLabel}; ${status}.`;
      if (ARCHIVE_OWNERSHIP_MESSAGES[archive.ownership]) li.append(` ${ARCHIVE_OWNERSHIP_MESSAGES[archive.ownership]}`);
      if (archive.reasonCode) {
        const reason = document.createElement('span');
        reason.className = 'processing-plan-item-reason';
        reason.textContent = `Blocker: ${archive.reasonCode}.`;
        li.append(reason);
      }
      list.append(li);
    });
    details.append(list);
  }

  const blockers = Array.isArray(plan.operationBlockers) ? plan.operationBlockers : [];
  if (blockers.length > 0) {
    const heading = document.createElement('h3');
    heading.textContent = 'Conflicts and blockers';
    details.append(heading);
    const list = document.createElement('ul');
    list.className = 'processing-plan-items';
    blockers.forEach((blocker) => {
      const li = document.createElement('li');
      li.className = 'processing-plan-item processing-plan-item--conflict';
      const target = blocker.relativePath ? ` (${basename(blocker.relativePath)})` : '';
      li.textContent = `${blocker.reason || blocker.code || 'This plan cannot be applied.'}${target}`
        .replace(/archives\[(\d+)\]/g, (_, index) => `Archive ${Number(index) + 1}`);
      list.append(li);
    });
    details.append(list);
  }
  details.hidden = false;
}

function archivePlanCanApply(plan) {
  if (plan?.operation !== 'archive') return true;
  const archives = Array.isArray(plan.archives) ? plan.archives : [];
  const blockers = Array.isArray(plan.operationBlockers) ? plan.operationBlockers : [];
  return archives.length > 0 && blockers.length === 0 && archives.every((archive) => archive.status === 'ready');
}


function renderArchiveResult(body, result) {
  const document = body.ownerDocument || globalThis.document;
  const sourceCount = Number(result.sourceCount ?? result.requestedCount) || 0;
  const artifacts = Array.isArray(result.artifacts) ? result.artifacts : [];
  // Only archives written and registered are generated (generatedCount); an
  // incomplete result also lists those that were not.
  const generated = Number.isSafeInteger(result.generatedCount) ? result.generatedCount : artifacts.length;
  const planned = generated === artifacts.length ? '' : ` of ${artifacts.length} planned`;
  const noun = `archive artifact${(planned ? artifacts.length : generated) === 1 ? '' : 's'}`;
  const summary = document.createElement('p');
  summary.textContent = `Generated ${generated}${planned} ${noun} from ${sourceCount} source asset${sourceCount === 1 ? '' : 's'}.`;
  body.append(summary);

  if (artifacts.length > 0) {
    const list = document.createElement('ul');
    const configurations = body.closest(ROOT_SELECTOR)?.__ccArchiveSubmittedBody?.options.archives || [];
    artifacts.forEach((artifact, index) => {
      const li = document.createElement('li');
      const container = String(artifact.containerFormat || artifact.format || '').toUpperCase();
      const entryLabel = artifact.entryCount === 1 ? 'entry' : 'entries';
      const status = GENERATED_OUTPUT_STATUS_TEXT[artifact.status] || '';
      li.textContent = `Archive ${index + 1}: ${artifact.relativePath} — ${String(artifact.format || container).toUpperCase()} (${container || 'archive'} container), ${archiveImageLabel({ ...configurations[index], ...artifact })}, ${artifact.entryCount ?? 0} ${entryLabel}.${status}`;
      if (status) li.dataset.archiveStatus = artifact.status;
      list.append(li);
    });
    body.append(list);
  }
}

const RESULT_RENDERERS = {
  rename: renderRenameResult,
  convert: renderConvertResult,
  'workflow-prompt': renderWorkflowResult,
  watermark: renderWatermarkResult,
  archive: renderArchiveResult,
};

function renderResult(root, operation, result) {
  const resultEl = root.querySelector('[data-processing-result]');
  const body = root.querySelector('[data-processing-result-body]');
  if (!resultEl || !body) return;
  body.innerHTML = '';
  resultEl.hidden = false;
  forgetAssetRefreshReport(root);
  (RESULT_RENDERERS[operation] || (() => {}))(body, result || {});
  // A later result replaces this one, and with it any report still loading.
  const job = root.__ccProcessingJob ?? null;
  body.__ccProcessingReportJob = job?.id ?? null;
  if (job) offerProcessingJobReport(root, body, job);
}

// ─── Detailed job report ────────────────────────────────────────────────
//
// A settled native job may keep a detailed report beside its result: its
// original sources, every archive's outcome, every member, the identities
// its registration recorded and its full diagnostics. Its status says
// whether one was published (summary first); only then is any detail asked
// for, one page at a time, only as far as the user asks, each page replacing
// the last, so what the page holds stays bounded however large the report.
// A job without one shows nothing more and asks for nothing.

const REPORT_SECTIONS = Object.freeze([
  ['artifacts', 'Archives', (summary) => summary.outputs],
  ['sources', 'Sources', (summary) => summary.sources],
  ['members', 'Members', (summary) => summary.members],
  ['identities', 'Registered identities', (summary) => summary.identities?.count],
  ['diagnostics', 'Diagnostics', (summary) => summary.diagnostics],
]);

const REPORT_REFUSALS = Object.freeze({
  PROCESSING_REPORT_EXPIRED: 'The detailed report is no longer available.',
  PROCESSING_REPORT_BUSY: 'Too many report pages are being read. Try again.',
  PROCESSING_REPORT_NOT_FOUND: 'This job has no detailed report.',
  PROCESSING_UNAVAILABLE: 'Processing is unavailable; the report cannot be read now.',
});

function processingJobReportPath(jobId, section, cursor) {
  const query = new URLSearchParams({ section });
  if (cursor) {
    query.set('position', String(cursor.position));
    query.set('offset', String(cursor.offset));
  }
  return `${PROCESSING_JOB_PATH(jobId)}/report?${query}`;
}

function reportItemText(section, item) {
  if (section === 'sources') return `${item.path} (asset ${item.asset_id ?? 'unknown'})`;
  if (section === 'members') return `${item.name} ← ${item.source_path} (asset ${item.asset_id ?? 'unknown'})`;
  if (section === 'identities') return `Item ${item.ordinal}: ${item.role} ${item.entity_id}`;
  if (section === 'artifacts') {
    const detail = item.detail ? ` — ${item.detail}` : '';
    return `${item.path ?? `Archive ${item.ordinal + 1}`}: ${String(item.state).replaceAll('_', ' ')}${detail}`;
  }
  return String(item.text ?? '');
}

function count(value, singular, plural = `${singular}s`) {
  const number = Number(value) || 0;
  return `${number} ${number === 1 ? singular : plural}`;
}

function reportSummaryText(summary) {
  const identities = summary.identities?.state === 'recorded'
    ? `, ${count(summary.identities.count, 'registered identity', 'registered identities')}`
    : '';
  return `Detailed report: ${count(summary.outputs, 'archive')}, ${count(summary.sources, 'source')}, `
    + `${count(summary.members, 'member')}${identities}, ${count(summary.diagnostics, 'diagnostic')}.`;
}

async function fetchProcessingJobReport(root, jobId, section, cursor) {
  const payload = await processingFetchJson(processingJobReportPath(jobId, section, cursor), {
    method: 'GET',
    csrf: root.dataset.csrf,
  });
  const page = payload?.report;
  if (!page || page.section !== section || !Array.isArray(page.items)) {
    throw new ProcessingRequestError('The report returned an unexpected response. Try again.');
  }
  return page;
}

/**
 * Offers `job`'s detailed report where its status says one was published:
 * its summary at once, from the status, and each section's detail only once
 * opened. A job whose status names no report asks for nothing.
 */
export function offerProcessingJobReport(root, body, job) {
  const report = job?.report;
  if (report?.state !== 'published' || !report.summary) return;
  const document = body.ownerDocument || globalThis.document;
  const section = document.createElement('section');
  section.dataset.processingReport = String(job.id);
  const summary = document.createElement('p');
  summary.textContent = reportSummaryText(report.summary);
  section.append(summary);
  if (report.detail === 'expired') {
    const expired = document.createElement('p');
    expired.textContent = REPORT_REFUSALS.PROCESSING_REPORT_EXPIRED;
    section.append(expired);
  } else {
    for (const [name, label, total] of REPORT_SECTIONS) {
      if (!(Number(total(report.summary)) > 0)) continue;
      section.append(reportSection(root, body, document, job.id, name, label));
    }
  }
  body.append(section);
}

// One section, read only once opened, one page at a time: each page replaces
// the one shown, so the page holds one page of items however large the
// report. "Next" follows the page's own cursor, "Previous" the cursors already
// followed, "Retry" repeats the last request after a failure; a diagnostic
// cut across pages continues where the last page ended.
function reportSection(root, body, document, jobId, section, label) {
  const details = document.createElement('details');
  details.dataset.processingReportSection = section;
  const title = document.createElement('summary');
  title.textContent = label;
  const list = document.createElement('ul');
  const status = document.createElement('p');
  status.setAttribute('role', 'status');
  const buttons = Object.fromEntries(['Previous', 'Next', 'Retry'].map((text) => {
    const button = document.createElement('button');
    button.type = 'button';
    button.textContent = text;
    button.hidden = true;
    button.dataset.processingReportNav = text.toLowerCase();
    return [text, button];
  }));
  details.append(title, list, status, buttons.Previous, buttons.Next, buttons.Retry);
  // The cursors of the pages before the one shown, and the one shown.
  const state = { trail: [], cursor: null, next: null, loading: false, started: false, shownFrom: 0 };

  const show = (page) => {
    list.replaceChildren(...page.items.map((item) => {
      const li = document.createElement('li');
      li.textContent = reportItemText(section, item);
      if (section === 'diagnostics' && item.offset > 0) li.dataset.processingReportContinued = 'true';
      return li;
    }));
    state.next = page.next;
    state.started = true;
    buttons.Next.hidden = page.next === null;
    buttons.Previous.hidden = state.trail.length === 0;
    buttons.Retry.hidden = true;
    const first = state.cursor?.position ?? 0;
    status.textContent = page.items.length === 0
      ? 'Nothing to show.'
      : `Showing ${first + 1}–${first + page.items.length} of ${page.total}.`;
  };

  const load = async (cursor, trail) => {
    if (state.loading) return;
    state.loading = true;
    Object.values(buttons).forEach((button) => { button.disabled = true; });
    try {
      const page = await fetchProcessingJobReport(root, jobId, section, cursor);
      if (!body.isConnected || body.__ccProcessingReportJob !== jobId) return;
      state.cursor = cursor;
      state.trail = trail;
      show(page);
    } catch (error) {
      status.textContent = REPORT_REFUSALS[error?.code] || error?.message || 'The report could not be read. Try again.';
      buttons.Retry.hidden = error?.code === 'PROCESSING_REPORT_EXPIRED' || error?.code === 'PROCESSING_REPORT_NOT_FOUND';
      state.retry = () => load(cursor, trail);
    } finally {
      state.loading = false;
      Object.values(buttons).forEach((button) => { button.disabled = false; });
    }
  };

  details.addEventListener('toggle', () => {
    if (details.open && !state.started && !state.loading) void load(null, []);
  });
  buttons.Next.addEventListener('click', () => {
    if (state.next) void load(state.next, [...state.trail, state.cursor]);
  });
  buttons.Previous.addEventListener('click', () => {
    if (state.trail.length > 0) void load(state.trail.at(-1), state.trail.slice(0, -1));
  });
  buttons.Retry.addEventListener('click', () => state.retry?.());
  return details;
}

// ─── Preset handling ─────────────────────────────────────────────────────

async function loadPresets(root) {
  const select = root.querySelector('[data-processing-preset-select]');
  if (!select) return;
  const operation = root.dataset.processingOperation;
  const projectId = root.dataset.projectId;
  try {
    const payload = await processingFetchJson(`/processing/presets?operationType=${encodeURIComponent(operation)}`, {
      method: 'GET',
      csrf: root.dataset.csrf,
    });
    root.__ccPresets = new Map((payload.presets || []).map((preset) => [String(preset.id), preset]));
    const current = select.value;
    Array.from(select.querySelectorAll('option:not(:first-child)')).forEach((option) => option.remove());
    (payload.presets || []).forEach((preset) => {
      const option = document.createElement('option');
      option.value = String(preset.id);
      option.textContent = preset.displayName;
      select.append(option);
    });
    if (root.__ccPresets.has(current)) select.value = current;
    syncCreatorCrateDropdownFromNative?.(select);
  } catch {
    // Presets remain unavailable; Custom is always usable.
  }
  updatePresetActionState(root);
  void projectId;
}

function applyPreset(root, preset) {
  const watermarkSelect = root.dataset.processingOperation === 'watermark'
    ? root.querySelector('#watermark-resource-select')
    : null;
  const selectedWatermarkId = watermarkSelect?.value || '';
  const config = root.dataset.processingOperation === 'watermark'
    ? normalizeWatermarkPresetConfig(preset?.config && typeof preset.config === 'object' ? preset.config : {})
    : (preset?.config || {});

  if (root.dataset.processingOperation === 'watermark') {
    root.__ccPreservedWatermarkArchiveConfig = Object.fromEntries(
      Array.from(LEGACY_WATERMARK_ARCHIVE_FIELDS)
        .filter((field) => Object.hasOwn(config, field))
        .map((field) => [field, config[field]]),
    );
  } else {
    root.__ccPreservedWatermarkArchiveConfig = {};
  }
  if (root.dataset.processingOperation === 'workflow-prompt') {
    applyWorkflowRulesToForm(root, 'positive', preset ? preset.config?.positive : null);
    applyWorkflowRulesToForm(root, 'negative', preset ? preset.config?.negative : null);
  } else {
    applyOptionsToForm(root, config);
  }
  if (root.dataset.processingOperation === 'watermark') {
    const outputCategorySelect = root.querySelector('[data-processing-field="outputCategorySlug"]');
    root.__ccMissingPresetOutputCategory = Boolean(
      config.outputCategorySlug && !outputCategorySelect?.value,
    );
    if (watermarkSelect) {
      // Global Watermarks are runtime-only state. Applying a preset may reset
      // the processing options, but it must never source or own the current selection.
      watermarkSelect.value = selectedWatermarkId;
      syncCreatorCrateDropdownFromNative(watermarkSelect);
    }
    syncCreatorCrateDropdownFromNative(outputCategorySelect);
    syncWatermarkProcessingState(root);
    updateWatermarkThumb(root);
  }
  clearModifiedState(root);
  hidePresetNameForm(root);
  updatePresetActionState(root);
  invalidatePreview(root);
  clearPlan(root);
}

function bindPresetSelect(root) {
  const select = root.querySelector('[data-processing-preset-select]');
  if (!select || isBound(select, 'preset')) return;
  markBound(select, 'preset');
  select.addEventListener('change', () => {
    const preset = root.__ccPresets?.get(select.value) || null;
    applyPreset(root, preset);
  });
}

// ─── Preset management (save / update / rename / delete) ────────────────
//
// Presets never carry runtime-only state: no projectId, assetIds, category,
// directory, recursive, or scope. Convert/Workflow configs come straight
// from the same field-collection helpers used for direct (non-preset)
  // requests; Watermark configs strip the global Watermark runtime binding.

function collectPresetConfig(root) {
  if (root.dataset.processingOperation === 'workflow-prompt') {
    return { positive: collectWorkflowRules(root, 'positive'), negative: collectWorkflowRules(root, 'negative') };
  }
  const options = collectOptions(root);
  if (root.dataset.processingOperation === 'watermark') {
    const {
      watermarkId, ...config
    } = options;
    Object.assign(config, root.__ccPreservedWatermarkArchiveConfig || {});
    return normalizeWatermarkPresetConfig(config);
  }
  return options;
}

function selectPresetOption(root, presetId) {
  const select = root.querySelector('[data-processing-preset-select]');
  if (select) select.value = presetId ? String(presetId) : '';
}

function clearModifiedState(root) {
  root.__ccDirty = false;
  const modifiedNote = root.querySelector('[data-processing-preset-modified]');
  if (modifiedNote) modifiedNote.hidden = true;
}

// The draft no longer matches the selected preset (or the last Preview).
function markConfigurationModified(root) {
  root.__ccDirty = true;
  const select = root.querySelector('[data-processing-preset-select]');
  const modifiedNote = root.querySelector('[data-processing-preset-modified]');
  if (select?.value && modifiedNote) modifiedNote.hidden = false;
  invalidatePreview(root);
}

// A workflow preset save only clears Modified when the rules still match
// what was sent: rows edited or toggled while the request was pending are
// not in the saved preset and stay a modified draft.
function settleSavedPresetDraft(root, sentConfig) {
  if (root.dataset.processingOperation === 'workflow-prompt'
    && JSON.stringify(collectPresetConfig(root)) !== sentConfig) {
    markConfigurationModified(root);
    return;
  }
  clearModifiedState(root);
}

function markPresetChanged(root) {
  invalidatePreview(root);
  clearPlan(root);
}

function updatePresetActionState(root) {
  const select = root.querySelector('[data-processing-preset-select]');
  const hasPreset = Boolean(select?.value);
  ['[data-processing-preset-update]', '[data-processing-preset-rename]', '[data-processing-preset-delete]'].forEach((selector) => {
    const button = root.querySelector(selector);
    if (!button) return;
    button.disabled = !hasPreset;
    button.setAttribute('aria-disabled', String(!hasPreset));
  });
  const exportButton = root.querySelector('[data-processing-preset-export]');
  if (exportButton) {
    const hasSavedPresets = Array.from(root.__ccPresets?.values?.() || [])
      .some((preset) => preset.operationType === root.dataset.processingOperation);
    exportButton.disabled = !hasSavedPresets;
    exportButton.setAttribute('aria-disabled', String(!hasSavedPresets));
  }
}

function hidePresetNameForm(root) {
  const form = root.querySelector('[data-processing-preset-name-form]');
  if (!form) return;
  form.hidden = true;
  form.removeAttribute('data-processing-preset-name-mode');
  const input = form.querySelector('[data-processing-preset-name-input]');
  if (input) input.value = '';
}

function openPresetNameForm(root, mode) {
  const form = root.querySelector('[data-processing-preset-name-form]');
  const input = form?.querySelector('[data-processing-preset-name-input]');
  const label = form?.querySelector('[data-processing-preset-name-label]');
  if (!form || !input) return;
  showError(root, '');
  form.hidden = false;
  form.setAttribute('data-processing-preset-name-mode', mode);
  if (mode === 'rename') {
    const select = root.querySelector('[data-processing-preset-select]');
    const preset = root.__ccPresets?.get(select?.value);
    input.value = preset?.displayName || '';
    if (label) label.textContent = 'Rename preset';
  } else {
    input.value = '';
    if (label) label.textContent = 'New preset name';
  }
  input.focus?.();
}

// ID-07.2e — Save as preset runs through the shared creation controller
// (processing.preset.create): one ticket per intentional Save, the exact
// submitted name and settings retained for a same-ticket retry, and an
// uncertain outcome kept on the recovery panel (Check / Retry / Cancel) with
// the name and settings intact instead of being reported as a failure. A
// replay of a lost answer selects the original preset; a genuine name
// conflict is reported as before. The type requires a key, which only the
// controller sends: where it cannot run, Save sends nothing and keeps the
// draft (an unkeyed Save would only be answered 428).
const PRESET_SAVE_URL = '/processing/presets';
const PRESET_SAVE_UNDISPATCHED = Object.freeze({
  noTransport: 'This browser cannot save the preset from here. Nothing was sent; your settings are still here.',
  serializeFailed: 'The preset could not be prepared. Nothing was sent; your settings are still here.',
  issueFailed: 'The preset could not be saved. Nothing was sent; your settings are still here.',
  issuanceUnresolved: 'An earlier Save as preset is not resolved yet and may still save its preset, so nothing new was started. Your settings are still here; review the earlier save first.',
});

function presetSaveRecoveryPanel(form) {
  const existing = form.querySelector('[data-creation-recovery]');
  if (existing) return existing;
  const panel = form.ownerDocument.createElement('div');
  panel.setAttribute('data-creation-recovery', '');
  panel.setAttribute('role', 'status');
  panel.setAttribute('aria-live', 'polite');
  panel.setAttribute('hidden', '');
  panel.className = 'creation-recovery-panel';
  const actions = form.querySelector('.processing-preset-name-form-actions');
  if (actions) form.insertBefore(panel, actions);
  else form.append(panel);
  return panel;
}

// The JSON body Save as preset sends.
function presetSaveIntent(root, displayName, config) {
  return createCreationIntent({
    action: PRESET_SAVE_URL,
    method: 'POST',
    encoding: 'json',
    json: JSON.stringify({ operationType: root.dataset.processingOperation, displayName, config }),
  });
}

// ID-07-F1b (F5) — the committed result a status, close or recovery answer
// carries (`creation.result`), when the answer has no domain body of its own:
// a Check result after a lost response is settled from that authoritative
// record rather than repeating the mutation.
function committedCreationResult(payload, context) {
  const result = payload?.creation?.result ?? context?.op?.outcome?.result ?? null;
  if (result?.state !== 'available') return null;
  return result.result && typeof result.result === 'object' ? result.result : null;
}

// ID-07-F1b (F4) — whether Save as preset still holds its submitted name and
// settings (sending, unresolved, or a result the user has not settled yet):
// reopening the dialog must not reset them or hide the recovery panel.
function presetSaveHeld(root) {
  const session = root.__ccPresetSaveSession;
  try {
    return Boolean(session && (session.busy() || session.unresolved() || session.retainsDraft()));
  } catch {
    return false;
  }
}

function bindPresetCreation(root) {
  const form = root.querySelector('[data-processing-preset-name-form]');
  const operationType = form?.getAttribute('data-creation-operation');
  const scope = form?.getAttribute('data-creation-scope');
  const windowObject = root.ownerDocument?.defaultView || globalThis;
  if (!operationType || !scope || typeof windowObject.fetch !== 'function') return null;
  let session;
  try {
    session = creationOperationRegistry(windowObject).session(
      form.getAttribute('data-creation-session') || `${scope}:save`, { operationType, scope },
    );
  } catch {
    return null;
  }
  const panel = presetSaveRecoveryPanel(form);
  const nameInput = () => form.querySelector('[data-processing-preset-name-input]');
  const serialize = () => presetSaveIntent(root, nameInput()?.value.trim() || '', collectPresetConfig(root));
  let retired = false;
  const host = {
    serialize,
    requiresDiscovery: form.hasAttribute('data-creation-discover'),
    // The dialog's settings are always present; an empty name is the
    // untouched Save as preset form.
    draftDirty: () => (nameInput()?.value.trim() || '') !== '',
    csrfToken: () => root.dataset.csrf || '',
    onCreated: async (payload, _response, context) => {
      // The controller calls this only while the dialog still holds exactly
      // the submitted name and settings, so the draft settles as before.
      const sentConfig = JSON.stringify(collectPresetConfig(root));
      hidePresetNameForm(root);
      retired = true;
      // A delivery answer carries `preset`; a Check result carries the
      // committed preset as its authoritative creation result.
      const presetId = payload?.preset?.id ?? committedCreationResult(payload, context)?.id;
      try {
        await loadPresets(root);
      } catch {
        setStatus(root, 'The preset was saved, but the preset list could not be refreshed. Reopen the dialog to see it.');
        return { refreshed: false };
      }
      if (presetId !== undefined && root.__ccPresets?.has(String(presetId))) {
        selectPresetOption(root, presetId);
        syncCreatorCrateDropdownFromNative?.(root.querySelector('[data-processing-preset-select]'));
        root.__ccPreservedWatermarkArchiveConfig = {};
        settleSavedPresetDraft(root, sentConfig);
        markPresetChanged(root);
      }
      updatePresetActionState(root);
      showError(root, '');
      setStatus(root, 'Preset saved.');
      return { refreshed: true };
    },
    formRetired: () => retired,
    // Newer edits are kept and not saved; the list still shows the result.
    refresh: async () => {
      try {
        await loadPresets(root);
        return { refreshed: true };
      } catch {
        return { refreshed: false };
      }
    },
    reviewChanges: null,
    allowCreateAnother: false,
    resetDraft: () => {
      hidePresetNameForm(root);
      showError(root, '');
      setStatus(root, '');
    },
    onRejected: (outcome, payload) => {
      const detail = Object.values(outcome?.fields || payload?.errors || {}).join(' ');
      showError(root, detail || outcome?.message || 'The preset could not be saved. Your settings were kept.');
    },
    onUnresolved: () => showError(root, ''),
    onUndispatched: (reason) => showError(root, PRESET_SAVE_UNDISPATCHED[reason] || PRESET_SAVE_UNDISPATCHED.issueFailed),
    render: (view) => {
      renderCreationRecovery(panel, view, (id) => runCreationAction(session, id));
      // An earlier save that still needs the user (found after a reload, or
      // left while the name form was closed) is shown with its form.
      if (!panel.hidden && form.hidden) {
        form.hidden = false;
        form.setAttribute('data-processing-preset-name-mode', 'save');
        const label = form.querySelector('[data-processing-preset-name-label]');
        if (label) label.textContent = 'New preset name';
      }
    },
  };
  session.attach(host);
  const rerender = () => { if (session.current) host.render(session.view()); };
  root.__ccPresetSaveSession = session;
  root.__ccPresetSaveRerender = rerender;
  root.addEventListener('input', rerender);
  root.addEventListener('change', rerender);
  if (host.requiresDiscovery) {
    // Earlier unresolved saves are looked for once the dialog is first
    // opened (a Save pressed before that waits for it).
    const dialog = root.closest?.('dialog');
    const start = () => { session.discover().catch(() => {}); };
    if (!dialog || dialog.open || typeof windowObject.MutationObserver !== 'function') start();
    else {
      const observer = new windowObject.MutationObserver(() => {
        if (!dialog.open) return;
        observer.disconnect();
        start();
      });
      observer.observe(dialog, { attributes: true, attributeFilter: ['open'] });
    }
  }
  return session;
}

// ID-07.3 — Import presets runs through the shared creation controller
// (processing.preset.import): one ticket per intentional import (each chosen
// file), the exact normalized bundle retained for a same-ticket retry, and an
// uncertain outcome kept on the import recovery panel (Check / Retry /
// Cancel) instead of being reported as a failure. A replay of a lost answer
// reports the original import summary; it never imports the bundle again.
const PRESET_IMPORT_URL = '/processing/presets/import';
const PRESET_IMPORT_UNDISPATCHED = Object.freeze({
  noTransport: 'This browser cannot import presets from here. Nothing was sent.',
  serializeFailed: 'The preset bundle could not be prepared. Nothing was sent.',
  issueFailed: 'The presets could not be imported. Nothing was sent.',
  issuanceUnresolved: 'An earlier preset import is not resolved yet and may still import its presets, so nothing new was started. Review the earlier import first.',
});

function presetImportRecoveryPanel(button) {
  const actions = button.closest('.form-actions') || button.parentElement;
  const existing = actions?.parentElement?.querySelector('[data-processing-preset-import-recovery]');
  if (existing) return existing;
  const panel = button.ownerDocument.createElement('div');
  panel.setAttribute('data-creation-recovery', '');
  panel.setAttribute('data-processing-preset-import-recovery', '');
  panel.setAttribute('role', 'status');
  panel.setAttribute('aria-live', 'polite');
  panel.setAttribute('hidden', '');
  panel.className = 'creation-recovery-panel';
  if (actions?.parentElement) actions.after(panel);
  else button.after(panel);
  return panel;
}

function bindPresetImportCreation(root) {
  const button = root.querySelector('[data-processing-preset-import]');
  const operationType = button?.getAttribute('data-creation-operation');
  const scope = button?.getAttribute('data-creation-scope');
  const windowObject = root.ownerDocument?.defaultView || globalThis;
  if (!operationType || !scope || typeof windowObject.fetch !== 'function') return null;
  let session;
  try {
    session = creationOperationRegistry(windowObject).session(
      button.getAttribute('data-creation-session') || `${scope}:import`, { operationType, scope },
    );
  } catch {
    return null;
  }
  const panel = presetImportRecoveryPanel(button);
  // The import's "draft" is the bundle of the file last chosen; it is the
  // intent the next submit() captures. Nothing is staged until a file is.
  let staged = null;
  let retired = true;
  const host = {
    serialize: () => (staged === null ? null : createCreationIntent({
      action: PRESET_IMPORT_URL,
      method: 'POST',
      encoding: 'json',
      json: staged,
    })),
    requiresDiscovery: button.hasAttribute('data-creation-discover'),
    draftDirty: () => staged !== null,
    csrfToken: () => root.dataset.csrf || '',
    onCreated: async (payload, _response, context) => {
      staged = null;
      retired = true;
      // A Check result has no domain body: the original counts come from the
      // committed import it carries.
      const summary = Number.isSafeInteger(payload?.imported)
        ? payload : (committedCreationResult(payload, context) ?? payload);
      try {
        await loadPresets(root);
      } catch {
        setStatus(root, 'The presets were imported, but the preset list could not be refreshed. Reopen the dialog to see them.');
        return { refreshed: false };
      }
      updatePresetActionState(root);
      showError(root, '');
      setStatus(root, presetImportSummary(summary));
      return { refreshed: true };
    },
    formRetired: () => retired,
    refresh: async () => {
      try {
        await loadPresets(root);
        updatePresetActionState(root);
        return { refreshed: true };
      } catch {
        return { refreshed: false };
      }
    },
    reviewChanges: null,
    allowCreateAnother: false,
    resetDraft: () => {
      staged = null;
      retired = true;
      showError(root, '');
      setStatus(root, '');
    },
    onRejected: (outcome, payload) => {
      const detail = Object.values(outcome?.fields || payload?.errors || {}).join(' ');
      showError(root, detail || outcome?.message || 'The preset bundle file could not be imported.');
    },
    onUnresolved: () => showError(root, ''),
    onUndispatched: (reason) => showError(root, PRESET_IMPORT_UNDISPATCHED[reason] || PRESET_IMPORT_UNDISPATCHED.issueFailed),
    render: (view) => {
      renderCreationRecovery(panel, view, (id) => runCreationAction(session, id));
      // An earlier import that still needs the user (found after a reload)
      // is shown with the Import presets action it belongs to.
      if (!panel.hidden) {
        const disclosure = panel.closest('details');
        if (disclosure && !disclosure.open) disclosure.open = true;
      }
    },
  };
  session.attach(host);
  if (host.requiresDiscovery) {
    const dialog = root.closest?.('dialog');
    const start = () => { session.discover().catch(() => {}); };
    if (!dialog || dialog.open || typeof windowObject.MutationObserver !== 'function') start();
    else {
      const observer = new windowObject.MutationObserver(() => {
        if (!dialog.open) return;
        observer.disconnect();
        start();
      });
      observer.observe(dialog, { attributes: true, attributeFilter: ['open'] });
    }
  }
  return {
    session,
    stage(bundle) {
      staged = JSON.stringify(bundle);
      retired = false;
    },
  };
}

async function renameSelectedPreset(root, displayName) {
  const id = root.querySelector('[data-processing-preset-select]')?.value;
  if (!id) return;
  await processingFetchJson(`/processing/presets/${id}/rename`, { csrf: root.dataset.csrf, body: { displayName } });
  await loadPresets(root);
  selectPresetOption(root, id);
  updatePresetActionState(root);
}

async function updateSelectedPreset(root) {
  const id = root.querySelector('[data-processing-preset-select]')?.value;
  if (!id) return;
  const config = collectPresetConfig(root);
  if (root.dataset.processingOperation === 'watermark') {
    Object.assign(config, root.__ccPreservedWatermarkArchiveConfig || {});
  }
  const body = { config };
  const sentConfig = JSON.stringify(config);
  await processingFetchJson(`/processing/presets/${id}/replace`, { csrf: root.dataset.csrf, body });
  await loadPresets(root);
  // The saved preset stays `id`, but the answer only settles the editor if
  // the user is still on that preset: after switching away while it was
  // pending, the visible selection and its draft belong to the newer choice.
  const select = root.querySelector('[data-processing-preset-select]');
  if (select?.value !== id) {
    updatePresetActionState(root);
    return;
  }
  settleSavedPresetDraft(root, sentConfig);
  updatePresetActionState(root);
  markPresetChanged(root);
}

async function deleteSelectedPreset(root, presetId) {
  const id = presetId || root.querySelector('[data-processing-preset-select]')?.value;
  if (!id) return;
  await processingFetchJson(`/processing/presets/${id}/delete`, { csrf: root.dataset.csrf, body: {} });
  await loadPresets(root);
  selectPresetOption(root, '');
  const select = root.querySelector('[data-processing-preset-select]');
  syncCreatorCrateDropdownFromNative?.(select);
  root.__ccPreservedWatermarkArchiveConfig = {};
  clearModifiedState(root);
  updatePresetActionState(root);
  markPresetChanged(root);
  creatorCrateDropdownSummaryForNativeSelect(select)?.focus?.({ preventScroll: true });
}

function bindPresetActions(root) {
  if (isBound(root, 'presetActions')) return;
  markBound(root, 'presetActions');
  const saveSession = bindPresetCreation(root);
  const importSession = bindPresetImportCreation(root);

  root.querySelector('[data-processing-preset-export]')?.addEventListener('click', () => {
    if (root.__ccPresetBusy) return;
    showError(root, '');
    try {
      const bundle = createPortablePresetBundle(root);
      downloadPresetBundle(root, bundle);
      setStatus(root, `Exported ${bundle.presets.length} presets.`);
    } catch (error) {
      showError(root, error.message);
    }
  });

  const importButton = root.querySelector('[data-processing-preset-import]');
  const importInput = root.querySelector('[data-processing-preset-import-input]');
  importButton?.addEventListener('click', () => {
    if (!root.__ccPresetBusy) importInput?.click?.();
  });
  importInput?.addEventListener('change', () => {
    void importPresetFile(root, importInput.files?.[0], importSession);
  });

  root.querySelector('[data-processing-preset-save]')?.addEventListener('click', () => {
    openPresetNameForm(root, 'save');
  });
  root.querySelector('[data-processing-preset-rename]')?.addEventListener('click', () => {
    if (!root.querySelector('[data-processing-preset-select]')?.value) return;
    openPresetNameForm(root, 'rename');
  });
  root.querySelector('[data-processing-preset-update]')?.addEventListener('click', async () => {
    if (!root.querySelector('[data-processing-preset-select]')?.value || root.__ccPresetBusy) return;
    root.__ccPresetBusy = true;
    showError(root, '');
    try {
      await updateSelectedPreset(root);
      setStatus(root, 'Preset updated.');
    } catch (error) {
      showError(root, error.message);
    } finally {
      root.__ccPresetBusy = false;
    }
  });
  const deleteButton = root.querySelector('[data-processing-preset-delete]');
  deleteButton?.addEventListener('click', async () => {
    const select = root.querySelector('[data-processing-preset-select]');
    const presetId = select?.value;
    const preset = root.__ccPresets?.get(presetId);
    if (!preset || root.__ccPresetBusy) return;
    const message = `Delete the preset "${preset.displayName}"? This does not delete Watermarks, scale maps, or generated files.`;
    root.__ccPresetBusy = true;
    showError(root, '');
    try {
      const confirmed = await requestAppConfirmation(liveDocument(root), {
        title: 'Delete preset',
        message,
        confirmLabel: 'Delete preset',
        opener: deleteButton,
      });
      if (!confirmed) return;
      await deleteSelectedPreset(root, presetId);
      setStatus(root, 'Preset deleted.');
    } catch (error) {
      showError(root, error.message);
    } finally {
      root.__ccPresetBusy = false;
    }
  });

  const nameForm = root.querySelector('[data-processing-preset-name-form]');
  nameForm?.querySelector('[data-processing-preset-name-cancel]')?.addEventListener('click', () => {
    hidePresetNameForm(root);
  });
  nameForm?.addEventListener('submit', async (event) => {
    event.preventDefault();
    if (root.__ccPresetBusy) return;
    const input = nameForm.querySelector('[data-processing-preset-name-input]');
    const mode = nameForm.getAttribute('data-processing-preset-name-mode');
    const displayName = input?.value.trim() || '';
    if (!displayName) { showError(root, 'A preset name is required.'); return; }
    root.__ccPresetBusy = true;
    showError(root, '');
    try {
      if (mode === 'rename') {
        await renameSelectedPreset(root, displayName);
        setStatus(root, 'Preset renamed.');
      } else if (saveSession) {
        // session.submit() captures the intent synchronously, before any
        // await; success, refusal and recovery are settled by the host.
        setStatus(root, '');
        await saveSession.submit();
        return;
      } else {
        showError(root, PRESET_SAVE_UNDISPATCHED.noTransport);
        return;
      }
      hidePresetNameForm(root);
    } catch (error) {
      showError(root, error.message);
    } finally {
      root.__ccPresetBusy = false;
    }
  });
}

function bindDirtyTracking(root) {
  if (isBound(root, 'dirty')) return;
  markBound(root, 'dirty');
  const isWatermarkRuntimeSelection = (target) => root.dataset.processingOperation === 'watermark'
    && target?.closest?.('#watermark-resource-select, [data-processing-field="watermarkId"]');
  const handleChange = (event) => {
    if (root.dataset.processingOperation === 'watermark') syncWatermarkFormatSettings(root);
    if (event.target.closest('[data-processing-preset-select]')) return;
    if (isWatermarkRuntimeSelection(event.target)) {
      // A global Watermark changes effective runtime input and therefore
      // invalidates Preview, but it does not modify the reusable preset config.
      invalidatePreview(root);
      syncWatermarkProcessingState(root);
      return;
    }
    if (!event.target.closest('[data-processing-field], [data-processing-scope], [data-processing-category-select], [data-processing-rule-row], [data-processing-rename-basename], [data-archive-field], [data-archive-replace]')) return;
    if (event.target.closest('[data-processing-field="outputCategorySlug"]')) {
      root.__ccMissingPresetOutputCategory = false;
      syncWatermarkProcessingState(root);
    }
    markConfigurationModified(root);
  };
  root.addEventListener('input', (event) => {
    handleChange(event);
  });
  root.addEventListener('change', (event) => {
    handleChange(event);
  });
  root.addEventListener('cc:archive-configuration-change', () => invalidatePreview(root));
}

function bindScopeControls(root) {
  if (isBound(root, 'scopeControls')) return;
  markBound(root, 'scopeControls');
  const scopeFieldset = root.querySelector('[data-processing-scope]');
  if (!scopeFieldset) return;
  scopeFieldset.addEventListener('change', (event) => {
    if (event.target.matches('[data-processing-category-select]')) {
      const categoryId = Number(event.target.value);
      if (Number.isSafeInteger(categoryId) && categoryId > 0) {
        syncCreatorCrateDropdownFromNative(event.target);
        const categoryRadio = root.querySelector('[data-processing-scope-option="category"]');
        if (categoryRadio) categoryRadio.checked = true;
        syncCategoryPickerState(root);
        updateScopeDisplay(root);
        invalidatePreview(root);
      }
      return;
    }
    if (event.target.matches('input[type="radio"]')) {
      syncCategoryPickerState(root);
    }
  });
}

// ─── Global Watermark resource select ──────────────────────────────────────

function watermarkOptionLabel(candidate) {
  const filename = candidate.filename || candidate.relativePath || `Watermark ${candidate.id}`;
  const relativePath = candidate.relativePath && candidate.relativePath !== filename
    ? ` — ${candidate.relativePath}`
    : '';
  return `${filename}${relativePath}`;
}

export function decorateWatermarkDropdownOptions(root) {
  const select = root?.querySelector?.('#watermark-resource-select');
  const dropdown = select?.parentElement?.querySelector?.('[data-cc-dropdown]');
  const candidates = root?.__ccWatermarkCandidates;
  const document = root?.ownerDocument || globalThis.document;
  if (!select || !dropdown || !(candidates instanceof Map) || !document?.createElement) return;

  dropdown.querySelectorAll?.('input[type="radio"]').forEach((input) => {
    const candidate = candidates.get(String(input.value ?? ''));
    const label = input.closest?.('label');
    if (!label) return;

    const existing = label.querySelector?.('.processing-watermark-option-content');
    if (!candidate) {
      if (!existing) return;
      const copy = existing.querySelector?.('.processing-watermark-option-copy');
      const text = document.createElement('span');
      text.textContent = copy?.textContent || '';
      existing.remove?.();
      label.appendChild?.(text);
      return;
    }

    const labelText = watermarkOptionLabel(candidate);
    if (existing) {
      const image = existing.querySelector?.('.processing-watermark-option-thumbnail');
      const copy = existing.querySelector?.('.processing-watermark-option-copy');
      if (image) image.setAttribute?.('src', `/processing/watermarks/${encodeURIComponent(candidate.id)}/image`);
      if (copy) copy.textContent = labelText;
      return;
    }

    const text = Array.from(label.children || []).find((child) => child.tagName === 'SPAN');
    const content = document.createElement('span');
    const image = document.createElement('img');
    const copy = document.createElement('span');
    content.setAttribute?.('class', 'processing-watermark-option-content');
    image.setAttribute?.('class', 'processing-watermark-option-thumbnail');
    image.setAttribute?.('src', `/processing/watermarks/${encodeURIComponent(candidate.id)}/image`);
    image.setAttribute?.('alt', '');
    image.setAttribute?.('loading', 'lazy');
    image.addEventListener?.('error', () => { image.hidden = true; });
    copy.setAttribute?.('class', 'processing-watermark-option-copy');
    copy.textContent = labelText;
    text?.remove?.();
    content.append(image, copy);
    label.appendChild?.(content);
  });
}

function selectedWatermarkId(root) {
  const value = root.querySelector('#watermark-resource-select')?.value || '';
  const id = Number(value);
  return Number.isSafeInteger(id) && id > 0 ? id : null;
}

function requireSelectedWatermarkId(root) {
  const id = selectedWatermarkId(root);
  if (!id) {
    throw new ProcessingRequestError('Select a global Watermark before previewing or applying.');
  }
  return id;
}

function syncWatermarkDefaultState(root) {
  if (root.dataset.processingOperation !== 'watermark') return;
  const button = root.querySelector('[data-processing-set-default-watermark]');
  const status = root.querySelector('[data-processing-watermark-default-status]');
  const selected = selectedWatermarkId(root);
  const isDefault = Boolean(selected) && String(root.__ccWatermarkDefaultId || '') === String(selected);
  if (button) {
    button.disabled = !selected || isDefault;
    button.setAttribute('aria-disabled', String(!selected || isDefault));
  }
  if (status) {
    status.hidden = !isDefault;
    status.textContent = isDefault ? 'Default Watermark' : '';
  }
}

function syncWatermarkProcessingState(root) {
  if (root.dataset.processingOperation !== 'watermark') return;
  const outputCategory = root.querySelector('[data-processing-field="outputCategorySlug"]')?.value || '';
  const hasSelection = Boolean(selectedWatermarkId(root)) && Boolean(outputCategory);
  const help = root.querySelector('[data-processing-output-category-help]');
  if (help) {
    help.textContent = root.__ccMissingPresetOutputCategory
      ? "The preset's output category is not available in this project. Choose another category."
      : outputCategory ? 'Generated Watermark outputs will be written beneath this project category.' : 'Choose an output category.';
  }
  const previewButton = root.querySelector('[data-processing-preview]');
  if (previewButton && !root.__ccProcessingBusy) {
    previewButton.disabled = !hasSelection;
    previewButton.setAttribute('aria-disabled', String(!hasSelection));
  }
  if (!hasSelection) invalidatePreview(root);
  syncWatermarkDefaultState(root);
}

async function fetchGlobalWatermarkCandidates(csrf) {
  const payload = await processingFetchJson('/processing/watermarks', { method: 'GET', csrf });
  return Array.isArray(payload.watermarks) ? payload.watermarks : [];
}

async function fetchGlobalWatermarkDefault(csrf) {
  const payload = await processingFetchJson('/processing/watermarks/default', { method: 'GET', csrf });
  return Number.isSafeInteger(payload.watermarkId) && payload.watermarkId > 0 ? String(payload.watermarkId) : '';
}

async function loadGlobalWatermarkCandidates(root, initialCandidates) {
  if (root.dataset.processingOperation !== 'watermark') return;
  const watermarkSelect = root.querySelector('#watermark-resource-select');
  try {
    const candidatesPromise = Array.isArray(initialCandidates)
      ? Promise.resolve(initialCandidates)
      : fetchGlobalWatermarkCandidates(root.dataset.csrf);
    const defaultPromise = fetchGlobalWatermarkDefault(root.dataset.csrf).catch(() => '');
    const [candidates, defaultId] = await Promise.all([candidatesPromise, defaultPromise]);
    root.__ccWatermarkCandidates = new Map(candidates.map((candidate) => [String(candidate.id), candidate]));
    root.__ccWatermarkDefaultId = root.__ccWatermarkCandidates.has(defaultId) ? defaultId : '';
    const current = watermarkSelect?.value;
    if (watermarkSelect) {
      Array.from(watermarkSelect.querySelectorAll('option:not(:first-child)')).forEach((option) => option.remove());
      candidates.forEach((candidate) => {
        const option = document.createElement('option');
        option.value = String(candidate.id);
        option.textContent = watermarkOptionLabel(candidate);
        watermarkSelect.append(option);
      });
      if (current && root.__ccWatermarkCandidates.has(current)) {
        watermarkSelect.value = current;
      } else if (current) {
        watermarkSelect.value = '';
        invalidatePreview(root);
      } else if (!Array.isArray(initialCandidates) && root.__ccWatermarkDefaultId) {
        watermarkSelect.value = root.__ccWatermarkDefaultId;
        root.__ccWatermarkExplicitSelection = false;
      }
      syncCreatorCrateDropdownFromNative(watermarkSelect);
      decorateWatermarkDropdownOptions(root);
      updateWatermarkThumb(root);
    }
  } catch {
    // Global Watermarks remain unavailable; do not invent a fallback option.
  } finally {
    syncWatermarkProcessingState(root);
  }
}

async function loadWatermarkResourceSelects(root, initialCandidates) {
  if (root.dataset.processingOperation !== 'watermark') return;
  await loadGlobalWatermarkCandidates(root, initialCandidates);
}

function updateWatermarkThumb(root) {
  const select = root.querySelector('#watermark-resource-select');
  const thumb = root.querySelector('[data-processing-watermark-thumb]');
  const img = root.querySelector('[data-processing-watermark-thumb-img]');
  if (!select || !thumb || !img) return;
  const id = select.value;
  if (!id) {
    thumb.hidden = true;
    img.removeAttribute('src');
    return;
  }
  const label = select.options[select.selectedIndex]?.textContent || 'Watermark';
  img.src = `/processing/watermarks/${encodeURIComponent(id)}/image`;
  img.alt = `Watermark: ${label}`;
  thumb.hidden = false;
}

function bindWatermarkResourceSelect(root) {
  const select = root.querySelector('#watermark-resource-select');
  if (!select || isBound(select, 'thumb')) return;
  markBound(select, 'thumb');
  select.addEventListener('change', () => {
    root.__ccWatermarkExplicitSelection = true;
    updateWatermarkThumb(root);
    syncWatermarkProcessingState(root);
  });
}

function bindWatermarkDefault(root) {
  const button = root.querySelector('[data-processing-set-default-watermark]');
  if (!button || isBound(button, 'default')) return;
  markBound(button, 'default');
  button.addEventListener('click', async () => {
    const watermarkId = selectedWatermarkId(root);
    if (!watermarkId || button.disabled) return;
    try {
      const payload = await processingFetchJson('/processing/watermarks/default', {
        csrf: root.dataset.csrf,
        body: { watermarkId: Number(watermarkId) },
      });
      root.__ccWatermarkDefaultId = Number.isSafeInteger(payload.watermarkId) ? String(payload.watermarkId) : '';
      syncWatermarkDefaultState(root);
    } catch (error) {
      showError(root, error.message);
    }
  });
}

function bindDeleteSourceWarning(root) {
  const checkbox = root.querySelector('[data-processing-delete-source-toggle] input[type="checkbox"]');
  const warning = root.querySelector('[data-processing-delete-source-warning]');
  if (!checkbox || !warning || isBound(checkbox, 'warning')) return;
  markBound(checkbox, 'warning');
  const sync = () => { warning.hidden = !checkbox.checked; };
  checkbox.addEventListener('change', sync);
  sync();
}

// ─── Workflow rule rows ─────────────────────────────────────────────────

let ruleRowCounter = 0;

// Rule rows reorder through the shared dedicated-reorder helper: the row
// itself is the drag surface and the focused row takes Up/Down/Home/End.
// The rule's controls (and the operation dropdown's panel) never start a drag.
const RULE_ROW_SELECTOR = '[data-processing-rule-row]';
const RULE_REORDER_EXCLUDED_SELECTOR = `${NOTES_REORDER_INTERACTIVE_SELECTOR}, [data-cc-dropdown]`;
const RULE_REORDER_HELP_ID = 'processing-workflow-rule-reorder-help';

function workflowRuleReorderConfig(root) {
  return {
    listSelector: '[data-processing-rule-list]',
    itemSelector: RULE_ROW_SELECTOR,
    wholeCardKeyboard: true,
    pointerDragSurfaceSelector: RULE_ROW_SELECTOR,
    pointerDragExcludedSelector: RULE_REORDER_EXCLUDED_SELECTOR,
    form: root,
    liveSelector: '[data-processing-rule-reorder-live]',
    // Rows render no visible position text; aria-posinset/setsize carry it.
    positionSelector: '[data-processing-rule-position]',
    idDataset: 'processingRuleKey',
    idAttribute: 'data-processing-rule-key',
    labelDataset: 'processingRuleLabel',
    labelAttribute: 'data-processing-rule-label',
    label: 'Rule',
    bindingKey: 'processingRuleReorderBound',
    isBusy: () => root.isConnected === false,
    // Rule order is read straight from DOM order by collectWorkflowRules().
    syncInput: () => true,
    // Fired only for a real order change, never for setup or refresh.
    onOrderChange: () => markConfigurationModified(root),
  };
}

// Each side is its own list, so a row can only move within its own side.
function refreshWorkflowRuleReorder(root) {
  ['positive', 'negative'].forEach((side) => {
    const section = root.querySelector(`[data-processing-rules="${side}"]`);
    if (section) refreshDedicatedReorder(section, workflowRuleReorderConfig(root));
  });
}

// A drag interrupted by the dialog closing ends through the helper's own
// dragend path, so no dragging/drop-indicator state survives a reopen.
function bindWorkflowRuleReorderLifecycle(root) {
  if (root.dataset.processingOperation !== 'workflow-prompt' || isBound(root, 'ruleReorderLifecycle')) return;
  markBound(root, 'ruleReorderLifecycle');
  root.closest?.('dialog')?.addEventListener('close', () => {
    const EventConstructor = root.ownerDocument?.defaultView?.Event || globalThis.Event;
    root.querySelectorAll(`${RULE_ROW_SELECTOR}.is-dragging`).forEach((row) => {
      row.dispatchEvent(new EventConstructor('dragend'));
    });
  });
}

function ruleOperationSelect(row) {
  return row.querySelector('[data-processing-rule-operation]');
}

function syncRuleRowFields(row) {
  const type = ruleOperationSelect(row)?.value || 'remove';
  const text = row.querySelector('[data-processing-rule-text]');
  const search = row.querySelector('[data-processing-rule-search]');
  const replacement = row.querySelector('[data-processing-rule-replacement]');
  const isReplace = type === 'replace';
  if (text) text.hidden = isReplace;
  if (search) search.hidden = !isReplace;
  if (replacement) replacement.hidden = !isReplace;
}

function makeRuleRowDropdownIdsUnique(row, rowNumber) {
  const ids = new Map();
  row.querySelectorAll('[id]').forEach((element) => {
    const currentId = element.id;
    if (!currentId) return;
    const nextId = `${currentId}-${rowNumber}`;
    ids.set(currentId, nextId);
    element.id = nextId;
  });

  ['for', 'aria-controls', 'aria-labelledby', 'aria-describedby'].forEach((attribute) => {
    row.querySelectorAll(`[${attribute}]`).forEach((element) => {
      const currentValue = element.getAttribute(attribute);
      if (!currentValue) return;
      const nextValue = currentValue.split(/\s+/).map((id) => ids.get(id) || id).join(' ');
      if (nextValue !== currentValue) element.setAttribute(attribute, nextValue);
    });
  });
}

function createRuleRow(root, side) {
  const template = root.querySelector('[data-processing-rule-row-template]');
  const fragment = template.content.cloneNode(true);
  const row = fragment.querySelector('[data-processing-rule-row]');
  ruleRowCounter += 1;
  makeRuleRowDropdownIdsUnique(row, ruleRowCounter);
  // Stable reorder identity plus the row-level drag/keyboard surface.
  const label = side === 'negative' ? 'Negative rule' : 'Positive rule';
  row.dataset.processingRuleKey = `rule-${ruleRowCounter}`;
  row.dataset.processingRuleLabel = label;
  row.draggable = true;
  row.tabIndex = 0;
  row.setAttribute('aria-label', label);
  row.setAttribute('aria-describedby', RULE_REORDER_HELP_ID);

  const operation = ruleOperationSelect(row);
  initializeCreatorCrateDropdown(row.querySelector('[data-cc-dropdown]'));
  operation?.addEventListener('change', () => syncRuleRowFields(row));
  row.querySelector('[data-processing-remove-rule]').addEventListener('click', () => {
    row.remove();
    refreshWorkflowRuleReorder(root);
    invalidatePreview(root);
    root.__ccDirty = true;
  });
  // Toggling only flips this row's state in place: the fields, dropdown
  // instance and row position are untouched, so re-enabling restores the
  // exact configuration.
  row.querySelector('[data-processing-toggle-rule]')?.addEventListener('click', () => {
    setRuleRowEnabled(row, !isRuleRowEnabled(row));
    markConfigurationModified(root);
  });
  setRuleRowEnabled(row, true);
  syncRuleRowFields(row);
  return row;
}

// Matches the server contract: a rule runs unless it is explicitly
// `enabled: false`; the canonical form omits `enabled` for enabled rules.
function isRuleRowEnabled(row) {
  return !row.hasAttribute('data-processing-rule-disabled');
}

function setRuleRowEnabled(row, enabled) {
  if (enabled) row.removeAttribute('data-processing-rule-disabled');
  else row.setAttribute('data-processing-rule-disabled', '');
  const toggle = row.querySelector('[data-processing-toggle-rule]');
  if (!toggle) return;
  const action = enabled ? 'Disable rule' : 'Enable rule';
  toggle.setAttribute('aria-pressed', String(enabled));
  toggle.setAttribute('aria-label', action);
  toggle.setAttribute('title', action);
}

function bindRuleAdders(root) {
  root.querySelectorAll('[data-processing-add-rule]').forEach((button) => {
    if (isBound(button, 'add-rule')) return;
    markBound(button, 'add-rule');
    button.addEventListener('click', () => {
      const side = button.dataset.processingAddRule;
      const list = root.querySelector(`[data-processing-rules="${side}"] [data-processing-rule-list]`);
      if (!list) return;
      list.append(createRuleRow(root, side));
      refreshWorkflowRuleReorder(root);
      root.__ccDirty = true;
      invalidatePreview(root);
    });
  });
}

function serializeRuleRow(row) {
  const type = ruleOperationSelect(row)?.value || 'remove';
  const disabled = isRuleRowEnabled(row) ? {} : { enabled: false };
  if (type === 'replace') {
    return {
      type,
      search: row.querySelector('[data-processing-rule-search]')?.value ?? '',
      replacement: row.querySelector('[data-processing-rule-replacement]')?.value ?? '',
      ...disabled,
    };
  }
  return { type, text: row.querySelector('[data-processing-rule-text]')?.value ?? '', ...disabled };
}

function collectWorkflowRules(root, side) {
  const rows = Array.from(root.querySelectorAll(`[data-processing-rules="${side}"] [data-processing-rule-row]`));
  return { rules: rows.map(serializeRuleRow) };
}

function applyWorkflowRulesToForm(root, side, ruleList) {
  const list = root.querySelector(`[data-processing-rules="${side}"] [data-processing-rule-list]`);
  if (!list) return;
  list.innerHTML = '';
  // Stored/returned preset config carries positive/negative as plain rule
  // arrays (see ProcessingPresetService/normalizePromptEditOptions); accept
  // the {rules:[...]} input shape too since some callers still pass that.
  const rules = Array.isArray(ruleList) ? ruleList : (ruleList?.rules || []);
  rules.forEach((rule) => {
    const row = createRuleRow(root, side);
    const operation = ruleOperationSelect(row);
    if (operation?.querySelector(`option[value="${rule.type}"]`)) {
      operation.value = rule.type;
      syncCreatorCrateDropdownFromNative(operation);
    }
    if (rule.type === 'replace') {
      const search = row.querySelector('[data-processing-rule-search]');
      const replacement = row.querySelector('[data-processing-rule-replacement]');
      if (search) search.value = rule.search ?? '';
      if (replacement) replacement.value = rule.replacement ?? '';
    } else {
      const text = row.querySelector('[data-processing-rule-text]');
      if (text) text.value = rule.text ?? '';
    }
    setRuleRowEnabled(row, rule.enabled !== false);
    syncRuleRowFields(row);
    list.append(row);
  });
  refreshWorkflowRuleReorder(root);
}

// ─── Payload assembly ────────────────────────────────────────────────────

function buildRequestBody(root) {
  const operation = root.dataset.processingOperation;
  if (operation === 'archive') {
    return { scope: resolveScope(root), options: collectArchiveOptions(root) };
  }
  if (operation === 'rename') {
    const selected = getSelectedRenameAssets(liveDocument(root));
    if (selected.length === 0) {
      throw new ProcessingRequestError('Select at least one asset in the browser list to rename.');
    }
    const inputs = Array.from(root.querySelectorAll('[data-processing-rename-basename]'));
    const renames = inputs.map((input) => ({
      assetId: Number(input.dataset.assetId),
      basename: input.value,
    }));
    if (renames.length !== selected.length) {
      throw new ProcessingRequestError('Rename fields are out of date. Close and reopen the dialog.');
    }
    return {
      scope: { type: 'selected', assetIds: selected.map((asset) => asset.assetId) },
      options: { renames },
    };
  }
  const scope = resolveScope(root);
  if (operation === 'watermark' && !root.querySelector('[data-processing-field="outputCategorySlug"]')?.value) {
    throw new ProcessingRequestError('Choose an output category.');
  }
  const presetSelect = root.querySelector('[data-processing-preset-select]');
  const usePreset = Boolean(presetSelect?.value) && !root.__ccDirty;

  if (usePreset) {
    const body = { scope, presetId: Number(presetSelect.value) };
    if (operation === 'watermark') {
      const watermarkId = requireSelectedWatermarkId(root);
      body.runtimeResources = {
        watermarkId,
      };
    }
    return body;
  }

  if (operation === 'workflow-prompt') {
    return { scope, options: { positive: collectWorkflowRules(root, 'positive'), negative: collectWorkflowRules(root, 'negative') } };
  }
  const options = collectOptions(root);
  if (operation === 'watermark') {
    validateWatermarkOutputSlots(root);
    // The selector is the only trusted source for the runtime global Watermark
    // identity. Strip stale runtime identities before constructing the request.
    const normalizedOptions = normalizeWatermarkPresetConfig(options);
    delete normalizedOptions.watermarkId;
    normalizedOptions.watermarkId = requireSelectedWatermarkId(root);
    return { scope, options: normalizedOptions };
  }
  return { scope, options };
}

// ─── Preview / Apply ─────────────────────────────────────────────────────

async function runPreview(root) {
  if (root.__ccProcessingBusy) return;
  const archive = root.dataset.processingOperation === 'archive';
  if (archive) invalidatePreview(root);
  const revision = root.__ccArchivePreviewRevision;
  showError(root, '');
  clearPlan(root);
  let body;
  try {
    body = buildRequestBody(root);
  } catch (error) {
    showError(root, error.message);
    return;
  }
  if (!archive) setBusy(root, true);
  const attempt = {};
  if (archive) root.__ccArchivePreviewAttempt = attempt;
  // Workflow rule rows stay editable while Preview is pending, so a late plan
  // only counts when it still describes the current request body.
  const workflow = root.dataset.processingOperation === 'workflow-prompt';
  const isCurrent = () => {
    if (!archive && !workflow) return true;
    if (archive && (root.__ccArchivePreviewAttempt !== attempt || root.__ccArchivePreviewRevision !== revision)) return false;
    try { return JSON.stringify(buildRequestBody(root)) === JSON.stringify(body); } catch { return false; }
  };
  const discardStale = () => {
    if (workflow) setStatus(root, 'Workflow rules changed. Run Preview again.');
  };
  setStatus(root, 'Loading preview…');
  try {
    const payload = await processingFetchJson(
      OPERATION_PLAN_PATH(root.dataset.projectId, root.dataset.processingOperation),
      { csrf: root.dataset.csrf, body },
    );
    if (!isCurrent()) { discardStale(); return; }
    if (archive && (payload.plan?.operation !== 'archive' || !Array.isArray(payload.plan.archives)
      || !Array.isArray(payload.plan.items))) {
      throw new ProcessingRequestError('The archive preview returned an unexpected response. Run Preview again.');
    }
    const canApply = renderPlan(root, payload.plan);
    root.__ccPreviewValid = canApply;
    root.__ccLastPreviewBody = JSON.stringify(body);
    const applyButton = root.querySelector('[data-processing-apply]');
    if (applyButton) {
      applyButton.disabled = !canApply;
      applyButton.setAttribute('aria-disabled', String(!canApply));
    }
    if (root.dataset.processingOperation === 'watermark') {
      await renderWatermarkPreview(root, body);
    }
    setStatus(root, canApply ? 'Preview ready.' : 'Preview ready, but conflicts or blockers must be resolved before Apply.');
  } catch (error) {
    if (!isCurrent()) { discardStale(); return; }
    if (error.code === PROCESSING_RECOVERY_REQUIRED_CODE) {
      enterProcessingRecoveryRequired(root, error.message);
    } else {
      // An earlier successful Preview no longer describes this request, so its
      // plan, Watermark image and Apply must not stay usable. Archive already
      // invalidated before its request.
      if (!archive) invalidatePreview(root);
      showError(root, error.message);
      setStatus(root, '');
    }
  } finally {
    if (!archive) setBusy(root, false);
    else if (root.__ccArchivePreviewAttempt === attempt) root.__ccArchivePreviewAttempt = null;
  }
}

function stopProcessingJobPolling(root) {
  if (root.__ccProcessingJobPollTimer) clearTimeout(root.__ccProcessingJobPollTimer);
  root.__ccProcessingJobPollTimer = null;
  root.__ccProcessingJobPollGeneration = (root.__ccProcessingJobPollGeneration || 0) + 1;
}

function claimProcessingJobCompletion(root, job) {
  if (root.__ccProcessingJobCompletion?.job === job) return null;
  const completion = { job };
  root.__ccProcessingJobCompletion = completion;
  return completion;
}

function processingJobStatus(job) {
  if (job.state === 'queued') return 'Processing queued.';
  if (job.state === 'running') {
    const { completed, total } = job.progress || {};
    if (Number.isFinite(completed) && Number.isFinite(total)) return `Processing… ${completed} of ${total}.`;
    return 'Processing…';
  }
  return '';
}

const POST_APPLY_REFRESH_STATUS = Object.freeze({
  pending: 'Applied. Refreshing assets…',
  installed: 'Applied. Assets refreshed.',
  failed: 'Applied, but the asset browser could not refresh. Use Refresh assets to try again.',
  superseded: 'Applied. A newer asset view is loading.',
  unavailable: 'Applied, but the asset browser could not refresh. Reload the page to see current assets.',
});

// Only this Apply's own refresh text may change: a newer Apply, Preview or
// reset owns the status otherwise.
function reportPostApplyRefresh(root, report, outcome) {
  const status = root.querySelector('[data-processing-status]');
  if (!status || root.__ccPostApplyRefreshReport !== report || status.textContent !== report.text) return;
  report.text = POST_APPLY_REFRESH_STATUS[outcome];
  status.textContent = report.text;
}

async function completeApply(root, { result, refreshUrl } = {}) {
  renderResult(root, root.dataset.processingOperation, result);
  invalidatePreview(root);
  if (AUTO_RESCAN_OPERATIONS.has(root.dataset.processingOperation)) {
    setStatus(root, 'Processing completed. Refreshing the asset index…');
    const report = { text: POST_APPLY_REFRESH_STATUS.pending };
    root.__ccPostApplyRefreshReport = report;
    try {
      // The one automatic scan is awaited as before; the GET is not, and only
      // its install (or a later recovery of it) reports assets refreshed.
      const { installation } = await rescanProjectAssetsAfterApply(root, {
        refreshUrl,
        refreshAssets: (document) => refreshProjectAssetsAfterMutation(document, {
          onRecovered: () => reportPostApplyRefresh(root, report, 'installed'),
        }),
      });
      setStatus(root, report.text);
      void installation.then((refresh) => reportPostApplyRefresh(root, report, refreshOutcome(refresh)));
    } catch {
      setStatus(root, 'Processing completed, but CreatorCrate could not refresh the asset index.');
    }
  } else {
    setStatus(root, 'Applied.');
  }
  requestRecoveryDetailsSync(root);
}

// A job that failed or was cancelled after it began may have established
// outputs, which its result describes in the same completion envelope as a
// success. The terminal message stays the job's own.
function renderSettledPartialResult(root, envelope) {
  if (envelope?.result) renderResult(root, root.dataset.processingOperation, envelope.result);
}

function scheduleProcessingJobPoll(root, job, generation) {
  if (root.__ccProcessingJob !== job || root.__ccProcessingJobPollGeneration !== generation) return;
  if (root.__ccProcessingJobPollTimer) clearTimeout(root.__ccProcessingJobPollTimer);
  root.__ccProcessingJobPollTimer = setTimeout(() => {
    root.__ccProcessingJobPollTimer = null;
    void pollProcessingJob(root);
  }, PROCESSING_JOB_POLL_INTERVAL_MS);
}

async function pollProcessingJob(root) {
  const job = root.__ccProcessingJob;
  const generation = root.__ccProcessingJobPollGeneration || 0;
  const polling = root.__ccProcessingJobPolling;
  if (!job || (polling?.job === job && polling.generation === generation)) return;
  const attempt = { job, generation };
  root.__ccProcessingJobPolling = attempt;
  try {
    const payload = await processingFetchJson(PROCESSING_JOB_PATH(job.id), {
      method: 'GET',
      csrf: root.dataset.csrf,
    });
    if (root.__ccProcessingJob !== job || root.__ccProcessingJobPollGeneration !== generation) return;

    const nextJob = payload?.job;
    if (!nextJob || nextJob.id !== job.id || typeof nextJob.state !== 'string') {
      throw new ProcessingRequestError('The processing job returned an unexpected response. Try again.');
    }
    if (root.dataset.processingOperation === 'archive') showError(root, '');
    job.state = nextJob.state;
    job.progress = nextJob.progress || null;
    // Summary first: a job whose report was published says so in its status.
    job.report = nextJob.report ?? null;

    if (ACTIVE_PROCESSING_JOB_STATES.has(job.state)) {
      setStatus(root, processingJobStatus(job));
      scheduleProcessingJobPoll(root, job, generation);
      return;
    }

    if (!TERMINAL_PROCESSING_JOB_STATES.has(job.state)) {
      throw new ProcessingRequestError('The processing job returned an unexpected status. Try again.');
    }

    const completion = job.state === 'succeeded' ? claimProcessingJobCompletion(root, job) : null;
    if (job.state === 'succeeded' && !completion) return;

    stopProcessingJobPolling(root);
    try {
      if (job.state === 'succeeded') {
        await completeApply(root, nextJob.result);
      } else if (job.state === 'failed') {
        renderSettledPartialResult(root, nextJob.result);
        if (nextJob.error?.code === PROCESSING_RECOVERY_REQUIRED_CODE) {
          enterProcessingRecoveryRequired(root, nextJob.error.message);
        } else {
          showError(root, nextJob.error?.message || 'Processing could not be completed.');
          setStatus(root, '');
          requestRecoveryDetailsSync(root);
        }
      } else {
        renderSettledPartialResult(root, nextJob.result);
        setStatus(root, 'Processing cancelled.');
      }
    } catch (error) {
      showError(root, error.message);
      setStatus(root, '');
    }
    if (completion && root.__ccProcessingJobCompletion !== completion) return;
    if (completion) root.__ccProcessingJobCompletion = null;
    if (root.__ccProcessingJob !== job) return;
    root.__ccProcessingJob = null;
    setBusy(root, false);
  } catch (error) {
    if (root.__ccProcessingJob === job && root.__ccProcessingJobPollGeneration === generation) {
      if (error.code === 'PROCESSING_JOB_NOT_FOUND') {
        stopProcessingJobPolling(root);
        root.__ccProcessingJob = null;
        setBusy(root, false);
        showError(root, 'The processing result is no longer available.');
        setStatus(root, '');
      } else {
        showError(root, error.message);
        setStatus(root, 'Could not check processing status. Retrying…');
        scheduleProcessingJobPoll(root, job, generation);
      }
    }
  } finally {
    if (root.__ccProcessingJobPolling === attempt) root.__ccProcessingJobPolling = null;
  }
}

function startProcessingJobPolling(root, jobId) {
  stopProcessingJobPolling(root);
  root.__ccProcessingJob = { id: jobId, state: 'queued', progress: null };
  setStatus(root, processingJobStatus(root.__ccProcessingJob));
  void pollProcessingJob(root);
}

async function cancelProcessingJob(root) {
  const job = root.__ccProcessingJob;
  if (!job || job.state !== 'queued') return;
  stopProcessingJobPolling(root);
  try {
    const payload = await processingFetchJson(`${PROCESSING_JOB_PATH(job.id)}/cancel`, {
      csrf: root.dataset.csrf,
    });
    if (root.__ccProcessingJob !== job || payload?.job?.state !== 'cancelled') return;
    root.__ccProcessingJob = null;
    setBusy(root, false);
    setStatus(root, 'Processing cancelled.');
  } catch {
    // A queued job can start between the last poll and this request. The backend
    // rejects that race with 409; retain the job so reopening the dialog resumes polling.
  }
}

function bindProcessingJobLifecycle(root) {
  if (isBound(root, 'jobLifecycle')) return;
  markBound(root, 'jobLifecycle');
  const dialog = root.closest?.('dialog');
  dialog?.addEventListener('close', () => {
    if (root.dataset.processingOperation === 'archive') invalidatePreview(root);
    const submission = root.__ccProcessingSubmission;
    if (submission) submission.closed = true;
    const job = root.__ccProcessingJob;
    stopProcessingJobPolling(root);
    if (job?.state === 'queued') void cancelProcessingJob(root);
  });
}

async function runApply(root) {
  if (root.__ccProcessingBusy || root.__ccProcessingJob || !root.__ccPreviewValid) return;
  showError(root, '');
  let body;
  try {
    body = buildRequestBody(root);
  } catch (error) {
    showError(root, error.message);
    return;
  }

  const archive = root.dataset.processingOperation === 'archive';
  if (archive && JSON.stringify(body) !== root.__ccLastPreviewBody) {
    invalidatePreview(root);
    showError(root, 'The archive configuration changed. Run Preview again before applying.');
    return;
  }
  if (archive) {
    root.__ccArchiveSubmittedBody = body;
    invalidatePreview(root);
  }

  const submission = {
    generation: (root.__ccProcessingSubmissionGeneration || 0) + 1,
    closed: false,
  };
  root.__ccProcessingSubmissionGeneration = submission.generation;
  root.__ccProcessingSubmission = submission;
  setBusy(root, true);
  setStatus(root, 'Applying…');
  try {
    const payload = await processingFetchJson(
      OPERATION_APPLY_PATH(root.dataset.projectId, root.dataset.processingOperation),
      { csrf: root.dataset.csrf, body },
    );
    if (root.__ccProcessingSubmission !== submission) return;

    if (typeof payload.jobId === 'string' && payload.jobId) {
      if (submission.closed) {
        root.__ccProcessingJob = { id: payload.jobId, state: 'queued', progress: null };
        root.__ccProcessingSubmission = null;
        void cancelProcessingJob(root);
      } else {
        root.__ccProcessingSubmission = null;
        startProcessingJobPolling(root, payload.jobId);
      }
    } else {
      if (archive) throw new ProcessingRequestError('The server did not return an archive job ID.');
      await completeApply(root, payload);
    }
  } catch (error) {
    if (root.__ccProcessingSubmission !== submission) return;
    if (archive && (!error.status || error.status >= 500)) {
      submission.uncertain = true;
      showError(root, 'The archive submission outcome is unknown. Do not submit again. Check the project outputs and processing recovery details before reloading.');
      setStatus(root, 'Archive submission could not be confirmed. Configuration remains locked to prevent duplicate generation.');
      requestRecoveryDetailsSync(root);
      return;
    }
    if (error.code === PROCESSING_RECOVERY_REQUIRED_CODE) {
      enterProcessingRecoveryRequired(root, error.message);
    } else {
      showError(root, error.message);
      setStatus(root, '');
      requestRecoveryDetailsSync(root);
    }
  } finally {
    if (root.__ccProcessingSubmission !== submission) return;
    if (submission.uncertain) return;
    root.__ccProcessingSubmission = null;
    if (!root.__ccProcessingJob) setBusy(root, false);
  }
}

function bindPreviewApply(root) {
  const previewButton = root.querySelector('[data-processing-preview]');
  const applyButton = root.querySelector('[data-processing-apply]');
  const refreshButton = root.querySelector('[data-processing-refresh]');
  if (previewButton && !isBound(previewButton, 'preview')) {
    markBound(previewButton, 'preview');
    previewButton.addEventListener('click', () => runPreview(root));
  }
  if (applyButton && !isBound(applyButton, 'apply')) {
    markBound(applyButton, 'apply');
    applyButton.addEventListener('click', () => runApply(root));
  }
  if (refreshButton && !isBound(refreshButton, 'refresh')) {
    markBound(refreshButton, 'refresh');
    // A read of Project Assets only: never Apply, a job, a scan or a reload.
    refreshButton.addEventListener('click', () => { void refreshAssetsFromResult(root); });
  }
}

// ─── Dialog lifecycle ────────────────────────────────────────────────────

function resetDialogState(root, { keepPresetName = false } = {}) {
  invalidatePreview(root);
  clearPlan(root);
  showError(root, '');
  setStatus(root, '');
  if (!keepPresetName) hidePresetNameForm(root);
  syncWatermarkFormatSettings(root);
}

function bindWatermarkPreviewLifecycle(root) {
  if (root.dataset.processingOperation !== 'watermark' || isBound(root, 'watermarkPreviewLifecycle')) return;
  markBound(root, 'watermarkPreviewLifecycle');
  const dialog = root.closest?.('dialog');
  dialog?.addEventListener('close', () => clearWatermarkVisualPreview(root));
}

function onDialogOpen(root) {
  const submission = root.__ccProcessingSubmission;
  if (submission && submission.generation === root.__ccProcessingSubmissionGeneration) submission.closed = false;
  if (root.dataset.processingOperation === 'archive'
    && (root.__ccProcessingJob || submission || root.__ccProcessingBusy)) {
    if (root.__ccProcessingJob) {
      setBusy(root, true);
      void pollProcessingJob(root);
    }
    return;
  }
  // ID-07-F1b (F4): an unresolved Save as preset keeps its submitted name,
  // settings and preset selection, and its recovery panel, across reopen.
  const presetSaveIsHeld = presetSaveHeld(root);
  if (!root.__ccProcessingJob && !submission && !root.__ccProcessingBusy && !presetSaveIsHeld) {
    resetFields(root);
    if (root.dataset.processingOperation === 'archive') resetArchiveEditor(root);
    if (root.dataset.processingOperation === 'workflow-prompt') {
      applyWorkflowRulesToForm(root, 'positive', null);
      applyWorkflowRulesToForm(root, 'negative', null);
    }
    selectPresetOption(root, '');
    syncCreatorCrateDropdownFromNative(root.querySelector('[data-processing-preset-select]'));
    clearModifiedState(root);
    updatePresetActionState(root);
    root.__ccWatermarkExplicitSelection = false;
    root.__ccMissingPresetOutputCategory = false;
    root.__ccPreservedWatermarkArchiveConfig = {};
  }
  applyDefaultScope(root);
  updateScopeDisplay(root);
  resetDialogState(root, { keepPresetName: presetSaveIsHeld });
  if (presetSaveIsHeld) root.__ccPresetSaveRerender?.();
  populateRenameFields(root);
  loadPresets(root);
  loadWatermarkResourceSelects(root);
  // A held Save as preset keeps exactly its submitted rules, empty groups
  // included: a starter row would make the draft differ from the submission.
  if (root.dataset.processingOperation === 'workflow-prompt' && !presetSaveIsHeld) ensureInitialWorkflowRow(root);
  if (root.__ccProcessingJob) {
    setBusy(root, true);
    void pollProcessingJob(root);
  } else if (root.dataset.processingOperation === 'rename') {
    root.querySelector('[data-processing-initial-focus]')?.focus?.();
  }
}

function bindDialogOpenTriggers(document) {
  if (isBound(document, 'openTriggers')) return;
  markBound(document, 'openTriggers');
  document.addEventListener('click', (event) => {
    const trigger = event.target.closest('[data-dialog-open]');
    if (!trigger) return;
    const dialogId = trigger.getAttribute('data-dialog-open');
    const dialog = document.getElementById(dialogId);
    const root = dialog?.querySelector(ROOT_SELECTOR);
    if (root) onDialogOpen(root);
    const manageWatermarks = dialog?.querySelector(MANAGE_WATERMARKS_SELECTOR);
    if (manageWatermarks) loadManagedWatermarks(manageWatermarks);
    const manageScaleMap = dialog?.querySelector(MANAGE_SCALE_MAP_SELECTOR);
    if (manageScaleMap) loadManagedScaleMap(manageScaleMap);
  });

  document.addEventListener('change', (event) => {
    if (!event.target.matches(ASSET_CHECKBOX_SELECTOR)) return;
    document.querySelectorAll(ROOT_SELECTOR).forEach((root) => {
      if (root.dataset.processingOperation === 'archive') {
        if (root.__ccProcessingBusy) return;
        invalidatePreview(root);
      }
      updateScopeDisplay(root);
    });
  });
}

// ─── Global Watermarks dialog ──────────────────────────────────────────────

function watermarkRowMarkup(document, candidate) {
  const li = document.createElement('li');
  li.className = 'processing-resource-row';
  li.dataset.watermarkId = String(candidate.id);

  const img = document.createElement('img');
  img.className = 'processing-resource-thumb';
  img.src = `/processing/watermarks/${encodeURIComponent(candidate.id)}/image`;
  img.alt = `Watermark preview: ${candidate.filename}`;
  img.loading = 'lazy';
  li.append(img);

  const meta = document.createElement('span');
  meta.className = 'processing-resource-meta';
  const dimensions = Number.isSafeInteger(candidate.width) && Number.isSafeInteger(candidate.height)
    ? ` (${candidate.width}×${candidate.height})`
    : '';
  meta.textContent = `${candidate.filename}${dimensions} — ${candidate.relativePath}`;
  li.append(meta);
  return li;
}

function watermarkEmptyStateMarkup(document) {
  const empty = document.createElement('li');
  empty.className = 'processing-resource-empty help-text';
  empty.textContent = "No Watermark PNGs found. Place PNG files in CreatorCrate's global watermarks folder, then Scan.";
  return empty;
}

function updateWatermarkScanButton(manageRoot) {
  const button = manageRoot.querySelector('[data-processing-scan-watermarks]');
  if (!button) return;
  const disabled = manageRoot.__ccBusy === true;
  button.disabled = disabled;
  button.setAttribute('aria-disabled', String(disabled));
}

async function loadManagedWatermarks(manageRoot, candidates) {
  const list = manageRoot.querySelector('[data-processing-watermark-list]');
  if (!list) return;
  try {
    const resolvedCandidates = Array.isArray(candidates)
      ? candidates
      : await fetchGlobalWatermarkCandidates(manageRoot.dataset.csrf);
    const document = liveDocument(manageRoot);
    manageRoot.__ccWatermarkCandidates = new Map(
      resolvedCandidates.map((candidate) => [String(candidate.id), candidate]),
    );
    list.innerHTML = '';
    if (resolvedCandidates.length === 0) {
      list.append(watermarkEmptyStateMarkup(document));
    } else {
      resolvedCandidates.forEach((candidate) => list.append(
        watermarkRowMarkup(document, candidate),
      ));
    }
    showError(manageRoot, '');
  } catch (error) {
    showError(manageRoot, error.message);
  } finally {
    updateWatermarkScanButton(manageRoot);
  }
}

function refreshWatermarkConsumers(manageRoot, candidates) {
  const document = liveDocument(manageRoot);
  const loads = [];
  document.querySelectorAll(ROOT_SELECTOR).forEach((root) => {
    if (root.dataset.processingOperation === 'watermark') loads.push(loadGlobalWatermarkCandidates(root, candidates));
  });
  return Promise.all(loads);
}

async function scanGlobalWatermarks(manageRoot) {
  if (manageRoot.__ccBusy) return;
  manageRoot.__ccBusy = true;
  updateWatermarkScanButton(manageRoot);
  showError(manageRoot, '');
  setStatus(manageRoot, 'Scanning Watermarks…');
  try {
    const payload = await processingFetchJson('/processing/watermarks/scan', {
      csrf: manageRoot.dataset.csrf,
      body: {},
    });
    const candidates = Array.isArray(payload.watermarks)
      ? payload.watermarks
      : await fetchGlobalWatermarkCandidates(manageRoot.dataset.csrf);
    await loadManagedWatermarks(manageRoot, candidates);
    await refreshWatermarkConsumers(manageRoot, candidates);
    const scan = payload.scan || {};
    const counts = [
      ['added', 'added'],
      ['updated', 'updated'],
      ['restored', 'restored'],
      ['removed', 'removed'],
      ['total', 'total'],
    ]
      .filter(([key]) => Number.isSafeInteger(scan[key]))
      .map(([key, label]) => `${scan[key]} ${label}`);
    setStatus(manageRoot, counts.length > 0 ? `Scan complete — ${counts.join(', ')}.` : 'Scan complete.');
  } catch (error) {
    showError(manageRoot, error.message);
    setStatus(manageRoot, '');
  } finally {
    manageRoot.__ccBusy = false;
    updateWatermarkScanButton(manageRoot);
  }
}

function bindManagedWatermarksDialog(manageRoot) {
  if (isBound(manageRoot, 'manageWatermarks')) return;
  markBound(manageRoot, 'manageWatermarks');
  manageRoot.querySelector('[data-processing-scan-watermarks]')?.addEventListener('click', () => {
    void scanGlobalWatermarks(manageRoot);
  });
  updateWatermarkScanButton(manageRoot);
}

// ─── Managed scale maps dialog ───────────────────────────────────────────

async function loadManagedScaleMap(manageRoot) {
  try {
    const payload = await processingFetchJson('/processing/scale-map', { method: 'GET', csrf: manageRoot.dataset.csrf });
    openScaleMapEditor(manageRoot, payload.definition);
    showError(manageRoot, '');
  } catch (error) {
    showError(manageRoot, error.message);
  }
}

function invalidateWatermarkPreviews(manageRoot) {
  const document = liveDocument(manageRoot);
  document.querySelectorAll(ROOT_SELECTOR).forEach((root) => {
    if (root.dataset.processingOperation === 'watermark') invalidatePreview(root);
  });
}

function scaleMapRow(document, width = '', height = '', scale = '') {
  const row = document.createElement('div');
  row.className = 'processing-scale-map-grid-row';
  const widthInput = document.createElement('input');
  widthInput.type = 'number'; widthInput.min = '1'; widthInput.step = '1'; widthInput.value = width;
  widthInput.setAttribute('aria-label', 'Width');
  const heightInput = document.createElement('input');
  heightInput.type = 'number'; heightInput.min = '1'; heightInput.step = '1'; heightInput.value = height;
  heightInput.setAttribute('aria-label', 'Height');
  const scaleInput = document.createElement('input');
  scaleInput.type = 'number'; scaleInput.min = '0'; scaleInput.step = 'any'; scaleInput.value = scale;
  scaleInput.setAttribute('aria-label', 'Scale');
  const removeButton = document.createElement('button');
  removeButton.type = 'button';
  removeButton.className = 'button button-small button-secondary';
  removeButton.textContent = 'Remove';
  removeButton.addEventListener('click', () => row.remove());
  row.append(widthInput, heightInput, scaleInput, removeButton);
  return row;
}

function openScaleMapEditor(manageRoot, definition) {
  const editor = manageRoot.querySelector('[data-processing-scale-map-editor]');
  const defaultInput = manageRoot.querySelector('[data-processing-scale-map-default]');
  const rows = manageRoot.querySelector('[data-processing-scale-map-rows]');
  if (!editor || !rows) return;
  const document = liveDocument(manageRoot);
  editor.hidden = false;
  rows.innerHTML = '';
  let defaultScale = '';
  Object.entries(definition || {}).forEach(([key, scale]) => {
    if (key === 'default') { defaultScale = String(scale); return; }
    const [width, height] = key.split('x');
    rows.append(scaleMapRow(document, width, height, String(scale)));
  });
  if (defaultInput) defaultInput.value = defaultScale;
  if (rows.children.length === 0) rows.append(scaleMapRow(document));
  enhanceNumberInputs(rows);
}

function collectScaleMapDefinition(manageRoot) {
  const rowsContainer = manageRoot.querySelector('[data-processing-scale-map-rows]');
  const rows = Array.from(rowsContainer?.children || []);
  const definition = {};
  for (const row of rows) {
    const [widthInput, heightInput, scaleInput] = Array.from(row.querySelectorAll('input'));
    const width = widthInput.value.trim();
    const height = heightInput.value.trim();
    const scale = scaleInput.value.trim();
    if (!width && !height && !scale) continue;
    if (!/^[1-9]\d*$/.test(width) || !/^[1-9]\d*$/.test(height)) {
      throw new ProcessingRequestError('Each resolution row needs a positive integer width and height.');
    }
    const scaleValue = Number(scale);
    if (!Number.isFinite(scaleValue) || scaleValue <= 0) {
      throw new ProcessingRequestError('Each resolution row needs a scale greater than 0.');
    }
    definition[`${width}x${height}`] = scaleValue;
  }
  const defaultInput = manageRoot.querySelector('[data-processing-scale-map-default]');
  const defaultRaw = defaultInput?.value.trim();
  if (defaultRaw) {
    const defaultValue = Number(defaultRaw);
    if (!Number.isFinite(defaultValue) || defaultValue <= 0) {
      throw new ProcessingRequestError('Default scale must be greater than 0.');
    }
    definition.default = defaultValue;
  }
  return definition;
}

function bindManagedScaleMapDialog(manageRoot) {
  if (isBound(manageRoot, 'manageScaleMap')) return;
  markBound(manageRoot, 'manageScaleMap');

  manageRoot.querySelector('[data-processing-scale-map-add-row]')?.addEventListener('click', () => {
    const rows = manageRoot.querySelector('[data-processing-scale-map-rows]');
    if (!rows) return;
    rows.append(scaleMapRow(liveDocument(manageRoot)));
    enhanceNumberInputs(rows);
  });
  manageRoot.addEventListener('click', async (event) => {
    const saveButton = event.target.closest('[data-processing-scale-map-save]');
    if (saveButton) {
      let definition;
      try {
        definition = collectScaleMapDefinition(manageRoot);
      } catch (error) {
        showError(manageRoot, error.message);
        return;
      }
      try {
        const payload = await processingFetchJson('/processing/scale-map/replace', {
          csrf: manageRoot.dataset.csrf, body: { definition },
        });
        openScaleMapEditor(manageRoot, payload.definition);
        invalidateWatermarkPreviews(manageRoot);
        setStatus(manageRoot, 'Scale Map saved. Preview has been invalidated.');
      } catch (error) {
        showError(manageRoot, error.message);
      }
    }
  });
}

// ─── Public entry point ──────────────────────────────────────────────────

export function enhanceProcessingDialogs(scope = globalThis.document) {
  const document = liveDocument(scope);
  if (!document || typeof document.querySelectorAll !== 'function') return 0;

  bindDialogOpenTriggers(document);

  let count = 0;
  document.querySelectorAll(ROOT_SELECTOR).forEach((root) => {
    if (isBound(root, 'root')) { count += 1; return; }
    markBound(root, 'root');
    bindPresetSelect(root);
    bindPresetActions(root);
    bindScopeControls(root);
    bindDirtyTracking(root);
    bindPreviewApply(root);
    bindProcessingJobLifecycle(root);
    bindWatermarkResourceSelect(root);
    bindWatermarkDefault(root);
    bindWatermarkPreviewLifecycle(root);
    bindDeleteSourceWarning(root);
    bindRuleAdders(root);
    bindWorkflowRuleReorderLifecycle(root);
    initializeArchiveEditor(root);
    updateScopeDisplay(root);
    syncWatermarkFormatSettings(root);
    syncWatermarkProcessingState(root);
    count += 1;
  });

  document.querySelectorAll(MANAGE_WATERMARKS_SELECTOR).forEach(bindManagedWatermarksDialog);
  document.querySelectorAll(MANAGE_SCALE_MAP_SELECTOR).forEach(bindManagedScaleMapDialog);

  return count;
}

// Exposed for the Workflow dialog's initial-empty-state convenience — one
// row per side so the dialog never opens with an empty, confusing list.
export function ensureInitialWorkflowRow(root) {
  ['positive', 'negative'].forEach((side) => {
    const list = root.querySelector(`[data-processing-rules="${side}"] [data-processing-rule-list]`);
    if (list && list.children.length === 0) list.append(createRuleRow(root, side));
  });
  refreshWorkflowRuleReorder(root);
}

if (typeof document !== 'undefined') {
  const run = () => enhanceProcessingDialogs(document);
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', run, { once: true });
  } else {
    run();
  }
}
