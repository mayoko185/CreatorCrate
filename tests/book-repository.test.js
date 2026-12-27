import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createBookRepository } from '../src/data/book-repository.js';
import { openTestDatabase } from './helpers/database.js';

describe('book repository', () => {
  let tmpDir;
  let db;
  let repository;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-books-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    repository = createBookRepository(db);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('create', () => {
    it('starts at zero and appends after the current maximum', () => {
      const first = repository.create({ title: 'First' });
      const second = repository.create({ title: 'Second' });
      db.prepare('DELETE FROM books WHERE id = ?').run(second.id);
      const third = repository.create({ title: 'Third' });

      expect(first.sort_order).toBe(0);
      expect(third.sort_order).toBe(1);
    });
  });

  describe('find and update', () => {
    it('finds and renames a Book', () => {
      const created = repository.create({ title: 'Before' });
      const found = repository.findById(created.id);
      const updated = repository.update(created.id, { title: 'After' });

      expect(found).toMatchObject({ id: created.id, title: 'Before' });
      expect(updated).toMatchObject({ id: created.id, title: 'After', sort_order: 0 });
    });

    it('returns undefined for missing Books', () => {
      expect(repository.findById(999999)).toBeUndefined();
      expect(repository.update(999999, { title: 'Missing' })).toBeUndefined();
    });
  });
});
