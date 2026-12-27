import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import { PAGE_DEFAULT_DEFINITIONS } from '../src/services/page-defaults-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { openTestDatabase } from './helpers/database.js';

describe('app meta repository for page defaults', () => {
  let tmpDir;
  let db;
  let repository;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-page-default-repository-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    repository = createAppMetaRepository(db);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('returns undefined for a missing saved value', () => {
    expect(repository.getValue(PAGE_DEFAULT_DEFINITIONS.projects.view.key)).toBeUndefined();
  });

  it('saves and replaces a value by key', () => {
    const key = PAGE_DEFAULT_DEFINITIONS.projects.view.key;

    expect(repository.setValue(key, 'list')).toBe('list');
    expect(repository.setValue(key, 'grid')).toBe('grid');
    expect(repository.getValue(key)).toBe('grid');
    expect(db.prepare('SELECT COUNT(*) AS count FROM app_meta WHERE key = ?').get(key).count).toBe(1);
  });

  it('leaves unrelated app_meta keys untouched', () => {
    repository.setValue('unrelated.preference', 'preserve-me');

    repository.setValue(PAGE_DEFAULT_DEFINITIONS.releases.sort.key, 'title');

    expect(repository.getValue('unrelated.preference')).toBe('preserve-me');
    expect(repository.getValue('asset_browser.default_category')).toBe('all');
  });

  it('materializes fallback-equivalent values without reporting an effective change, as Core saves them', async () => {
    const key = PAGE_DEFAULT_DEFINITIONS.releases.sort.key;
    const save = (sort, expected) => catalogueChangesOf(db).savePageDefaults('releases', { sort, order: 'asc' }, { expected });

    expect(await save('planned', 0)).toEqual({ generation: 1, changed: 0 });
    expect(repository.getValue(key)).toBe('planned');

    expect(await save('title', 1)).toEqual({ generation: 2, changed: 1 });
    expect(await save('title', 2)).toEqual({ generation: 3, changed: 0 });
    expect(repository.getValue(key)).toBe('title');
  });
});
