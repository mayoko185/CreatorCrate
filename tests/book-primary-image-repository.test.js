import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAssetRepository } from './helpers/stored-assets.js';
import { createBookPrimaryImageRepository } from '../src/data/book-primary-image-repository.js';
import { createBookRepository } from '../src/data/book-repository.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { openTestDatabase } from './helpers/database.js';

describe('book primary-image repository', () => {
  let db;
  let assetRepository;
  let bookRepository;
  let repository;
  let project;

  beforeEach(() => {
    db = openTestDatabase();
    assetRepository = createAssetRepository(db);
    bookRepository = createBookRepository(db);
    repository = createBookPrimaryImageRepository(db);
    project = createProject('Primary image assets');
  });

  afterEach(() => {
    closeDatabase(db);
    db = undefined;
  });

  function createProject(title) {
    return createProjectRepository(db).create({
      title,
      slug: title.toLowerCase().replaceAll(' ', '-'),
      description: '',
      notes: '',
      status: 'tbd',
      priority: 'normal',
      plannedDate: null,
      publishedDate: null,
      patreonUrl: null,
      projectType: 'images',
    });
  }

  function createBook(title) {
    return bookRepository.create({ title });
  }

  function createAsset(relativePath) {
    return assetRepository.upsert(project.id, relativePath, {
      filename: path.basename(relativePath),
      extension: 'png',
      mimeType: 'image/png',
      sizeBytes: 100,
      modifiedAt: '2026-08-24T12:00:00.000Z',
    });
  }

  it('finds a stored relationship and returns undefined when one is missing', () => {
    const book = createBook('Stored relationship');
    const missingBook = createBook('Missing relationship');
    const asset = createAsset('stored.png');

    repository.setPrimaryImage(book.id, asset.id);

    expect(repository.findByBookId(book.id)).toEqual({
      book_id: book.id,
      asset_id: asset.id, managed_asset_id: null, source: { kind: 'project_asset', id: asset.id },
    });
    expect(repository.findByBookId(missingBook.id)).toBeUndefined();
  });

  it('inserts a relationship and replaces its asset without adding another row', () => {
    const book = createBook('Replace relationship');
    const firstAsset = createAsset('first.png');
    const secondAsset = createAsset('second.png');

    expect(repository.setPrimaryImage(book.id, firstAsset.id)).toEqual({
      book_id: book.id,
      asset_id: firstAsset.id, managed_asset_id: null, source: { kind: 'project_asset', id: firstAsset.id },
    });
    expect(repository.setPrimaryImage(book.id, secondAsset.id)).toEqual({
      book_id: book.id,
      asset_id: secondAsset.id, managed_asset_id: null, source: { kind: 'project_asset', id: secondAsset.id },
    });
    expect(db.prepare(
      'SELECT COUNT(*) FROM book_primary_images WHERE book_id = ?'
    ).pluck().get(book.id)).toBe(1);
    expect(repository.findByBookId(book.id)).toEqual({
      book_id: book.id,
      asset_id: secondAsset.id, managed_asset_id: null, source: { kind: 'project_asset', id: secondAsset.id },
    });
  });

});
