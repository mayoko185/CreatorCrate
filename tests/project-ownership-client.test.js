/**
 * The client of project ownership recovery (src/native/project-ownership-client.js):
 * what it asks CreatorCrate Core for, what it takes for an answer, and that it
 * gives way to an operation this process carries out. What Core does with it is
 * judged by Core's own tests and by tests/project-ownership-recovery-http.test.js.
 */
import { describe, it, expect, vi } from 'vitest';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import {
  OWNERSHIP_RECOVERY_JOB_KIND, ProjectOwnershipRecoveryError, createProjectOwnershipClient,
} from '../src/native/project-ownership-client.js';
import { WorkerErrorResponse, isOwnershipRead, readReadResult } from '../src/native/worker-protocol.js';

const VERSION = 'a'.repeat(32);
const TOLD = {
  project_id: 7, action: 'none', reason: 'bound', plan: null, binding: 'bound', marker: 'matching', classification: null, status_version: 'b'.repeat(32),
};
const STATUS = {
  projectId: 7, action: 'none', reason: 'bound', plan: null, binding: 'bound', marker: 'matching', classification: null, statusVersion: 'b'.repeat(32),
};

function clientOver({ told = null, admit = async () => 5, follow = null, ownershipRecovery = async () => TOLD } = {}) {
  const released = vi.fn();
  const channel = {
    reserve: vi.fn(() => ({ release: released })),
    admit: vi.fn(admit),
    follow: vi.fn(follow ?? (async (delivery, { consume }) => {
      delivery.authorized = true;
      return consume({ result: { [OWNERSHIP_RECOVERY_JOB_KIND]: told } });
    })),
  };
  const projectOperationCoordinator = createProjectOperationCoordinator();
  const catalogueReads = { projects: { ownershipRecovery: vi.fn(ownershipRecovery) } };
  return {
    client: createProjectOwnershipClient({ channel: () => channel, catalogueReads, projectOperationCoordinator }),
    channel, released, projectOperationCoordinator, catalogueReads,
  };
}

const outcome = (told) => ({ project: 7, outcome: 'recovered', code: null, reason: null, plan: 'create-marker', cleanup: 'none', recovery: TOLD, ...told });

describe('project ownership client', () => {
  it('tells the status Core reads, and none of an unknown project', async () => {
    const { client, catalogueReads } = clientOver();
    await expect(client.getRecoveryStatus(7)).resolves.toEqual(STATUS);
    catalogueReads.projects.ownershipRecovery.mockResolvedValueOnce(null);
    await expect(client.getRecoveryStatus(8)).resolves.toBeNull();
  });

  it('asks for exactly the confirmed recovery and tells what came of it', async () => {
    const { client, channel, released } = clientOver({ told: outcome() });
    await expect(client.recover(7, { statusVersion: VERSION })).resolves.toEqual({
      outcome: 'recovered', plan: 'create-marker', cleanup: 'none', recovery: STATUS,
    });
    expect(channel.admit).toHaveBeenCalledExactlyOnceWith(null, { kind: OWNERSHIP_RECOVERY_JOB_KIND, project: '7', status_version: VERSION });
    expect(released).toHaveBeenCalledOnce();
  });

  it.each([
    ['PROJECT_NOT_FOUND', 404], ['RECOVERY_STATE_CHANGED', 409], ['RECOVERY_NOT_REQUIRED', 409], ['RECOVERY_BLOCKED', 409], ['RECOVERY_UNAVAILABLE', 503],
  ])('tells the refusal %s as %i with the fresh status', async (code, status) => {
    const { client } = clientOver({ told: outcome({ outcome: 'refused', code, reason: 'why', plan: null }) });
    await expect(client.recover(7, { statusVersion: VERSION })).rejects.toMatchObject({
      name: 'ProjectOwnershipRecoveryError', code, status, reason: 'why', recovery: STATUS,
    });
  });

  it('asks Core for nothing without a confirmation or beside an operation of this process', async () => {
    const { client, channel, projectOperationCoordinator } = clientOver({ told: outcome() });
    for (const statusVersion of [undefined, null, 5, '', 'A'.repeat(32), 'a'.repeat(31)]) {
      // eslint-disable-next-line no-await-in-loop
      await expect(client.recover(7, { statusVersion })).rejects.toMatchObject({ code: 'RECOVERY_CONFIRMATION_REQUIRED', status: 400 });
    }
    let finish;
    const processing = projectOperationCoordinator.runAsync(7, () => new Promise((resolve) => { finish = resolve; }));
    await expect(client.recover(7, { statusVersion: VERSION })).rejects.toMatchObject({ code: 'RECOVERY_UNAVAILABLE', reason: 'project-busy' });
    expect(channel.admit).not.toHaveBeenCalled();
    // Another project is not held up.
    await expect(client.recover(8, { statusVersion: VERSION })).rejects.toBeInstanceOf(ProjectOwnershipRecoveryError);
    expect(channel.admit).toHaveBeenCalledOnce();
    finish();
    await processing;
    await vi.waitFor(() => expect(projectOperationCoordinator.isActive(7)).toBe(false));
    await expect(client.recover(7, { statusVersion: VERSION })).resolves.toMatchObject({ outcome: 'recovered' });
  });

  it('never asks twice, and tells a lost answer as one to try again', async () => {
    const lost = clientOver({ follow: async (delivery) => { delivery.authorized = true; throw new Error('the session ended'); } });
    await expect(lost.client.recover(7, { statusVersion: VERSION })).rejects.toMatchObject({ code: 'RECOVERY_UNAVAILABLE', reason: 'recovery-failed', recovery: null });
    expect(lost.channel.admit).toHaveBeenCalledOnce();
    expect(lost.released).toHaveBeenCalledOnce();
    expect(lost.projectOperationCoordinator.isActive(7)).toBe(false);
    for (const told of [null, outcome({ project: 8 }), outcome({ outcome: 'something' })]) {
      // eslint-disable-next-line no-await-in-loop
      await expect(clientOver({ told }).client.recover(7, { statusVersion: VERSION })).rejects.toMatchObject({ code: 'RECOVERY_UNAVAILABLE' });
    }
  });

  it('leaves a refusal of the request itself to the request', async () => {
    const refusal = new WorkerErrorResponse({ code: 'csrf_invalid', message: 'no', id: 1 });
    const { client } = clientOver({ admit: async () => { throw refusal; } });
    await expect(client.recover(7, { statusVersion: VERSION })).rejects.toBe(refusal);
  });

  it('takes only the ownership of the project it asked for', () => {
    const request = { type: 'catalogue_projects', read: 'ownership_recovery', subject: 'project:7', query: {} };
    expect(isOwnershipRead(request.type, request)).toBe(true);
    expect(isOwnershipRead('catalogue_projects', { read: 'workspace' })).toBe(false);
    expect(readReadResult({ type: 'ownership_recovery', recovery: TOLD }, request)).toEqual({ recovery: TOLD });
    expect(readReadResult({ type: 'ownership_recovery', recovery: null }, request)).toEqual({ recovery: null });
    for (const recovery of [undefined, { ...TOLD, project_id: 8 }, { ...TOLD, action: 'recover' }, { ...TOLD, status_version: 'x' }]) {
      expect(() => readReadResult({ type: 'ownership_recovery', recovery }, request)).toThrow();
    }
    expect(() => readReadResult({ type: 'asset_presence', present: true }, request)).toThrow();
  });
});
