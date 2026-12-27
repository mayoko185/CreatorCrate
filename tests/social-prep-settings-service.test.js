import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import {
  createSocialPrepSettingsService,
  SocialPrepSettingsValidationError,
  SOCIAL_PREP_ENABLED_KEY,
  SOCIAL_PREP_PLATFORMS_KEY,
} from '../src/services/social-prep-settings-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { openTestDatabase } from './helpers/database.js';

describe('Social Preparation settings service', () => {
  let tmpDir;
  let db;
  let repository;
  let service;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-social-prep-settings-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    repository = createAppMetaRepository(db);
    service = createSocialPrepSettingsService({
      settings: { getValue: (key) => repository.getValue(key), refresh: async () => {} }, changes: catalogueChangesOf(db),
    });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('defaults to disabled with no configured platforms', () => {
    expect(service.getSettings()).toEqual({ enabled: false, platforms: [] });
  });

  it('stores enabled state using the app_meta boolean convention', async () => {
    for (const [enabled, stored] of [[true, '1'], [false, '0']]) {
      await service.save({ enabled, platforms: [] });
      expect(repository.getValue(SOCIAL_PREP_ENABLED_KEY)).toBe(stored);
      expect(service.isEnabled()).toBe(enabled);
    }
  });

  it('stores selected platforms in canonical order as a comma-separated value', async () => {
    await service.save({ enabled: true, platforms: ['bluesky', 'patreon'] });
    expect(repository.getValue(SOCIAL_PREP_PLATFORMS_KEY)).toBe('patreon,bluesky');
    expect(service.getPlatforms()).toEqual(['patreon', 'bluesky']);
  });

  it('allows an empty platform selection', async () => {
    await service.save({ enabled: true, platforms: [] });
    expect(service.getSettings()).toEqual({ enabled: true, platforms: [] });
  });

  it('rejects unknown and duplicate platforms and stores neither setting', async () => {
    for (const platforms of [['mastodon'], ['x', 'x']]) {
      await expect(service.save({ enabled: true, platforms })).rejects.toThrow(SocialPrepSettingsValidationError);
    }
    expect(service.getSettings()).toEqual({ enabled: false, platforms: [] });
  });

  it('returns no platforms for malformed stored values', () => {
    for (const value of [
      'mastodon',
      'patreon,patreon',
      'x,patreon',
      ',patreon',
      'patreon,',
      'patreon, bluesky',
    ]) {
      repository.setValue(SOCIAL_PREP_PLATFORMS_KEY, value);
      expect(service.getPlatforms()).toEqual([]);
    }
  });

  it('requires valid dependencies and enabled state', async () => {
    expect(() => createSocialPrepSettingsService({})).toThrow(
      'createSocialPrepSettingsService requires a settings dependency.'
    );
    await expect(service.save({ enabled: 'true', platforms: [] })).rejects.toThrow(
      'Social Preparation enabled state must be a boolean.'
    );
  });
});
