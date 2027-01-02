/**
 * The jobs of Archive, Watermark, Convert and Workflow Prompt as CreatorCrate
 * Core is asked for them (src/native/processing-client.js `submit`): what each
 * is submitted as, and the specification it is delivered with. Core alone
 * changes the project's files and the database, and decides every fact named
 * here again under the claims of the paths it concerns; nothing here writes
 * either, and there is no other implementation to fall back to.
 *
 * The selection and the options are checked as a job is asked for, and its
 * project's ownership token is read then. Its `plan`, called once Core selected
 * the job, describes the operation from what is recorded and in the project
 * now, with the rules a Preview uses, so nothing already known to be ineligible
 * is rendered. What it throws refuses the job before it began. Every job is
 * presented by the report Core publishes of it; `planned` tells its page the
 * few facts of the request a report does not count.
 */
import fs from 'node:fs';
import path from 'node:path';
import { CatalogueReadError } from '../native/catalogue-client.js';
import { refusesAuthority } from '../native/request-authority.js';
import { resolveContainedAssetPath } from '../storage/asset-file.js';
import { deriveExtensionFromFilename } from './asset-metadata.js';
import { classifyAssetPath } from './asset-path-classification.js';
import {
  ARCHIVE_SOURCE_IMAGE_EXTENSIONS,
  ARCHIVES_GENERATED_BY,
  ArchiveProcessingError,
  deriveArchivePlans,
  normalizeArchiveOptions,
  replaceExtension,
} from './archive-processing.js';
import {
  AssetProcessingError,
  isSupportedConversionSource,
  normalizeConversionOptions,
  normalizeRelativePath,
  pathKey,
  WATERMARK_SOURCE_IMAGE_EXTENSIONS,
} from './asset-processing-contracts.js';
import { generatedOutputSizeMismatch, isOwnedWatermarkDestination, isValidGeneratedOutputSha256 } from './asset-processing-shared.js';
import { createProjectDirectoryOwnershipVerifier } from './project-directory-ownership.js';
import { isProjectArchived } from './project-state.js';
import { WATERMARK_ARCHIVE_KINDS, WatermarkArchiveError, deriveWatermarkArchivePlans } from './watermark-archive.js';
import {
  WATERMARK_WINDOW_SCALE_MAP,
  WatermarkEngineError,
  deriveWatermarkOutputPlan,
  normalizeWatermarkOptions,
  resolveWatermarkOutputCategory,
} from './watermark-engine.js';
import { normalizeOrUsePromptEditOptions } from './workflow-prompt-editor.js';

const WATERMARK_GENERATED_BY = 'watermark';
// The registration context versions of the operations planned here. Core
// registers their rounds itself, under the authorization it admitted (native
// `generated::Authorization`).
const ARCHIVES_VERSION = 2;
const WATERMARK_VERSION = 2;
const COMIC_EXTENSIONS = new Set(['cbz', 'cbr', 'cb7']);

const isPositiveSafeInteger = (value) => Number.isSafeInteger(value) && value > 0;
const isPresent = (asset) => asset?.is_present === 1 || asset?.is_present === true;
const refusal = (message, code, cause) => new AssetProcessingError(message, { code, cause });

function assertSelection(projectId, assetIds) {
  if (!isPositiveSafeInteger(projectId)) throw refusal('projectId must be a positive integer.', 'INVALID_PROJECT_ID');
  if (!Array.isArray(assetIds)) throw refusal('assetIds must be an array.', 'INVALID_ASSET_SELECTION');
  if (assetIds.length === 0) throw refusal('No assets selected.', 'NO_ASSETS_SELECTED');
  const seen = new Set();
  for (const assetId of assetIds) {
    if (!isPositiveSafeInteger(assetId)) throw refusal('assetIds must contain only positive integer IDs.', 'INVALID_ASSET_SELECTION');
    if (seen.has(assetId)) throw refusal('Duplicate asset IDs in selection.', 'DUPLICATE_ASSET_SELECTION');
    seen.add(assetId);
  }
}

// What `normalize` makes of the options, its own refusals in this module's terms.
function normalized(normalize, fallbackCode) {
  try {
    return normalize();
  } catch (err) {
    if (err instanceof AssetProcessingError) throw err;
    throw refusal(err.message, err.code || fallbackCode, err);
  }
}

function watermarkOptionsOf(options, scaleMap) {
  const settled = normalized(() => {
    try {
      return normalizeWatermarkOptions(options, { scaleMap });
    } catch (err) {
      throw err instanceof WatermarkEngineError ? err : refusal('Watermark options are invalid.', 'INVALID_OPTIONS', err);
    }
  }, 'INVALID_OPTIONS');
  if (!isPositiveSafeInteger(options?.watermarkId)) throw refusal('watermarkId must be a positive integer.', 'INVALID_WATERMARK_ID');
  return { ...settled, watermarkId: options.watermarkId };
}

function resolveContained(projectDir, relativePath, code, label) {
  try {
    return resolveContainedAssetPath(projectDir, relativePath, { checkFinalSymlink: false });
  } catch (err) {
    throw refusal(`${label} path is unsafe.`, code, err);
  }
}

function inspectSource(absPath) {
  let stats;
  try {
    stats = fs.lstatSync(absPath);
  } catch (err) {
    if (err.code === 'ENOENT') throw refusal('Source file does not exist.', 'SOURCE_MISSING');
    throw refusal('Source file cannot be accessed.', 'SOURCE_PATH_UNSAFE', err);
  }
  if (stats.isSymbolicLink()) throw refusal('Source file is a symbolic link.', 'SOURCE_SYMLINK');
  if (!stats.isFile()) throw refusal('Source path does not point to a regular file.', 'SOURCE_NOT_REGULAR');
}

// The regular file at a destination, or null where there is none.
function inspectDestination(absPath) {
  let stats;
  try {
    stats = fs.lstatSync(absPath);
  } catch (err) {
    if (err.code === 'ENOENT') return null;
    throw refusal('The output destination cannot be accessed.', 'OUTPUT_PATH_UNSAFE', err);
  }
  if (stats.isSymbolicLink()) throw refusal('The output destination is a symbolic link.', 'OUTPUT_PATH_UNSAFE');
  if (!stats.isFile()) throw refusal('The output destination is not a regular file.', 'OUTPUT_PATH_UNSAFE');
  return stats;
}

// Archive plans without their member lists: every plan holds every selected
// source, named by the plan's extension, so the member names are checked for
// collisions once per distinct extension, and never listed per plan (the
// native decoder derives them).
function deriveCompactArchivePlans({ sources, options, projectSlug }) {
  const plans = deriveArchivePlans({ sources: [], options, projectSlug });
  const checked = new Set();
  for (const plan of plans) {
    const extension = plan.imageFormat === 'jpeg' ? 'jpg' : plan.imageFormat;
    if (checked.has(extension)) continue;
    checked.add(extension);
    const names = new Map();
    for (const source of sources) {
      const name = replaceExtension(source.sourceRelativePath, extension);
      const key = name.toLowerCase();
      if (names.has(key)) {
        throw new ArchiveProcessingError(
          `Archive ${path.posix.basename(plan.relativePath)} has conflicting entry names: "${names.get(key)}" and "${name}".`,
          { code: 'ARCHIVE_ENTRY_COLLISION' },
        );
      }
      names.set(key, name);
    }
  }
  return sources.length === 0 ? [] : plans.map((plan) => ({ ...plan, entries: null }));
}

// The business authorization of one planned Watermark image (native
// `generated::Authorization`, the one field contract between Core's admission
// and its registration): the managed Watermark's original identity, the
// requested source, mode, variant and category binding, and the owned
// destination row's generated facts as planning read them (null: a new row is
// inserted). Descriptive metadata (size, modification time, presence,
// animation, source generation) is deliberately absent: it authorizes nothing.
function watermarkAuthorization(item, options, identity) {
  const { destination } = item;
  return {
    watermark: {
      watermark: { id: identity.id, storage_key: identity.storageKey },
      mode: options.mode,
      variant: item.output.variant ?? null,
      source: { id: item.asset.id, path: item.sourceRelativePath },
      category: item.classification.categoryId ?? null,
      nested_path: item.classification.nestedPath ?? '',
      destination: destination ? {
        id: destination.id,
        generated_source_asset_id: destination.generated_source_asset_id,
        generated_source_relative_path: destination.generated_source_relative_path,
        generated_mode: destination.generated_mode,
        generated_variant: destination.generated_variant ?? null,
        generated_output_sha256: destination.generated_output_sha256,
        generated_watermark_id: destination.generated_watermark_id,
        generated_output_provenance: destination.generated_output_provenance ?? null,
      } : null,
    },
  };
}

// That of one planned archive: its kind, the owned artifact row to update (null:
// a new row is inserted), for a comic destination the indexed companion asset
// row the publication updates (null: none indexed), and for an archive of
// watermarked images the managed Watermark's original identity and the mode.
function archiveAuthorization(archive, watermark = null) {
  return {
    archive: {
      kind: archive.kind,
      artifact: archive.artifact ? {
        id: archive.artifact.id,
        sha256: archive.artifact.sha256,
        output_provenance: archive.artifact.output_provenance ?? null,
      } : null,
      ...(COMIC_EXTENSIONS.has(deriveExtensionFromFilename(archive.relativePath)) ? { comic: archive.companion } : {}),
      ...(watermark ? { watermark } : {}),
    },
  };
}

/**
 * @param {object} deps
 * @param {ReturnType<import('../native/catalogue-client.js').createCatalogueReads>['assets']} deps.reads -
 *   the asset reads of CreatorCrate Core
 * @param {string} deps.projectsRoot
 * @param {object} deps.projectDirectoryOwnershipRepository
 * @param {object} [deps.watermarkService] - the managed Watermarks (`resolveForNativeProcessing`)
 * @param {object} [deps.watermarkScaleMap] - the scale map of a request whose options carry none
 */
export function createAssetProcessingService({
  reads, projectsRoot, projectDirectoryOwnershipRepository, watermarkService = null, watermarkScaleMap = WATERMARK_WINDOW_SCALE_MAP,
} = {}) {
  if (typeof reads?.processingScope !== 'function' || typeof reads.processingDestinations !== 'function') {
    throw new Error('createAssetProcessingService requires the asset reads of CreatorCrate Core.');
  }
  if (!projectsRoot) throw new Error('createAssetProcessingService requires a projectsRoot dependency.');
  if (!projectDirectoryOwnershipRepository) {
    throw new Error('createAssetProcessingService requires a projectDirectoryOwnershipRepository dependency.');
  }
  const ownershipVerifier = createProjectDirectoryOwnershipVerifier({ ownershipRepository: projectDirectoryOwnershipRepository, projectsRoot });

  // The ownership token an operation is submitted under. Core compares it with
  // the current binding, and the directory's marker, before it reads a source.
  function ownerOf(projectId) {
    const ownership = projectDirectoryOwnershipRepository.findByProjectId(projectId);
    if (ownership?.state !== 'bound' || !/^[0-9a-f]{64}$/.test(ownership.token)) {
      throw refusal('The project ownership token is required.', 'PROJECT_OWNERSHIP_REQUIRED');
    }
    return ownership.token;
  }

  function projectDirectory(project) {
    if (typeof project.project_dir !== 'string' || project.project_dir === '') {
      throw refusal('Project has no stored directory path.', 'PROJECT_DIRECTORY_UNSAFE');
    }
    return ownershipVerifier.verifyProject(project).absPath;
  }

  const scopeOf = (projectId, project) => ({ project_id: projectId, directory: project.project_dir, archived: isProjectArchived(project) });

  // The selected assets as they are recorded now, in the order they were
  // selected, each present, of an image type in `supports` and selected once.
  async function selected(projectId, assetIds, supports, unsupported) {
    const told = await reads.processingScope(projectId, { assetIds });
    if (!told) throw refusal(`Project ${projectId} not found.`, 'PROJECT_NOT_FOUND');
    const keys = new Set();
    const sources = assetIds.map((assetId) => {
      const asset = told.assets.get(assetId);
      if (!asset || asset.project_id !== projectId) throw refusal(`Asset ${assetId} not found.`, 'ASSET_NOT_FOUND');
      if (!isPresent(asset)) throw refusal(`Asset ${assetId} is marked missing.`, 'ASSET_MISSING');
      if (typeof asset.relative_path !== 'string' || asset.relative_path.length === 0) {
        throw refusal('The selected asset path is unsafe.', 'SOURCE_PATH_UNSAFE');
      }
      const sourceRelativePath = normalizeRelativePath(asset.relative_path);
      if (!supports(deriveExtensionFromFilename(path.posix.basename(sourceRelativePath)))) throw refusal(unsupported, 'UNSUPPORTED_SOURCE_TYPE');
      const key = pathKey(sourceRelativePath);
      if (keys.has(key)) throw refusal('Two selected assets resolve to the same source path.', 'INTRA_BATCH_COLLISION');
      keys.add(key);
      return { asset, sourceRelativePath };
    });
    return { sources, categories: told.categories };
  }

  const idsAndPaths = (sources) => ({ ids: sources.map(({ asset }) => asset.id), paths: sources.map((source) => source.sourceRelativePath) });

  // The archives `derivePlans` makes of `sources`, each with a destination that
  // is free or is the archive CreatorCrate recorded there, which is offered for
  // replacement only where the user enabled it. Its content is never read here:
  // Core verifies the recorded digest once, where it captures that archive.
  async function planArchives(project, projectDir, sources, options, { derivePlans, generatedBy, watermarkId = null, label }) {
    if (!options.archives && !options.makeArchives && !options.makeCbz) return [];
    if (options.archiveResizedOnlyBlocked) {
      throw refusal('Refusing to create archives from resized-only output unless resized archive inclusion is explicitly enabled.', 'RESIZED_ONLY_ARCHIVE_BLOCKED');
    }
    let plans;
    try {
      plans = derivePlans({ sources, options, projectSlug: String(project.slug || 'project') });
    } catch (err) {
      if (err instanceof WatermarkArchiveError || err instanceof ArchiveProcessingError) throw refusal(err.message, err.code, err);
      throw err;
    }
    // A compact plan lists no members (`entries: null`); every plan holds every source.
    if (plans.some((plan) => plan.entries !== null && plan.entries.length === 0)) return [];
    const recorded = await reads.processingDestinations(project.id, { paths: plans.map((plan) => plan.relativePath) });
    const conflict = (message) => refusal(message, 'ARCHIVE_DESTINATION_CONFLICT');

    const taken = new Set();
    return plans.map((plan) => {
      const absPath = resolveContained(projectDir, plan.relativePath, 'ARCHIVE_PATH_UNSAFE', 'Archive');
      const stats = inspectDestination(absPath);
      const identity = stats ? fs.lstatSync(absPath, { bigint: true }) : null;
      const keys = [pathKey(stats ? fs.realpathSync(absPath) : absPath), ...(identity?.ino > 0n ? [`${identity.dev}:${identity.ino}`] : [])];
      if (keys.some((key) => taken.has(key))) throw refusal('Two archives target the same filesystem destination.', 'INTRA_BATCH_COLLISION');
      keys.forEach((key) => taken.add(key));

      const artifact = recorded.artifacts.get(plan.relativePath) ?? null;
      if (!artifact && stats) throw conflict(`The ${label} destination already exists and is not owned by CreatorCrate.`);
      if (artifact) {
        if (artifact.kind !== plan.kind || artifact.generated_by !== generatedBy || !isValidGeneratedOutputSha256(artifact.sha256)
          || artifact.generated_watermark_id !== watermarkId) {
          throw conflict(`The indexed ${label} has invalid ownership provenance.`);
        }
        if (stats && generatedOutputSizeMismatch(artifact, stats)) throw conflict(`The existing ${label} is no longer owned by CreatorCrate.`);
        if (stats && !options.replaceExistingArchives) throw conflict(`The ${label} destination already exists and replacement is disabled.`);
      }

      let companion = null;
      const extension = deriveExtensionFromFilename(plan.relativePath);
      const indexed = COMIC_EXTENSIONS.has(extension) ? recorded.assets.get(plan.relativePath) : undefined;
      if (indexed) {
        if (indexed.extension?.toLowerCase() !== extension) throw conflict('The indexed comic does not match the archive destination.');
        companion = indexed.id;
      }
      return { ...plan, artifact, companion, incumbent: artifact && stats ? { sha256: artifact.sha256.toLowerCase() } : null };
    });
  }

  /**
   * Archive as the native `archive_create` job. Its specification names the
   * selected sources once, in selection order, and no member list, as every
   * archive holds every source.
   */
  function archiveCreateJob(projectId, assetIds, rawOptions) {
    assertSelection(projectId, assetIds);
    const options = normalized(() => normalizeArchiveOptions(rawOptions), 'INVALID_ARCHIVE_OPTIONS');
    const owner = ownerOf(projectId);
    const plan = async ({ project }) => {
      const projectDir = projectDirectory(project);
      const { sources } = await selected(
        projectId, assetIds, (extension) => ARCHIVE_SOURCE_IMAGE_EXTENSIONS.has(extension), 'The selected asset is not a supported archive source image.',
      );
      const archives = await planArchives({ ...project, id: projectId }, projectDir, sources, options, {
        derivePlans: deriveCompactArchivePlans, generatedBy: ARCHIVES_GENERATED_BY, label: 'standalone archive',
      });
      const specification = {
        scope: scopeOf(projectId, project),
        registration: { operation: 'archives', version: ARCHIVES_VERSION },
        sources: idsAndPaths(sources),
        owner,
        archives: archives.map((archive) => ({
          format: archive.format,
          image_format: archive.imageFormat,
          ...(archive.imageFormat === 'png' ? {} : { quality: archive.quality }),
          ...(archive.imageFormat === 'webp' ? { lossless: archive.lossless } : {}),
          path: archive.relativePath,
          ...(archive.incumbent ? { incumbent: archive.incumbent } : {}),
          registration: { relativePath: archive.relativePath },
          authorization: archiveAuthorization(archive),
        })),
      };
      return {
        specification: JSON.stringify(specification),
        paths: archives.length,
        planned: { requested: assetIds.length, archives: archives.length },
      };
    };
    return { kind: 'archive_create', presentation: 'report', plan };
  }

  // The images a Watermark is to make. An output whose destination exists while
  // overwriting is disabled is skipped; any other occupied destination must be
  // the indexed Watermark output of the same source, which is offered for
  // replacement with its recorded digest.
  async function planWatermarkImages(projectId, projectDir, sources, categories, options) {
    const derived = sources.map((source) => {
      try {
        return deriveWatermarkOutputPlan(source.sourceRelativePath, options);
      } catch (err) {
        throw refusal(err instanceof WatermarkEngineError ? err.message : 'A selected image cannot be watermarked.', err.code ?? 'WATERMARK_PROCESSING_FAILED', err);
      }
    });
    const recorded = await reads.processingDestinations(projectId, {
      paths: derived.flatMap(({ outputs }) => outputs.map((output) => output.outputRelativePath)),
      assetIds: options.deleteSource ? sources.map(({ asset }) => asset.id) : [],
    });
    if (recorded.published.size > 0) {
      throw refusal(`Assets associated with a published release cannot be deleted: ${[...recorded.published].join(', ')}.`, 'PUBLISHED_RELEASE_ASSET_PROTECTED');
    }
    const absolute = sources.map((source) => resolveContained(projectDir, source.sourceRelativePath, 'SOURCE_PATH_UNSAFE', 'Source'));
    absolute.forEach(inspectSource);
    const taken = new Set(absolute.map(pathKey));
    const items = [];
    const planned = sources.map((source, index) => {
      const { asset, sourceRelativePath } = source;
      let skipped = 0;
      for (const output of derived[index].outputs) {
        const absPath = resolveContained(projectDir, output.outputRelativePath, 'OUTPUT_PATH_UNSAFE', 'Output');
        const key = pathKey(absPath);
        if (taken.has(key)) throw refusal('Watermark outputs collide with another selected source or output.', 'INTRA_BATCH_COLLISION');
        taken.add(key);
        const destination = recorded.assets.get(output.outputRelativePath) ?? null;
        const stats = inspectDestination(absPath);
        if (stats && !options.overwrite) {
          skipped += 1;
          continue;
        }
        if (!destination && stats) throw refusal('The watermark output destination already exists.', 'OUTPUT_DESTINATION_CONFLICT');
        const classification = classifyAssetPath(output.outputRelativePath, categories);
        if (destination && (!isOwnedWatermarkDestination({
          destinationAsset: destination,
          sourceAsset: asset,
          sourceRelativePath,
          outputRelativePath: output.outputRelativePath,
          outputCategoryId: classification.categoryId,
          outputNestedPath: classification.nestedPath,
          variant: output.variant,
          options,
          assetExists: () => destination.generated_source_exists === 1,
          watermarkId: options.watermarkId,
        }) || (stats && generatedOutputSizeMismatch(destination, stats)))) {
          throw refusal('The existing watermark destination is not owned by this operation.', 'OUTPUT_DESTINATION_CONFLICT');
        }
        items.push({
          asset, sourceRelativePath, source: index, output, classification, destination,
          incumbent: destination && stats ? { sha256: destination.generated_output_sha256.toLowerCase() } : null,
        });
      }
      return { ...source, derivedOutput: derived[index], skipped };
    });
    return { items, planned };
  }

  /**
   * Watermark as the native `watermark_create` job. The Watermark is named by
   * its path beneath the managed Watermark root and read by Core as it is then;
   * the options travel with their scale map to the renderer's own normalization.
   * The specification names the selected sources once, and the archives' members
   * by their sizes alone, as every archive holds every source in each of them.
   *
   * With Delete source, the sources of which nothing was skipped are deleted
   * once everything is registered; Core decides again, three times, that no
   * published release has one.
   */
  function watermarkCreateJob(projectId, assetIds, rawOptions) {
    assertSelection(projectId, assetIds);
    // The scale map an operation runs with is the one its accepted plan was made
    // with, which its options carry. A change of the managed map after that is
    // the next operation's.
    const scaleMap = rawOptions && Object.hasOwn(rawOptions, 'scaleMap') ? rawOptions.scaleMap : watermarkScaleMap;
    const options = watermarkOptionsOf(rawOptions, scaleMap);
    if (typeof watermarkService?.resolveForNativeProcessing !== 'function') {
      throw refusal('Global Watermark processing is unavailable.', 'WATERMARK_SERVICE_UNAVAILABLE');
    }
    const owner = ownerOf(projectId);
    const plan = async ({ project }) => {
      const projectDir = projectDirectory(project);
      const { sources, categories } = await selected(
        projectId, assetIds, (extension) => WATERMARK_SOURCE_IMAGE_EXTENSIONS.has(extension), 'The selected asset is not a supported watermark source image.',
      );
      normalized(() => resolveWatermarkOutputCategory(categories, options.outputCategorySlug), 'INVALID_OPTIONS');
      let watermark;
      try {
        watermark = await watermarkService.resolveForNativeProcessing(options.watermarkId);
      } catch (cause) {
        if (cause instanceof CatalogueReadError || refusesAuthority(cause)) throw cause;
        throw refusal(cause?.message || 'The global Watermark is unavailable.', cause?.code || 'WATERMARK_FILE_INVALID', cause);
      }
      const { items, planned } = await planWatermarkImages(projectId, projectDir, sources, categories, options);
      const archives = await planArchives({ ...project, id: projectId }, projectDir, planned, options, {
        derivePlans: deriveWatermarkArchivePlans, generatedBy: WATERMARK_GENERATED_BY, watermarkId: options.watermarkId, label: 'archive',
      });
      const removed = options.deleteSource
        ? planned.flatMap((source, index) => (source.derivedOutput.outputs.length > 0 && source.skipped === 0 ? [index] : [])) : [];
      // The scale map travels beside the options, which Core keeps to a bound.
      const { scaleMap: _, ...rendererOptions } = rawOptions;
      const specification = {
        scope: scopeOf(projectId, project),
        owner,
        registration: { operation: 'watermark', version: WATERMARK_VERSION, watermarkId: options.watermarkId, mode: options.mode },
        watermark: watermark.relativePath,
        options: rendererOptions,
        // Absent, the renderer's normalization falls back to the built-in map; null is none.
        scale_map: scaleMap === undefined ? WATERMARK_WINDOW_SCALE_MAP : scaleMap,
        sources: idsAndPaths(sources),
        outputs: items.map((item) => ({
          source: item.source,
          path: item.output.outputRelativePath,
          format: item.output.outputFormat,
          max_dimension: item.output.maxDimension,
          ...(item.incumbent ? { incumbent: item.incumbent } : {}),
          registration: {
            relativePath: item.output.outputRelativePath,
            filename: item.output.outputFilename,
            extension: item.output.outputExtension,
          },
          authorization: watermarkAuthorization(item, options, watermark.identity),
        })),
        archives: archives.map((archive) => ({
          format: archive.format,
          image_format: archive.kind === WATERMARK_ARCHIVE_KINDS.webp ? 'webp' : 'jpeg',
          quality: archive.quality,
          path: archive.relativePath,
          members: archive.sizes.map((size) => ({ suffix: size.suffix, max_dimension: size.maxDimension })),
          ...(archive.incumbent ? { incumbent: archive.incumbent } : {}),
          registration: { relativePath: archive.relativePath },
          authorization: archiveAuthorization(archive, {
            id: watermark.identity.id, storage_key: watermark.identity.storageKey, mode: options.mode,
          }),
        })),
        remove_sources: removed,
      };
      return {
        specification: JSON.stringify(specification),
        paths: items.length + archives.length + removed.length,
        planned: {
          requested: assetIds.length,
          images: items.length,
          archives: archives.length,
          skipped: planned.reduce((total, source) => total + source.skipped, 0),
          removed: removed.length,
        },
      };
    };
    return { kind: 'watermark_create', presentation: 'report', plan };
  }

  /**
   * Convert as the native `convert_create` job. Where each image is published,
   * and its original moved, follows from its source, the format and the
   * handling, so the specification cannot say otherwise; Core looks every
   * destination up, and every published release, itself.
   */
  function convertCreateJob(projectId, assetIds, rawOptions) {
    assertSelection(projectId, assetIds);
    const options = normalizeConversionOptions(rawOptions);
    const owner = ownerOf(projectId);
    const plan = async ({ project }) => {
      projectDirectory(project);
      const { sources } = await selected(projectId, assetIds, isSupportedConversionSource, 'The selected asset is not a supported image.');
      const specification = {
        scope: scopeOf(projectId, project),
        owner,
        format: options.format,
        quality: options.quality,
        original_handling: options.originalHandling,
        conversions: sources.map(({ asset, sourceRelativePath }) => ({ asset: asset.id, source: sourceRelativePath })),
      };
      return {
        specification: JSON.stringify(specification),
        // An original that is not kept is another path that changes.
        paths: sources.length * (options.originalHandling === 'keep' ? 1 : 2),
        planned: { requested: assetIds.length, format: options.format, originals: options.originalHandling },
      };
    };
    return { kind: 'convert_create', presentation: 'report', plan };
  }

  /**
   * Workflow Prompt as the native `workflow_prompt_edit` job: every selected PNG
   * rewritten in its own place, by the rules as they were normalized. An image
   * they change nothing in is left alone, and its output says why.
   */
  function workflowPromptEditJob(projectId, assetIds, rawOptions) {
    assertSelection(projectId, assetIds);
    const { positive, negative } = normalized(() => normalizeOrUsePromptEditOptions(rawOptions), 'INVALID_PROMPT_OPTIONS');
    const owner = ownerOf(projectId);
    const plan = async ({ project }) => {
      projectDirectory(project);
      const { sources } = await selected(projectId, assetIds, (extension) => extension === 'png', 'The selected asset is not a PNG image.');
      const specification = {
        scope: scopeOf(projectId, project),
        owner,
        options: { positive, negative },
        edits: sources.map(({ asset, sourceRelativePath }) => ({ asset: asset.id, source: sourceRelativePath })),
      };
      return { specification: JSON.stringify(specification), paths: sources.length, planned: { requested: assetIds.length } };
    };
    return { kind: 'workflow_prompt_edit', presentation: 'report', plan };
  }

  return Object.freeze({ archiveCreateJob, watermarkCreateJob, convertCreateJob, workflowPromptEditJob });
}
