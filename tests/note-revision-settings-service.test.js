import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase, openDatabase } from '../src/db.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import {
  createNoteRevisionSettingsService,
  DEFAULT_NOTE_REVISION_RETENTION,
  NOTE_REVISION_RETENTION_KEY,
  NoteRevisionSettingsValidationError,
} from '../src/services/note-revision-settings-service.js';
import { createDatabaseFile } from './helpers/database.js';

describe('Note revision settings service', () => {
  let tmpDir;
  let databasePath;
  let db;
  let repository;
  let service;

  function openService() {
    db = openDatabase(databasePath);
    repository = createAppMetaRepository(db);
    service = createNoteRevisionSettingsService({ settings: repository });
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-note-revision-settings-'));
    databasePath = path.join(tmpDir, 'test.db');
    createDatabaseFile(databasePath);
    openService();
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('returns the unsaved fallback and exposes that it is the default', () => {
    expect(service.getRevisionRetentionSetting()).toEqual({ value: DEFAULT_NOTE_REVISION_RETENTION, isDefault: true });
    expect(repository.getValue(NOTE_REVISION_RETENTION_KEY)).toBeUndefined();
  });

  it('reads a stored value, also after service and database reconstruction', () => {
    repository.setValue(NOTE_REVISION_RETENTION_KEY, '24');
    expect(service.getRevisionRetentionSetting()).toEqual({ value: 24, isDefault: false });
    closeDatabase(db);
    openService();
    expect(service.getRevisionRetentionSetting().value).toBe(24);
  });

  it('rejects a malformed persisted value rather than silently treating it as the default', () => {
    repository.setValue(NOTE_REVISION_RETENTION_KEY, 'broken');
    expect(() => service.getRevisionRetentionSetting()).toThrow(NoteRevisionSettingsValidationError);
  });

  it('requires settings to read', () => {
    expect(() => createNoteRevisionSettingsService()).toThrow(
      'createNoteRevisionSettingsService requires a settings dependency.',
    );
  });
});
