/**
 * The settings changed through the application's own services, each change
 * decided and written by CreatorCrate Core over the test's database.
 */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { closeDatabase } from '../src/db.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import { createGeneratedImageRebuildRepository, GENERATED_IMAGE_REBUILD_KEY } from '../src/data/generated-image-rebuild-repository.js';
import { ApplicationSettingsValidationError, createApplicationSettingsService } from '../src/services/application-settings-service.js';
import { NOTE_REVISION_RETENTION_KEY, NoteRevisionSettingsValidationError } from '../src/services/note-revision-settings-service.js';
import { createNsfwFilterSettingsService } from '../src/services/nsfw-filter-settings-service.js';
import {
  createOpenLocallySettingsService,
  OPEN_LOCALLY_WINDOWS_PROJECTS_PATH_KEY,
  OpenLocallySettingsValidationError,
} from '../src/services/open-locally-settings-service.js';
import {
  createPageDefaultsService,
  PageDefaultsGenerationConflictError,
  PageDefaultValidationError,
} from '../src/services/page-defaults-service.js';
import {
  createPreviewCategorySettingsService,
  PreviewCategoryValidationError,
} from '../src/services/preview-category-settings-service.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { openTestDatabase } from './helpers/database.js';
import { rebuildQueue } from './helpers/rebuild-queue.js';
import { categoryDefaultsOf, savedSettingsOf, storedSettings } from './helpers/saved-settings.js';

describe('settings changed through CreatorCrate Core', () => {
  let db;
  let meta;
  let deps;

  beforeEach(() => {
    db = openTestDatabase(':memory:');
    meta = createAppMetaRepository(db);
    deps = { settings: storedSettings(db), changes: catalogueChangesOf(db) };
  });
  afterEach(() => closeDatabase(db));

  const everything = () => db.prepare('SELECT key, value FROM app_meta ORDER BY key').raw().all();
  const refusal = async (promise) => promise.then(() => { throw new Error('expected a refusal'); }, (error) => error);

  describe('the complete save', () => {
    const save = (submitted) => createApplicationSettingsService(deps).save({ pages: { new_project: {} }, rebuilds: true, ...submitted });

    it('saves everything it was given, says what changed and queues the rebuild it needs', async () => {
      const saved = await save({
        pages: { new_project: { status: 'planned' }, releases: { sort: 'title' } },
        images: {
          thumbnailFormat: 'png', thumbnailWebpQuality: '95', thumbnailMaxDimension: '64',
          previewFormat: 'original', previewWebpQuality: '1', previewMaxDimension: 2560,
        },
        clockFormat: '12h',
        noteRevisions: 24,
      });
      expect(saved).toEqual({ changed: { new_project: 1, releases: 1, images: 6, display: 1, notes: 1 }, rebuildQueued: true });
      const settings = savedSettingsOf(db);
      expect(settings.getImagePolicy()).toEqual({
        thumbnail: { format: 'png', webpQuality: 95, maxDimension: 64 },
        preview: { format: 'original', webpQuality: 1, maxDimension: 2560 },
      });
      expect(settings.getClockFormatSetting()).toEqual({ value: '12h', isDefault: false });
      expect(settings.getRevisionRetentionSetting()).toEqual({ value: 24, isDefault: false });
      const record = JSON.parse(meta.getValue(GENERATED_IMAGE_REBUILD_KEY));
      expect(record).toMatchObject({ mode: 'automatic', phase: 'queued', reconcileAll: false, targetPolicy: settings.getImagePolicy() });
      // The worker compares the two as text.
      expect(JSON.stringify(record.targetPolicy)).toBe(JSON.stringify(settings.getImagePolicy()));
      expect(await save({ clockFormat: '12h' })).toEqual({ changed: {}, rebuildQueued: false });
    });

    it('names every value that cannot be saved and writes none of the others', async () => {
      const before = everything();
      const error = await refusal(save({
        pages: { new_project: { status: 'gone' }, calendar: { view: ['grid'], weekStart: 'sunday' } },
        images: { thumbnailFormat: 'png', previewFormat: 'gif' },
        clockFormat: null,
        noteRevisions: '3',
      }));
      expect(error).toBeInstanceOf(ApplicationSettingsValidationError);
      expect(error.pages).toEqual({
        new_project: { status: 'Value "gone" is not supported for new_project.status.' },
        calendar: { view: 'Value "grid" is not supported for calendar.view.' },
      });
      expect(error.fields).toEqual({
        clockFormat: 'Clock format must be 12h or 24h.',
        imagesPreviewFormat: 'Preview format must be webp, png, original.',
      });
      expect(everything()).toEqual(before);
    });

    it('refuses every number of note revisions but a positive safe integer', async () => {
      await save({ noteRevisions: 7 });
      for (const value of [0, -1, 1.5, Number.MAX_SAFE_INTEGER + 1, '', ' ', '0', '-1', '1.5', 'abc', '007', [], {}, null]) {
        // eslint-disable-next-line no-await-in-loop
        const error = await refusal(save({ clockFormat: '12h', noteRevisions: value }));
        expect(error, JSON.stringify(value)).toBeInstanceOf(NoteRevisionSettingsValidationError);
        expect(error.errors).toEqual({ revisionRetention: 'Revision retention must be a positive safe integer.' });
      }
      expect(meta.getValue(NOTE_REVISION_RETENTION_KEY)).toBe('7');
      expect(savedSettingsOf(db).getClockFormatSetting().isDefault).toBe(true);
    });

    it('refuses image settings out of their range', async () => {
      for (const [name, value] of [
        ['thumbnailFormat', 'original'], ['thumbnailWebpQuality', '0'], ['thumbnailWebpQuality', '96'], ['thumbnailWebpQuality', '1.5'],
        ['previewWebpQuality', '0'], ['previewWebpQuality', '96'], ['thumbnailMaxDimension', '63'], ['thumbnailMaxDimension', '513'],
        ['previewMaxDimension', '319'], ['previewMaxDimension', '2561'], ['previewMaxDimension', '320.5'],
      ]) {
        // eslint-disable-next-line no-await-in-loop
        const { fields } = await refusal(save({ images: { [name]: value } }));
        expect(Object.keys(fields), `${name} ${value}`).toEqual([`images${name[0].toUpperCase()}${name.slice(1)}`]);
      }
    });

    it('queues the rebuild of a changed policy, whatever an earlier run left', async () => {
      const BEFORE = { thumbnail: { format: 'webp', webpQuality: 80, maxDimension: 256 }, preview: { format: 'webp', webpQuality: 60, maxDimension: 1600 } };
      const prior = (record) => ({
        version: 1, runId: 'earlier', mode: 'automatic', phase: 'queued', previousPolicy: BEFORE, targetPolicy: BEFORE, reconcileAll: false,
        cursor: 0, upperBound: 9, total: 9, attempted: 0, succeeded: 0, failed: 0, skipped: 0, failures: [], ...record,
      });
      const repository = createGeneratedImageRebuildRepository(db, meta);
      const current = () => {
        const record = repository.get();
        return record && { ...record, runId: record.runId === 'earlier' ? 'earlier' : 'its own' };
      };
      const outcomes = new Set();
      for (const earlier of [
        null, prior({ phase: 'completed', cursor: 9 }), prior({}), prior({ started: true }), prior({ phase: 'running' }),
        prior({ phase: 'running', cursor: 4 }), prior({ reconcileAll: true }), prior({ phase: 'failed', cursor: 4 }), prior({ phase: 'failed', cursor: 9 }),
        prior({ mode: 'manual', previousPolicy: null, phase: 'running' }), prior({ mode: 'manual', previousPolicy: null, phase: 'failed', cursor: 4 }),
      ]) {
        for (const [from, to] of [
          [{}, { previewWebpQuality: 70 }],
          // Hidden by the format in effect: nothing is made differently.
          [{ thumbnailFormat: 'png', previewFormat: 'png' }, { thumbnailWebpQuality: 50 }],
          [{ previewFormat: 'original' }, { previewMaxDimension: 800, thumbnailFormat: 'webp' }],
        ]) {
          const arrange = () => {
            db.prepare("DELETE FROM app_meta WHERE key LIKE 'images.%'").run();
            savedSettingsOf(db).setImageSettings(from);
            if (earlier) repository.save(earlier);
          };
          arrange();
          const previous = savedSettingsOf(db).getImagePolicy();
          // eslint-disable-next-line no-await-in-loop
          const saved = await save({ images: to });
          const byCore = current();
          const target = savedSettingsOf(db).getImagePolicy();
          arrange();
          expect(rebuildQueue(repository).queueAutomatic(previous, target)).toBe(saved.rebuildQueued);
          expect(current()).toEqual(byCore);
          outcomes.add(`${saved.rebuildQueued} ${byCore?.reconcileAll}`);
        }
      }
      expect([...outcomes].sort()).toEqual(['false false', 'false undefined', 'true false', 'true true']);
    });

    it('records a manual rebuild under the saved policy', async () => {
      savedSettingsOf(db).setImageSettings({ previewMaxDimension: 640 });
      await createApplicationSettingsService(deps).queueImageRebuild();
      expect(JSON.parse(meta.getValue(GENERATED_IMAGE_REBUILD_KEY))).toMatchObject({
        mode: 'manual', phase: 'queued', previousPolicy: null, targetPolicy: savedSettingsOf(db).getImagePolicy(),
      });
    });
  });

  describe('saved page defaults', () => {
    const service = () => createPageDefaultsService(deps);

    it('words Core\'s refusal of a value as the page shows it', async () => {
      const values = { view: 'grid', gridStyle: 'cropped', sort: 'title', order: 'asc', status: ['tbd', 'gone'], projectType: 'images', tag: '99' };
      const before = everything();
      const error = await refusal(service().savePageDefaults('projects', values, { expectedGeneration: 0 }));
      expect(error).toBeInstanceOf(PageDefaultValidationError);
      expect(error.errors).toEqual({
        status: 'Value "tbd,gone" is not supported for projects.status.',
        tag: 'Value "99" is not supported for projects.tag.',
      });
      expect(everything()).toEqual(before);
      await service().savePageDefaults('projects', { ...values, status: ['tbd', 'archived', 'tbd'], tag: 'all' }, { expectedGeneration: 0 });
      expect(meta.getValue('page_defaults.projects.status')).toBe('["tbd","archived"]');
      expect(meta.getValue('page_defaults.projects.project_type')).toBe('["images"]');
    });

    it('tells a stale write the generation that is current', async () => {
      const values = { sort: 'title', order: 'desc' };
      expect(await service().savePageDefaults('releases', values, { expectedGeneration: 0 })).toEqual({ generation: 1, changed: 2 });
      for (const [run, expectedGeneration] of [
        [() => service().savePageDefaults('releases', values, { expectedGeneration: 0 }), 0],
        [() => service().resetGlobalPageDefaults('releases', { expectedGeneration: null }), null],
      ]) {
        // eslint-disable-next-line no-await-in-loop
        const error = await refusal(run());
        expect(error).toBeInstanceOf(PageDefaultsGenerationConflictError);
        expect(error).toMatchObject({ page: 'releases', expectedGeneration, currentGeneration: 1 });
      }
      expect(await service().resetGlobalPageDefaults('releases', { expectedGeneration: 1 })).toEqual({
        generation: 2, reset: { page: 'releases', scope: 'global', changed: true, deletedOptions: ['sort', 'order'] },
      });
      expect(service().getMutationGeneration('releases')).toBe(2);
    });

    it('activates and resets one project\'s own defaults', async () => {
      const [first, second] = ['a', 'b'].map((slug) => db.prepare(
        "INSERT INTO projects (title, slug, status, project_type) VALUES (?, ?, 'tbd', 'images') RETURNING id",
      ).pluck().get(slug, slug));
      const assets = {
        view: 'list', gridStyle: 'cropped', gridSize: 'large', listSize: 'compact', sort: 'size', order: 'desc', pageSize: 'all', extension: 'all', tag: 'all',
      };
      await service().savePageDefaults('projectAssets', assets, { scope: 'project', projectId: first });
      expect(service().resolve('projectAssets', 'view', undefined, undefined, { projectId: first })).toBe('list');
      expect(service().resolve('projectAssets', 'view', undefined, undefined, { projectId: second })).toBe('grid');
      expect(await service().activatePageDefaultScope('projectAssets', 'global', { projectId: first })).toEqual({
        page: 'projectAssets', projectId: first, previousScope: 'project', activeScope: 'global', changed: true,
      });
      // Dormant, not deleted; and a missing one is Global's once they are used again.
      expect(service().resolve('projectAssets', 'view', undefined, undefined, { projectId: first })).toBe('grid');
      db.prepare("DELETE FROM project_page_defaults WHERE option_key = 'sort'").run();
      await service().activatePageDefaultScope('projectAssets', 'project', { projectId: first });
      expect(service().resolvePageDefaults('projectAssets', {}, {}, { projectId: first })).toEqual({ ...assets, sort: 'filename' });
      expect(db.prepare('SELECT COUNT(*) FROM project_page_defaults').pluck().get()).toBe(8);
      expect(await service().resetProjectPageDefaults('projectAssets', { projectId: first })).toMatchObject({
        scope: 'project', projectId: first, changed: true, previousScope: 'project', activeScope: 'global', scopeChanged: true,
        deletedOptions: ['extension', 'gridSize', 'gridStyle', 'listSize', 'order', 'pageSize', 'tag', 'view'],
      });
    });
  });

  describe('Open locally', () => {
    const service = () => createOpenLocallySettingsService(deps);

    it('stores a normalized folder and clears it', async () => {
      for (const [folder, stored, changed] of [
        ['D:\\example\\', 'D:\\example', true], ['D:/example/', 'D:\\example', false], ['n:\\ai project files\\€ Studios', 'n:\\ai project files\\€ Studios', true],
      ]) {
        // eslint-disable-next-line no-await-in-loop
        expect(await service().setWindowsProjectsPath(folder)).toEqual({ changed });
        expect(service().getWindowsProjectsPath()).toBe(stored);
      }
      expect(await service().clearWindowsProjectsPath()).toEqual({ changed: true });
      expect(service().getWindowsProjectsPath()).toBeNull();
      expect(await service().clearWindowsProjectsPath()).toEqual({ changed: false });
    });

    it.each([
      ['empty or blank', ['', '   ']],
      ['relative', ['example', 'foo/bar', '\\foo', '/foo']],
      ['drive-relative', ['C:foo', 'c:foo', 'C:']],
      ['the bare drive root, which would normalize to a relative one', ['C:\\', 'C:/', 'c:\\', 'c:/']],
      ['a network share', ['\\\\server\\share', '//server/share', '\\\\server']],
      ['a device', ['\\\\?\\C:\\foo', '\\\\.\\C:\\foo', '//?/C:/foo']],
      ['one with traversal segments', ['N:\\AI\\..\\Project Files', 'D:\\example\\..', 'N:\\.\\example']],
      ['one with control characters', ['N:\\AI\u0007Project', 'N:\\AI\u0000Project', 'N:\\AI\tProject']],
      ['an alternate data stream', ['D:\\example:stream', 'N:\\folder:name\\example']],
    ])('refuses a folder that is %s', async (_, folders) => {
      for (const folder of folders) {
        // eslint-disable-next-line no-await-in-loop
        const error = await refusal(service().setWindowsProjectsPath(folder));
        expect(error, folder).toBeInstanceOf(OpenLocallySettingsValidationError);
        expect(error.errors.windowsProjectsPath).toMatch(/^Windows projects path /);
      }
      expect(meta.getValue(OPEN_LOCALLY_WINDOWS_PROJECTS_PATH_KEY)).toBeUndefined();
    });
  });

  it('turning the NSFW filter on creates its tag once, with it', async () => {
    const created = [];
    const service = createNsfwFilterSettingsService({ ...deps, tagService: { recordTagCreatedActivity: (tag) => created.push(tag.display_name) } });
    expect(await service.setEnabled(true)).toEqual({ changed: true });
    expect(service.isEnabled()).toBe(true);
    expect(await service.setEnabled(false)).toEqual({ changed: true });
    expect(await service.setEnabled(true)).toEqual({ changed: true });
    expect(created).toEqual(['NSFW']);
    await expect(service.setEnabled('1')).rejects.toThrow(TypeError);
  });

  it('the preview category is disabled or an enabled default category', async () => {
    const service = createPreviewCategorySettingsService(deps);
    expect(await service.setPreviewCategory('wip')).toEqual({ value: 'wip', changed: true });
    categoryDefaultsOf(db).setDefaultEnabled(categoryDefaultsOf(db).listDefaults().find(({ directory_slug: slug }) => slug === 'krz').id, false);
    for (const [value, message] of [
      ['krz', 'The selected preview category is disabled.'],
      ['gone', 'Preview category must be Disabled or an enabled global category slug.'],
      ['', 'Preview category must be Disabled or an enabled global category slug.'],
    ]) {
      // eslint-disable-next-line no-await-in-loop
      const error = await refusal(service.setPreviewCategory(value));
      expect(error).toBeInstanceOf(PreviewCategoryValidationError);
      expect(error.errors).toEqual({ value: message });
    }
    expect(service.getPreviewCategory()).toBe('wip');
    expect(await service.setPreviewCategory('__disabled__')).toEqual({ value: '__disabled__', changed: true });
  });
});
