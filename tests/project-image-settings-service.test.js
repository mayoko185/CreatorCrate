import { describe, expect, it } from 'vitest';
import {
  PROJECT_IMAGE_SETTINGS,
  createProjectImageSettingsService,
  validateProjectImageSetting,
} from '../src/services/project-image-settings-service.js';

describe('project image settings policy', () => {
  function fixture() {
    const values = new Map();
    const service = createProjectImageSettingsService({
      settings: {
        getValue: (key) => values.get(key),
        setValue: (key, value) => values.set(key, value),
      },
    });
    return { values, service };
  }

  it('resolves missing settings without writing app_meta', () => {
    const { values, service } = fixture();
    expect(service.getPolicy()).toEqual({
      thumbnail: { format: 'webp', webpQuality: 80, maxDimension: 256 },
      preview: { format: 'webp', webpQuality: 90, maxDimension: 1600 },
    });
    expect(values.size).toBe(0);
    for (const name of Object.keys(PROJECT_IMAGE_SETTINGS)) {
      expect(service.getSetting(name).isDefault).toBe(true);
    }
  });

  it('reads the stored settings, and the default of one that is not valid', () => {
    const { values, service } = fixture();
    const stored = ['png', '95', '64', 'original', '1', '2560'];
    Object.values(PROJECT_IMAGE_SETTINGS).forEach(({ key }, index) => values.set(key, stored[index]));
    expect(service.getPolicy()).toEqual({
      thumbnail: { format: 'png', webpQuality: 95, maxDimension: 64 },
      preview: { format: 'original', webpQuality: 1, maxDimension: 2560 },
    });
    values.set(PROJECT_IMAGE_SETTINGS.previewFormat.key, 'gif');
    expect(service.getSetting('previewFormat')).toEqual({ value: 'webp', isDefault: true });
  });

  it.each([
    ['thumbnailFormat', 'original'],
    ['previewFormat', 'gif'],
    ['thumbnailWebpQuality', '0'],
    ['thumbnailWebpQuality', '96'],
    ['thumbnailWebpQuality', '1.5'],
    ['thumbnailMaxDimension', '513'],
    ['previewMaxDimension', '319'],
    ['previewMaxDimension', '320.5'],
  ])('rejects %s = %s', (name, value) => {
    expect(() => validateProjectImageSetting(name, value)).toThrow();
  });
});
