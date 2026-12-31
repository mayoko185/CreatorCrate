// The application's client of projects: what it asks CreatorCrate Core for,
// what each end of an operation is told as, and how a move or deletion stands
// beside the operations this process still carries out itself. What Core does
// with a project is tested where it does it, and through this client in
// project-service.test.js.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import request from 'supertest';
import { closeDatabase } from '../src/db.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { createProjectClient, PROJECT_JOB_GRANT, PROJECT_JOB_KIND } from '../src/native/project-client.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { createApp } from './helpers/app.js';
import { openTestDatabase } from './helpers/database.js';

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
const clientOver = (channel, projectOperationCoordinator = createProjectOperationCoordinator()) => createProjectClient({ channel: () => channel, projectOperationCoordinator });
const input = { title: 'T', description: 'D', notes: 'N', status: 'tbd', projectType: 'images', patreonUrl: '' };
const done = (operation, more = {}) => ({ operation, outcome: 'done', id: 7, title: 'T', project: { id: 7, title: 'T' }, ...more });

describe('the client of projects', () => {
  it('requires the connection of Core and the project coordinator', () => {
    expect(() => createProjectClient({ projectOperationCoordinator: {} })).toThrow(TypeError);
    expect(() => createProjectClient({ channel: () => {} })).toThrow(TypeError);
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

  it('asks for a change that moves nothing once, beside whatever has the project\'s files', async () => {
    const coordinator = createProjectOperationCoordinator();
    const channel = channelOf(done('update'));
    const client = clientOver(channel, coordinator);
    let end;
    const other = coordinator.runAsync(7, () => new Promise((resolve) => { end = resolve; }));
    await client.update(7, input);
    expect(channel.asked.map(({ moves, fields }) => [moves, 'tags' in fields])).toEqual([[false, false]]);
    end();
    await other;
  });

  it('asks again for a change that moves the directory, holding the project meanwhile', async () => {
    const coordinator = createProjectOperationCoordinator();
    let end;
    const wait = new Promise((resolve) => { end = resolve; });
    const channel = channelOf({ operation: 'update', outcome: 'refused', code: 'PROJECT_RELOCATES', id: 7 }, { ...done('update'), wait });
    const client = clientOver(channel, coordinator);
    const change = client.update(7, input, { tagIds: [] });
    await vi.waitFor(() => expect(channel.asked).toHaveLength(2));
    expect([client.isMoving(7), client.isMoving(8), coordinator.isActive(7), coordinator.isActive(8)]).toEqual([true, false, true, false]);
    end();
    expect(await change).toMatchObject({ id: 7 });
    expect(channel.asked.map(({ moves }) => moves)).toEqual([false, true]);
    expect([client.isMoving(7), coordinator.isActive(7), channel.held]).toEqual([false, false, 0]);
  });

  it('refuses a move and a deletion at once while this process has the project\'s files', async () => {
    const coordinator = createProjectOperationCoordinator();
    const channel = channelOf({ operation: 'update', outcome: 'refused', code: 'PROJECT_RELOCATES', id: 7 });
    const client = clientOver(channel, coordinator);
    let end;
    const other = coordinator.runAsync(7, () => new Promise((resolve) => { end = resolve; }));
    const busy = { name: 'ProjectConflictError', code: 'PROJECT_BUSY', status: 409 };
    expect(await caught(client.update(7, input))).toMatchObject(busy);
    expect(await caught(client.deleteProject(7))).toMatchObject(busy);
    expect(channel.asked.map(({ operation, moves }) => [operation, moves])).toEqual([['update', false]]);
    end();
    await other;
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
      expect([channel.asked.length, channel.held, client.isMoving(7)]).toEqual([1, 0, false]);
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

describe('a project\'s requests beside the operations of this process', () => {
  let directory;
  let db;
  let app;
  let coordinator;
  let project;

  beforeEach(() => {
    directory = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-project-client-'));
    const projectsRoot = path.join(directory, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(directory, 'app.db'));
    coordinator = createProjectOperationCoordinator();
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot: directory, startGeneratedImageRebuild: false, projectOperationCoordinator: coordinator,
    });
    project = app.locals.projectService.create({ title: 'Mine', status: 'tbd', projectType: 'images' });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(directory, { recursive: true, force: true });
  });

  const send = (route, form = {}) => request(app).post(`/projects/${project.id}${route}`).set('Accept', 'application/json').type('form').send(form);

  it('are refused as busy where they concern its files, and only there', async () => {
    let end;
    const other = coordinator.runAsync(project.id, () => new Promise((resolve) => { end = resolve; }));
    const renamed = await send('', { title: 'Another', status: 'tbd' }).expect(409);
    expect(renamed.body).toMatchObject({ status: 'error', code: 'PROJECT_BUSY', message: 'Another project operation is already in progress. Try again.' });
    const deleted = await send('/delete').expect(409);
    expect(deleted.body).toMatchObject({ code: 'PROJECT_BUSY', outcome: 'refused', projectId: project.id });
    await send('', { title: 'Mine', status: 'completed', notes: 'Changed' }).expect(200);
    end();
    await other;
    expect(db.prepare('SELECT title, status, notes, project_dir FROM projects').all()).toEqual([
      { title: 'Mine', status: 'completed', notes: 'Changed', project_dir: project.project_dir },
    ]);
    await send('', { title: 'Another', status: 'tbd' }).expect(200);
  });

  it('keep processing from being applied to files that are being moved', async () => {
    const isMoving = vi.fn(() => true);
    const moving = createApp({ appName: 'CreatorCrate', db, projectsRoot: path.join(directory, 'projects') }, {
      appDataRoot: directory, startGeneratedImageRebuild: false, projectClient: { isMoving },
    });
    const refused = await request(moving).post(`/projects/${project.id}/assets/processing/watermark/apply`).set('Accept', 'application/json').send({}).expect(409);
    expect(refused.body.error.code).toBe('PROJECT_BUSY');
    expect(isMoving).toHaveBeenCalledWith(project.id);
  });
});
