import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import request from 'supertest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import sharp from 'sharp';
import { createApp, shelfOf, pagesOf } from './helpers/app.js';
import { closeDatabase } from '../src/db.js';
import { AUTH_CONFIG, authenticate } from './helpers/auth.js';
import { buildBookPrimaryImageModel, resolveBookPrimaryImageMedia } from '../src/services/primary-image-presenter.js';
import { makeAnimatedWebp } from './helpers/animated-webp.js';
import { managedImageRecord, selectManagedImage, storeManagedImage } from './helpers/managed-cover-double.js';
import { createManagedMediaService } from '../src/services/managed-media-service.js';
import { openTestDatabase } from './helpers/database.js';
import { createBookPrimaryImageService } from '../src/services/book-primary-image-service.js';
import { coverCoreOf } from './helpers/book-covers.js';

function captureChapterDetailLocals(app) {
  const renders = [];
  const originalRender = app.response.render;
  app.response.render = function captureRender(view, renderLocals, callback) {
    if (view === 'notes/chapters/detail.njk') renders.push(renderLocals);
    return originalRender.call(this, view, renderLocals, callback);
  };
  return {
    all: () => renders,
    restore: () => { app.response.render = originalRender; },
  };
}

describe('WP7C2 managed media HTTP and Book presentation', () => {
  let tmp, db, app, agent, record, book, sourceFile, lookup, managedMediaService;
  beforeEach(async () => {
    tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-wp7c2-'));
    db = openTestDatabase();
    lookup = vi.fn(async (id) => managedImageRecord(db, id) ?? null);
    managedMediaService = createManagedMediaService({
      managedAssetRoot: path.join(tmp, 'assets'), previewRoot: path.join(tmp, 'previews'), findManagedImage: (id) => lookup(id),
    });
    app = createApp({ appName: 'CreatorCrate', db, previewRoot: path.join(tmp, 'previews') }, {
      appDataRoot: tmp, authConfig: AUTH_CONFIG, managedMediaService,
    });
    ({ agent } = await authenticate(app));
    const bytes = await sharp({ create: { width: 20, height: 10, channels: 3, background: 'red' } }).png().toBuffer();
    record = await storeManagedImage(db, path.join(tmp, 'assets'), bytes);
    sourceFile = path.join(tmp, 'assets', record.storage_key);
    book = shelfOf(app).createBook({ title: 'Managed cover' });
    selectManagedImage(db, book.id, record.id);
  });
  afterEach(() => {
    vi.restoreAllMocks();
    closeDatabase(db);
    fs.rmSync(tmp, { recursive: true, force: true });
  });
  const url = (id, kind = 'thumbnail') => `/managed-assets/${id}/${kind}`;
  function selected() {
    expect(shelfOf(app).coverOf(book.id))
      .toEqual({ kind: 'managed_asset', id: record.id });
  }
  it.each(['thumbnail', 'preview'])('serves authenticated %s bytes with media headers; anonymous requests cannot generate media', async (kind) => {
    const anonymous = await request(app).get(url(record.id, kind));
    expect(anonymous.status).toBe(302);
    expect(anonymous.headers.location).toContain('/login');
    expect(lookup).not.toHaveBeenCalled();
    const res = await agent.get(url(record.id, kind)).expect(200);
    expect(res.headers['content-type']).toBe('image/webp');
    expect(res.headers['x-content-type-options']).toBe('nosniff');
    expect(res.headers['cache-control']).toBe('private, max-age=0, must-revalidate');
    expect((await sharp(res.body).metadata()).format).toBe('webp');
    expect(res.body).toEqual((await app.locals.managedMediaService.getDerivative(record.id, kind)).bytes);
  });
  it('asks Core for the record in the application itself, under the authority of the request', async () => {
    const served = createApp({ appName: 'CreatorCrate', db, previewRoot: path.join(tmp, 'core-previews') }, { appDataRoot: tmp, authConfig: AUTH_CONFIG });
    const operator = await authenticate(served);
    for (const kind of ['thumbnail', 'preview']) {
      const res = await operator.agent.get(url(record.id, kind)).expect(200);
      expect(res.body).toEqual((await managedMediaService.getDerivative(record.id, kind)).bytes);
    }
    await operator.agent.get(url('00000000-0000-4000-8000-000000000000')).expect(404);
    await request(served).get(url(record.id)).expect(302);
  });
  it('serves animated managed preview bytes while its thumbnail stays static and cacheable', async () => {
    const bytes = await makeAnimatedWebp(3, { width: 20, height: 10,
      delay: [80, 120, 160], loop: 4, transparent: true });
    const animated = await storeManagedImage(db, path.join(tmp, 'assets'), bytes);
    const thumbnail = await agent.get(url(animated.id, 'thumbnail')).expect(200);
    const preview = await agent.get(url(animated.id, 'preview')).expect(200);
    expect(thumbnail.headers['content-type']).toBe('image/webp');
    expect(preview.headers['content-type']).toBe('image/webp');
    const thumbnailMetadata = await sharp(thumbnail.body, { animated: true, pages: -1 }).metadata();
    expect(thumbnailMetadata).toMatchObject({ format: 'webp', width: 20, height: 10 });
    expect(thumbnailMetadata.pages ?? 1).toBe(1);
    expect(await sharp(preview.body, { animated: true, pages: -1 }).metadata())
      .toMatchObject({ format: 'webp', width: 20, height: 30, pageHeight: 10,
        pages: 3, delay: [80, 120, 160], loop: 4 });
    const repeated = await agent.get(url(animated.id, 'preview')).expect(200);
    expect(repeated.body).toEqual(preview.body);
    expect((await app.locals.managedMediaService.getDerivative(animated.id, 'preview')).cacheHit).toBe(true);
  });
  it.each(['missing', 'corrupt'])('keeps %s source selected and returns safe unavailable media and cover', async (damage) => {
    if (damage === 'missing') fs.unlinkSync(sourceFile);
    else fs.writeFileSync(sourceFile, 'corrupt');
    for (const kind of ['thumbnail', 'preview']) {
      const res = await agent.get(url(record.id, kind)).expect(404);
      expect(res.text).toBe('Not found');
      expect(res.headers['cache-control']).toBe('no-store');
      expect(res.headers['x-content-type-options']).toBe('nosniff');
    }
    const [presented] = await resolveBookPrimaryImageMedia(
      await createBookPrimaryImageService(coverCoreOf(db)).attachPrimaryImages([book]), app.locals.managedMediaService);
    expect(presented.primaryImage).toMatchObject({ state: 'unavailable', unavailableReason: 'source_unavailable',
      selectedAssetId: null, selectedSource: { kind: 'managed_asset', id: record.id }, thumbnailUrl: null, previewUrl: null });
    for (const route of ['/notes', `/notes/books/${book.id}`, `/notes/books/${book.id}/edit`]) {
      const res = await agent.get(route).expect(200);
      expect(res.text).toContain('Image unavailable');
      expect(res.text).not.toContain(url(record.id));
      expect(res.text).not.toContain(record.storage_key);
    }
    selected();
    expect(managedImageRecord(db, record.id)).toBeDefined();
  });
  it('maps cache infrastructure failure to the existing safe 503 behavior', async () => {
    fs.writeFileSync(path.join(tmp, 'previews'), 'not a directory');
    const res = await agent.get(url(record.id)).expect(503);
    expect(res.text).toBe('Preview unavailable');
    expect(res.headers['cache-control']).toBe('no-store');
    selected();
  });
  it('maps a cache read EIO to 503 rather than 404', async () => {
    const first = await app.locals.managedMediaService.getDerivative(record.id, 'thumbnail');
    const file = path.join(tmp, 'previews', 'managed-assets', record.id, first.revision, 'thumbnail.webp');
    const open = fs.openSync;
    vi.spyOn(fs, 'openSync').mockImplementation((candidate, ...args) => {
      if (candidate === file) throw Object.assign(new Error('cache read failed'), { code: 'EIO' });
      return open(candidate, ...args);
    });
    const res = await agent.get(url(record.id)).expect(503);
    expect(res.text).toBe('Preview unavailable');
    expect(res.headers['cache-control']).toBe('no-store');
  });
  it('routes unexpected repository failures through the controlled 500 handler', async () => {
    const failure = new TypeError('repository runtime failure');
    lookup.mockImplementation(async () => { throw failure; });
    const res = await agent.get(url(record.id)).expect(500);
    expect(res.text).toContain('Something went wrong.');
    expect(res.text).not.toContain(failure.message);
    expect(res.headers['cache-control']).toBe('no-store');
  });
  it('rejects missing/malformed IDs before repository access and ignores path inputs', async () => {
    const projectLookup = vi.spyOn(app.locals.projectService, 'findById');
    const assetLookup = vi.spyOn(app.locals.assetScanner.repository, 'findById');
    for (const id of ['1', 'invalid', '..%5Csource.png', '%2Fetc%2Fpasswd']) {
      await agent.get(url(id)).expect(404);
    }
    expect(lookup).not.toHaveBeenCalled();
    await agent.get(url('00000000-0000-0000-0000-000000000000')).expect(404);
    const res = await agent.get(url(record.id)).query({ path: sourceFile, storage_key: '../other', kind: 'original' }).expect(200);
    expect((await sharp(res.body).metadata()).format).toBe('webp');
    for (const suffix of ['original', 'source.png', 'metadata']) await agent.get(`/managed-assets/${record.id}/${suffix}`).expect(404);
    await agent.get(`/managed-assets/${record.id}`).expect(404);
    await agent.get(`/assets/${record.storage_key}`).expect(404);
    expect(projectLookup).not.toHaveBeenCalled();
    expect(assetLookup).not.toHaveBeenCalled();
  });
  it.each(['available', 'unavailable'])('renders a %s managed selection on Chapter and Page detail without adding it to navigation', async (state) => {
    const chapter = shelfOf(app).createChapter({ bookId: book.id, title: 'Chapter' });
    const note = pagesOf(app).createNote({ chapterId: chapter.id, title: 'Page' });
    if (state === 'unavailable') fs.unlinkSync(sourceFile);
    const capture = captureChapterDetailLocals(app);
    try {
      for (const route of [`/notes/chapters/${chapter.id}`, `/notes/chapters/${chapter.id}/edit`, `/notes/new?chapterId=${chapter.id}`]) {
        const res = await agent.get(route).expect(200);
        expect(res.text).toContain(`/notes/books/${book.id}`);
        expect(res.text).not.toContain(record.storage_key);
        if (state === 'available') {
          expect(res.text).toContain(url(record.id, 'preview'));
          expect(res.text).not.toContain('asset-image--nsfw-blurred');
        } else {
          expect(res.text).toContain('data-primary-image-state="unavailable"');
          expect(res.text).toContain('Image unavailable');
          expect(res.text).not.toContain('/managed-assets/');
        }
      }
    } finally {
      capture.restore();
    }
    expect(capture.all()).toHaveLength(3);
    for (const locals of capture.all()) {
      expect(locals.book.primaryImage).toMatchObject({
        state,
        selectedAssetId: null,
        selectedSource: { kind: 'managed_asset', id: record.id },
        thumbnailUrl: state === 'available' ? url(record.id) : null,
        previewUrl: state === 'available' ? url(record.id, 'preview') : null,
      });
      if (state === 'available') expect(locals.book.nsfwBlur).toBe(false);
      else expect(locals.book).not.toHaveProperty('nsfwBlur');
      expect(locals.noteCreateForm.book).toBe(locals.book);
      expect(locals.chapterEditForm.book).toBe(locals.book);
    }
    for (const route of [`/notes/${note.id}`, `/notes/${note.id}/edit`]) {
      const res = await agent.get(route).expect(200);
      expect(res.text).toContain(`/notes/books/${book.id}`);
      expect(res.text).not.toContain(record.storage_key);
      if (state === 'available') {
        expect(res.text).toContain(url(record.id, 'preview'));
        expect(res.text).not.toContain('asset-image--nsfw-blurred');
      } else {
        expect(res.text).toContain('data-primary-image-state="unavailable"');
        expect(res.text).toContain('Image unavailable');
        expect(res.text).not.toContain('/managed-assets/');
      }
    }
    selected();
  });
  it('presents mixed Books without Project identity or Project lookup fallback', async () => {
    const project = { id: 42, primaryImage: buildBookPrimaryImageModel(
      { asset_id: 7, source: { kind: 'project_asset', id: 7 } },
      { id: 7, project_id: 9, is_present: 1, extension: 'png', mime_type: 'image/png', relative_path: 'cover.png', size_bytes: 100, modified_at: '2026-09-06 12:00:00' }) };
    const none = { id: 43, primaryImage: buildBookPrimaryImageModel(null, null) };
    const [managed] = await createBookPrimaryImageService(coverCoreOf(db)).attachPrimaryImages([book]);
    const result = await resolveBookPrimaryImageMedia([none, project, managed], app.locals.managedMediaService);
    expect(result[0]).toBe(none);
    expect(result[1]).toBe(project);
    expect(project.primaryImage.previewUrl).toContain('/projects/9/assets/7/preview');
    expect(result[2].primaryImage).toMatchObject({ state: 'available', selectedAssetId: null,
      selectedSource: { kind: 'managed_asset', id: record.id }, thumbnailUrl: url(record.id), previewUrl: url(record.id, 'preview') });
    const shelf = await agent.get('/notes').expect(200);
    expect(shelf.text).toContain(url(record.id));
    for (const route of [`/notes/books/${book.id}`, `/notes/books/${book.id}/edit`, `/notes/books/${book.id}/chapters/new`, `/notes/new?bookId=${book.id}`]) {
      const res = await agent.get(route).expect(200);
      expect(res.text).toContain(url(record.id, 'preview'));
      expect(res.text).not.toContain('asset-image--nsfw-blurred');
    }
    selected();
  });
});
