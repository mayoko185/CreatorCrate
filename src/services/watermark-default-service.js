import { WatermarkServiceError } from './watermark-service.js';

export const DEFAULT_WATERMARK_META_KEY = 'processing.watermark.default_id';

function parseStoredId(value) {
  if (typeof value !== 'string' || !/^[1-9]\d*$/.test(value)) return null;
  const id = Number(value);
  return Number.isSafeInteger(id) ? id : null;
}

function parseWatermarkId(value) {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value <= 0) {
    throw new WatermarkServiceError('watermarkId must be a positive integer.', { code: 'INVALID_WATERMARK_ID' });
  }
  return value;
}

export function createWatermarkDefaultService({ appMetaRepository, watermarkService } = {}) {
  if (!appMetaRepository || typeof appMetaRepository.getValue !== 'function' || typeof appMetaRepository.setValue !== 'function') {
    throw new TypeError('createWatermarkDefaultService requires an app metadata repository.');
  }
  if (!watermarkService || typeof watermarkService.readCurrent !== 'function') {
    throw new TypeError('createWatermarkDefaultService requires a watermark service.');
  }

  // The default is eligible while its file is currently a contained PNG, as
  // processing reads it; a valid replacement since the last Scan stays the
  // default. The stored ID is kept while unavailable, so it returns with the file.
  function getDefaultWatermarkId() {
    const id = parseStoredId(appMetaRepository.getValue(DEFAULT_WATERMARK_META_KEY));
    if (id === null) return null;
    try {
      watermarkService.readCurrent(id);
      return id;
    } catch {
      return null;
    }
  }

  function setDefaultWatermarkIdWithOutcome(value) {
    const id = parseWatermarkId(value);
    watermarkService.readCurrent(id);
    const previousWatermarkId = getDefaultWatermarkId();
    if (previousWatermarkId === id) return { watermarkId: id, changed: false };
    appMetaRepository.setValue(DEFAULT_WATERMARK_META_KEY, String(id));
    return { watermarkId: getDefaultWatermarkId(), changed: true };
  }

  return {
    getDefaultWatermarkId,
    setDefaultWatermarkId(value) { return setDefaultWatermarkIdWithOutcome(value).watermarkId; },
    setDefaultWatermarkIdWithOutcome,
  };
}
