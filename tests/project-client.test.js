// The application's client of projects: what it asks CreatorCrate Core for,
// what each end of an operation is told as, and how a move or deletion stands
// beside the operations this process still carries out itself. What Core does
// with a project is tested where it does it, and through this client in
// project-service.test.js.
import { describe, expect, it, vi } from 'vitest';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { createProjectClient, PROJECT_JOB_GRANT, PROJECT_JOB_KIND } from '../src/native/project-client.js';

const caught = (promise) => promise.then(() => { throw new Error('it did not fail'); }, (error) => error);

// A delivery channel whose jobs end as `answers` say, one after the other: with
// a retained outcome, with an error after authorization, or before it.
function channelOf(...answers) {
  const asked = [];
  const channel = {
    asked,
    held: 0,
    reserve() { channel.held += 1; return { release: () => { channel.held -= 1; } }; },
    admit: vi.fn(async () => 11),
    async follow(delivery, { prepare, consume, ...rest }) {
      asked.push({ ...JSON.parse((await prepare()).text), rest });
      const answer = answers.shift();
      const { before, after, wait, ...told } = answer;
      if (before) { delivery.refusal = before; return null; }
      delivery.authorized = true;
      await wait;
      if (after) throw after;
      return consume({ result: { [PROJECT_JOB_KIND]: told } });
    },
  };
  return channel;
}
const clientOver = (channel) => createProjectClient({ channel: () => channel });
const input = { title: 'T', description: 'D', notes: 'N', status: 'tbd', projectType: 'images', patreonUrl: '' };
const done = (operation, more = {}) => ({ operation, outcome: 'done', id: 7, title: 'T', project: { id: 7, title: 'T' }, ...more });

describe('the client of projects', () => {
  it('asks for a change that moves nothing once, and again only for one that moves the directory', async () => {
    const plain = channelOf(done('update'));
    await clientOver(plain).update(7, input);
    expect(plain.asked.map(({ moves, fields }) => [moves, 'tags' in fields])).toEqual([[false, false]]);
    const moving = channelOf({ operation: 'update', outcome: 'refused', code: 'PROJECT_RELOCATES', id: 7 }, done('update'));
    expect(await clientOver(moving).update(7, input, { tagIds: [] })).toMatchObject({ id: 7 });
    expect(moving.asked.map(({ moves }) => moves)).toEqual([false, true]);
    expect([plain.held, moving.held]).toEqual([0, 0]);
  });

  it('requires the connection of Core', () => {
    expect(() => createProjectClient({})).toThrow(TypeError);
  });

  it('asks for a creation once, with what was submitted, and gives its hold back', async () => {
    const channel = channelOf(done('create'));
    expect(await clientOver(channel).create(input, { tagIds: [2, 1, 2] })).toEqual({ id: 7, title: 'T', description: 'D', notes: 'N' });
    expect(channel.admit).toHaveBeenCalledWith(null, { kind: PROJECT_JOB_KIND, project: PROJECT_JOB_GRANT });
    expect(channel.asked).toHaveLength(1);
    const [{ operation, fields }] = channel.asked;
    expect({ operation, fields }).toEqual({
      operation: 'create', fields: { title: 'T', description: 'D', notes: 'N', status: 'tbd', project_type: 'images', tags: [2, 1] },
    });
    expect(channel.held).toBe(0);
  });

  it('refuses tag selections that are none before Core is asked', async () => {
    const channel = channelOf();
    for (const tagIds of [['1'], [0], [1.5], 'x']) {
      // eslint-disable-next-line no-await-in-loop
      expect(await caught(clientOver(channel).create(input, { tagIds }))).toMatchObject({ name: 'ProjectValidationError', errors: { tagIds: expect.any(String) } });
    }
    expect(channel.asked).toEqual([]);
  });

  it('tells each refusal of Core in the application\'s own terms', async () => {
    const cases = [
      [{ code: 'PROJECT_INVALID', fields: { title: 'Bad.' } }, { name: 'ProjectValidationError', errors: { title: 'Bad.' } }],
      [{ code: 'project_not_found' }, { name: 'ProjectNotFoundError' }],
      [{ code: 'MARKER_MISMATCH' }, { name: 'ProjectOwnershipError', code: 'MARKER_MISMATCH' }],
      [{ code: 'PROJECT_WITHOUT_DIRECTORY' }, { name: 'ProjectOwnershipError', code: 'PROJECT_DIRECTORY_INVALID' }],
      [{ code: 'PROJECT_BUSY' }, { name: 'ProjectConflictError', status: 409 }],
      [{ code: 'PROJECT_RECOVERY_PENDING' }, { name: 'ProjectConflictError', status: 409 }],
      [{ code: 'never heard of' }, { name: 'CatalogueChangeError', disposition: 'uncertain' }],
    ];
    for (const [refusal, expected] of cases) {
      const told = { outcome: 'refused', id: 7, ...refusal };
      const client = clientOver(channelOf({ operation: 'update', ...told }, { operation: 'delete', ...told }));
      // eslint-disable-next-line no-await-in-loop
      expect([await caught(client.update(7, input)), await caught(client.deleteProject(7))]).toMatchObject([expected, expected]);
    }
  });

  it('tells a deletion as exactly what was established of it', async () => {
    const lost = new Error('lost');
    const cases = [
      [{ outcome: 'failed' }, { name: 'ProjectDeletionError', outcome: 'not_changed' }],
      [{ outcome: 'recovery_required' }, { name: 'ProjectDeletionError', outcome: 'recovery_required' }],
      [{ outcome: 'done', title: 'T', cleanup: 'incomplete' }, { name: 'ProjectDeletionError', outcome: 'cleanup_incomplete', project: { id: 7, title: 'T' } }],
      [{ outcome: 'unknown' }, { name: 'CatalogueChangeError', disposition: 'uncertain' }],
      [{ outcome: 'something else' }, { name: 'CatalogueChangeError', disposition: 'uncertain' }],
      [{ outcome: 'done', cleanup: 'complete' }, { name: 'CatalogueChangeError', disposition: 'uncertain' }],
      [{ outcome: 'done', title: 'T', cleanup: 'complete', id: 8 }, { name: 'CatalogueChangeError', disposition: 'uncertain' }],
      [{ outcome: 'done', title: 'T', cleanup: 'complete', operation: 'update' }, { name: 'CatalogueChangeError', disposition: 'uncertain' }],
      [{ after: lost }, { name: 'CatalogueChangeError', disposition: 'uncertain', cause: lost }],
      [{ before: lost }, { name: 'CatalogueChangeError', disposition: 'not_performed' }],
    ];
    for (const [told, expected] of cases) {
      const channel = channelOf({ operation: 'delete', id: 7, ...told });
      const client = clientOver(channel);
      // eslint-disable-next-line no-await-in-loop
      expect(await caught(client.deleteProject(7)), JSON.stringify(told)).toMatchObject(expected);
      expect([channel.asked.length, channel.held]).toEqual([1, 0]);
    }
    expect(await clientOver(channelOf(done('delete', { cleanup: 'complete' }))).deleteProject(7)).toEqual({ id: 7, title: 'T' });
  });

  it('says that nothing was done where Core could not be asked', async () => {
    const channel = channelOf();
    channel.admit.mockRejectedValue(Object.assign(new Error('full'), { code: 'native_busy' }));
    expect(await caught(clientOver(channel).create(input))).toMatchObject({ disposition: 'not_performed', busy: true });
    channel.reserve = () => { throw new Error('gone'); };
    expect(await caught(clientOver(channel).create(input))).toBeInstanceOf(CatalogueChangeError);
    expect([channel.asked, channel.held]).toEqual([[], 0]);
  });
});
