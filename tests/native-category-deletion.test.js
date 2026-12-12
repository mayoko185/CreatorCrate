// The Node.js side of the native category deletion (WP3-D5, C1B-D1 to D3):
// the existing category transaction as the native round's registration,
// written with its receipt, for a captured or an absent directory; a closed
// round that no delayed request can commit; the mapping of native outcomes to
// the existing category refusals, with no filesystem step of Node.js's own;
// and category directory creation refused while a native effect holds its
// path, with compatible category management unaffected. The native capture,
// admission, closure, restoration and recovery are covered by the worker's own
// tests (`category::tests`).
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, runMigrations, closeDatabase } from '../src/db.js';
import { readCreationGeneration } from '../src/data/creation-operation-repository.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createAssetBrowserPreferenceRepository } from '../src/data/asset-browser-preference-repository.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { createAssetRepository } from '../src/data/asset-repository.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { createProjectService } from '../src/services/project-service.js';
import { createTestProjectOptionCatalogueService } from './helpers/project-option-catalogue.js';
import { createNativePendingPaths } from '../src/native/pending-paths.js';
import { CLOSED_PERMIT, attemptRegistration, createRegistrationReceipts } from '../src/native/registration-receipts.js';
import {
  NATIVE_CATEGORY_DELETION_LABEL,
  AssetCategoryNotFoundError,
  createProjectAssetCategoryService,
} from '../src/services/project-asset-category-service.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const CANDIDATE = fileURLToPath(new URL('../native/creatorcrate-native/schema/effects.sql', import.meta.url));
const PERMIT = 'aa'.repeat(16);

let tmpDir;
let db;
let categories;
let preferences;
let assets;
let project;
let projectDir;
let native;

function service(nativeCategoryDeletion) {
  return createProjectAssetCategoryService({
    db,
    projectRepository: createProjectRepository(db),
    assetCategoryRepository: categories,
    assetRepository: assets,
    assetBrowserPreferenceRepository: preferences,
    projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
    projectsRoot: path.join(tmpDir, 'projects'),
    logger: { error: vi.fn() },
    nativeCategoryDeletion,
    nativePendingPaths: createNativePendingPaths(db, { rootLabel: 'projects' }),
  });
}

// A native operation of the project in `phase`, with items `[effect, path,
// pending, context, state]` (the state `applied` if pending, otherwise
// `planned`); the first item is in round 1 under PERMIT if `round`.
let operations = 0;
function nativeOperation({ label = 'Watermark', phase = 'executing', items, round = false }) {
  operations += 1;
  const id = String(operations).padStart(32, '0');
  db.prepare(`INSERT INTO native_operations
      (operation_id, generation, label, project_id, root_label, private_dir, phase,
       registration_round, permit_token, created_at, updated_at)
    VALUES (?, ?, ?, ?, 'projects', 'private', ?, ?, ?, 1, 1)`)
    .run(id, readCreationGeneration(db), label, project.id, phase, round ? 1 : 0, round ? PERMIT : null);
  items.forEach(([effect, itemPath, pending, context, state], ordinal) => {
    db.prepare(`INSERT INTO native_operation_items
        (operation_id, ordinal, effect, path, state, pending, registered_round, registration_context)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?)`)
      .run(id, ordinal, effect, itemPath, state ?? (pending ? 'applied' : 'planned'), pending ? 1 : 0,
        round && ordinal === 0 ? 1 : null, context);
  });
  return id;
}

const requiring = (categoryId) => JSON.stringify({ authorization: { watermark: { category: categoryId } } });
const deletionContext = (category) => JSON.stringify({
  category_deletion: { project_id: project.id, category_id: category.id, slug: category.directory_slug },
});

beforeEach(() => {
  tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-native-category-'));
  fs.mkdirSync(path.join(tmpDir, 'projects'));
  db = openDatabase(path.join(tmpDir, 'test.db'));
  runMigrations(db, MIGRATIONS_DIR);
  db.exec(fs.readFileSync(CANDIDATE, 'utf8'));
  categories = createAssetCategoryRepository(db);
  preferences = createAssetBrowserPreferenceRepository(db);
  assets = createAssetRepository(db);
  const projectService = createProjectService(db, path.join(tmpDir, 'projects'), {
    assetCategoryService: createAssetCategoryService(categories),
    assetBrowserPreferenceRepository: preferences,
    projectOptionCatalogueService: createTestProjectOptionCatalogueService(db),
    projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
  });
  project = projectService.create({
    title: 'Native categories', description: '', notes: '', status: 'tbd', priority: 'normal',
    plannedDate: null, publishedDate: null, patreonUrl: null,
  });
  projectDir = resolveProjectDir(path.join(tmpDir, 'projects'), project.project_dir);
  native = { deleteCategory: vi.fn() };
});

afterEach(() => {
  closeDatabase(db);
  fs.rmSync(tmpDir, { recursive: true, force: true });
});

describe('native category deletion registration', () => {
  it('deletes the category row with its preference reset atomically with the receipt, once', () => {
    const [category, other] = categories.listProjectCategories(project.id);
    preferences.upsertProjectPreference(project.id, 'category', category.id);
    const id = nativeOperation({
      label: NATIVE_CATEGORY_DELETION_LABEL, phase: 'registering', round: true,
      items: [['capture', category.directory_slug, true, deletionContext(category)]],
    });
    const receipts = createRegistrationReceipts(db);
    const register = (round) => service(native).registerNativeDeletion(round);
    const gate = { operation_id: id, generation: readCreationGeneration(db), round: 1, permit_token: PERMIT };

    expect(attemptRegistration(receipts, gate, register)).toBe('committed');
    expect(categories.findProjectCategoryById(project.id, category.id)).toBeUndefined();
    const receipt = () => db.prepare('SELECT reply FROM native_registration_receipts').pluck().all();
    expect(categories.findProjectCategoryById(project.id, other.id).display_order).toBe(0);
    expect(preferences.findProjectPreference(project.id)).toMatchObject({
      default_category_mode: 'inherit', default_category_id: null,
    });
    expect(receipt()).toEqual(['{"deleted":1}']);
    // A lost reply: the same request replays the recorded reply.
    expect(attemptRegistration(receipts, gate, register)).toBe('committed');
    // Native records are the worker's: the transaction only read them.
    expect(db.prepare('SELECT state, pending FROM native_operation_items').get()).toEqual({ state: 'applied', pending: 1 });
    // Closing a later round (as the worker does) never touches a committed
    // receipt, which still replays.
    db.prepare('UPDATE native_operations SET phase = ? WHERE operation_id = ?').run('cleanup', id);
    expect(attemptRegistration(receipts, gate, register)).toBe('committed');
    expect(receipt()).toEqual(['{"deleted":1}']);
  });

  it('deletes the row records-only for an absent directory, its member recorded not applied', () => {
    const [category] = categories.listProjectCategories(project.id);
    const id = nativeOperation({
      label: NATIVE_CATEGORY_DELETION_LABEL, phase: 'registering', round: true,
      items: [['capture', category.directory_slug, true, deletionContext(category), 'not_applied']],
    });
    const gate = { operation_id: id, generation: readCreationGeneration(db), round: 1, permit_token: PERMIT };
    const register = (round) => service(native).registerNativeDeletion(round);
    expect(attemptRegistration(createRegistrationReceipts(db), gate, register)).toBe('committed');
    expect(categories.findProjectCategoryById(project.id, category.id)).toBeUndefined();
    expect(db.prepare('SELECT state, pending FROM native_operation_items').get()).toEqual({ state: 'not_applied', pending: 1 });
  });

  it('refuses every request for a closed round, delayed or carrying the closed permit, deleting nothing', () => {
    const [category] = categories.listProjectCategories(project.id);
    const id = nativeOperation({
      label: NATIVE_CATEGORY_DELETION_LABEL, phase: 'registering', round: true,
      items: [['capture', category.directory_slug, true, deletionContext(category)]],
    });
    // The worker's closure: the permit withdrawn and the operation moved on.
    db.prepare('UPDATE native_operations SET phase = ?, permit_token = ? WHERE operation_id = ?')
      .run('cleanup', CLOSED_PERMIT, id);
    const receipts = createRegistrationReceipts(db);
    const register = vi.fn((round) => service(native).registerNativeDeletion(round));
    const generation = readCreationGeneration(db);
    for (const permit of [PERMIT, CLOSED_PERMIT]) {
      const gate = { operation_id: id, generation, round: 1, permit_token: permit };
      expect(attemptRegistration(receipts, gate, register)).toBe('refused');
    }
    // Even if the operation were registering again, the old permit is not its own.
    db.prepare('UPDATE native_operations SET phase = ? WHERE operation_id = ?').run('registering', id);
    expect(attemptRegistration(receipts, { operation_id: id, generation, round: 1, permit_token: PERMIT }, register))
      .toBe('refused');
    expect(register).not.toHaveBeenCalled();
    expect(categories.findProjectCategoryById(project.id, category.id)).toBeDefined();
    expect(db.prepare('SELECT count(*) FROM native_registration_receipts').pluck().get()).toBe(0);
  });

  it('refuses a round whose category is referenced again, deleting nothing', () => {
    const [category] = categories.listProjectCategories(project.id);
    db.prepare(`INSERT INTO assets (project_id, relative_path, filename, category_id)
      VALUES (?, ?, 'a.png', ?)`).run(project.id, `${category.directory_slug}/a.png`, category.id);
    const id = nativeOperation({
      label: NATIVE_CATEGORY_DELETION_LABEL, phase: 'registering', round: true,
      items: [['capture', category.directory_slug, true, deletionContext(category)]],
    });
    const gate = { operation_id: id, generation: readCreationGeneration(db), round: 1, permit_token: PERMIT };
    const attempt = attemptRegistration(createRegistrationReceipts(db), gate, (round) => service(native).registerNativeDeletion(round));
    expect(attempt).toBe('refused');
    expect(categories.findProjectCategoryById(project.id, category.id)).toBeDefined();
    expect(db.prepare('SELECT count(*) FROM native_registration_receipts').pluck().get()).toBe(0);
  });
});

describe('native category deletion outcomes', () => {
  it('maps native outcomes to the existing refusals, never touching the directory itself', async () => {
    const [category] = categories.listProjectCategories(project.id);
    const directory = path.join(projectDir, category.directory_slug);
    fs.mkdirSync(directory, { recursive: true });
    const cases = [
      [{ outcome: 'refused', refusal: 'in_use' }, 'IN_USE'],
      [{ outcome: 'refused', refusal: 'has_assets' }, 'HAS_ASSETS'],
      [{ outcome: 'refused', refusal: 'not_empty' }, 'NOT_EMPTY'],
      [{ outcome: 'refused', refusal: 'link' }, 'PATH_UNSAFE'],
      [{ outcome: 'refused', refusal: 'not_registered' }, 'NOT_DELETED'],
      [{ outcome: 'unregistered' }, 'NATIVE_UNSETTLED'],
      [{ outcome: 'uncertain' }, 'NATIVE_UNSETTLED'],
    ];
    for (const [outcome, code] of cases) {
      native.deleteCategory.mockResolvedValueOnce(outcome);
      await expect(service(native).delete(project.id, category.id)).rejects.toMatchObject({ code });
    }
    native.deleteCategory.mockResolvedValueOnce({ outcome: 'refused', refusal: 'category_missing' });
    await expect(service(native).delete(project.id, category.id)).rejects.toBeInstanceOf(AssetCategoryNotFoundError);
    expect(native.deleteCategory).toHaveBeenLastCalledWith({
      projectId: project.id, categoryId: category.id, slug: category.directory_slug,
    });
    expect(fs.statSync(directory).isDirectory()).toBe(true);
    expect(categories.findProjectCategoryById(project.id, category.id)).toBeDefined();

    for (const directory of ['captured', 'absent']) {
      native.deleteCategory.mockResolvedValueOnce({ outcome: 'deleted', directory });
      await expect(service(native).delete(project.id, category.id)).resolves.toBe(true);
    }
    // The native round's registration deleted the row; nothing here did.
    expect(categories.findProjectCategoryById(project.id, category.id)).toBeDefined();

    // A refused registration names the reference that refused it, as of now.
    db.prepare(`INSERT INTO assets (project_id, relative_path, filename, category_id)
      VALUES (?, 'late.png', 'late.png', ?)`).run(project.id, category.id);
    native.deleteCategory.mockResolvedValueOnce({ outcome: 'refused', refusal: 'not_registered' });
    await expect(service(native).delete(project.id, category.id)).rejects.toMatchObject({ code: 'HAS_ASSETS' });
  });

  it('reports an absent directory\'s deletion as the native round settled it, deleting nothing itself', async () => {
    const [first] = categories.listProjectCategories(project.id);
    fs.rmSync(path.join(projectDir, first.directory_slug), { recursive: true, force: true });
    native.deleteCategory.mockResolvedValueOnce({ outcome: 'deleted', directory: 'absent' });
    await expect(service(native).delete(project.id, first.id)).resolves.toBe(true);
    // The row is the round's to delete; no records-only deletion runs here.
    expect(categories.findProjectCategoryById(project.id, first.id)).toBeDefined();
    expect(fs.existsSync(path.join(projectDir, first.directory_slug))).toBe(false);
  });
});

describe('category directory creation under native effects', () => {
  // A native category deletion's capture of the directory, admitted and
  // unsettled: its path is protected.
  const deleting = (category) => nativeOperation({
    label: NATIVE_CATEGORY_DELETION_LABEL,
    items: [['capture', category.directory_slug, true, deletionContext(category)]],
  });

  it('refuses only the directory creation a native deletion holds, leaving other category management available', () => {
    const [first, second, third] = categories.listProjectCategories(project.id);
    const categoryService = service(native);
    fs.rmSync(path.join(projectDir, first.directory_slug), { recursive: true, force: true });
    categories.setProjectCategoryEnabled(project.id, first.id, false);
    const held = deleting(first);

    expect(() => categoryService.setEnabled(project.id, first.id, true)).toThrow(expect.objectContaining({ code: 'DIRECTORY_IN_USE' }));
    expect(fs.existsSync(path.join(projectDir, first.directory_slug))).toBe(false);
    expect(categories.findProjectCategoryById(project.id, first.id).enabled).toBe(0);

    // Catalogue-only changes of the held category and every change of the
    // others stay available.
    categoryService.editDisplayName(project.id, first.id, { displayName: 'Renamed' });
    categoryService.setEnabled(project.id, first.id, false);
    categoryService.reorder(project.id, [third.id, second.id, first.id, ...categories.listProjectCategories(project.id)
      .map((c) => c.id).filter((id) => ![first.id, second.id, third.id].includes(id))]);
    categoryService.setEnabled(project.id, second.id, false);
    fs.mkdirSync(path.join(projectDir, second.directory_slug), { recursive: true });
    expect(categoryService.setEnabled(project.id, second.id, true).enabled).toBe(1);
    const added = categoryService.add(project.id, { displayName: 'Fresh', directorySlug: 'fresh' });
    expect(fs.statSync(path.join(projectDir, 'fresh')).isDirectory()).toBe(true);
    expect(added.enabled).toBe(1);

    // Once the deletion's protection is released, enabling creates it.
    db.prepare('UPDATE native_operations SET phase = ?, outcome = ? WHERE operation_id = ?').run('settled', 'resolved', held);
    expect(categoryService.setEnabled(project.id, first.id, true).enabled).toBe(1);
    expect(fs.statSync(path.join(projectDir, first.directory_slug)).isDirectory()).toBe(true);
  });

  it('refuses adding an enabled category whose directory a native effect still holds, creating nothing', () => {
    // A deleted category whose native deletion has not settled yet: its row is
    // gone, its directory's path still protected.
    nativeOperation({
      label: NATIVE_CATEGORY_DELETION_LABEL,
      items: [['capture', 'reused', true, JSON.stringify({ category_deletion: { project_id: project.id, category_id: 999, slug: 'reused' } })]],
    });
    const categoryService = service(native);
    expect(() => categoryService.add(project.id, { displayName: 'Reused', directorySlug: 'reused' }))
      .toThrow(expect.objectContaining({ code: 'DIRECTORY_IN_USE' }));
    expect(fs.existsSync(path.join(projectDir, 'reused'))).toBe(false);
    expect(categories.listProjectCategories(project.id).some((c) => c.directory_slug === 'reused')).toBe(false);
    // A disabled category creates no directory and is a catalogue change only.
    const disabled = categoryService.add(project.id, { displayName: 'Reused', directorySlug: 'reused', enabled: false });
    expect(disabled.enabled).toBe(0);
  });
});
