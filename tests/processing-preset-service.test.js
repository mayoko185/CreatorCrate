// The preset service over CreatorCrate Core itself: what the dialogs list, how
// a change and its refusal are told, and how a preset is resolved for one
// execution. What a preset may hold, the bundle rules and the system presets
// are Core's own tests (native/creatorcrate-native/src/presets/tests.rs and
// persistence/presets/tests.rs); keyed creation and import are the
// processing-preset-*-http tests.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { CatalogueReadError } from '../src/native/catalogue-client.js';
import { createProcessingPresetService, ProcessingPresetServiceError } from '../src/services/processing-preset-service.js';
import { applyPromptRules } from '../src/services/workflow-prompt-editor.js';
import { openTestDatabase } from './helpers/database.js';
import { processingServicesOf, storePreset } from './helpers/processing-configuration.js';

const CONVERT = { format: 'png', originalHandling: 'keep', quality: 85 };

describe('processing preset service', () => {
  let tmpDir;
  let db;
  let service;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-processing-preset-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    service = processingServicesOf(db).presets;
  });

  afterEach(() => {
    if (db) closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const stored = (id) => db.prepare('SELECT * FROM processing_presets WHERE id = ?').get(id);
  const seeded = async (systemKey) => (await service.listPresets()).find((preset) => preset.systemKey === systemKey);

  it('lists the nine system presets of an initialized database in their public form', async () => {
    const presets = await service.listPresets();
    expect(presets.map(({ systemKey }) => systemKey).sort()).toEqual([
      'convert-webp-85-delete-originals', 'convert-webp-85-move-originals', 'watermark-patreon', 'watermark-social',
      'workflow-benji', 'workflow-general', 'workflow-max', 'workflow-oliver', 'workflow-rory',
    ]);
    expect(await seeded('watermark-patreon')).toEqual({
      id: expect.any(Number),
      operationType: 'watermark',
      displayName: 'Patreon Watermark',
      systemKey: 'watermark-patreon',
      configVersion: 1,
      config: expect.objectContaining({
        mode: 'patreon', outputCategorySlug: 'wm', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, opacity: 1,
      }),
      watermarkId: null,
      createdAt: expect.any(String),
      updatedAt: expect.any(String),
    });
    expect((await seeded('watermark-social')).config).toMatchObject({
      mode: 'social', outputCategorySlug: 'wm-lq', maxDimension: 1100, primaryFormat: null, resizedFormat: 'png', deleteSource: true,
    });
    const workflow = await service.listPresets({ operationType: 'workflow-prompt' });
    expect(workflow.map(({ displayName }) => displayName)).toEqual(['Benji', 'General', 'Max', 'Oliver', 'Rory']);
    await expect(service.listPresets({ operationType: 'archive' })).rejects.toMatchObject({ code: 'INVALID_PRESET_OPERATION' });
    expect(db.prepare('SELECT value FROM app_meta WHERE key = ?').get('processing_presets.seed_version_2')).toEqual({ value: '1' });
  });

  it('keeps the system presets the user\'s: a deleted one stays deleted', async () => {
    const { id } = await seeded('workflow-general');
    await service.deletePreset(id);
    expect(await seeded('workflow-general')).toBeUndefined();
    await expect(service.deletePreset(id)).rejects.toMatchObject({ code: 'PRESET_NOT_FOUND' });
  });

  it('tells stored settings as they are normalized now without rewriting them', async () => {
    const legacy = JSON.stringify({ mode: 'custom', singleSuffix: '_legacy' });
    const preset = await service.getPreset(storePreset(db, { operationType: 'watermark', displayName: 'Legacy suffix', config: legacy }));
    expect(preset.config).toMatchObject({ unresizedSuffix: '_legacy', resizedSuffix: '_lq_wm' });
    expect(preset.config).not.toHaveProperty('singleSuffix');
    expect(stored(preset.id).config_json).toBe(legacy);

    const rules = { positive: [{ type: 'append', text: ' tail' }], negative: [] };
    const id = storePreset(db, { operationType: 'workflow-prompt', displayName: 'Legacy rules', config: rules });
    expect((await service.getPreset(id)).config).toEqual(rules);
    expect(applyPromptRules('head', (await service.resolvePresetForExecution(id)).options.positive)).toBe('head tail');
  });

  it('renames and replaces, telling whether anything changed', async () => {
    const id = storePreset(db, { operationType: 'convert', displayName: 'Mine', config: CONVERT });
    expect(await service.renamePreset(id, ' Mine ')).toMatchObject({ changed: false, preset: { displayName: 'Mine' } });
    expect(await service.renamePreset(id, 'Yours')).toMatchObject({ changed: true, preset: { id, displayName: 'Yours', config: CONVERT } });
    expect(await service.replacePreset(id, { config: { quality: 85, originalHandling: 'keep', format: 'png' } })).toMatchObject({ changed: false });
    const replaced = await service.replacePreset(id, { config: { format: 'gif', originalHandling: 'move' } });
    expect(replaced).toMatchObject({ changed: true, preset: { config: { format: 'gif', originalHandling: 'move', quality: 85 } } });
    expect(stored(id).config_json).toBe('{"format":"gif","originalHandling":"move","quality":85}');
  });

  it('refuses with the codes and messages of the preset rules, changing nothing', async () => {
    const id = storePreset(db, { operationType: 'convert', displayName: 'Mine', config: CONVERT });
    const before = stored(id);
    const refused = (work, code, message) => expect(work).rejects.toMatchObject({ name: 'ProcessingPresetServiceError', code, message });
    await refused(service.renamePreset(id, 'WEBP 85 — move originals'), 'PRESET_NAME_CONFLICT', 'A preset with that operation type and display name already exists.');
    await refused(service.renamePreset(id, ' '), 'INVALID_PRESET_NAME', 'Preset display name is invalid.');
    await refused(service.renamePreset(id, 5), 'INVALID_PRESET_NAME', 'Preset display name must be a string.');
    await refused(service.renamePreset(999, 'X'), 'PRESET_NOT_FOUND', 'Processing preset not found.');
    await refused(service.renamePreset('1', 'X'), 'INVALID_PRESET_ID', 'presetId must be a positive integer.');
    await refused(service.replacePreset(id, { config: { ...CONVERT, quality: 96 } }), 'INVALID_QUALITY', 'Quality must be an integer from 1 to 95.');
    for (const config of [undefined, null, [], 'x']) {
      await refused(service.replacePreset(id, { config }), 'INVALID_PRESET_CONFIG', 'Preset configuration must be an object.');
    }
    for (const field of ['watermarkId', 'scaleMapId', 'assetIds', 'directory', 'scope']) {
      await refused(
        service.replacePreset(id, { config: { ...CONVERT, [field]: 1 } }),
        'PRESET_FIELD_NOT_ALLOWED',
        'Convert preset configuration contains an unsupported or runtime-only field.',
      );
    }
    expect(stored(id)).toEqual(before);
  });

  it('keeps disabled workflow rules and the order of all of them', async () => {
    const config = {
      positive: [
        { type: 'remove', text: 'cat', enabled: false },
        { type: 'replace', search: 'one', replacement: 'the' },
        { type: 'append', text: ' post', enabled: false },
      ],
      negative: [{ type: 'prepend', text: 'bad, ', enabled: false }],
    };
    const id = storePreset(db, { operationType: 'workflow-prompt', displayName: 'Toggles', config });
    const resolved = await service.resolvePresetForExecution(id);
    expect(resolved.options).toEqual(config);
    expect(applyPromptRules('one cat', resolved.options.positive)).toBe('the cat');
    expect(applyPromptRules('worse', resolved.options.negative)).toBe('worse');

    const positive = config.positive.map(({ enabled, ...rule }) => rule);
    const outcome = await service.replacePreset(id, { config: { ...config, positive } });
    expect(outcome).toMatchObject({ changed: true, preset: { config: { positive } } });
    // An explicit enabled: true is the same stored configuration as an absent one.
    expect((await service.replacePreset(id, { config: { ...config, positive: positive.map((rule) => ({ ...rule, enabled: true })) } })).changed)
      .toBe(false);
  });

  it('matches the supplied workflow command transformations for the usable system presets', async () => {
    const byKey = Object.fromEntries((await service.listPresets({ operationType: 'workflow-prompt' })).map((preset) => [preset.systemKey, preset]));
    const general = applyPromptRules('<lora:Illustrious\\concept\\erection_under_clothes.safetensors:1.0>, masterwork, test', byKey['workflow-general'].config.positive);
    expect(general).toContain('<lora:Illustrious/concept/erection_under_clothes:0.8>');
    expect(general).not.toContain('masterwork, ');
    for (const [key, before, after] of [
      ['workflow-benji', '<lora:Mayoko\\benji\\benji_run15_2026-03-23_1392-40.safetensors:0.8>', '<lora:Mayoko/benji/benji_run15_2026-03-23_1392-40:0.7>'],
      ['workflow-max', '<lora:Mayoko\\max\\max_run5_2026-03-23_1600_40.safetensors:0.8>', '<lora:Mayoko/max/max_run5_2026-03-23_1600_40:0.7>'],
      ['workflow-oliver', '<lora:Mayoko\\oliver\\oliver_run3_2026-05-04-1360-40.safetensors:0.8>', '<lora:Mayoko/oliver/oliver_run3_2026-05-04-1360-40:0.7>'],
      ['workflow-rory', '<lora:Mayoko\\rory\\rory_run2_2026-06-1280.safetensors:0.8>', '<lora:Mayoko/rory/rory_run2_2026-06-1280:0.7>'],
    ]) expect(applyPromptRules(before, byKey[key].config.positive), key).toBe(after);
    expect(applyPromptRules('bad', byKey['workflow-benji'].config.negative)).toBe('extra abs, bad');
  });

  it('requires a global runtime Watermark ID and keeps it runtime-only', async () => {
    const { id } = await seeded('watermark-patreon');
    await expect(service.resolvePresetForExecution(id)).rejects.toMatchObject({ code: 'WATERMARK_REQUIRED' });
    await expect(service.resolvePresetForExecution(id, { watermarkId: null })).rejects.toMatchObject({ code: 'WATERMARK_REQUIRED' });
    await expect(service.resolvePresetForExecution(id, { watermarkId: '4' })).rejects.toMatchObject({ code: 'INVALID_WATERMARK_ID' });
    await expect(service.resolvePresetForExecution(id, [])).rejects.toMatchObject({ code: 'INVALID_PRESET_RESOURCES' });
    expect(await service.resolvePresetForExecution(id, { watermarkId: 4 })).toMatchObject({
      watermarkId: 4, options: { mode: 'patreon', watermarkId: 4 },
    });
    expect((await service.getPreset(id)).watermarkId).toBeNull();
  });

  it('lists a preset whose stored settings cannot be used as invalid and never executes it', async () => {
    const id = storePreset(db, { operationType: 'convert', displayName: 'Broken', config: '{"format":"tiff"}' });
    expect((await service.listPresets({ operationType: 'convert' })).find((preset) => preset.id === id)).toEqual({
      id, operationType: 'convert', displayName: 'Broken', systemKey: null, invalid: true,
    });
    for (const work of [service.getPreset(id), service.resolvePresetForExecution(id), service.renamePreset(id, 'X'), service.replacePreset(id, { config: CONVERT })]) {
      await expect(work).rejects.toMatchObject({ code: 'PRESET_INVALID', message: 'Stored preset configuration is invalid.' });
    }
    await service.deletePreset(id);
    expect(stored(id)).toBeUndefined();
  });
});

describe('processing preset service without an answer from Core', () => {
  const told = { preset: { id: 3, operation_type: 'convert', display_name: 'Kept' }, changed: true };

  it('reports a committed change although the preset cannot be read afterwards', async () => {
    const reads = { presets: vi.fn(), preset: vi.fn(async () => { throw new CatalogueReadError(503, 'native_busy', 'busy'); }) };
    const service = createProcessingPresetService({ reads, changes: { renamePreset: vi.fn(async () => told) } });
    expect(await service.renamePreset(3, 'Kept')).toEqual({
      preset: { id: 3, operationType: 'convert', displayName: 'Kept' }, changed: true,
    });
    // Deleted meanwhile.
    reads.preset.mockResolvedValueOnce(null);
    expect((await service.renamePreset(3, 'Kept')).preset.displayName).toBe('Kept');
  });

  it('keeps an unanswered read or change its own error', async () => {
    const unconfirmed = new CatalogueChangeError('uncertain');
    const service = createProcessingPresetService({
      reads: { presets: vi.fn(async () => { throw new CatalogueReadError(503, 'x', 'y'); }), preset: vi.fn() },
      changes: { renamePreset: vi.fn(), deletePreset: vi.fn(async () => { throw unconfirmed; }) },
    });
    await expect(service.listPresets()).rejects.toBeInstanceOf(CatalogueReadError);
    await expect(service.deletePreset(3)).rejects.toBe(unconfirmed);
    expect(() => createProcessingPresetService({})).toThrow(TypeError);
    expect(new ProcessingPresetServiceError('x', { code: 'Y' })).toMatchObject({ code: 'Y' });
  });
});
