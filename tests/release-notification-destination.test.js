import { describe, it, expect } from 'vitest';
import {
  computeDestinationIdentity,
  ReleaseNotificationDestinationError,
} from '../src/services/release-notification-transports/destination.js';

const EMAIL = { host: 'smtp.example.test', port: 587, from: 'cc@example.test', to: 'me@example.test' };

describe('release notification destination identity', () => {
  // Stored identities decide whether queued work is cancelled, so an upgrade
  // must compute the ones it computed before.
  it('computes the identities earlier versions stored', () => {
    expect(computeDestinationIdentity('email', EMAIL)).toBe('9c76cd0391523598e2663e3a8325da49076b581fa5156b3513fcea7a90c50bb1');
    expect(computeDestinationIdentity('ntfy', { server: 'https://ntfy.example.test/', topic: 't' })).toBe('e362e044035e54e9f69170f972091308a3f6053ea11640f0e91271054d8492aa');
    expect(computeDestinationIdentity('gotify', { server: 'https://gotify.example.test/g/', token: 'A.1' })).toBe('c01614d97f5f339b1c208e7deb8e07141b7413ae52daf6417352e1a817341457');
    expect(computeDestinationIdentity('webhook', { url: 'https://hooks.example.test/in?sig=1' })).toBe('2f537c45a9f964adfe53ba5dca3e9ed7b4581dc74c7e71d285725fed4310d073');
  });

  it('follows where a message goes, not how it is authorized or written', () => {
    const same = (channel, left, right) => computeDestinationIdentity(channel, left) === computeDestinationIdentity(channel, right);
    expect(same('email', EMAIL, { ...EMAIL, host: ' SMTP.example.test ', to: 'ME@example.test', password: 'x' })).toBe(true);
    expect(same('email', EMAIL, { ...EMAIL, to: 'you@example.test' })).toBe(false);
    expect(same('email', EMAIL, { ...EMAIL, port: 465 })).toBe(false);
    const ntfy = { server: 'https://ntfy.example.test', topic: 't' };
    expect(same('ntfy', ntfy, { ...ntfy, server: 'https://u:p@ntfy.example.test/?q#f', token: 'tk' })).toBe(true);
    expect(same('ntfy', ntfy, { ...ntfy, topic: 'u' })).toBe(false);
    // A Gotify token names the application a message goes to.
    expect(same('gotify', { server: ntfy.server, token: 'A' }, { server: ntfy.server, token: 'B' })).toBe(false);
    expect(same('webhook', { url: 'https://h.example.test/a' }, { url: 'https://h.example.test/b' })).toBe(false);
  });

  it('is opaque, and refuses what names no destination by its field alone', () => {
    expect(computeDestinationIdentity('webhook', { url: 'https://h.example.test/secret' })).toMatch(/^[0-9a-f]{64}$/);
    for (const [channel, config, field] of [
      ['email', { ...EMAIL, port: 0 }, 'port'], ['email', { ...EMAIL, to: ' ' }, 'to'],
      ['ntfy', { server: 'ftp://secret.example.test', topic: 't' }, 'server'], ['webhook', { url: 'secret' }, 'url'],
      ['gotify', undefined, 'server'], ['pager', {}, 'channel'],
    ]) {
      let refused;
      try { computeDestinationIdentity(channel, config); } catch (err) { refused = err; }
      expect(refused).toBeInstanceOf(ReleaseNotificationDestinationError);
      expect(refused.field).toBe(field);
      expect(refused.message).not.toContain('secret');
    }
  });
});
