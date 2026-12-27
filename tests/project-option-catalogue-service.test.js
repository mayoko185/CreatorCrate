import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createAppMetaRepository } from '../src/data/app-meta-repository.js';
import { PROJECT_STATUS_CATALOGUE_KEY } from '../src/services/project-option-catalogue-reader.js';
import {
  createProjectOptionCatalogueService,
  ProjectOptionCatalogueConflictError,
  ProjectOptionCatalogueIntegrityError,
  ProjectOptionCatalogueValidationError,
} from '../src/services/project-option-catalogue-service.js';
import { catalogueRecords } from './helpers/catalogue-records.js';
import { createTestProjectOptionCatalogueService } from './helpers/project-option-catalogue.js';
import { openTestDatabase } from './helpers/database.js';

function rawDocument(db, key) {
  return JSON.parse(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(key));
}

function insertProject(db, { slug, status = 'tbd', projectType = 'images', archived = false }) {
  return db.prepare(`
    INSERT INTO projects (title, slug, status, project_type, archived_at)
    VALUES (?, ?, ?, ?, ?)
  `).run(slug, slug, status, projectType, archived ? '2026-09-09 00:00:00' : null);
}

describe('Project option catalogue service', () => {
  let tmpDir;
  let db;
  let repository;
  let records;
  let service;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-project-option-catalogue-'));
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    repository = createAppMetaRepository(db);
    records = catalogueRecords(db);
    service = createTestProjectOptionCatalogueService(db);
  });

  afterEach(() => {
    closeDatabase(db);
    db = undefined;
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('requires its reads and changes', () => {
    expect(() => createProjectOptionCatalogueService()).toThrow('requires its options and changes');
  });

  it('reads both catalogues in their stored order and refuses a stored document it cannot use', async () => {
    const { status, projectType } = await service.getCatalogues();
    expect(status).toEqual(records.getStatusCatalogue());
    expect(projectType).toEqual(records.getProjectTypeCatalogue());

    for (const stored of ['{not json', JSON.stringify({ version: 2, entries: [] })]) {
      repository.setValue(PROJECT_STATUS_CATALOGUE_KEY, stored);
      await expect(service.updateOptionColor('status', { value: 'tbd', color: '#010203' }))
        .rejects.toThrow(ProjectOptionCatalogueIntegrityError);
      expect(repository.getValue(PROJECT_STATUS_CATALOGUE_KEY)).toBe(stored);
    }
  });

  it('changes one color, normalized, and nothing else', async () => {
    const before = records.getStatusCatalogue();
    expect(await service.updateOptionColor('status', { value: 'ready', color: ' #abcdef ' }))
      .toEqual({ value: 'ready', label: 'Ready', color: '#ABCDEF' });
    expect(records.getStatusCatalogue())
      .toEqual(before.map((entry) => (entry.value === 'ready' ? { ...entry, color: '#ABCDEF' } : entry)));
    for (const input of [{ value: 'ready', color: '#123' }, { value: 'ready' }, { value: 'unknown', color: '#010203' }]) {
      await expect(service.updateOptionColor('status', input)).rejects.toThrow(ProjectOptionCatalogueValidationError);
    }
    expect(records.getStatusCatalogue().find(({ value }) => value === 'ready').color).toBe('#ABCDEF');
  });

  it('knows no archived status to change or delete', async () => {
    expect((await service.getCatalogues()).status.some(({ value }) => value === 'archived')).toBe(false);
    await expect(service.deleteOption('status', 'archived')).rejects.toThrow(ProjectOptionCatalogueValidationError);
  });

  it('accepts only exact reorder permutations and changes order only', async () => {
    const before = records.getProjectTypeCatalogue();
    const ordered = ['wallpaper', 'animation', 'comic', 'images'];
    await service.reorderOptions('projectType', ordered);
    expect(records.getProjectTypeCatalogue().map(({ value }) => value)).toEqual(ordered);
    expect(new Map(records.getProjectTypeCatalogue().map((entry) => [entry.value, entry])))
      .toEqual(new Map(before.map((entry) => [entry.value, entry])));

    for (const malformed of [
      ['wallpaper', 'animation', 'comic'],
      ['wallpaper', 'animation', 'comic', 'comic'],
      ['wallpaper', 'animation', 'comic', 'unknown'],
      ['wallpaper', 'animation', 'comic', 'tbd'],
    ]) {
      await expect(service.reorderOptions('projectType', malformed)).rejects
        .toThrow(ProjectOptionCatalogueValidationError);
    }
    expect(records.getProjectTypeCatalogue().map(({ value }) => value)).toEqual(ordered);
  });

  it.each([
    ['status', 'tbd', 'page_defaults.new_project.status', 'planned', 'NEW_PROJECT_STATUS_DEFAULT'],
    ['projectType', 'images', 'page_defaults.new_project.project_type', 'comic', 'NEW_PROJECT_TYPE_DEFAULT'],
  ])('blocks former seeded %s option %s only while the configured creation default references it', async (
    kind, value, defaultKey, replacement, blockerCode,
  ) => {
    const before = (await service.getDeletionMetadata(kind)).find((entry) => entry.value === value);
    expect(before.deletion).not.toHaveProperty('protected');
    expect(before.deletion.savedDefaultBlockers.map(({ code }) => code)).toContain(blockerCode);
    await expect(service.deleteOption(kind, value)).rejects.toThrow(
      expect.objectContaining({ code: 'OPTION_DEFAULT_REFERENCED' }),
    );

    repository.setValue(defaultKey, replacement);
    await service.deleteOption(kind, value);
    const catalogue = kind === 'status'
      ? records.getStatusCatalogue()
      : records.getProjectTypeCatalogue();
    expect(catalogue.some((entry) => entry.value === value)).toBe(false);
  });

  it.each([
    ['status', 'tbd', 'page_defaults.new_project.status', 'planned'],
    ['projectType', 'images', 'page_defaults.new_project.project_type', 'comic'],
  ])('reassigns every Project from former seeded %s option %s after its default changes', async (
    kind, value, defaultKey, replacement,
  ) => {
    repository.setValue(defaultKey, replacement);
    insertProject(db, {
      slug: `${value}-one`,
      status: kind === 'status' ? value : 'planned',
      projectType: kind === 'projectType' ? value : 'comic',
    });
    insertProject(db, {
      slug: `${value}-two`,
      status: kind === 'status' ? value : 'planned',
      projectType: kind === 'projectType' ? value : 'comic',
      archived: true,
    });

    await service.deleteOption(kind, value, replacement);
    const column = kind === 'status' ? 'status' : 'project_type';
    expect(db.prepare(`SELECT ${column} FROM projects WHERE slug LIKE ? ORDER BY slug`)
      .pluck().all(`${value}-%`)).toEqual([replacement, replacement]);
  });

  it('atomically reassigns active and archived Project references before deletion', async () => {
    records.addOption('status', { name: 'Blocked Active', color: '#123456' });
    records.addOption('projectType', { name: 'Archived Type', color: '#654321' });
    insertProject(db, { slug: 'active', status: 'blocked-active' });
    insertProject(db, { slug: 'second', status: 'blocked-active' });
    insertProject(db, { slug: 'archived', projectType: 'archived-type', archived: true });

    await service.deleteOption('status', 'blocked-active', 'tbd');
    await service.deleteOption('projectType', 'archived-type', 'images');
    expect(db.prepare("SELECT status FROM projects WHERE slug IN ('active', 'second') ORDER BY slug")
      .pluck().all()).toEqual(['tbd', 'tbd']);
    expect(db.prepare("SELECT project_type FROM projects WHERE slug = 'archived'").pluck().get())
      .toBe('images');
    expect(db.prepare("SELECT archived_at FROM projects WHERE slug = 'archived'").pluck().get())
      .toBe('2026-09-09 00:00:00');
    expect(records.getStatusCatalogue().some(({ value }) => value === 'blocked-active')).toBe(false);
    expect(records.getProjectTypeCatalogue().some(({ value }) => value === 'archived-type')).toBe(false);
  });

  it('requires, validates, and rejects stale or inapplicable replacements', async () => {
    const { value: source } = records.addOption('status', { name: 'Replace Source', color: '#123456' });
    const { value: stale } = records.addOption('status', { name: 'Stale Target', color: '#654321' });
    insertProject(db, { slug: 'referenced', status: source });

    await expect(service.deleteOption('status', source)).rejects.toThrow(
      expect.objectContaining({ code: 'OPTION_REPLACEMENT_REQUIRED' }),
    );
    for (const replacement of [source, 'unknown', 'comic', 'archived', ['planned']]) {
      await expect(service.deleteOption('status', source, replacement)).rejects.toThrow(
        expect.objectContaining({ code: 'OPTION_REPLACEMENT_INVALID' }),
      );
    }
    await service.deleteOption('status', stale);
    await expect(service.deleteOption('status', source, stale)).rejects.toThrow(
      expect.objectContaining({ code: 'OPTION_REPLACEMENT_INVALID' }),
    );
    expect(db.prepare("SELECT status FROM projects WHERE slug = 'referenced'").pluck().get())
      .toBe(source);

    db.prepare('UPDATE projects SET status = ? WHERE status = ?').run('planned', source);
    await expect(service.deleteOption('status', source, 'tbd')).rejects.toThrow(
      expect.objectContaining({ code: 'OPTION_REPLACEMENT_UNEXPECTED' }),
    );
    expect(records.getStatusCatalogue().some(({ value }) => value === source)).toBe(true);
  });

  it('deletes an unused option only when no replacement is supplied', async () => {
    const { value } = records.addOption('projectType', { name: 'Unused Type', color: '#123456' });
    const projectsBefore = db.prepare('SELECT * FROM projects ORDER BY id').all();
    await expect(service.deleteOption('projectType', value, 'images')).rejects.toThrow(
      expect.objectContaining({ code: 'OPTION_REPLACEMENT_UNEXPECTED' }),
    );
    expect(db.prepare('SELECT * FROM projects ORDER BY id').all()).toEqual(projectsBefore);
    await service.deleteOption('projectType', value);
  });

  it.each([
    ['status', 'New Default Status', 'page_defaults.new_project.status', null],
    ['projectType', 'New Default Type', 'page_defaults.new_project.project_type', null],
    ['status', 'Filter Status', 'page_defaults.projects.status', null],
    ['projectType', 'Filter Type', 'page_defaults.projects.project_type', null],
    ['status', 'Scoped Status', null, ['projects', 'status']],
    ['projectType', 'Scoped Type', null, ['projects', 'projectType']],
  ])('blocks %s option %s selected by a saved default', async (kind, name, globalKey, scoped) => {
    const { value } = records.addOption(kind, { name, color: '#123456' });
    if (globalKey) repository.setValue(globalKey, value);
    if (scoped) {
      const projectId = Number(insertProject(db, { slug: `owner-${value}` }).lastInsertRowid);
      db.prepare(`
        INSERT INTO project_page_defaults (project_id, page_key, option_key, value)
        VALUES (?, ?, ?, ?)
      `).run(projectId, scoped[0], scoped[1], value);
    }

    insertProject(db, { slug: `referenced-${value}`, status: kind === 'status' ? value : 'tbd', projectType: kind === 'projectType' ? value : 'images' });
    await expect(service.deleteOption(kind, value, kind === 'status' ? 'tbd' : 'images')).rejects.toThrow(
      expect.objectContaining({ code: 'OPTION_DEFAULT_REFERENCED' }),
    );
    expect((kind === 'status' ? records.getStatusCatalogue() : records.getProjectTypeCatalogue())
      .some((entry) => entry.value === value)).toBe(true);
    const project = db.prepare('SELECT status, project_type FROM projects WHERE slug = ?')
      .get(`referenced-${value}`);
    expect(project[kind === 'status' ? 'status' : 'project_type']).toBe(value);
  });

  it('blocks a saved default even when no Project references the option', async () => {
    const { value } = records.addOption('projectType', { name: 'Default Only', color: '#123456' });
    repository.setValue('page_defaults.projects.project_type', value);

    await expect(service.deleteOption('projectType', value)).rejects.toThrow(
      expect.objectContaining({ code: 'OPTION_DEFAULT_REFERENCED' }),
    );
    expect(records.getProjectTypeCatalogue().some((entry) => entry.value === value)).toBe(true);
  });

  it('WP2 blocks deletion of an option inside saved Global and project-scoped multivalue selections', async () => {
    const status = records.addOption('status', { name: 'Multi Status', color: '#123456' }).value;
    const type = records.addOption('projectType', { name: 'Multi Type', color: '#123456' }).value;
    repository.setValue('page_defaults.projects.status', JSON.stringify(['planned', status]));
    const owner = Number(insertProject(db, { slug: 'multi-owner' }).lastInsertRowid);
    const other = Number(insertProject(db, { slug: 'multi-other' }).lastInsertRowid);
    const insertScoped = db.prepare(`
      INSERT INTO project_page_defaults (project_id, page_key, option_key, value)
      VALUES (?, 'projects', ?, ?)
    `);
    insertScoped.run(owner, 'projectType', JSON.stringify(['images', type]));
    insertScoped.run(other, 'projectType', type);

    const statusEntry = (await service.getDeletionMetadata('status')).find((entry) => entry.value === status);
    expect(statusEntry.deletion.savedDefaultBlockers.map(({ code, referenceCount }) => ({ code, referenceCount })))
      .toEqual([{ code: 'PROJECTS_GLOBAL_STATUS_DEFAULT', referenceCount: 1 }]);
    const typeEntry = (await service.getDeletionMetadata('projectType')).find((entry) => entry.value === type);
    expect(typeEntry.deletion.savedDefaultBlockers.map(({ code, referenceCount }) => ({ code, referenceCount })))
      .toEqual([{ code: 'PROJECTS_PROJECT_TYPE_DEFAULT', referenceCount: 2 }]);

    for (const [kind, value] of [['status', status], ['projectType', type]]) {
      await expect(service.deleteOption(kind, value)).rejects.toThrow(
        expect.objectContaining({ code: 'OPTION_DEFAULT_REFERENCED' }),
      );
    }
    expect(records.getStatusCatalogue().some((entry) => entry.value === status)).toBe(true);
    expect(records.getProjectTypeCatalogue().some((entry) => entry.value === type)).toBe(true);
  });

  it('F1 blocks deletion of an option inside saved arrays with leading JSON whitespace', async () => {
    const status = records.addOption('status', { name: 'Review Whitespace', color: '#123456' }).value;
    const type = records.addOption('projectType', { name: 'Review Whitespace Type', color: '#123456' }).value;
    const spare = records.addOption('status', { name: 'Unrelated Spare', color: '#123456' }).value;
    repository.setValue('page_defaults.projects.status', ` \n${JSON.stringify([status])}`);
    const owner = Number(insertProject(db, { slug: 'whitespace-owner' }).lastInsertRowid);
    db.prepare(`
      INSERT INTO project_page_defaults (project_id, page_key, option_key, value)
      VALUES (?, 'projects', 'projectType', ?)
    `).run(owner, `\n\t ${JSON.stringify(['images', type])}`);
    // Malformed Global JSON behind whitespace is handled safely and is not a
    // reference, so Project Type's only blocker is the project-scoped one.
    repository.setValue('page_defaults.projects.project_type', ` \n["${type}"`);

    const statusEntry = (await service.getDeletionMetadata('status')).find((entry) => entry.value === status);
    expect(statusEntry.deletion.savedDefaultBlockers.map(({ code, referenceCount }) => ({ code, referenceCount })))
      .toEqual([{ code: 'PROJECTS_GLOBAL_STATUS_DEFAULT', referenceCount: 1 }]);
    const typeEntry = (await service.getDeletionMetadata('projectType')).find((entry) => entry.value === type);
    expect(typeEntry.deletion.savedDefaultBlockers.map(({ code, referenceCount }) => ({ code, referenceCount })))
      .toEqual([{ code: 'PROJECTS_PROJECT_TYPE_DEFAULT', referenceCount: 1 }]);

    for (const [kind, value] of [['status', status], ['projectType', type]]) {
      await expect(service.deleteOption(kind, value)).rejects.toThrow(
        expect.objectContaining({ code: 'OPTION_DEFAULT_REFERENCED' }),
      );
    }
    expect(records.getStatusCatalogue().some((entry) => entry.value === status)).toBe(true);
    expect(records.getProjectTypeCatalogue().some((entry) => entry.value === type)).toBe(true);
    // An option no saved default selects stays deletable under the usual rules.
    await service.deleteOption('status', spare);
  });

  it('WP2 does not treat unrelated, malformed, or non-multivalue stored text as a selection reference', async () => {
    const value = records.addOption('status', { name: 'Loose', color: '#123456' }).value;
    // Substring and non-array JSON never match; the New Project default is
    // scalar-only, so a JSON array stored there is not parsed as a selection.
    repository.setValue('page_defaults.projects.status', `["${value}"`);
    repository.setValue('page_defaults.new_project.status', JSON.stringify([value]));
    const owner = Number(insertProject(db, { slug: 'loose-owner' }).lastInsertRowid);
    db.prepare(`
      INSERT INTO project_page_defaults (project_id, page_key, option_key, value)
      VALUES (?, 'projects', 'status', ?)
    `).run(owner, JSON.stringify({ value }));

    const entry = (await service.getDeletionMetadata('status')).find((candidate) => candidate.value === value);
    expect(entry.deletion.savedDefaultBlockers).toEqual([]);
    await service.deleteOption('status', value);
  });

  it('builds authoritative deletion metadata with counts, blockers, and ordered replacements', async () => {
    const { value } = records.addOption('status', { name: 'Metadata Source', color: '#123456' });
    insertProject(db, { slug: 'metadata-one', status: value });
    insertProject(db, { slug: 'metadata-two', status: value });
    repository.setValue('page_defaults.new_project.status', value);
    repository.setValue('page_defaults.projects.status', value);
    const scopedOwner = Number(insertProject(db, { slug: 'metadata-owner' }).lastInsertRowid);
    db.prepare(`
      INSERT INTO project_page_defaults (project_id, page_key, option_key, value)
      VALUES (?, 'projects', 'status', ?)
    `).run(scopedOwner, value);

    const metadata = await service.getDeletionMetadata('status');
    const source = metadata.find((entry) => entry.value === value);
    expect(source.deletion).not.toHaveProperty('protected');
    expect(source.deletion.projectReferenceCount).toBe(2);
    expect(source.deletion.savedDefaultBlockers.map(({ code, referenceCount }) => ({ code, referenceCount })))
      .toEqual([
        { code: 'NEW_PROJECT_STATUS_DEFAULT', referenceCount: 1 },
        { code: 'PROJECTS_GLOBAL_STATUS_DEFAULT', referenceCount: 1 },
        { code: 'PROJECTS_PROJECT_STATUS_DEFAULT', referenceCount: 1 },
      ]);
    expect(source.deletion.savedDefaultBlockers[0].remediation)
      .toEqual({ href: '/settings/defaults#defaults-new-projects', label: 'Settings Defaults — New Projects' });
    expect(source.deletion.savedDefaultBlockers[2]).not.toHaveProperty('remediation');
    expect(source.deletion.eligibleReplacements).toEqual(
      records.getStatusCatalogue()
        .filter((entry) => entry.value !== value && entry.value !== 'archived')
        .map(({ value: replacementValue, label }) => ({ value: replacementValue, label })),
    );
    expect(metadata.every((entry) => !Object.hasOwn(entry.deletion, 'protected'))).toBe(true);
  });

  it('ignores Dashboard-only saved section state and deletes an otherwise unused option', async () => {
    const { value } = records.addOption('status', { name: 'Dashboard Only', color: '#123456' });
    repository.setValue('page_defaults.dashboard', JSON.stringify({
      version: 1,
      order: [`status:${value}`],
      sections: { [`status:${value}`]: { visible: true, itemCount: 8 } },
    }));

    await service.deleteOption('status', value);
    expect(records.getStatusCatalogue().some((entry) => entry.value === value)).toBe(false);
  });

  it('keeps a default-blocked deletion unchanged', async () => {
    const before = rawDocument(db, PROJECT_STATUS_CATALOGUE_KEY);
    await expect(service.deleteOption('status', 'tbd')).rejects.toThrow(ProjectOptionCatalogueConflictError);
    expect(rawDocument(db, PROJECT_STATUS_CATALOGUE_KEY)).toEqual(before);
  });

});
