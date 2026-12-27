/** The default asset categories, changed by CreatorCrate Core over the test's database. */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { closeDatabase } from '../src/db.js';
import {
  AssetCategoryNotFoundError,
  AssetCategoryStaleError,
  AssetCategoryValidationError,
  createAssetCategoryDefaultService,
} from '../src/services/asset-category-default-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { openTestDatabase } from './helpers/database.js';
import { savedSettingsOf, storedSettings } from './helpers/saved-settings.js';

describe('asset category default service', () => {
  let db;
  let service;

  beforeEach(() => {
    db = openTestDatabase(':memory:');
    service = createAssetCategoryDefaultService({ settings: storedSettings(db), changes: catalogueChangesOf(db) });
  });
  afterEach(() => closeDatabase(db));

  const slugs = () => service.listDefaults().map((category) => category.directory_slug);
  const bySlug = (slug) => service.listDefaults().find((category) => category.directory_slug === slug);

  it('edits a category only from the details it still has', async () => {
    const { id } = bySlug('wip');
    const expected = { displayName: 'WIP', directorySlug: 'wip' };
    await service.editDefault(id, { displayName: ' Work ', directorySlug: 'work', expected });
    expect(bySlug('work')).toMatchObject({ id, display_name: 'Work' });
    const stale = await service.editDefault(id, { displayName: 'Other', directorySlug: 'other', expected }).catch((error) => error);
    expect(stale).toBeInstanceOf(AssetCategoryStaleError);
    expect(stale.current).toMatchObject({ id, display_name: 'Work', directory_slug: 'work' });
    await expect(service.editDefault(999, { displayName: 'A', directorySlug: 'a', expected })).rejects.toThrow(AssetCategoryNotFoundError);
    const now = { displayName: 'Work', directorySlug: 'work' };
    for (const [input, errors] of [
      [{ displayName: '', directorySlug: 'Not A Slug' }, ['directorySlug', 'displayName']],
      [{ displayName: 'Work', directorySlug: 'final' }, ['directorySlug']],
      [{ displayName: undefined, directorySlug: ['work'] }, ['directorySlug', 'displayName']],
    ]) {
      // eslint-disable-next-line no-await-in-loop
      const error = await service.editDefault(id, { ...input, expected: now }).catch((refused) => refused);
      expect(error).toBeInstanceOf(AssetCategoryValidationError);
      expect(Object.keys(error.errors).sort()).toEqual(errors);
    }
    await expect(service.editDefault(id, { displayName: 'A', directorySlug: 'a' })).rejects.toThrow(AssetCategoryValidationError);
    expect(bySlug('work').display_name).toBe('Work');
  });

  it('enables, orders and deletes', async () => {
    const { id } = bySlug('krz');
    await service.setDefaultEnabled(id, false);
    expect(bySlug('krz').enabled).toBe(0);
    await expect(service.setDefaultEnabled(999, true)).rejects.toThrow(AssetCategoryNotFoundError);
    await expect(service.setDefaultEnabled(id, 'false')).rejects.toThrow(AssetCategoryValidationError);

    const ids = service.listDefaults().map((category) => category.id).reverse();
    await service.reorderDefaults(ids);
    expect(slugs()).toEqual(['wm-lq', 'wm', 'krz', 'wip', 'final']);
    for (const order of [ids.slice(1), [...ids, 999], [...ids.slice(1), ids[1]], 'x', [1.5]]) {
      // eslint-disable-next-line no-await-in-loop
      await expect(service.reorderDefaults(order)).rejects.toThrow(AssetCategoryValidationError);
    }
    expect(slugs()).toEqual(['wm-lq', 'wm', 'krz', 'wip', 'final']);

    savedSettingsOf(db).setPreviewCategory('krz');
    expect(await service.deleteDefault(id)).toEqual({
      category: { id, display_name: 'KRZ', directory_slug: 'krz', enabled: false }, browserDefault: false, previewCategory: true,
    });
    await expect(service.deleteDefault(id)).rejects.toThrow(AssetCategoryNotFoundError);
    expect(slugs()).toEqual(['wm-lq', 'wm', 'wip', 'final']);
  });

  it.each([0, -1, 1.5, '1', null, undefined, Number.NaN])('refuses %p as an id before anything is asked', async (id) => {
    const unasked = createAssetCategoryDefaultService({ settings: storedSettings(db), changes: {} });
    await expect(unasked.deleteDefault(id)).rejects.toThrow(AssetCategoryValidationError);
    await expect(unasked.setDefaultEnabled(id, true)).rejects.toThrow(AssetCategoryValidationError);
    await expect(unasked.editDefault(id, {})).rejects.toThrow(AssetCategoryValidationError);
  });
});
