import { describe, expect, it, vi } from 'vitest';
import { NativeJobError } from '../src/native/job-delivery.js';
import {
  createHelperClient, HelperInputTooLargeError, HelperRefusal, HelperRequestError,
} from '../src/native/helper-client.js';
import { currentRequestAuthority } from '../src/native/request-authority.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { createSocialPrepService } from '../src/services/social-prep-service.js';

const TOKEN = 't'.repeat(43);
const refused = (code) => new WorkerErrorResponse({ code, message: code, id: 1 });

/** A client over an authority that records what it is given and a channel that answers. */
function client({ change = async () => ({ outcome: 'committed', applied: {} }), read = [], deny } = {}) {
  const evidence = [];
  const authority = {
    async withAuthority(given, request, use) {
      evidence.push({ given, request });
      if (deny) return { denied: deny };
      return { value: await use({ authority: 1, authority_owner: 'o' }) };
    },
  };
  const authorized = (type, target) => currentRequestAuthority()(type, target, async () => {});
  const channel = {
    changeForHelper: vi.fn(async (fields) => {
      await authorized('helper_change', { kind: fields.change, project: fields.session });
      return change(fields);
    }),
    readPaged: vi.fn(async (type, fields, begin) => {
      await authorized(type, { kind: fields.read, project: fields.subject });
      const taker = begin();
      for (const record of read) taker.record(record);
      return taker.end();
    }),
  };
  return { helper: createHelperClient({ authority, channel: () => channel }), channel, evidence };
}

describe('the helper client', () => {
  it('asks under the capability alone, and names no release', async () => {
    const { helper, channel, evidence } = client({ read: [[131, 's', 5, 'redeemed', 'd'], [133, 'x', 'ready', null, 1, null, null, 1]] });
    await helper.report(TOKEN, 's', 'x', { status: 'failed', detailCode: null, message: 'm' });
    expect(await helper.status(TOKEN, 's')).toEqual({
      id: 's', releaseId: 5, state: 'redeemed', attemptDeadlineAt: 'd',
      platforms: [{ platform: 'x', status: 'ready', detailCode: null, attempts: 1, preparedAt: null, postedAt: null }],
    });
    // No cookie, visitor or CSRF token is any part of the evidence.
    expect(evidence.map(({ given }) => given)).toEqual([{ session: TOKEN }, { session: TOKEN }]);
    expect(channel.changeForHelper).toHaveBeenCalledWith({
      change: 'report', session: 's', platform: 'x', status: 'failed', detail_code: undefined, message: 'm',
    });
  });

  it('tells every refusal by its code and nothing it was not told', async () => {
    const { helper } = client({ read: [[130, 'token_expired']], change: async () => ({ outcome: 'refused', refusal: 'RELEASE_LINK_CONFLICT', fields: { releaseLink: 'l' } }) });
    await expect(helper.status(TOKEN, 's')).rejects.toMatchObject({ name: 'HelperRefusal', code: 'token_expired' });
    await expect(helper.changeReleaseLink(TOKEN, 's', 'a', 'b')).rejects.toMatchObject({ code: 'RELEASE_LINK_CONFLICT', fields: { releaseLink: 'l' } });
    await expect(client({ deny: 'capability_invalid' }).helper.status(TOKEN, 's')).rejects.toMatchObject({ code: 'token_invalid' });
  });

  it('resolves an authorization again that an operator\'s sign-out made stale, and gives up in the end', async () => {
    let stale = 2;
    const { helper, channel } = client({
      change: async () => { if (stale > 0) { stale -= 1; throw refused('authority_stale'); } return { outcome: 'committed', applied: { changed: true } }; },
    });
    await expect(helper.changeReleaseLink(TOKEN, 's', null, null)).resolves.toEqual({ changed: true });
    expect(channel.changeForHelper).toHaveBeenCalledTimes(3);
    await expect(client({ change: async () => { throw refused('authority_stale'); } }).helper.redeem(TOKEN, 'd'))
      .rejects.toBeInstanceOf(HelperRefusal);
  });

  it('tells a change that did nothing from one whose outcome is unknown', async () => {
    const outcomeOf = (change) => client({ change }).helper.confirmPosted(TOKEN, 's', 'x').catch((err) => [err.constructor, err.status]);
    expect(await outcomeOf(async () => { throw new NativeJobError('native_busy', 'busy'); })).toEqual([HelperRequestError, 503]);
    expect(await outcomeOf(async () => ({ outcome: 'failed', failure: 'f' }))).toEqual([HelperRequestError, 503]);
    expect(await outcomeOf(async () => { throw new NativeJobError('interrupted', 'lost'); })).toEqual([HelperRequestError, 500]);
    expect(await outcomeOf(async () => ({ outcome: 'uncertain', failure: 'f' }))).toEqual([HelperRequestError, 500]);
    expect(await outcomeOf(async () => null)).toEqual([HelperRequestError, 500]);
  });

  it('never sends a change no request can carry', async () => {
    const { helper, channel } = client();
    await expect(helper.report(TOKEN, 's', 'x', { status: 'failed', message: '\u20ac'.repeat(21_000) })).rejects.toBeInstanceOf(HelperInputTooLargeError);
    expect(channel.changeForHelper).not.toHaveBeenCalled();
  });

  it('gives a redemption its own bearer token, whose digest alone is sent', async () => {
    const sent = [];
    const { helper } = client({
      change: async (fields) => { sent.push(fields); return { outcome: 'committed', applied: { session_id: 's', release_id: 5 } }; },
      read: [[131, 's', 5, 'redeemed', 'd'], [137, 'T', 'D', 'p', null]],
    });
    const { mediaToken, prepared } = await createSocialPrepService({ helper }).redeem(TOKEN);
    expect(mediaToken).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect(sent).toEqual([{ change: 'redeem', token_digest: expect.stringMatching(/^[0-9a-f]{64}$/) }]);
    expect(JSON.stringify(sent)).not.toContain(mediaToken);
    expect(prepared).toMatchObject({ id: 's', title: 'T', description: 'D', projectDir: 'p', windowsRoot: null, assets: [] });
  });
});
