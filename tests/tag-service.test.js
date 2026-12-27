import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { CatalogueChangeError } from '../src/native/catalogue-changes.js';
import { createTagService, TagNotFoundError, TagValidationError } from '../src/services/tag-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { catalogueRecords } from './helpers/catalogue-records.js';
import { openTestDatabase } from './helpers/database.js';

const TAKEN = { name: 'A tag with this name already exists.' };

describe('tag service over CreatorCrate Core', () => {
  // A tag as Core gives it, of its stored row.
  const given = ({ id, display_name, normalized_name }) => ({ id, display_name, normalized_name });
  let tmpDir;
  let db;
  let records;
  let applicationLogger;
  let service;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-tag-service-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    records = catalogueRecords(db);
    applicationLogger = { info: vi.fn() };
    service = createTagService({ tags: catalogueReadsOf(db).tags, changes: catalogueChangesOf(db), applicationLogger });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const logged = () => applicationLogger.info.mock.calls.map(([entry]) => [entry.event, entry.context.tagId]);
  const errorsOf = async (change) => {
    const error = await change.then(() => null, (caught) => caught);
    expect(error).toBeInstanceOf(TagValidationError);
    return error.errors;
  };

  it('requires its reads and changes', () => {
    expect(() => createTagService()).toThrow('createTagService requires its tags and changes dependencies.');
    expect(() => createTagService({ tags: {} })).toThrow('createTagService requires its tags and changes dependencies.');
  });

  it('lists the catalogue in its order and finds one tag', async () => {
    expect(await service.listTags()).toEqual([]);
    for (const name of ['zeta', 'Alpha', 'beta']) records.createTag({ name });
    expect(await service.listTags()).toEqual(records.list().map(given));
    const [alpha] = records.list();
    expect(await service.getTag(alpha.id)).toEqual(given(alpha));
    await expect(service.getTag(999999)).rejects.toThrow(TagNotFoundError);
  });

  it.each([undefined, null, 0, -1, 1.5, '1', NaN, Number.MAX_SAFE_INTEGER + 1])('refuses the id %p before asking Core', async (id) => {
    const asked = vi.fn();
    const refusing = createTagService({ tags: { find: asked }, changes: { renameTag: asked, deleteTag: asked } });
    expect(await errorsOf(refusing.getTag(id))).toEqual({ id: 'id must be a positive integer.' });
    expect(await errorsOf(refusing.renameTag(id, { name: 'Name' }))).toHaveProperty('id');
    expect(await errorsOf(refusing.deleteTag(id))).toHaveProperty('id');
    expect(asked).not.toHaveBeenCalled();
  });

  it('creates the tag of a name once, whatever its case', async () => {
    const created = await service.ensureTag('  Client  Draft / 日本語!  ');
    expect(created).toMatchObject({ display_name: 'Client  Draft / 日本語!', normalized_name: 'client  draft / 日本語!' });
    expect((await service.ensureTag('CLIENT  DRAFT / 日本語!')).id).toBe(created.id);
    expect(records.list().map(given)).toEqual([created]);
    expect(logged()).toEqual([['tag.created', created.id]]);
  });

  it('renames a tag, keeping its id, creation time and assignments', async () => {
    const tag = records.createTag({ name: 'Draft' });
    db.prepare("INSERT INTO projects (id, title, slug, status, project_type) VALUES (1, 'P', 'p', 'tbd', 'images')").run();
    records.assignToProject(1, tag.id);
    const renamed = await service.renameTag(tag.id, { name: ' Final ' });
    expect(renamed).toMatchObject({ id: tag.id, display_name: 'Final', normalized_name: 'final' });
    expect(records.findById(tag.id).created_at).toBe(tag.created_at);
    expect(records.listProjectTags(1).map(({ id }) => id)).toEqual([tag.id]);
    expect(logged()).toEqual([['tag.renamed', tag.id]]);
  });

  it('records a change of capitalization and not a rename that changes nothing', async () => {
    const tag = records.createTag({ name: 'landscape' });
    expect((await service.renameTag(tag.id, { name: 'Landscape' })).display_name).toBe('Landscape');
    expect(logged()).toEqual([['tag.renamed', tag.id]]);
    await service.renameTag(tag.id, { name: 'Landscape' });
    expect(logged()).toHaveLength(1);
  });

  it('words every refused name and changes nothing', async () => {
    const [first, second] = ['First', 'Second'].map((name) => records.createTag({ name }));
    const before = records.list();
    expect(await errorsOf(service.renameTag(second.id, { name: ' FIRST ' }))).toEqual(TAKEN);
    for (const input of [undefined, {}, { name: null }, { name: ['First'] }, { name: '   ' }, { name: 'x'.repeat(101) }]) {
      expect(await errorsOf(service.renameTag(first.id, input))).toHaveProperty('name');
    }
    // The name is judged before the tag is looked for.
    expect(await errorsOf(service.renameTag(999999, { name: '' }))).toHaveProperty('name');
    await expect(service.renameTag(999999, { name: 'Missing' })).rejects.toThrow(TagNotFoundError);
    expect(records.list()).toEqual(before);
    expect(logged()).toEqual([]);
    await service.renameTag(first.id, { name: 'x'.repeat(100) });
  });

  it('deletes a tag with its assignments and no owner of them', async () => {
    const [deleted, retained] = ['Deleted', 'Retained'].map((name) => records.createTag({ name }));
    db.prepare("INSERT INTO projects (id, title, slug, status, project_type) VALUES (1, 'P', 'p', 'tbd', 'images')").run();
    db.prepare("INSERT INTO assets (id, project_id, relative_path, filename) VALUES (1, 1, 'a.png', 'a.png')").run();
    records.replaceProjectTags(1, [deleted.id, retained.id]);
    records.replaceAssetTags(1, [deleted.id, retained.id]);
    await service.deleteTag(deleted.id);
    expect(records.list()).toEqual([retained]);
    expect(records.listProjectTags(1)).toEqual([retained]);
    expect(records.listAssetTags(1)).toEqual([retained]);
    expect(db.prepare('SELECT COUNT(*) FROM projects').pluck().get()).toBe(1);
    expect(logged()).toEqual([['tag.deleted', deleted.id]]);
    await expect(service.deleteTag(deleted.id)).rejects.toThrow(TagNotFoundError);
    expect(logged()).toHaveLength(1);
  });

  it('keeps a confirmed change when its activity cannot be recorded, and records none that was not confirmed', async () => {
    const tag = records.createTag({ name: 'Draft' });
    applicationLogger.info.mockImplementation(() => { throw new Error('the log is unavailable'); });
    expect((await service.renameTag(tag.id, { name: 'Final' })).display_name).toBe('Final');

    const info = vi.fn();
    const uncertain = new CatalogueChangeError('uncertain');
    const unknown = createTagService({ tags: {}, changes: { deleteTag: vi.fn().mockRejectedValue(uncertain) }, applicationLogger: { info } });
    await expect(unknown.deleteTag(tag.id)).rejects.toBe(uncertain);
    expect(info).not.toHaveBeenCalled();
  });
});
