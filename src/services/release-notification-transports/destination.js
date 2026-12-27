import crypto from 'node:crypto';

export class ReleaseNotificationDestinationError extends Error {
  constructor(channel, field) {
    // Only the channel and field name are reported; destination values may
    // embed secrets (webhook URLs, Gotify tokens).
    super(`Invalid ${channel} notification destination: ${field}.`);
    this.name = 'ReleaseNotificationDestinationError';
    this.channel = channel;
    this.field = field;
  }
}

function requireText(channel, field, value) {
  if (typeof value !== 'string' || value.trim() === '') {
    throw new ReleaseNotificationDestinationError(channel, field);
  }
  return value.trim();
}

function parseHttpUrl(channel, field, value) {
  let url;
  try {
    url = new URL(requireText(channel, field, value));
  } catch {
    throw new ReleaseNotificationDestinationError(channel, field);
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    throw new ReleaseNotificationDestinationError(channel, field);
  }
  return url;
}

/** Server routing identity without embedded credentials, query, or trailing slash. */
function serverIdentity(channel, field, value) {
  const url = parseHttpUrl(channel, field, value);
  return `${url.protocol}//${url.host}${url.pathname.replace(/\/+$/, '')}`;
}

function identityFields(channel, source) {
  switch (channel) {
    case 'email': {
      const { port } = source;
      if (!Number.isSafeInteger(port) || port < 1 || port > 65535) {
        throw new ReleaseNotificationDestinationError(channel, 'port');
      }
      return [
        requireText(channel, 'host', source.host).toLowerCase(),
        port,
        requireText(channel, 'from', source.from).toLowerCase(),
        requireText(channel, 'to', source.to).toLowerCase(),
      ];
    }
    case 'ntfy':
      return [serverIdentity(channel, 'server', source.server), requireText(channel, 'topic', source.topic)];
    case 'gotify':
      return [serverIdentity(channel, 'server', source.server), requireText(channel, 'token', source.token)];
    case 'webhook':
      return [parseHttpUrl(channel, 'url', source.url).href];
    default:
      throw new ReleaseNotificationDestinationError('unknown', 'channel');
  }
}

/**
 * Opaque, deterministic routing identity for one channel destination: all that
 * CreatorCrate Core is ever told, and stores, of where a message goes. Only
 * the fields that decide *where* it goes participate, so rotating an SMTP
 * password, ntfy access token, or webhook auth header keeps pending retries
 * valid. A Gotify application token names the destination application, so a new
 * token is a new destination.
 */
export function computeDestinationIdentity(channel, config) {
  const fields = identityFields(channel, config ?? {});
  return crypto.createHash('sha256')
    .update(JSON.stringify(['creatorcrate.release-notification.destination.v1', channel, ...fields])).digest('hex');
}
