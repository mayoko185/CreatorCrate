// What CreatorCrate Core is asked for when a processing operation is applied:
// the specification each job maker plans from what is recorded and in the
// project now, and what it refuses before anything begins. What Core makes of
// them is covered over the real worker (native-archive-connected,
// native-watermark-connected, native-processing-connected).
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';
import { deriveArchivePlans, normalizeArchiveOptions } from '../src/services/archive-processing.js';
import { createAssetProcessingService } from '../src/services/asset-processing-service.js';
import { WATERMARK_WINDOW_SCALE_MAP } from '../src/services/watermark-engine.js';
import { catalogueReadsOf } from './helpers/catalogue-core.js';
import { assetCategoriesOf, createAssetCategoryRepository } from './helpers/category-records.js';
import { openTestDatabase } from './helpers/database.js';
import { createTestProjectOptionCatalogueReader } from './helpers/project-option-catalogue.js';
import { createProjectService } from './helpers/project-records.js';
import { createAssetRepository } from './helpers/stored-assets.js';

const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
const CONVERT = { format: 'webp', quality: 80, originalHandling: 'keep' };
const WATERMARK = { mode: 'custom', watermarkId: 7, outputCategorySlug: 'wm', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null };
const RULES = { positive: { rules: [{ type: 'append', text: ', detailed' }] }, negative: { rules: [] } };

describe('the jobs of processing', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let projects;
  let assets;
  let service;
  let project;
  let root;

  const ownership = () => createProjectDirectoryOwnershipRepository(db);
  const boundToken = () => ownership().findByProjectId(project.id).token;
  const category = (slug) => createAssetCategoryRepository(db).listProjectCategories(project.id).find((each) => each.directory_slug === slug);
  const create = (title) => projects.create({
    title, description: '', notes: '', status: 'tbd', priority: 'normal', plannedDate: null, publishedDate: null, patreonUrl: null,
  });

  // A file of the project and its row. Its content is never read to plan anything.
  function asset(relativePath, { content = relativePath, owner = project, ...overrides } = {}) {
    const dir = path.join(projectsRoot, owner.project_dir);
    fs.mkdirSync(path.dirname(path.join(dir, relativePath)), { recursive: true });
    fs.writeFileSync(path.join(dir, relativePath), content);
    const filename = path.posix.basename(relativePath);
    const [top, ...rest] = path.posix.dirname(relativePath).split('/');
    return assets.upsert(owner.id, relativePath, {
      filename, extension: path.posix.extname(filename).slice(1).toLowerCase(), mimeType: 'image/png',
      sizeBytes: Buffer.byteLength(content), modifiedAt: null, categoryId: category(top.toLowerCase())?.id ?? null, nestedPath: rest.join('/'), ...overrides,
    });
  }

  async function planned(maker, selection, options) {
    const job = service[maker](project.id, selection.map(({ id }) => id), options);
    const { specification, ...rest } = await job.plan({ projectId: project.id, project });
    return { job, specification: JSON.parse(specification), ...rest };
  }

  function publish(...ids) {
    const release = db.prepare("INSERT INTO releases (project_id, title, published_date) VALUES (?, 'Out', '2026-01-01') RETURNING id").pluck().get(project.id);
    for (const id of ids) db.prepare('INSERT INTO release_assets (release_id, asset_id) VALUES (?, ?)').run(release, id);
  }

  const snapshot = () => ({
    files: fs.readdirSync(root, { recursive: true }).sort(),
    rows: ['assets', 'generated_artifacts', 'native_operations'].map((table) => db.prepare(`SELECT * FROM ${table}`).all()),
  });

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-processing-jobs-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    assets = createAssetRepository(db);
    projects = createProjectService(db, projectsRoot, {
      assetCategoryService: assetCategoriesOf(db), projectOptionCatalogueService: createTestProjectOptionCatalogueReader(db),
    });
    project = create('Job Plans');
    root = path.join(projectsRoot, project.project_dir);
    db.prepare(`INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height) VALUES (7, 'Mark', 'mark.png', ?, 12, 8)`).run('a'.repeat(64));
    service = createAssetProcessingService({
      reads: catalogueReadsOf(db).assets,
      projectsRoot,
      projectDirectoryOwnershipRepository: ownership(),
      watermarkService: {
        resolveForNativeProcessing: async (id) => ({ relativePath: 'marks/mark.png', identity: { id, storageKey: 'mark.png' } }),
      },
    });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe.each([
    ['archiveCreateJob', 'archive_create', { setName: 'Set' }],
    ['watermarkCreateJob', 'watermark_create', WATERMARK],
    ['convertCreateJob', 'convert_create', CONVERT],
    ['workflowPromptEditJob', 'workflow_prompt_edit', RULES],
  ])('%s', (maker, kind, options) => {
    it('is presented by its report, names its project and owner, and changes nothing by planning', async () => {
      const source = asset('Final/a.png');
      const before = snapshot();
      const { job, specification, paths, planned: facts } = await planned(maker, [source], options);
      expect(job).toEqual({ kind, presentation: 'report', plan: expect.any(Function) });
      expect(specification).toMatchObject({
        owner: boundToken(), scope: { project_id: project.id, directory: project.project_dir, archived: false },
      });
      expect(paths).toBeGreaterThan(0);
      expect(facts.requested).toBe(1);
      expect(snapshot()).toEqual(before);
    });

    it('refuses a selection that is none, and a project whose ownership is not bound, as it is asked for', () => {
      const source = asset('Final/a.png');
      const asked = (ids, of = project.id) => () => service[maker](of, ids, options);
      expect(asked([])).toThrow(expect.objectContaining({ code: 'NO_ASSETS_SELECTED' }));
      for (const ids of ['1', [0], [source.id, '2']]) expect(asked(ids)).toThrow(expect.objectContaining({ code: 'INVALID_ASSET_SELECTION' }));
      expect(asked([source.id, source.id])).toThrow(expect.objectContaining({ code: 'DUPLICATE_ASSET_SELECTION' }));
      expect(asked([source.id], 0)).toThrow(expect.objectContaining({ code: 'INVALID_PROJECT_ID' }));
      db.prepare("UPDATE project_directory_ownership SET state = 'pending' WHERE project_id = ?").run(project.id);
      expect(asked([source.id])).toThrow(expect.objectContaining({ code: 'PROJECT_OWNERSHIP_REQUIRED' }));
    });

    it('refuses what changed of its selection since, and a directory that is another\'s, once it is planned', async () => {
      const source = asset('Final/a.png');
      const foreign = asset('b.png', { owner: create('Elsewhere') });
      const document = asset('Final/notes.txt');
      await expect(planned(maker, [foreign], options)).rejects.toMatchObject({ code: 'ASSET_NOT_FOUND' });
      await expect(planned(maker, [{ id: 999_999 }], options)).rejects.toMatchObject({ code: 'ASSET_NOT_FOUND' });
      await expect(planned(maker, [document], options)).rejects.toMatchObject({ code: 'UNSUPPORTED_SOURCE_TYPE' });
      db.prepare('UPDATE assets SET is_present = 0 WHERE id = ?').run(source.id);
      await expect(planned(maker, [source], options)).rejects.toMatchObject({ code: 'ASSET_MISSING' });
      db.prepare('UPDATE assets SET is_present = 1 WHERE id = ?').run(source.id);
      fs.writeFileSync(path.join(root, '.creatorcrate-owner'), `creatorcrate-owner/1 ${'c'.repeat(64)}\n`);
      await expect(planned(maker, [source], options)).rejects.toMatchObject({ name: 'ProjectOwnershipError' });
    });
  });

  it('refuse options that are none as they are asked for', () => {
    const { id } = asset('Final/a.png');
    expect(() => service.archiveCreateJob(project.id, [id], { archives: [{ archiveFormat: 'rar', imageFormat: 'png' }] })).toThrow();
    expect(() => service.watermarkCreateJob(project.id, [id], { ...WATERMARK, watermarkId: undefined })).toThrow(expect.objectContaining({ code: 'INVALID_WATERMARK_ID' }));
    expect(() => service.convertCreateJob(project.id, [id], { ...CONVERT, originalHandling: 'shred' })).toThrow(expect.objectContaining({ code: 'INVALID_ORIGINAL_HANDLING' }));
    expect(() => service.workflowPromptEditJob(project.id, [id], { positive: { rules: [{ type: 'shout' }] } })).toThrow();
  });

  describe('Archive', () => {
    // Every archive holds every selected source, so the specification names
    // them once and lists no members; those Core derives are the Preview's. With
    // CC_COMPACT_FIXTURES set, both are written there for its decoder's check.
    it('names the selection once, in its order, with the archives a Preview shows', async () => {
      const selection = ['Final/page.png', 'Final/Ünï €/页 2.JPEG', 'Final/.hidden.png', 'Final/a.b.c.webp', "Final/x 'q' & 1.png"].map((name) => asset(name));
      const sources = selection.map((each) => ({ asset: each, sourceRelativePath: each.relative_path }));
      const fixtures = [];
      for (const options of [
        { setName: 'One' },
        { archives: [
          { archiveFormat: 'cbz', imageFormat: 'jpeg', quality: 80, setName: 'Multi' },
          { archiveFormat: '7z', imageFormat: 'webp', lossless: true, setName: 'Multi' },
          { archiveFormat: 'zip', imageFormat: 'png', setName: 'Multi' },
          { archiveFormat: 'cb7', imageFormat: 'webp', quality: 70, lossless: false, setName: 'Multi' },
        ] },
      ]) {
        // eslint-disable-next-line no-await-in-loop
        const { specification, paths, planned: facts } = await planned('archiveCreateJob', selection, options);
        const shown = deriveArchivePlans({ sources, options: normalizeArchiveOptions(options), projectSlug: project.slug });
        expect(specification.sources).toEqual({ ids: selection.map(({ id }) => id), paths: sources.map(({ sourceRelativePath }) => sourceRelativePath) });
        expect(specification.registration).toEqual({ operation: 'archives', version: 2 });
        expect([paths, facts]).toEqual([shown.length, { requested: selection.length, archives: shown.length }]);
        expect(specification.archives).toEqual(shown.map((plan) => ({
          format: plan.format,
          image_format: plan.imageFormat,
          ...(plan.imageFormat === 'png' ? {} : { quality: plan.quality }),
          ...(plan.imageFormat === 'webp' ? { lossless: plan.lossless } : {}),
          path: plan.relativePath,
          registration: { relativePath: plan.relativePath },
          // A new row is inserted; a comic expects no indexed companion.
          authorization: { archive: { kind: plan.kind, artifact: null, ...(/\.cb[z7]$/.test(plan.relativePath) ? { comic: null } : {}) } },
        })));
        fixtures.push({
          project: String(project.id), specification: JSON.stringify(specification), members: shown.map((plan) => plan.entries.map(({ name }) => name)),
        });
      }
      const directory = process.env.CC_COMPACT_FIXTURES;
      if (!directory) return;
      fs.mkdirSync(directory, { recursive: true });
      fs.writeFileSync(path.join(directory, 'compact-specifications.json'), JSON.stringify(fixtures));
    });

    it('refuses member names that are one where case is ignored', async () => {
      const selection = [asset('Final/page.png'), asset('Final/PAGE.jpg')];
      await expect(planned('archiveCreateJob', selection, { setName: 'Twin' })).rejects.toMatchObject({ code: 'ARCHIVE_ENTRY_COLLISION' });
    });

    it('offers only an archive recorded as made here for replacement, only when enabled, and reads none of it', async () => {
      const source = asset('Final/a.png');
      const options = { archives: [{ archiveFormat: 'cbz', imageFormat: 'png', setName: 'Owned' }] };
      const replacing = { ...options, replaceExistingArchives: true };
      const { specification: { archives: [fresh] } } = await planned('archiveCreateJob', [source], options);
      const bytes = 'made before';
      const made = path.join(root, fresh.path);
      fs.mkdirSync(path.dirname(made), { recursive: true });
      fs.writeFileSync(made, bytes);
      const conflict = expect.objectContaining({ code: 'ARCHIVE_DESTINATION_CONFLICT' });
      // Never one nobody recorded, whatever the request enables.
      await expect(planned('archiveCreateJob', [source], replacing)).rejects.toEqual(conflict);
      const artifact = db.prepare(`INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
        VALUES (?, ?, ?, 'archives', ?, ?) RETURNING id`).pluck().get(project.id, fresh.path, fresh.authorization.archive.kind, sha256(bytes), bytes.length);
      const comic = asset(fresh.path, { content: bytes });
      await expect(planned('archiveCreateJob', [source], options)).rejects.toEqual(conflict);

      // Of the recorded size, with the recorded digest for Core to verify.
      fs.writeFileSync(made, 'made beforE');
      const { specification: { archives: [replaced] } } = await planned('archiveCreateJob', [source], replacing);
      expect(replaced).toMatchObject({
        path: fresh.path, incumbent: { sha256: sha256(bytes) },
        authorization: { archive: { artifact: { id: artifact, sha256: sha256(bytes), output_provenance: null }, comic: comic.id } },
      });
      fs.appendFileSync(made, 'x');
      await expect(planned('archiveCreateJob', [source], replacing)).rejects.toEqual(conflict);
      // Gone from the project, it is made anew under the row it has.
      fs.rmSync(made);
      const { specification: { archives: [again] } } = await planned('archiveCreateJob', [source], options);
      expect(again).not.toHaveProperty('incumbent');
      expect(again.authorization.archive.artifact.id).toBe(artifact);
    });
  });

  describe('Watermark', () => {
    beforeEach(() => createAssetCategoryRepository(db).listProjectCategories(project.id));

    it('names the Watermark, every output with what is authorized of it, and the scale map it was planned with', async () => {
      const selection = [asset('Final/a.png'), asset('Final/sub/b.jpg')];
      const { specification, paths, planned: facts } = await planned('watermarkCreateJob', selection, WATERMARK);
      expect(specification).toMatchObject({
        watermark: 'marks/mark.png', registration: { operation: 'watermark', version: 2, watermarkId: 7, mode: 'custom' },
        sources: { ids: selection.map(({ id }) => id), paths: ['Final/a.png', 'Final/sub/b.jpg'] },
        options: WATERMARK, scale_map: WATERMARK_WINDOW_SCALE_MAP, archives: [], remove_sources: [],
      });
      expect(specification.outputs.map(({ source, format, max_dimension: size }) => [source, format, size])).toEqual([[0, 'png', null], [1, 'png', null]]);
      const [first] = specification.outputs;
      expect(first.path.startsWith('wm/')).toBe(true);
      expect(first).not.toHaveProperty('incumbent');
      expect(first.authorization.watermark).toMatchObject({
        watermark: { id: 7, storage_key: 'mark.png' }, mode: 'custom', source: { id: selection[0].id, path: 'Final/a.png' },
        category: category('wm').id, nested_path: '', destination: null,
      });
      expect([paths, facts]).toEqual([2, { requested: 2, images: 2, archives: 0, skipped: 0, removed: 0 }]);

      const mine = { '1024x1024': 0.5, default: 0.25 };
      const accepted = await planned('watermarkCreateJob', selection, { ...WATERMARK, scaleMap: mine });
      expect(accepted.specification.scale_map).toEqual(mine);
      expect(accepted.specification.options).not.toHaveProperty('scaleMap');
    });

    it('skips what exists, or replaces what was made of the same source, and nothing else that is there', async () => {
      const source = asset('Final/a.png');
      const { specification: { outputs: [fresh] } } = await planned('watermarkCreateJob', [source], WATERMARK);
      const conflict = expect.objectContaining({ code: 'OUTPUT_DESTINATION_CONFLICT' });
      const bytes = 'an output';
      const made = path.join(root, fresh.path);
      fs.writeFileSync(made, bytes);
      const skipped = await planned('watermarkCreateJob', [source], { ...WATERMARK, overwrite: false, deleteSource: true });
      expect(skipped.specification).toMatchObject({ outputs: [], remove_sources: [] });
      expect([skipped.paths, skipped.planned]).toEqual([0, { requested: 1, images: 0, archives: 0, skipped: 1, removed: 0 }]);

      const replacing = { ...WATERMARK, overwrite: true };
      await expect(planned('watermarkCreateJob', [source], replacing)).rejects.toEqual(conflict);
      const output = asset(fresh.path, { content: bytes });
      await expect(planned('watermarkCreateJob', [source], replacing)).rejects.toEqual(conflict);
      db.prepare(`UPDATE assets SET generated_by = 'watermark', generated_source_asset_id = ?, generated_source_relative_path = ?, generated_mode = 'custom',
        generated_variant = ?, generated_output_sha256 = ?, generated_watermark_id = 7 WHERE id = ?`)
        .run(source.id, source.relative_path, fresh.authorization.watermark.variant, sha256(bytes), output.id);
      const { specification: { outputs: [replaced] } } = await planned('watermarkCreateJob', [source], replacing);
      expect(replaced).toMatchObject({
        incumbent: { sha256: sha256(bytes) },
        authorization: { watermark: { destination: { id: output.id, generated_source_asset_id: source.id, generated_output_sha256: sha256(bytes) } } },
      });
      // Made of another image, or no longer of the recorded size.
      const other = asset('Final/a.webp');
      await expect(planned('watermarkCreateJob', [other], replacing)).rejects.toEqual(conflict);
      fs.appendFileSync(made, 'x');
      await expect(planned('watermarkCreateJob', [source], replacing)).rejects.toEqual(conflict);
    });

    it('removes only the sources of which everything is made, and none that a published release has', async () => {
      const [whole, partly] = [asset('Final/a.png'), asset('Final/b.png')];
      const options = { ...WATERMARK, secondaryFormat: 'jpg', deleteSource: true, overwrite: false };
      const { specification } = await planned('watermarkCreateJob', [whole, partly], options);
      expect(specification.remove_sources).toEqual([0, 1]);
      const taken = specification.outputs.find(({ source }) => source === 1).path;
      fs.writeFileSync(path.join(root, taken), 'there already');
      const second = await planned('watermarkCreateJob', [whole, partly], options);
      expect(second.specification.remove_sources).toEqual([0]);
      expect(second.planned).toMatchObject({ skipped: 1, removed: 1 });
      expect(second.paths).toBe(second.specification.outputs.length + 1);
      publish(whole.id);
      await expect(planned('watermarkCreateJob', [whole, partly], options)).rejects.toMatchObject({ code: 'PUBLISHED_RELEASE_ASSET_PROTECTED' });
      await expect(planned('watermarkCreateJob', [whole, partly], { ...options, deleteSource: false })).resolves.toBeTruthy();
    });

    it('makes its archives of the sizes of its images, under the Watermark\'s own identity', async () => {
      const source = asset('Final/a.png');
      const { specification, paths, planned: facts } = await planned('watermarkCreateJob', [source], { ...WATERMARK, makeArchives: true, makeCbz: true, setName: 'Set' });
      expect(specification.archives.length).toBe(facts.archives);
      expect(specification.archives.length).toBeGreaterThan(1);
      expect(paths).toBe(specification.outputs.length + specification.archives.length);
      for (const archive of specification.archives) {
        expect(archive.members.length).toBeGreaterThan(0);
        expect(archive.authorization.archive.watermark).toEqual({ id: 7, storage_key: 'mark.png', mode: 'custom' });
      }
      expect(specification.archives.some(({ authorization }) => authorization.archive.comic === null)).toBe(true);
    });
  });

  it('Convert names each source by its asset, and says what becomes of its original', async () => {
    const selection = [asset('Final/b.png'), asset('Final/a.gif')];
    for (const [originalHandling, paths] of [['keep', 2], ['move', 4], ['delete', 4]]) {
      // eslint-disable-next-line no-await-in-loop
      const plan = await planned('convertCreateJob', selection, { ...CONVERT, originalHandling });
      expect(plan.specification).toEqual({
        scope: expect.any(Object), owner: boundToken(), format: 'webp', quality: 80, original_handling: originalHandling,
        conversions: [{ asset: selection[0].id, source: 'Final/b.png' }, { asset: selection[1].id, source: 'Final/a.gif' }],
      });
      expect([plan.paths, plan.planned]).toEqual([paths, { requested: 2, format: 'webp', originals: originalHandling }]);
    }
  });

  it('Workflow Prompt edits each PNG in its own place by the normalized rules', async () => {
    const selection = [asset('Final/b.png'), asset('Final/a.png')];
    const { specification, paths, planned: facts } = await planned('workflowPromptEditJob', selection, RULES);
    expect(specification).toEqual({
      scope: expect.any(Object), owner: boundToken(),
      options: { positive: expect.anything(), negative: expect.anything() },
      edits: [{ asset: selection[0].id, source: 'Final/b.png' }, { asset: selection[1].id, source: 'Final/a.png' }],
    });
    expect([paths, facts]).toEqual([2, { requested: 2 }]);
    await expect(planned('workflowPromptEditJob', [asset('Final/c.jpg')], RULES)).rejects.toMatchObject({ code: 'UNSUPPORTED_SOURCE_TYPE' });
  });
});
