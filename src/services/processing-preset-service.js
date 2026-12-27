/**
 * The processing presets as their dialogs use them: listed, renamed, given
 * other settings, deleted and resolved for one execution. CreatorCrate Core
 * reads and changes them and alone decides what a preset may hold
 * (native/creatorcrate-native/src/presets.rs); this service words its answers
 * and refusals as the processing routes always have. A preset is created by a
 * keyed operation (processing-preset-creation-operations.js), and Core itself
 * establishes the system presets when it initializes a database.
 */
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { CatalogueReadError } from '../native/catalogue-client.js';

export const PROCESSING_PRESET_OPERATION_TYPES = Object.freeze({
  CONVERT: 'convert',
  WORKFLOW_PROMPT: 'workflow-prompt',
  WATERMARK: 'watermark',
});
const OPERATION_TYPES = new Set(Object.values(PROCESSING_PRESET_OPERATION_TYPES));

export class ProcessingPresetServiceError extends Error {
  constructor(message, { code, cause } = {}) {
    super(message, { cause });
    this.name = 'ProcessingPresetServiceError';
    this.code = code;
  }
}

function isPositiveId(value) {
  return Number.isSafeInteger(value) && value > 0;
}

function requireId(id) {
  if (!isPositiveId(id)) throw new ProcessingPresetServiceError('presetId must be a positive integer.', { code: 'INVALID_PRESET_ID' });
}

/** The public form of a preset as Core reads it. */
export function presentProcessingPreset(preset) {
  const named = {
    id: preset.id, operationType: preset.operation_type, displayName: preset.display_name, systemKey: preset.system_key,
  };
  // Stored settings the current release cannot read.
  if (preset.config === null) return { ...named, invalid: true };
  return {
    ...named,
    configVersion: preset.config_version,
    config: preset.config,
    watermarkId: null,
    createdAt: preset.created_at,
    updatedAt: preset.updated_at,
  };
}

/**
 * @param {object} deps
 * @param {object} deps.reads - Core's processing reads (catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 */
export function createProcessingPresetService({ reads, changes } = {}) {
  if (typeof reads?.presets !== 'function' || typeof changes?.renamePreset !== 'function') {
    throw new TypeError('createProcessingPresetService requires the Core processing reads and changes.');
  }

  // A refusal of Core, as this service's own error.
  async function decided(change) {
    try {
      return await change;
    } catch (cause) {
      if (!(cause instanceof CatalogueChangeRefusal)) throw cause;
      const [message = 'The preset was not changed.'] = Object.values(cause.fields ?? {});
      throw new ProcessingPresetServiceError(message, { code: cause.code, cause });
    }
  }

  async function getPreset(id) {
    requireId(id);
    const preset = await reads.preset(id);
    if (!preset) throw new ProcessingPresetServiceError('Processing preset not found.', { code: 'PRESET_NOT_FOUND' });
    if (preset.config === null) {
      throw new ProcessingPresetServiceError('Stored preset configuration is invalid.', { code: 'PRESET_INVALID' });
    }
    return presentProcessingPreset(preset);
  }

  // The preset a committed change is about, with its settings. The change
  // stands whether or not they can be read now: then only what Core told of
  // the preset is known.
  async function changedPreset({ preset, changed }) {
    const told = { id: preset.id, operationType: preset.operation_type, displayName: preset.display_name };
    try {
      return { preset: await getPreset(preset.id), changed };
    } catch (error) {
      if (!(error instanceof CatalogueReadError || error instanceof ProcessingPresetServiceError)) throw error;
      return { preset: told, changed };
    }
  }

  return {
    async listPresets({ operationType } = {}) {
      if (operationType !== undefined && !OPERATION_TYPES.has(operationType)) {
        throw new ProcessingPresetServiceError('Preset operation type is unsupported.', { code: 'INVALID_PRESET_OPERATION' });
      }
      return (await reads.presets(operationType)).map(presentProcessingPreset);
    },
    getPreset,
    /** `{ preset, changed }`: whether the name is another than before. */
    async renamePreset(id, displayName) {
      requireId(id);
      if (typeof displayName !== 'string') {
        throw new ProcessingPresetServiceError('Preset display name must be a string.', { code: 'INVALID_PRESET_NAME' });
      }
      return changedPreset(await decided(changes.renamePreset(id, displayName)));
    },
    /** `{ preset, changed }`: whether the settings mean anything else than before. */
    async replacePreset(id, { config } = {}) {
      requireId(id);
      return changedPreset(await decided(changes.replacePreset(id, config)));
    },
    async deletePreset(id) {
      requireId(id);
      await decided(changes.deletePreset(id));
    },
    /**
     * A preset's options for one execution. A Watermark preset carries the
     * runtime-selected Watermark ID without reading the Watermark: the
     * processing planner resolves it for every Preview and Apply, exactly as
     * for Custom options, and remains the one authority that refuses a missing
     * or invalid file and accepts a valid PNG replaced since the last Scan.
     */
    async resolvePresetForExecution(id, runtimeResources = {}) {
      const preset = await getPreset(id);
      if (!runtimeResources || typeof runtimeResources !== 'object' || Array.isArray(runtimeResources)) {
        throw new ProcessingPresetServiceError('Runtime preset resources must be an object.', { code: 'INVALID_PRESET_RESOURCES' });
      }
      if (preset.operationType !== 'watermark') return { ...preset, options: preset.config };
      const { watermarkId = null } = runtimeResources;
      if (watermarkId === null) {
        throw new ProcessingPresetServiceError('A global Watermark must be selected before execution.', { code: 'WATERMARK_REQUIRED' });
      }
      if (!isPositiveId(watermarkId)) {
        throw new ProcessingPresetServiceError('watermarkId must be a positive integer.', { code: 'INVALID_WATERMARK_ID' });
      }
      return { ...preset, options: { ...preset.config, watermarkId }, watermarkId };
    },
  };
}
