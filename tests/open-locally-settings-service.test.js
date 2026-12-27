/**
 * What the Open locally settings service reads. Storing a folder, and which
 * ones are refused, is tested through CreatorCrate Core
 * (application-settings-service.test.js).
 */
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import {
  createOpenLocallySettingsService,
  OPEN_LOCALLY_WINDOWS_PROJECTS_PATH_KEY,
} from '../src/services/open-locally-settings-service.js';
import { openTestDatabase } from './helpers/database.js';

describe('open locally settings service', () => {
  let tmpDir;
  let db;
  let repository;
  let service;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-open-locally-settings-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    repository = createAppMetaRepository(db);
    service = createOpenLocallySettingsService({ settings: repository });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('returns null when no windows projects path is configured', () => {
    expect(service.getWindowsProjectsPath()).toBeNull();
  });

  it('reads the stored path, normalized', () => {
    for (const [stored, read] of [['D:\\example', 'D:\\example'], ['D:/example/', 'D:\\example'], ['n:\\ai\\€ Studios', 'n:\\ai\\€ Studios'], ['', null]]) {
      repository.setValue(OPEN_LOCALLY_WINDOWS_PROJECTS_PATH_KEY, stored);
      expect(service.getWindowsProjectsPath()).toBe(read);
    }
  });

  it('shows a malformed stored path as it is', () => {
    repository.setValue(OPEN_LOCALLY_WINDOWS_PROJECTS_PATH_KEY, '\\\\server\\share');
    expect(service.getWindowsProjectsPath()).toBe('\\\\server\\share');
  });

  it('requires settings to read', () => {
    expect(() => createOpenLocallySettingsService({})).toThrow(
      'createOpenLocallySettingsService requires a settings dependency.'
    );
  });
});
