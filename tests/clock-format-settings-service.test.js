import { describe, expect, it } from 'vitest';
import {
  CLOCK_FORMAT_KEY,
  ClockFormatSettingsValidationError,
  createClockFormatSettingsService,
} from '../src/services/clock-format-settings-service.js';

describe('clock format settings service', () => {
  it('uses the 24-hour fallback and reads only valid values', () => {
    const values = new Map();
    const service = createClockFormatSettingsService({ settings: { getValue: (key) => values.get(key) } });

    expect(service.getClockFormatSetting()).toEqual({ value: '24h', isDefault: true });
    values.set(CLOCK_FORMAT_KEY, '12h');
    expect(service.getClockFormat()).toBe('12h');
    values.set(CLOCK_FORMAT_KEY, '24h');
    expect(service.getClockFormatSetting()).toEqual({ value: '24h', isDefault: false });
    values.set(CLOCK_FORMAT_KEY, 'invalid');
    expect(() => service.getClockFormat()).toThrow(ClockFormatSettingsValidationError);
  });
});
