/** The fixed notification channels, in the order they are shown and asked for. */
export const RELEASE_NOTIFICATION_CHANNELS = Object.freeze(['email', 'ntfy', 'gotify', 'webhook']);

const HOUR = 60;
const DAY = 24 * HOUR;

/**
 * The minutes each timing can have, for wording a refused one in the units its
 * form offers. CreatorCrate Core decides what can be saved.
 */
export const RELEASE_NOTIFICATION_TIMING_LIMITS = Object.freeze({
  advanceLeadMinutes: Object.freeze({ min: 1, max: 30 * DAY }),
  overdueGraceMinutes: Object.freeze({ min: 0, max: 30 * DAY }),
  overdueRepeatIntervalMinutes: Object.freeze({ min: HOUR, max: 30 * DAY }),
});
