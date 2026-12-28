// The fence between a project scan and the file actions this process still
// carries out: an action is never held up or refused, a scan waits for it in
// this process, and every end of that wait is immediate.
import { describe, expect, it, vi } from 'vitest';
import { ScanInterruptedError, createStage4ScanFence } from '../src/native/stage4-scan-fence.js';

const pending = async (promise) => {
  let settled = false;
  promise.then(() => { settled = true; }, () => { settled = true; });
  await new Promise((resolve) => { setImmediate(resolve); });
  return !settled;
};
// An action of the project still under way, and what ends it.
function underWay(fence, projectId = 7) {
  let end;
  const action = fence.mutate(projectId, () => new Promise((resolve) => { end = resolve; }));
  return { action, end: (value) => { end(value); return action; } };
}

describe('the fence of the file actions of this process', () => {
  it('runs an action at once and returns or throws as it does, a synchronous one synchronously', async () => {
    const fence = createStage4ScanFence();
    expect(fence.mutate(7, () => 'done')).toBe('done');
    const failure = new Error('refused');
    expect(() => fence.mutate(7, () => { throw failure; })).toThrow(failure);
    await expect(fence.mutate(7, async () => 'later')).resolves.toBe('later');
    await expect(fence.mutate(7, async () => { throw failure; })).rejects.toBe(failure);
    // However each ended, none is under way any more.
    await expect(fence.settled(7)).resolves.toBe(8);
  });

  it('never makes an action wait for a scan or for another action', () => {
    const fence = createStage4ScanFence();
    const first = underWay(fence);
    void fence.settled(7);
    const order = [];
    fence.mutate(7, () => { order.push('second'); fence.mutate(7, () => order.push('nested')); });
    expect(order).toEqual(['second', 'nested']);
    first.end();
  });

  it('has a scan wait until no action of its own project is under way', async () => {
    const fence = createStage4ScanFence();
    await expect(fence.settled(7)).resolves.toBe(0);
    const [first, second] = [underWay(fence), underWay(fence)];
    const waiting = fence.settled(7);
    expect(await pending(waiting)).toBe(true);
    await expect(fence.settled(8)).resolves.toBe(0);
    await first.end();
    expect(await pending(waiting)).toBe(true);
    await second.end();
    const epoch = await waiting;
    expect(fence.unchanged(7, epoch)).toBe(true);
  });

  it('tells a scan of every action since its epoch: one that ended, one that failed and one still under way', async () => {
    const fence = createStage4ScanFence();
    for (const act of [
      () => fence.mutate(7, () => {}),
      () => { try { fence.mutate(7, () => { throw new Error('x'); }); } catch { /* counted all the same */ } },
      () => underWay(fence),
    ]) {
      const epoch = await fence.settled(7);
      expect(fence.unchanged(7, epoch)).toBe(true);
      fence.mutate(8, () => {});
      expect(fence.unchanged(7, epoch)).toBe(true);
      act();
      expect(fence.unchanged(7, epoch)).toBe(false);
    }
  });

  it.each([
    ['its request ends', (fence, controller) => controller.abort()],
    ['a maintenance begins', (fence) => fence.pauseForMaintenance()],
    ['the application stops', (fence) => fence.stop()],
    ['another graph takes over', (fence) => fence.supersede()],
  ])('ends a wait at once when %s, leaving the action alone', async (_name, interrupt) => {
    const fence = createStage4ScanFence();
    const { action, end } = underWay(fence);
    const controller = new AbortController();
    const waiting = fence.settled(7, { signal: controller.signal });
    expect(await pending(waiting)).toBe(true);
    interrupt(fence, controller);
    await expect(waiting).rejects.toBeInstanceOf(ScanInterruptedError);
    expect(await pending(action)).toBe(true);
    await end();
  });

  it('begins no scan while it is closed, and again once every maintenance ended', async () => {
    const fence = createStage4ScanFence();
    const [one, two] = [fence.pauseForMaintenance(), fence.pauseForMaintenance()];
    await one.waitForIdle();
    one.release();
    one.release();
    await expect(fence.settled(7)).rejects.toMatchObject({ code: 'SCAN_INTERRUPTED' });
    expect(() => fence.assertOpen()).toThrow(ScanInterruptedError);
    expect(fence.mutate(7, () => 'still done')).toBe('still done');
    two.release();
    await expect(fence.settled(7)).resolves.toBe(2);
    fence.stop();
    await expect(fence.settled(7)).rejects.toMatchObject({ code: 'SCAN_INTERRUPTED' });
    // What a scan already saw is still known when the application stops, but
    // not once another graph's actions are out of this one's sight.
    expect(fence.unchanged(7, 2)).toBe(true);
    fence.supersede();
    expect(fence.unchanged(7, 2)).toBe(false);
  });

  it('ends no wait it does not have to: an aborted one leaves nothing behind', async () => {
    const fence = createStage4ScanFence();
    const { end } = underWay(fence);
    const controller = new AbortController();
    const remove = vi.spyOn(controller.signal, 'removeEventListener');
    const [abandoned, waiting] = [fence.settled(7, { signal: controller.signal }), fence.settled(7)];
    controller.abort();
    await expect(abandoned).rejects.toMatchObject({ code: 'SCAN_INTERRUPTED' });
    expect(remove).toHaveBeenCalled();
    expect(await pending(waiting)).toBe(true);
    await end();
    await expect(waiting).resolves.toBe(2);
  });

  it('counts exactly the named methods of a service, by their first argument', async () => {
    const fence = createStage4ScanFence();
    const rename = vi.fn((projectId, name) => `${projectId}/${name}`);
    const counted = fence.counting({ root: 'r', rename, list: vi.fn(() => []) }, ['rename', 'absent']);
    expect(counted).toMatchObject({ root: 'r' });
    expect(counted).not.toHaveProperty('absent');
    counted.list(7);
    expect(fence.unchanged(7, 0)).toBe(true);
    expect(counted.rename(7, 'b.png')).toBe('7/b.png');
    expect(rename).toHaveBeenCalledWith(7, 'b.png');
    expect(fence.unchanged(7, 0)).toBe(false);
    // It stays the service it was, unless that cannot be changed.
    const service = { rename };
    expect(fence.counting(service, ['rename'])).toBe(service);
    const frozen = Object.freeze({ rename });
    const epoch = await fence.settled(7);
    expect(fence.counting(frozen, ['rename']).rename(7, 'c.png')).toBe('7/c.png');
    expect(frozen.rename).toBe(rename);
    expect(fence.unchanged(7, epoch)).toBe(false);
    expect(fence.counting(null, ['rename'])).toBeNull();
  });
});
