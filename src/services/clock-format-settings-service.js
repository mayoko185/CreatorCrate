export const CLOCK_FORMAT_KEY = 'display.clock_format';
export const DEFAULT_CLOCK_FORMAT = '24h';

export class ClockFormatSettingsValidationError extends Error {
  constructor() {
    super('Clock format must be 12h or 24h.');
    this.name = 'ClockFormatSettingsValidationError';
  }
}

export function validateClockFormat(value) {
  if (value !== '12h' && value !== '24h') {
    throw new ClockFormatSettingsValidationError();
  }
  return value;
}

/** The saved clock format, over `settings` (src/native/request-settings.js). */
export function createClockFormatSettingsService({ settings } = {}) {
  if (typeof settings?.getValue !== 'function') {
    throw new Error('createClockFormatSettingsService requires a settings dependency.');
  }

  function getClockFormatSetting() {
    const stored = settings.getValue(CLOCK_FORMAT_KEY);
    return stored === undefined
      ? { value: DEFAULT_CLOCK_FORMAT, isDefault: true }
      : { value: validateClockFormat(stored), isDefault: false };
  }

  return {
    getClockFormatSetting,
    getClockFormat() {
      return getClockFormatSetting().value;
    },
  };
}
