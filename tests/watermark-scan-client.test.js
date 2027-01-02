import { describe, expect, it, vi } from 'vitest';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import {
  WATERMARK_SCAN_GRANT, WATERMARK_SCAN_JOB_KIND, WatermarkScanError, createWatermarkScanClient,
} from '../src/native/watermark-scan-client.js';

const SCAN = { added: 2, updated: 1, restored: 0, removed: 3, total: 9, failed: 0, errors: [] };
const refusal = (code) => new WorkerErrorResponse({ code, message: 'refused', id: null });

function clientOver({ told = { scan: SCAN }, admit = async () => 5, reserve = null, refused } = {}) {
  const released = vi.fn();
  const channel = {
    reserve: vi.fn(reserve ?? (() => ({ release: released }))),
    admit: vi.fn(admit),
    follow: vi.fn(async (delivery, { consume }) => {
      delivery.refusal = refused;
      return consume({ result: { [WATERMARK_SCAN_JOB_KIND]: told } });
    }),
  };
  return { client: createWatermarkScanClient({ channel: () => channel }), channel, released };
}

describe('Watermark scan client', () => {
  it('asks for one scan under its own grant and tells what came of it', async () => {
    const { client, channel, released } = clientOver();
    await expect(client.scan()).resolves.toEqual({ added: 2, updated: 1, restored: 0, removed: 3, total: 9, failed: 0 });
    expect(channel.admit).toHaveBeenCalledExactlyOnceWith(null, { kind: 'watermark_scan', project: WATERMARK_SCAN_GRANT });
    expect(channel.follow).toHaveBeenCalledOnce();
    expect(released).toHaveBeenCalledOnce();
  });

  it('names the files that could not be used as far as they are told, and counts all', async () => {
    const errors = [{ relativePath: 'a.png', code: 'INVALID_WATERMARK_PNG' }];
    const { client } = clientOver({ told: { scan: { ...SCAN, failed: 400, errors } } });
    await expect(client.scan()).resolves.toMatchObject({ failed: 400, errors });
  });

  it.each([
    ['WATERMARK_STORAGE_UNAVAILABLE', undefined], ['WATERMARK_SOURCE_UNSAFE', undefined],
    ['WATERMARK_SCAN_BUSY', 503], ['WATERMARK_SCAN_INTERRUPTED', 503], ['WATERMARK_SCAN_FAILED', 500],
  ])('tells Core\'s own reason %s', async (code, status) => {
    const { client, released } = clientOver({ told: { scan: null, code, message: 'Why.' } });
    const error = await client.scan().catch((err) => err);
    expect(error).toBeInstanceOf(WatermarkScanError);
    expect([error.code, error.message, error.status]).toEqual([code, 'Why.', status]);
    expect(released).toHaveBeenCalledOnce();
  });

  it('leaves the refusal of the request itself as it is, and never asks again', async () => {
    for (const given of [{ admit: async () => { throw refusal('csrf_invalid'); } }, { refused: refusal('csrf_invalid') }]) {
      const { client, channel, released } = clientOver(given);
      // eslint-disable-next-line no-await-in-loop
      await expect(client.scan()).rejects.toMatchObject({ code: 'csrf_invalid' });
      expect(channel.admit).toHaveBeenCalledOnce();
      expect(released).toHaveBeenCalledOnce();
    }
  });

  it('tells a scan nobody knows the end of as failed', async () => {
    const lost = new Error('the connection ended');
    const ways = [
      { admit: async () => { throw lost; } }, { reserve: () => { throw lost; } }, { told: null }, { told: { scan: { ...SCAN, total: 'many' } } },
      { told: { scan: { ...SCAN, errors: null } } },
    ];
    for (const given of ways) {
      const { client, channel } = clientOver(given);
      // eslint-disable-next-line no-await-in-loop
      await expect(client.scan()).rejects.toMatchObject({ name: 'WatermarkScanError', code: 'WATERMARK_SCAN_FAILED', status: 500, message: 'The Watermark scan could not be completed.' });
      expect(channel.admit.mock.calls.length).toBeLessThan(2);
    }
  });

  it('needs a connection', () => {
    expect(() => createWatermarkScanClient()).toThrow(TypeError);
  });
});
