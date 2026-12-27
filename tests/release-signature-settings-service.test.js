import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import {
  createReleaseSignatureSettingsService,
  RELEASE_SIGNATURES_KEY,
  ReleaseSignatureIntegrityError,
  ReleaseSignatureValidationError,
} from '../src/services/release-signature-settings-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { openTestDatabase } from './helpers/database.js';

describe('release signature settings service', () => {
  let dir;
  let db;
  let repository;
  let service;
  let settings;

  beforeEach(() => {
    dir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-signatures-'));
    db = openTestDatabase(path.join(dir, 'test.db'));
    repository = createAppMetaRepository(db);
    // As a request reads them; what it reads again is what is stored by then.
    settings = { getValue: (key) => repository.getValue(key), refresh: vi.fn(async () => {}) };
    service = createReleaseSignatureSettingsService({ settings, changes: catalogueChangesOf(db) });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(dir, { recursive: true, force: true });
  });

  it('starts empty and persists additions, stable edits, and authoritative order', async () => {
    expect(service.getConfiguration()).toEqual({ version: 1, entries: [], defaultId: null });
    const first = await service.add({ name: ' Standard ', body: '  line one\r\nline two  ' });
    expect(first.defaultId).toBeNull();
    const firstId = first.entries[0].id;
    const second = await service.add({ name: 'Short', body: '' });
    const secondId = second.entries[1].id;
    expect(second.entries.map(({ id }) => id)).toEqual([firstId, secondId]);
    await service.edit(firstId, { name: 'Revised', body: '  revised\n' });
    await service.reorder([secondId, firstId]);
    expect(settings.refresh).toHaveBeenCalledTimes(4);
    expect(service.getConfiguration()).toEqual({ version: 1, entries: [
        { id: secondId, name: 'Short', body: '' },
        { id: firstId, name: 'Revised', body: '  revised\n' },
      ], defaultId: null });
  });

  it('sets and clears default, and deletion clears only the selected default', async () => {
    const firstId = (await service.add({ name: 'First', body: 'one' })).entries[0].id;
    const secondId = (await service.add({ name: 'Second', body: 'two' })).entries[1].id;
    expect((await service.setDefault(firstId)).defaultId).toBe(firstId);
    expect((await service.delete(secondId)).defaultId).toBe(firstId);
    expect((await service.delete(firstId)).defaultId).toBeNull();
    const thirdId = (await service.add({ name: 'Third', body: 'three' })).entries[0].id;
    expect((await service.setDefault(thirdId)).defaultId).toBe(thirdId);
    expect((await service.setDefault(null)).defaultId).toBeNull();
  });

  it('rejects invalid mutations without replacing the stored document', async () => {
    const ids = [(await service.add({ name: 'First', body: 'one' })).entries[0].id];
    ids.push((await service.add({ name: 'Second', body: 'two' })).entries[1].id);
    const stored = repository.getValue(RELEASE_SIGNATURES_KEY);
    for (const order of [[ids[0]], [ids[0], ids[0]], [ids[0], 'unknown']]) {
      await expect(service.reorder(order)).rejects.toThrow(ReleaseSignatureValidationError);
    }
    await expect(service.setDefault('00000000-0000-4000-8000-000000000000')).rejects.toThrow(ReleaseSignatureValidationError);
    await expect(service.edit(ids[0], { name: 'Changed', body: 123 })).rejects.toThrow(ReleaseSignatureValidationError);
    await expect(service.add({ name: ' ', body: 'bad' })).rejects.toThrow(ReleaseSignatureValidationError);
    await expect(service.add({ name: 'Too long', body: 'x'.repeat(4001) })).rejects.toThrow(ReleaseSignatureValidationError);
    expect(repository.getValue(RELEASE_SIGNATURES_KEY)).toBe(stored);
  });

  it('never tells a committed change as failed when it cannot be shown', async () => {
    settings.refresh.mockImplementation(async () => { settings.getValue = () => { throw new Error('read fault'); }; });
    await expect(service.add({ name: 'Kept', body: '' })).rejects.toMatchObject({
      name: 'ReleaseSignaturesUnshownError', status: 503, message: expect.stringContaining('were changed'),
    });
    expect(JSON.parse(repository.getValue(RELEASE_SIGNATURES_KEY)).entries).toHaveLength(1);
  });

  it('rejects malformed stored documents without silently resetting them', async () => {
    const malformed = [
      '{bad',
      JSON.stringify({ version: 2, entries: [], defaultId: null }),
      JSON.stringify({ version: 1, entries: [{ id: 'bad', name: 'Bad', body: '' }], defaultId: null }),
      JSON.stringify({ version: 1, entries: [
        { id: '00000000-0000-4000-8000-000000000000', name: 'One', body: '' },
        { id: '00000000-0000-4000-8000-000000000000', name: 'Two', body: '' },
      ], defaultId: null }),
      JSON.stringify({ version: 1, entries: [], defaultId: '00000000-0000-4000-8000-000000000000' }),
    ];
    for (const value of malformed) {
      repository.setValue(RELEASE_SIGNATURES_KEY, value);
      expect(() => service.getConfiguration()).toThrow(ReleaseSignatureIntegrityError);
      // Core refuses to change it, and no refusal of the submission is told.
      await expect(service.add({ name: 'Valid', body: '' })).rejects.toMatchObject({ disposition: 'not_performed' });
      expect(repository.getValue(RELEASE_SIGNATURES_KEY)).toBe(value);
    }
  });
});
