import { describe, expect, it, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import { createHash } from 'node:crypto';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import sharp from 'sharp';
import { openDatabase, runMigrations, closeDatabase } from '../src/db.js';
import { createAssetRepository } from '../src/data/asset-repository.js';
import { createGeneratedArtifactRepository } from '../src/data/generated-artifact-repository.js';
import { createWatermarkScaleMapRepository } from '../src/data/watermark-scale-map-repository.js';
import { createWatermarkRepository } from '../src/data/watermark-repository.js';
import { createProcessingPresetRepository } from '../src/data/processing-preset-repository.js';
import { createAssetCategoryRepository } from '../src/data/asset-category-repository.js';
import { createAssetBrowserPreferenceRepository } from '../src/data/asset-browser-preference-repository.js';
import { createAssetCategoryService } from '../src/services/asset-category-service.js';
import { createProjectRepository } from '../src/data/project-repository.js';
import { createProjectService } from '../src/services/project-service.js';
import { createTestProjectOptionCatalogueService } from './helpers/project-option-catalogue.js';
import { createAssetProcessingScopeService } from '../src/services/asset-processing-scope-service.js';
import { createAssetProcessingPlanner as createAssetProcessingPlannerRaw } from '../src/services/asset-processing-planner.js';
import { createAssetActionService } from '../src/services/asset-action-service.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import { createWatermarkScaleMapService } from '../src/services/watermark-scale-map-service.js';
import { createWatermarkService } from '../src/services/watermark-service.js';
import { createProcessingPresetService } from '../src/services/processing-preset-service.js';
import { createPngChunk, PNG_SIGNATURE } from '../src/services/workflow-prompt-editor.js';
import { resolveProjectDir } from '../src/storage/project-storage.js';
import { createProjectDirectoryOwnershipRepository } from '../src/data/project-directory-ownership-repository.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));

function createAssetProcessingPlanner(dependencies) {
  const planner = createAssetProcessingPlannerRaw(dependencies);
  const planWatermark = planner.planWatermark.bind(planner);
  const renderWatermarkPreview = planner.renderWatermarkPreview.bind(planner);
  return {
    ...planner,
    planWatermark(projectId, scope, options = {}) {
      const outputCategorySlug = options.mode === 'social' ? 'wm-lq' : 'wm';
      return planWatermark(projectId, scope, { outputCategorySlug, ...options });
    },
    renderWatermarkPreview(projectId, scope, options = {}) {
      const outputCategorySlug = options.mode === 'social' ? 'wm-lq' : 'wm';
      return renderWatermarkPreview(projectId, scope, { outputCategorySlug, ...options });
    },
  };
}

function projectInput() {
  return {
    title: 'Processing Planner Project',
    description: '',
    notes: '',
    status: 'tbd',
    priority: 'normal',
    plannedDate: null,
    publishedDate: null,
    patreonUrl: null,
  };
}

async function imageBuffer(format = 'png', width = 40, height = 24) {
  const image = sharp({
    create: {
      width,
      height,
      channels: 4,
      background: { r: 80, g: 120, b: 180, alpha: 1 },
    },
  });
  return format === 'jpg'
    ? image.jpeg({ quality: 85 }).toBuffer()
    : image[format]().toBuffer();
}

function textChunk(key, value) {
  return createPngChunk('tEXt', Buffer.concat([
    Buffer.from(key, 'latin1'),
    Buffer.from([0]),
    Buffer.from(value, 'utf8'),
  ]));
}

function promptPng(key, value) {
  return Buffer.concat([
    PNG_SIGNATURE,
    createPngChunk('IHDR', Buffer.alloc(13)),
    textChunk(key, value),
    createPngChunk('IEND'),
  ]);
}

function comfyWorkflow() {
  return JSON.stringify({
    '1': {
      class_type: 'KSampler',
      inputs: { positive: ['2', 0], negative: ['3', 0] },
    },
    '2': {
      class_type: 'CLIPTextEncode',
      inputs: { text: 'portrait subject' },
    },
    '3': {
      class_type: 'CLIPTextEncode',
      inputs: { text: 'blurry' },
    },
  });
}

function sha256(buffer) {
  return createHash('sha256').update(buffer).digest('hex');
}

function snapshotTree(root) {
  const entries = [];
  function visit(directory, relativeDirectory) {
    for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
      const relativePath = relativeDirectory
        ? `${relativeDirectory}/${entry.name}`
        : entry.name;
      const absolutePath = path.join(directory, entry.name);
      const stats = fs.lstatSync(absolutePath);
      if (entry.isDirectory()) {
        entries.push(['directory', relativePath]);
        visit(absolutePath, relativePath);
      } else if (entry.isFile()) {
        entries.push([
          'file',
          relativePath,
          stats.size,
          stats.mtimeMs,
          sha256(fs.readFileSync(absolutePath)),
        ]);
      } else {
        entries.push(['other', relativePath, stats.mode]);
      }
    }
  }
  visit(root, '');
  return entries;
}

function snapshotDatabase(db) {
  return {
    assets: db.prepare('SELECT * FROM assets ORDER BY id').all(),
    releaseAssets: db.prepare('SELECT * FROM release_assets ORDER BY release_id, asset_id').all(),
  };
}

describe('asset processing planner', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let projectRepository;
  let assetRepository;
  let categoryRepository;
  let assetCategoryService;
  let projectService;
  let scopeService;
  let planner;
  let plannerDependencies;
  let project;
  let projectDir;
  let finalCategory;
  let wmCategory;
  let watermarkPath;
  let baseImage;
  let sharpInputs;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-planner-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    db = openDatabase(path.join(tmpDir, 'test.db'));
    runMigrations(db, MIGRATIONS_DIR);
    projectRepository = createProjectRepository(db);
    assetRepository = createAssetRepository(db);
    const generatedArtifactRepository = createGeneratedArtifactRepository(db);
    categoryRepository = createAssetCategoryRepository(db);
    assetCategoryService = createAssetCategoryService(categoryRepository);
    projectService = createProjectService(db, projectsRoot, {
      assetCategoryService,
      assetBrowserPreferenceRepository: createAssetBrowserPreferenceRepository(db),
      projectOptionCatalogueService: createTestProjectOptionCatalogueService(db),
    });
    project = projectService.create(projectInput());
    projectDir = resolveProjectDir(projectsRoot, project.project_dir);
    finalCategory = categoryRepository.listProjectCategories(project.id)
      .find((category) => category.directory_slug === 'final');
    wmCategory = categoryRepository.listProjectCategories(project.id)
      .find((category) => category.directory_slug === 'wm');
    baseImage = await imageBuffer();
    watermarkPath = path.join(tmpDir, 'trusted-watermark.png');
    fs.writeFileSync(watermarkPath, await sharp({
      create: {
        width: 12,
        height: 8,
        channels: 4,
        background: { r: 255, g: 255, b: 255, alpha: 1 },
      },
    }).png().toBuffer());
    scopeService = createAssetProcessingScopeService({ projectRepository, assetRepository });
    sharpInputs = [];
    const renameCapability = Object.freeze({});
    const assetActionService = createAssetActionService({
      projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
      projectRepository,
      assetRepository,
      assetCategoryRepository: categoryRepository,
      projectsRoot,
      projectOperationCoordinator: createProjectOperationCoordinator(),
      alreadyCoordinatedCapability: renameCapability,
    });
    plannerDependencies = {
      projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
      scopeService,
      projectRepository,
      assetRepository,
      generatedArtifactRepository,
      assetCategoryService,
      projectsRoot,
      watermarkPath,
      watermarkRoot: tmpDir,
      renamePlanner: assetActionService.createProcessingPlanner(renameCapability),
      sharpImplementation: (input, ...rest) => {
        sharpInputs.push(input);
        return sharp(input, ...rest);
      },
    };
    planner = createAssetProcessingPlanner(plannerDependencies);
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function writeAsset(relativePath, buffer = baseImage, mimeType = null) {
    const normalized = relativePath.replace(/\\/g, '/');
    const filename = path.posix.basename(normalized);
    const absolutePath = path.join(projectDir, ...normalized.split('/'));
    fs.mkdirSync(path.dirname(absolutePath), { recursive: true });
    fs.writeFileSync(absolutePath, buffer);
    const stats = fs.statSync(absolutePath);
    const extension = filename.slice(filename.lastIndexOf('.') + 1).toLowerCase();
    return assetRepository.upsert(project.id, normalized, {
      categoryId: normalized.toLowerCase().startsWith('final/') ? finalCategory.id : null,
      nestedPath: '',
      filename,
      extension,
      mimeType: mimeType || (extension === 'jpg' || extension === 'jpeg' ? 'image/jpeg' : `image/${extension}`),
      sizeBytes: stats.size,
      modifiedAt: stats.mtime.toISOString(),
    });
  }

  function addPublishedRelease(assetId) {
    const releaseId = db.prepare(`
      INSERT INTO releases (project_id, title, description, notes, planned_date,
                            published_date, patreon_url, archived_at)
      VALUES (?, 'Published', '', '', NULL, '2026-01-01', NULL, NULL)
      RETURNING id
    `).get(project.id).id;
    db.prepare(`
      INSERT INTO release_assets (release_id, asset_id, role, sort_order)
      VALUES (?, ?, 'attachment', 0)
    `).run(releaseId, assetId);
  }

  function setWatermarkProvenance(asset, source, mode, digest) {
    db.prepare(`
      UPDATE assets
      SET generated_by = 'watermark',
          generated_source_asset_id = ?,
          generated_source_relative_path = ?,
          generated_mode = ?,
          generated_variant = 'unresized',
          generated_output_sha256 = ?
      WHERE id = ?
    `).run(source.id, source.relative_path, mode, digest, asset.id);
  }

  it('plans selected Rename mappings in frozen asset order and preserves extensions', async () => {
    const first = writeAsset('Final/first.png');
    const second = writeAsset('second.jpg');

    const plan = await planner.planRename(project.id, {
      type: 'selected', assetIds: [second.id, first.id],
    }, {
      renames: [
        { assetId: String(first.id), basename: 'renamed-first' },
        { assetId: second.id, basename: 'renamed-second' },
      ],
    });

    expect(plan).toMatchObject({
      operation: 'rename',
      projectId: project.id,
      scope: { type: 'selected', assetIds: [second.id, first.id] },
      assetIds: [second.id, first.id],
      options: {
        renames: [
          { assetId: second.id, basename: 'renamed-second' },
          { assetId: first.id, basename: 'renamed-first' },
        ],
      },
      counts: { total: 2, eligible: 2, changed: 2, conflicts: 0 },
    });
    expect(plan.items.map((item) => item.plannedDestination)).toEqual([
      expect.objectContaining({ relativePath: 'renamed-second.jpg', filename: 'renamed-second.jpg', extension: 'jpg' }),
      expect.objectContaining({ relativePath: 'Final/renamed-first.png', filename: 'renamed-first.png', extension: 'png' }),
    ]);
  });

  it('skips supported WebM/MP4 videos in every image operation without decoding them, while Rename treats them as ordinary assets', async () => {
    const image = writeAsset('Final/still.png');
    const videoBytes = Buffer.from('not-an-image-video-bytes');
    const webm = writeAsset('Final/clip.webm', videoBytes, 'video/webm');
    const mp4 = writeAsset('Final/clip.mp4', videoBytes, 'video/mp4');
    const videoIds = [webm.id, mp4.id];
    const scope = { type: 'selected', assetIds: [image.id, ...videoIds] };
    const expectVideosSkipped = (plan) => {
      for (const assetId of videoIds) {
        expect(plan.items.find((item) => item.assetId === assetId)).toMatchObject({
          eligible: false,
          status: 'skipped',
          operationEligibility: 'unsupported',
          reasonCode: 'UNSUPPORTED_SOURCE_TYPE',
          plannedDestination: null,
        });
      }
    };

    const convert = await planner.planConvert(project.id, scope, { format: 'webp', originalHandling: 'keep' });
    expectVideosSkipped(convert);
    expect(convert.items.find((item) => item.assetId === image.id)).toMatchObject({ eligible: true, status: 'ready' });
    expect(convert.counts).toMatchObject({ total: 3, eligible: 1, skipped: 2 });

    const watermark = await planner.planWatermark(project.id, scope, {
      mode: 'patreon', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false,
    });
    expectVideosSkipped(watermark);
    expect(watermark.items.find((item) => item.assetId === image.id)).toMatchObject({ eligible: true });

    expectVideosSkipped(await planner.planWorkflowPromptEdit(project.id, scope, {
      positive: { rules: [{ type: 'append', text: ', detailed' }] },
      negative: { rules: [] },
    }));
    expectVideosSkipped(planner.planArchives(project.id, scope, { archiveFormat: '7z', makeCbz: false, setName: 'Set' }));

    // Video-only selections have no eligible image work at all.
    const videoOnly = await planner.planConvert(project.id, { type: 'selected', assetIds: videoIds }, {
      format: 'png', originalHandling: 'keep',
    });
    expectVideosSkipped(videoOnly);
    expect(videoOnly.counts).toMatchObject({ total: 2, eligible: 0, skipped: 2 });

    // The spy is live (the PNG was inspected), and no video bytes ever reached it.
    expect(sharpInputs.length).toBeGreaterThan(0);
    expect(sharpInputs.some((input) => Buffer.isBuffer(input) && input.equals(videoBytes))).toBe(false);
    expect(sharpInputs.some((input) => typeof input === 'string' && /\.(?:webm|mp4)$/i.test(input))).toBe(false);

    const rename = await planner.planRename(project.id, { type: 'selected', assetIds: videoIds }, {
      renames: [{ assetId: webm.id, basename: 'renamed-clip' }, { assetId: mp4.id, basename: 'renamed-clip' }],
    });
    expect(rename.counts).toMatchObject({ total: 2, eligible: 2, changed: 2, conflicts: 0 });
    expect(rename.items.map((item) => item.plannedDestination)).toEqual([
      expect.objectContaining({ relativePath: 'Final/renamed-clip.webm', extension: 'webm' }),
      expect.objectContaining({ relativePath: 'Final/renamed-clip.mp4', extension: 'mp4' }),
    ]);
  });

  it.each([
    ['missing mapping', [{ assetId: 0, basename: 'unused' }], 'RENAME_MAPPING_SCOPE_MISMATCH'],
    ['extra mapping', null, 'RENAME_MAPPING_SCOPE_MISMATCH'],
    ['duplicate mapping', 'duplicate', 'DUPLICATE_RENAME_MAPPING'],
  ])('rejects malformed Rename batch membership: %s', async (_label, mappingKind, code) => {
    const first = writeAsset('Final/member-one.png');
    const second = writeAsset('Final/member-two.png');
    let renames;
    if (mappingKind === null) {
      renames = [
        { assetId: first.id, basename: 'one' },
        { assetId: second.id, basename: 'two' },
        { assetId: 999999, basename: 'extra' },
      ];
    } else if (mappingKind === 'duplicate') {
      renames = [
        { assetId: first.id, basename: 'one' },
        { assetId: first.id, basename: 'again' },
      ];
    } else {
      renames = [{ assetId: first.id, basename: 'one' }];
    }

    await expect(planner.planRename(project.id, {
      type: 'selected', assetIds: [first.id, second.id],
    }, { renames })).rejects.toMatchObject({ code });
  });

  it('reports invalid, unchanged, case-only, indexed, filesystem, and intra-batch Rename conflicts', async () => {
    const invalid = writeAsset('Final/invalid.png');
    const unchanged = writeAsset('Final/same.png');
    const caseOnly = writeAsset('Final/Case.png');
    const indexed = writeAsset('Final/indexed-source.png');
    writeAsset('Final/indexed-target.png');
    const filesystem = writeAsset('Final/filesystem-source.png');
    fs.writeFileSync(path.join(projectDir, 'Final', 'filesystem-target.png'), baseImage);
    const collisionOne = writeAsset('Final/collision-one.png');
    const collisionTwo = writeAsset('Final/collision-two.png');
    const assets = [invalid, unchanged, caseOnly, indexed, filesystem, collisionOne, collisionTwo];

    const plan = await planner.planRename(project.id, {
      type: 'selected', assetIds: assets.map((asset) => asset.id),
    }, {
      renames: [
        { assetId: invalid.id, basename: 'bad/name' },
        { assetId: unchanged.id, basename: 'same' },
        { assetId: caseOnly.id, basename: 'case' },
        { assetId: indexed.id, basename: 'indexed-target' },
        { assetId: filesystem.id, basename: 'filesystem-target' },
        { assetId: collisionOne.id, basename: 'collision' },
        { assetId: collisionTwo.id, basename: 'collision' },
      ],
    });

    expect(plan.items.map((item) => [item.assetId, item.status, item.reasonCode])).toEqual([
      [invalid.id, 'error', 'INVALID_FILENAME'],
      [unchanged.id, 'error', 'UNCHANGED_LOCATION'],
      [caseOnly.id, 'error', 'CASE_ONLY_RENAME_UNSUPPORTED'],
      [indexed.id, 'conflict', 'DESTINATION_CONFLICT'],
      [filesystem.id, 'conflict', 'DESTINATION_CONFLICT'],
      [collisionOne.id, 'conflict', 'INTRA_BATCH_DESTINATION_CONFLICT'],
      [collisionTwo.id, 'conflict', 'INTRA_BATCH_DESTINATION_CONFLICT'],
    ]);
  });

  it('plans Convert across selected and directory scopes without mutation', async () => {
    const png = writeAsset('Final/render.png');
    const jpg = writeAsset('Final/photo.jpg');
    const bmp = writeAsset('Final/bitmap.bmp');
    const gif = writeAsset('Final/animation.gif');
    const nested = writeAsset('Final/nested/deep.webp');
    const unsupported = writeAsset('Final/readme.txt', Buffer.from('text'));
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const selectedPlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [png.id, jpg.id, bmp.id, gif.id, unsupported.id],
    }, { format: 'webp', originalHandling: 'keep' });
    const directoryPlan = await planner.planConvert(project.id, {
      type: 'directory',
      relativePath: 'Final',
      recursive: false,
    }, { format: 'webp', originalHandling: 'keep' });
    const recursivePlan = await planner.planConvert(project.id, {
      type: 'directory',
      relativePath: 'Final',
      recursive: true,
    }, { format: 'webp', originalHandling: 'keep' });

    expect(selectedPlan.operation).toBe('convert');
    expect(selectedPlan.assetIds).toEqual([png.id, jpg.id, bmp.id, gif.id, unsupported.id]);
    expect(selectedPlan.options.quality).toBe(85);
    expect(selectedPlan.counts).toMatchObject({ total: 5, eligible: 4, skipped: 1, changed: 4 });
    expect(selectedPlan.items.find((item) => item.assetId === unsupported.id)).toMatchObject({
      status: 'skipped',
      operationEligibility: 'unsupported',
      reasonCode: 'UNSUPPORTED_SOURCE_TYPE',
    });
    expect(selectedPlan.items.find((item) => item.assetId === png.id)).toMatchObject({
      status: 'ready',
      plannedDestination: {
        relativePath: 'Final/render.webp',
        action: 'create-output',
      },
    });
    expect(directoryPlan.assetIds).toEqual(directoryPlan.items.map((item) => item.assetId));
    expect(directoryPlan.items.map((item) => item.relativePath)).toEqual([
      'Final/animation.gif',
      'Final/bitmap.bmp',
      'Final/photo.jpg',
      'Final/readme.txt',
      'Final/render.png',
    ]);
    expect(recursivePlan.items.some((item) => item.assetId === nested.id)).toBe(true);
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
    expect(fs.readdirSync(projectDir).filter((name) => name.startsWith('.creatorcrate-') && name !== '.creatorcrate-owner')).toEqual([]);
  });

  it('plans Convert same-extension re-encode, move/delete guards, and collisions', async () => {
    const same = writeAsset('Final/in-place.png');
    const move = writeAsset('Final/move.png');
    const deleteSource = writeAsset('Final/protected.png');
    const collisionPng = writeAsset('Final/collision.png');
    const collisionJpg = writeAsset('Final/collision.jpg');
    writeAsset('Final/existing.webp');
    addPublishedRelease(deleteSource.id);

    const samePlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [same.id],
    }, { format: 'png', originalHandling: 'keep' });
    const blockedPlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [same.id],
    }, { format: 'png', originalHandling: 'move' });
    const movePlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [move.id],
    }, { format: 'webp', originalHandling: 'move' });
    const deletePlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [deleteSource.id],
    }, { format: 'webp', originalHandling: 'delete' });
    const collisionPlan = await planner.planConvert(project.id, {
      type: 'selected',
      assetIds: [collisionPng.id, collisionJpg.id],
    }, { format: 'webp', originalHandling: 'keep' });

    expect(samePlan.items[0]).toMatchObject({
      status: 'ready',
      plannedDestination: {
        relativePath: 'Final/in-place.png',
        action: 'reencode-in-place',
        sameExtension: true,
      },
    });
    expect(blockedPlan.items[0]).toMatchObject({ status: 'blocked', reasonCode: 'INVALID_ORIGINAL_HANDLING' });
    expect(movePlan.items[0]).toMatchObject({
      status: 'ready',
      sourceAction: { type: 'move', destinationRelativePath: 'Final/originals/move.png' },
    });
    expect(deletePlan.items[0]).toMatchObject({ status: 'blocked', reasonCode: 'PUBLISHED_RELEASE_PROTECTED' });
    expect(collisionPlan.items).toEqual(expect.arrayContaining([
      expect.objectContaining({ status: 'conflict', reasonCode: 'INTRA_PLAN_COLLISION' }),
      expect.objectContaining({ status: 'conflict', reasonCode: 'INTRA_PLAN_COLLISION' }),
    ]));
  });

  it('plans Workflow Prompt Editor changes, no-ops, missing metadata, and corrupt PNGs per item', async () => {
    const comfy = writeAsset('Final/comfy.png', promptPng('workflow', comfyWorkflow()));
    const parameters = writeAsset(
      'Final/a1111.png',
      promptPng('parameters', 'Positive prompt: sunset\nNegative prompt: blurry\nSteps: 20'),
    );
    const noWorkflow = writeAsset('Final/no-workflow.png', promptPng('comment', 'plain image'));
    const unchanged = writeAsset('Final/unchanged.png', promptPng('parameters', 'Positive prompt: sunset'));
    const corrupt = writeAsset('Final/corrupt.png', Buffer.from('not a png'));
    const jpg = writeAsset('Final/not-eligible.jpg');
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const plan = await planner.planWorkflowPromptEdit(project.id, {
      type: 'mixed',
      entries: [
        { type: 'asset', assetId: comfy.id },
        { type: 'directory', relativePath: 'Final', recursive: false },
      ],
    }, {
      positive: { rules: [{ type: 'replace', search: 'portrait', replacement: 'landscape' }] },
      negative: { rules: [{ type: 'append', text: ', low quality' }] },
    });
    const unchangedPlan = await planner.planWorkflowPromptEdit(project.id, {
      type: 'selected',
      assetIds: [unchanged.id],
    }, { positive: { rules: [{ type: 'replace', search: 'missing', replacement: 'still missing' }] } });

    expect(plan.operation).toBe('workflowPromptEdit');
    expect(plan.items.find((item) => item.assetId === comfy.id)).toMatchObject({
      status: 'ready',
      metadataKey: 'workflow',
      beforePositive: 'portrait subject',
      afterPositive: 'landscape subject',
      beforeNegative: 'blurry',
      afterNegative: 'blurry, low quality',
      positiveChanged: true,
      negativeChanged: true,
    });
    expect(plan.items.find((item) => item.assetId === parameters.id)).toMatchObject({
      status: 'ready',
      metadataKey: 'parameters',
      beforePositive: 'sunset',
      afterPositive: 'sunset',
      beforeNegative: 'blurry',
      afterNegative: 'blurry, low quality',
    });
    expect(plan.items.find((item) => item.assetId === noWorkflow.id)).toMatchObject({
      status: 'blocked',
      reasonCode: 'NO_WORKFLOW_METADATA',
    });
    expect(unchangedPlan.items[0]).toMatchObject({
      status: 'unchanged',
      reasonCode: 'NO_PROMPT_CHANGES',
      metadataKey: 'parameters',
    });
    expect(plan.items.find((item) => item.assetId === corrupt.id)).toMatchObject({
      status: 'error',
      reasonCode: 'MALFORMED_PNG',
    });
    expect(plan.items.find((item) => item.assetId === jpg.id)).toMatchObject({
      status: 'skipped',
      operationEligibility: 'unsupported',
      reasonCode: 'UNSUPPORTED_SOURCE_TYPE',
    });
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
    expect(fs.readdirSync(projectDir).filter((name) => name.startsWith('.creatorcrate-') && name !== '.creatorcrate-owner')).toEqual([]);
  });

  it('accepts all seeded Workflow presets through the planner execution entry point', async () => {
    const source = writeAsset('Final/preset-workflow.png', promptPng('workflow', comfyWorkflow()));
    const scaleMapService = createWatermarkScaleMapService({
      repository: createWatermarkScaleMapRepository(db),
    });
    const presetService = createProcessingPresetService({
      repository: createProcessingPresetRepository(db),
      scaleMapService,
    });
    presetService.seedReferencePresets();

    const plans = await Promise.all(presetService.listPresets({ operationType: 'workflow-prompt' }).map(async (preset) => {
      const resolved = presetService.resolvePresetForExecution(preset.id);
      return planner.planWorkflowPromptEdit(project.id, { type: 'selected', assetIds: [source.id] }, resolved.options);
    }));
    const benji = plans.find((plan) => plan.items[0].afterNegative === 'extra abs, blurry');

    expect(plans).toHaveLength(5);
    expect(plans).toEqual(expect.arrayContaining([
      expect.objectContaining({ operation: 'workflowPromptEdit' }),
    ]));
    expect(benji.items[0]).toMatchObject({ status: 'ready', afterNegative: 'extra abs, blurry' });
    await expect(planner.planWorkflowPromptEdit(project.id, { type: 'selected', assetIds: [source.id] }, {
      positive: [], negative: { rules: [] },
    })).rejects.toMatchObject({ code: 'INVALID_PROMPT_RULES' });
  });

  // A preset carries only the runtime Watermark selection. The planner reads that Watermark as
  // it is now for native processing, so a valid PNG replaced since the last Scan needs no rescan.
  it('plans a seeded Watermark preset with a valid PNG replaced since the last Scan', async () => {
    const source = writeAsset('Final/preset-watermark.png', await imageBuffer('png', 100, 60));
    const watermarkService = createWatermarkService({ repository: createWatermarkRepository(db), projectsRoot });
    watermarkService.ensureRoot();
    const watermarkFile = path.join(projectsRoot, 'watermarks', 'badge.png');
    fs.writeFileSync(watermarkFile, fs.readFileSync(watermarkPath));
    await watermarkService.scanWatermarks();
    const [{ id: watermarkId }] = watermarkService.listWatermarks();
    const presetService = createProcessingPresetService({ repository: createProcessingPresetRepository(db) });
    presetService.seedReferencePresets();
    const patreon = presetService.listPresets({ operationType: 'watermark' })
      .find(({ systemKey }) => systemKey === 'watermark-patreon');
    const presetOptions = () => presetService.resolvePresetForExecution(patreon.id, { watermarkId }).options;
    const scope = { type: 'selected', assetIds: [source.id] };
    const nativePlanner = createAssetProcessingPlanner({ ...plannerDependencies, nativeWatermark: true, watermarkService });
    const legacyPlanner = createAssetProcessingPlanner({ ...plannerDependencies, watermarkService });

    fs.writeFileSync(watermarkFile, await imageBuffer('png', 10, 6));
    expect(presetOptions()).toMatchObject({ mode: 'patreon', watermarkId });
    expect((await nativePlanner.planWatermark(project.id, scope, presetOptions())).items[0])
      .toMatchObject({ assetId: source.id, status: 'ready' });
    expect(await nativePlanner.renderWatermarkPreview(project.id, scope, presetOptions()))
      .toMatchObject({ eligibleCount: 1 });
    // Legacy processing keeps requiring the digest its last Scan recorded.
    await expect(legacyPlanner.planWatermark(project.id, scope, presetOptions()))
      .rejects.toMatchObject({ code: 'WATERMARK_RESOURCE_TAMPERED' });

    // The planner refuses a selected Watermark that is not a PNG or is missing.
    fs.writeFileSync(watermarkFile, 'GIF89a not a PNG');
    await expect(nativePlanner.renderWatermarkPreview(project.id, scope, presetOptions()))
      .rejects.toMatchObject({ code: 'WATERMARK_FILE_INVALID' });
    fs.rmSync(watermarkFile);
    await expect(nativePlanner.planWatermark(project.id, scope, presetOptions()))
      .rejects.toMatchObject({ code: 'WATERMARK_FILE_INVALID' });
  });

  it('plans Watermark outputs, ownership, deletion protection, and geometry without writing', async () => {
    const patreon = writeAsset('Final/patreon.png', await imageBuffer('png', 100, 60));
    const social = writeAsset('Final/social.png', await imageBuffer('png', 100, 60));
    const unsupported = writeAsset('Final/source.txt', Buffer.from('not an image'));
    const safeSource = writeAsset('Final/safe.png');
    const safeOutputBuffer = await imageBuffer();
    const safeOutput = writeAsset('wm/safe_wm.png', safeOutputBuffer);
    db.prepare('UPDATE assets SET category_id = ?, nested_path = ? WHERE id = ?').run(wmCategory.id, '', safeOutput.id);
    setWatermarkProvenance(safeOutput, safeSource, 'patreon', sha256(safeOutputBuffer));
    const missingSource = writeAsset('Final/missing-generated.png');
    const missingOutput = assetRepository.upsert(project.id, 'wm/missing-generated_wm.png', {
      categoryId: wmCategory.id,
      nestedPath: '',
      filename: 'missing-generated_wm.png',
      extension: 'png',
      mimeType: 'image/png',
      sizeBytes: 0,
      modifiedAt: null,
    });
    setWatermarkProvenance(missingOutput, missingSource, 'patreon', 'a'.repeat(64));
    const malformedSource = writeAsset('Final/malformed.png');
    const malformedOutput = writeAsset('wm/malformed_wm.png');
    db.prepare('UPDATE assets SET category_id = ?, nested_path = ? WHERE id = ?').run(wmCategory.id, '', malformedOutput.id);
    setWatermarkProvenance(malformedOutput, malformedSource, 'patreon', 'not-a-sha256');
    const protectedSource = writeAsset('Final/protected-watermark.png');
    addPublishedRelease(protectedSource.id);
    const foreignSource = writeAsset('Final/foreign.png');
    const foreignDestinationPath = path.join(projectDir, 'wm', 'foreign_wm.png');
    fs.mkdirSync(path.dirname(foreignDestinationPath), { recursive: true });
    fs.writeFileSync(foreignDestinationPath, await imageBuffer());
    const collisionPng = writeAsset('Final/collision.png');
    const collisionJpg = writeAsset('Final/collision.jpg');

    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);
    const patreonPlan = await planner.planWatermark(project.id, {
      type: 'selected',
      assetIds: [patreon.id, unsupported.id, safeSource.id, missingSource.id, malformedSource.id],
    }, { mode: 'patreon', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false });
    const socialPlan = await planner.planWatermark(project.id, {
      type: 'selected',
      assetIds: [social.id, protectedSource.id],
    }, { mode: 'social', primaryFormat: null, secondaryFormat: null, resizedFormat: 'png' });
    const foreignPlan = await planner.planWatermark(project.id, {
      type: 'selected',
      assetIds: [foreignSource.id],
    }, { mode: 'patreon', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false });
    const collisionPlan = await planner.planWatermark(project.id, {
      type: 'selected',
      assetIds: [collisionPng.id, collisionJpg.id],
    }, { mode: 'social', primaryFormat: null, secondaryFormat: null, resizedFormat: 'png', deleteSource: false });
    await expect(planner.planWatermark(project.id, {
      type: 'selected', assetIds: [patreon.id],
    }, { mode: 'patreon', outputCategorySlug: 'missing-category' }))
      .rejects.toMatchObject({ code: 'OUTPUT_CATEGORY_NOT_FOUND' });
    await expect(planner.planWatermark(project.id, {
      type: 'selected', assetIds: [patreon.id],
    }, { mode: 'patreon', outputCategorySlug: '../outside' }))
      .rejects.toMatchObject({ code: 'INVALID_OUTPUT_CATEGORY' });

    expect(patreonPlan.items.find((item) => item.assetId === patreon.id)).toMatchObject({
      status: 'ready',
      plannedDestination: {
        relativePath: 'wm/patreon_wm.png',
        existsInIndex: false,
        existsOnFilesystem: false,
      },
      sourceAction: { type: 'keep' },
      geometry: {
        output: { width: 100, height: 60 },
        geometry: {
          sourceDimensions: { width: 100, height: 60 },
          compositeDimensions: { width: 100, height: 60 },
          effectiveScale: 0.1,
          scaleBasis: 'window',
          scaleBasisPixels: 60,
        },
      },
    });
    // Matching metadata and hash with legacy NULL provenance is not replaceable (Apply
    // refuses it), so Preview reports the same permanent blocker.
    expect(patreonPlan.items.find((item) => item.assetId === safeSource.id)).toMatchObject({
      status: 'conflict',
      reasonCode: 'FOREIGN_DESTINATION',
    });
    expect(patreonPlan.items.find((item) => item.assetId === missingSource.id)).toMatchObject({
      status: 'ready',
      destinationOwnership: 'missing-generated-destination',
    });
    expect(patreonPlan.items.find((item) => item.assetId === malformedSource.id)).toMatchObject({
      status: 'conflict',
      reasonCode: 'MALFORMED_PROVENANCE',
    });
    expect(patreonPlan.items.find((item) => item.assetId === unsupported.id)).toMatchObject({
      status: 'skipped',
      operationEligibility: 'unsupported',
      reasonCode: 'UNSUPPORTED_SOURCE_TYPE',
    });
    expect(socialPlan.items.find((item) => item.assetId === social.id)).toMatchObject({
      status: 'ready',
      sourceAction: { type: 'delete', destructive: true },
      plannedDestination: { relativePath: 'wm-lq/social_lq_wm.png' },
    });
    expect(socialPlan.items.find((item) => item.assetId === protectedSource.id)).toMatchObject({
      status: 'blocked',
      reasonCode: 'PUBLISHED_RELEASE_PROTECTED',
    });
    expect(foreignPlan.items[0]).toMatchObject({
      status: 'conflict',
      reasonCode: 'DESTINATION_EXISTS',
    });
    expect(collisionPlan.items).toEqual(expect.arrayContaining([
      expect.objectContaining({ status: 'conflict', reasonCode: 'INTRA_PLAN_COLLISION' }),
      expect.objectContaining({ status: 'conflict', reasonCode: 'INTRA_PLAN_COLLISION' }),
    ]));
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
    expect(fs.readdirSync(projectDir).filter((name) => name.startsWith('.creatorcrate-') && name !== '.creatorcrate-owner')).toEqual([]);
  });

  describe('generated-output replacement provenance', () => {
    const UNSAFE_REPLACE_REASON = 'CreatorCrate cannot safely replace the existing watermark output.';

    function provenanceOf(absolutePath, { birthtimeNs } = {}) {
      const stats = fs.lstatSync(absolutePath, { bigint: true });
      return `v1:${stats.dev}:${stats.ino}:${birthtimeNs ?? stats.birthtimeNs}`;
    }

    // Same bytes, separate filesystem object: the replacement exists before the original
    // is removed, so it cannot reuse the original's identity.
    function replaceWithSameBytes(absolutePath) {
      const replacementPath = `${absolutePath}.replacement`;
      fs.writeFileSync(replacementPath, fs.readFileSync(absolutePath));
      fs.unlinkSync(absolutePath);
      fs.renameSync(replacementPath, absolutePath);
    }

    function hasDurableBirthtime(absolutePath) {
      return fs.lstatSync(absolutePath, { bigint: true }).birthtimeNs > 0n;
    }

    async function writeOwnedWatermarkOutput(name) {
      const source = writeAsset(`Final/${name}.png`);
      const buffer = await imageBuffer();
      const output = writeAsset(`wm/${name}_wm.png`, buffer);
      db.prepare('UPDATE assets SET category_id = ?, nested_path = ? WHERE id = ?').run(wmCategory.id, '', output.id);
      setWatermarkProvenance(output, source, 'patreon', sha256(buffer));
      const absolutePath = path.join(projectDir, 'wm', `${name}_wm.png`);
      const setOutputProvenance = (value) => db.prepare(
        'UPDATE assets SET generated_output_provenance = ? WHERE id = ?',
      ).run(value, output.id);
      return { source, absolutePath, setOutputProvenance };
    }

    function planWatermarkOutputs(assetIds) {
      return planner.planWatermark(project.id, { type: 'selected', assetIds }, {
        mode: 'patreon', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false,
      });
    }

    function expectUnsafeReplacement(item) {
      expect(item).toMatchObject({
        status: 'conflict',
        reasonCode: 'FOREIGN_DESTINATION',
        reason: UNSAFE_REPLACE_REASON,
      });
      expect(item).not.toHaveProperty('destinationOwnership');
      expect(item.plannedDestinations).toEqual([
        expect.objectContaining({ status: 'conflict', reasonCode: 'FOREIGN_DESTINATION' }),
      ]);
    }

    // Host-independent: NULL and zero-birth-time provenance never prove ownership, so
    // these blockers must hold even where the filesystem reports no birth time.
    it('blocks Watermark replacement when the output has NULL or zero-birthtime provenance', async () => {
      const legacy = await writeOwnedWatermarkOutput('legacy');
      const zeroBirth = await writeOwnedWatermarkOutput('zero-birth');
      const absent = writeAsset('Final/absent.png');
      zeroBirth.setOutputProvenance(provenanceOf(zeroBirth.absolutePath, { birthtimeNs: 0n }));

      const beforeTree = snapshotTree(projectDir);
      const beforeDatabase = snapshotDatabase(db);
      const plan = await planWatermarkOutputs([legacy.source.id, zeroBirth.source.id, absent.id]);
      const itemFor = (source) => plan.items.find((item) => item.assetId === source.id);

      expectUnsafeReplacement(itemFor(legacy.source));
      expectUnsafeReplacement(itemFor(zeroBirth.source));
      expect(itemFor(absent)).toMatchObject({
        status: 'ready',
        destinationOwnership: 'new-destination',
        plannedDestination: { existsInIndex: false, existsOnFilesystem: false },
      });
      // Preview never records or upgrades provenance from the current path.
      expect(snapshotTree(projectDir)).toEqual(beforeTree);
      expect(snapshotDatabase(db)).toEqual(beforeDatabase);
      expect(db.prepare('SELECT generated_output_provenance FROM assets WHERE relative_path = ?')
        .pluck().get('wm/legacy_wm.png')).toBeNull();
    });

    // A valid tuple can only be recorded from a host that reports a durable birth time.
    it('replaces only the provenance-recorded Watermark output object', async (ctx) => {
      const owned = await writeOwnedWatermarkOutput('owned');
      const substituted = await writeOwnedWatermarkOutput('substituted');
      if (!hasDurableBirthtime(owned.absolutePath)) ctx.skip();
      owned.setOutputProvenance(provenanceOf(owned.absolutePath));
      substituted.setOutputProvenance(provenanceOf(substituted.absolutePath));
      replaceWithSameBytes(substituted.absolutePath);

      const beforeTree = snapshotTree(projectDir);
      const beforeDatabase = snapshotDatabase(db);
      const plan = await planWatermarkOutputs([owned.source.id, substituted.source.id]);
      const itemFor = (source) => plan.items.find((item) => item.assetId === source.id);

      expectUnsafeReplacement(itemFor(substituted.source));
      expect(itemFor(owned.source)).toMatchObject({
        status: 'ready',
        destinationOwnership: 'creatorcrate-owned-overwrite',
        plannedDestinations: [expect.objectContaining({ status: 'planned', reasonCode: null })],
      });
      expect(snapshotTree(projectDir)).toEqual(beforeTree);
      expect(snapshotDatabase(db)).toEqual(beforeDatabase);
    });

    // Native Watermark execution reads the managed Watermark as it is now and verifies a
    // replaced output's recorded digest once, when it runs; Preview plans for exactly that and
    // reports the workflows native processing does not perform yet.
    it('plans native Watermark replacement without hashing or durable provenance', async () => {
      const watermarkReads = [];
      const watermarkService = {
        resolveForProcessing() { throw new Error('native Preview reads the current Watermark'); },
        readForNativePreview(id) {
          watermarkReads.push(id);
          return { watermark: { id }, bytes: fs.readFileSync(watermarkPath) };
        },
      };
      const nativePlanner = createAssetProcessingPlanner({
        ...plannerDependencies, nativeWatermark: true, watermarkService,
      });
      const owned = await writeOwnedWatermarkOutput('native');
      db.prepare(`INSERT INTO watermarks (id, display_name, storage_key, sha256, width, height)
        VALUES (1, 'native', 'wm-native.png', ?, 12, 8)`).run('a'.repeat(64));
      db.prepare("UPDATE assets SET generated_watermark_id = 1 WHERE relative_path = 'wm/native_wm.png'").run();
      const options = {
        mode: 'patreon', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null,
        deleteSource: false, watermarkId: 1,
      };
      const plannerReads = [];
      const plan = async (overrides = {}) => {
        const readFileSync = vi.spyOn(fs, 'readFileSync');
        try {
          return await nativePlanner.planWatermark(project.id, { type: 'selected', assetIds: [owned.source.id] }, {
            ...options, ...overrides,
          });
        } finally {
          plannerReads.push(...readFileSync.mock.calls.map(([file]) => file));
          readFileSync.mockRestore();
        }
      };

      // NULL provenance and an unread incumbent: replaceable, its digest verified when it runs.
      const ready = await plan();
      expect(ready.items[0]).toMatchObject({ status: 'ready', destinationOwnership: 'creatorcrate-owned-overwrite' });
      expect(ready.operationBlockers).toEqual([]);
      expect(watermarkReads).toEqual([1]);
      expect(plannerReads).not.toContain(owned.absolutePath);

      // A recorded size that differs is refused without reading the file.
      fs.appendFileSync(owned.absolutePath, 'x');
      expect((await plan()).items[0]).toMatchObject({ status: 'conflict', reasonCode: 'FOREIGN_DESTINATION' });
      expect(plannerReads).not.toContain(owned.absolutePath);

      // Source removal and Watermark archives are reported, never silently ignored.
      const blocked = await plan({ deleteSource: true, makeArchives: true });
      expect(blocked.operationBlockers.map((blocker) => blocker.code))
        .toEqual(['NATIVE_SOURCE_REMOVAL_UNAVAILABLE', 'NATIVE_WATERMARK_ARCHIVES_UNAVAILABLE']);
      expect(blocked.archives).toEqual([]);
    });

    async function planArchiveReplacement(generatedBy, planFor) {
      const initial = await planFor();
      const target = initial.archives[0];
      expect(target).toMatchObject({ status: 'ready', ownership: 'new-artifact' });
      const absolutePath = path.join(projectDir, ...target.relativePath.split('/'));
      fs.mkdirSync(path.dirname(absolutePath), { recursive: true });
      const bytes = Buffer.from(`previous ${target.kind} archive`);
      fs.writeFileSync(absolutePath, bytes);
      const artifactId = Number(db.prepare(`
        INSERT INTO generated_artifacts (project_id, relative_path, kind, generated_by, sha256, size_bytes)
        VALUES (?, ?, ?, ?, ?, ?)
      `).run(project.id, target.relativePath, target.kind, generatedBy, sha256(bytes), bytes.length).lastInsertRowid);
      const setOutputProvenance = (value) => db.prepare(
        'UPDATE generated_artifacts SET output_provenance = ? WHERE id = ?',
      ).run(value, artifactId);
      // Returns the whole plan: an archive conflict must also block the operation.
      const planTarget = async () => {
        const beforeTree = snapshotTree(projectDir);
        const beforeArtifacts = db.prepare('SELECT * FROM generated_artifacts ORDER BY id').all();
        const plan = await planFor();
        expect(snapshotTree(projectDir)).toEqual(beforeTree);
        expect(db.prepare('SELECT * FROM generated_artifacts ORDER BY id').all()).toEqual(beforeArtifacts);
        return { plan, archive: plan.archives.find((archive) => archive.relativePath === target.relativePath) };
      };
      return { absolutePath, relativePath: target.relativePath, setOutputProvenance, planTarget };
    }

    const BLOCKED_ARCHIVE = { status: 'conflict', reasonCode: 'ARCHIVE_DESTINATION_CONFLICT', ownership: 'invalid-provenance' };

    function expectArchiveBlocked({ plan, archive }, relativePath, blockerReason) {
      expect(archive).toMatchObject(BLOCKED_ARCHIVE);
      expect(plan.operationBlockers).toEqual([expect.objectContaining({
        code: 'ARCHIVE_DESTINATION_CONFLICT',
        reason: blockerReason(relativePath),
        relativePath,
      })]);
    }

    // Host-independent: the stored tuples are synthetic, so no durable birth time is needed.
    async function expectArchiveReplacementBlockedWithoutDurableProvenance(generatedBy, planFor, blockerReason) {
      const { absolutePath, relativePath, setOutputProvenance, planTarget } = await planArchiveReplacement(generatedBy, planFor);

      // Legacy NULL provenance: row and hash match, but the object is unproven.
      expectArchiveBlocked(await planTarget(), relativePath, blockerReason);

      // Zero birth time is never a durable discriminator.
      setOutputProvenance(provenanceOf(absolutePath, { birthtimeNs: 0n }));
      expectArchiveBlocked(await planTarget(), relativePath, blockerReason);
    }

    // A valid tuple can only be recorded from a host that reports a durable birth time.
    async function expectArchiveReplacementRequiresRecordedObject(ctx, generatedBy, planFor, blockerReason) {
      const { absolutePath, relativePath, setOutputProvenance, planTarget } = await planArchiveReplacement(generatedBy, planFor);
      if (!hasDurableBirthtime(absolutePath)) ctx.skip();

      // The exact provenance-recorded object may be replaced.
      setOutputProvenance(provenanceOf(absolutePath));
      const ready = await planTarget();
      expect(ready.archive).toMatchObject({ status: 'ready', reasonCode: null, ownership: 'creatorcrate-owned-replace' });
      expect(ready.plan.operationBlockers).toEqual([]);

      // A same-byte substitute is a different object.
      replaceWithSameBytes(absolutePath);
      expectArchiveBlocked(await planTarget(), relativePath, blockerReason);
    }

    const archiveCases = [
      {
        label: 'Watermark archive',
        generatedBy: 'watermark',
        blockerReason: () => 'CreatorCrate cannot safely replace the existing generated archive.',
        planFor: () => {
          const source = writeAsset('Final/archive-source.png');
          return () => planner.planWatermark(project.id, { type: 'selected', assetIds: [source.id] }, {
            mode: 'custom', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false,
            makeArchives: true, replaceExistingArchives: true, setName: 'Provenance Set',
          });
        },
      },
      {
        label: 'Archives',
        generatedBy: 'archives',
        blockerReason: (relativePath) => `The planned archive ${relativePath} cannot be safely applied.`,
        planFor: () => {
          const source = writeAsset('Final/archives-source.png');
          return () => planner.planArchives(project.id, { type: 'selected', assetIds: [source.id] }, {
            makeArchives: true, replaceExistingArchives: true, setName: 'Provenance Archives',
          });
        },
      },
    ];

    // Native execution verifies the recorded digest once, when it runs: its planning reads
    // no incumbent content and needs no recorded filesystem identity.
    it('plans native Archive replacement without hashing or durable provenance', async () => {
      const nativePlanner = createAssetProcessingPlanner({ ...plannerDependencies, nativeArchiveReplacement: true });
      const source = writeAsset('Final/native-source.png');
      const mode = { planner: nativePlanner, replaceExistingArchives: true };
      // Files the planner itself reads (planTarget's own tree snapshots excluded).
      const plannerReads = [];
      const { absolutePath, relativePath, planTarget } = await planArchiveReplacement('archives', () => {
        const readFileSync = vi.spyOn(fs, 'readFileSync');
        try {
          return mode.planner.planArchives(project.id, { type: 'selected', assetIds: [source.id] }, {
            makeArchives: true, replaceExistingArchives: mode.replaceExistingArchives, setName: 'Native Archives',
          });
        } finally {
          plannerReads.push(...readFileSync.mock.calls.map(([file]) => file));
          readFileSync.mockRestore();
        }
      });
      const conflict = (ownership) => ({ status: 'conflict', reasonCode: 'ARCHIVE_DESTINATION_CONFLICT', ownership });

      // NULL provenance, recorded size.
      const ready = await planTarget();
      expect(ready.archive).toMatchObject({ status: 'ready', reasonCode: null, ownership: 'creatorcrate-owned-replace' });
      expect(ready.plan.operationBlockers).toEqual([]);

      mode.replaceExistingArchives = false;
      expect((await planTarget()).archive).toMatchObject(conflict('replace-disabled'));
      mode.replaceExistingArchives = true;

      fs.appendFileSync(absolutePath, 'x');
      const resized = await planTarget();
      expect(resized.archive).toMatchObject(conflict('externally-replaced'));
      expect(resized.plan.operationBlockers).toEqual([expect.objectContaining({ relativePath })]);
      expect(plannerReads).not.toContain(absolutePath);

      // The default planner keeps the legacy hash and durable provenance requirements.
      mode.planner = planner;
      expect((await planTarget()).archive).toMatchObject(conflict('externally-replaced'));
      expect(plannerReads).toContain(absolutePath);
    });

    for (const { label, generatedBy, blockerReason, planFor } of archiveCases) {
      it(`blocks ${label} replacement when the archive has NULL or zero-birthtime provenance`, async () => {
        await expectArchiveReplacementBlockedWithoutDurableProvenance(generatedBy, planFor(), blockerReason);
      });

      it(`replaces only the provenance-recorded ${label} object`, async (ctx) => {
        await expectArchiveReplacementRequiresRecordedObject(ctx, generatedBy, planFor(), blockerReason);
      });
    }
  });

  it('previews ZIP and CBZ artifacts without writing them and reports resized-only blockers', async () => {
    const source = writeAsset('Final/sub/archive.png');
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const plan = await planner.planWatermark(project.id, {
      type: 'selected', assetIds: [source.id],
    }, {
      mode: 'custom', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false,
      makeArchives: true, makeCbz: true, setName: 'Preview Set',
    });
    expect(plan.archives).toEqual(expect.arrayContaining([
      expect.objectContaining({ relativePath: 'Preview Set_jpg_q80.zip', entryCount: 1, variants: ['unresized'], status: 'ready' }),
      expect.objectContaining({ relativePath: 'Preview Set_webp_q90.zip', entryCount: 1, variants: ['unresized'], status: 'ready' }),
      expect.objectContaining({ relativePath: 'Preview Set_jpg_q85.cbz', entryCount: 1, format: 'cbz', status: 'ready' }),
    ]));
    const sevenPlan = await planner.planWatermark(project.id, {
      type: 'selected', assetIds: [source.id],
    }, {
      mode: 'custom', primaryFormat: 'png', secondaryFormat: null, resizedFormat: null, deleteSource: false,
      makeArchives: true, makeCbz: true, archiveFormat: '7z', setName: 'Preview 7z',
    });
    expect(sevenPlan.archives).toEqual(expect.arrayContaining([
      expect.objectContaining({ relativePath: 'Preview 7z_jpg_q80.7z', format: '7z', entryCount: 1, status: 'ready' }),
      expect.objectContaining({ relativePath: 'Preview 7z_webp_q90.7z', format: '7z', entryCount: 1, status: 'ready' }),
      expect.objectContaining({ relativePath: 'Preview 7z_jpg_q85.cbz', format: 'cbz', entryCount: 1, status: 'ready' }),
    ]));

    const blocked = await planner.planWatermark(project.id, {
      type: 'selected', assetIds: [source.id],
    }, {
      mode: 'custom', primaryFormat: null, secondaryFormat: null, resizedFormat: 'png', deleteSource: true,
      maxDimension: 20, makeArchives: true,
    });
    expect(blocked.operationBlockers).toEqual(expect.arrayContaining([
      expect.objectContaining({ code: 'RESIZED_ONLY_ARCHIVE_BLOCKED', preventsSourceDeletion: true }),
    ]));
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
  });

  it('renders the first canonical Watermark source in memory with the primary resized variant', async () => {
    const first = writeAsset('Final/a-first.png', await imageBuffer('png', 100, 60));
    const second = writeAsset('Final/b-second.png', await imageBuffer('png', 100, 60));
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const preview = await planner.renderWatermarkPreview(project.id, {
      type: 'selected', assetIds: [second.id, first.id],
    }, {
      mode: 'custom', primaryFormat: null, secondaryFormat: null, resizedFormat: 'png', maxDimension: 40, deleteSource: false,
    });

    expect(preview).toMatchObject({
      filename: 'b-second.png', eligibleCount: 2, variant: 'resized', contentType: 'image/png', width: 40, height: 24,
    });
    expect(preview.buffer).toBeInstanceOf(Buffer);
    expect(preview.buffer.equals(baseImage)).toBe(false);
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
  });

  it('prepares the Watermark for plan and Preview with the normalized trimWatermark option', async () => {
    const source = writeAsset('Final/trim-margins.png', await imageBuffer('png', 100, 60));
    // A 10x10 visible square inside a 40x10 canvas: trimming changes the aspect ratio.
    fs.writeFileSync(watermarkPath, await sharp({
      create: { width: 10, height: 10, channels: 4, background: { r: 255, g: 255, b: 255, alpha: 1 } },
    }).extend({ left: 15, right: 15, background: { r: 0, g: 0, b: 0, alpha: 0 } }).png().toBuffer());
    const scope = { type: 'selected', assetIds: [source.id] };
    const options = { mode: 'custom', outputFormat: 'png', deleteSource: false, fixedWatermarkWidthPx: 20 };
    const plannedWatermark = async (extra) => {
      const plan = await planner.planWatermark(project.id, scope, { ...options, ...extra });
      const { width, height } = plan.items[0].geometry.watermark;
      return { width, height };
    };

    expect(await plannedWatermark({})).toEqual({ width: 20, height: 20 });
    expect(await plannedWatermark({ trimWatermark: true })).toEqual({ width: 20, height: 20 });
    expect(await plannedWatermark({ trimWatermark: false })).toEqual({ width: 20, height: 5 });

    const trimmedPreview = await planner.renderWatermarkPreview(project.id, scope, { ...options, trimWatermark: true });
    const untrimmedPreview = await planner.renderWatermarkPreview(project.id, scope, { ...options, trimWatermark: false });
    expect(trimmedPreview).toMatchObject({ width: 100, height: 60 });
    expect(untrimmedPreview).toMatchObject({ width: 100, height: 60 });
    expect(untrimmedPreview.buffer.equals(trimmedPreview.buffer)).toBe(false);
  });

  it('uses the canonical scale map for plan geometry and ignores a historical request ID', async () => {
    const source = writeAsset('Final/managed-scale.png', await imageBuffer('png', 100, 60));
    const scaleMapRepository = createWatermarkScaleMapRepository(db);
    const scaleMapService = createWatermarkScaleMapService({ repository: scaleMapRepository });
    const canonicalId = Number(db.prepare(`
      INSERT INTO watermark_scale_maps (display_name, system_key, definition_json)
      VALUES ('Reference', 'reference-watermark-scale-map', '{"100x60":0.35,"default":0.1}')
    `).run().lastInsertRowid);
    const historicalId = Number(db.prepare(`
      INSERT INTO watermark_scale_maps (display_name, definition_json)
      VALUES ('Historical map', '{"100x60":0.9,"default":0.1}')
    `).run().lastInsertRowid);
    const managedPlanner = createAssetProcessingPlanner({
      projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
      scopeService, projectRepository, assetRepository, assetCategoryService, projectsRoot,
      watermarkPath, watermarkRoot: tmpDir, scaleMapService,
    });
    const beforeTree = snapshotTree(projectDir);
    const beforeDatabase = snapshotDatabase(db);

    const canonicalRequest = await managedPlanner.planWatermark(project.id, { type: 'selected', assetIds: [source.id] }, {
      mode: 'custom', outputFormat: 'png', deleteSource: false, scaleMapId: canonicalId,
    });
    const historicalRequest = await managedPlanner.planWatermark(project.id, { type: 'selected', assetIds: [source.id] }, {
      mode: 'custom', outputFormat: 'png', deleteSource: false, scaleMapId: historicalId,
    });

    expect(canonicalRequest).not.toHaveProperty('scaleMap');
    expect(canonicalRequest.items[0].geometry.watermark.scale).toBe(0.35);
    expect(historicalRequest.items[0].geometry.watermark.scale).toBe(0.35);
    expect(scaleMapRepository.findById(historicalId).definition_json).toBe('{"100x60":0.9,"default":0.1}');
    expect(snapshotTree(projectDir)).toEqual(beforeTree);
    expect(snapshotDatabase(db)).toEqual(beforeDatabase);
  });
});
