// What Core's actions on a project hold of it together against this process's own work.
import { describe, expect, it } from 'vitest';
import { createProjectHold } from '../src/native/project-hold.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';

const deferred = () => { let end; const wait = new Promise((resolve) => { end = resolve; }); return { wait, end }; };
const busy = () => Object.assign(new Error('busy'), { code: 'PROJECT_BUSY' });

describe('the hold of a project', () => {
  it('is shared by its actions, given up with the last, and told of meanwhile', async () => {
    const coordinator = createProjectOperationCoordinator();
    const hold = createProjectHold(coordinator);
    const [first, second] = [deferred(), deferred()];
    const running = [hold.together(7, () => first.wait, busy), hold.together(7, () => second.wait, busy)];
    expect([hold.isActing(7), hold.isActing(9), hold.isHeldElsewhere(7), coordinator.isActive(7), coordinator.isActive(9)]).toEqual([true, false, false, true, false]);
    first.end('a');
    expect(await running[0]).toBe('a');
    expect([hold.isActing(7), coordinator.isActive(7)]).toEqual([true, true]);
    second.end('b');
    expect(await running[1]).toBe('b');
    expect([hold.isActing(7), coordinator.isActive(7)]).toEqual([false, false]);
    expect(coordinator.run(7, () => 'free')).toBe('free');
  });

  it('refuses an action at once beside anything else, never queues it, and is given up by one that fails', async () => {
    const coordinator = createProjectOperationCoordinator();
    const hold = createProjectHold(coordinator);
    const other = deferred();
    const processing = coordinator.runAsync(7, () => other.wait);
    let ran = false;
    await expect(hold.together(7, () => { ran = true; }, busy)).rejects.toMatchObject({ code: 'PROJECT_BUSY' });
    expect([ran, hold.isActing(7), hold.isHeldElsewhere(7), hold.isHeldElsewhere(9)]).toEqual([false, false, true, false]);
    other.end();
    await processing;
    await new Promise((resolve) => { setImmediate(resolve); });
    await expect(hold.together(7, async () => { throw new Error('lost'); }, busy)).rejects.toThrow('lost');
    expect([hold.isActing(7), coordinator.isActive(7)]).toEqual([false, false]);
  });

  it('requires the coordinator', () => expect(() => createProjectHold()).toThrow(/projectOperationCoordinator/));
});
