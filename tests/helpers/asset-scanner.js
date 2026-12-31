/**
 * Indexes the files a test has made, without a worker: a shorthand for the
 * fixtures of tests that are not about scans. It stands for no behaviour of
 * the application, whose every scan is CreatorCrate Core's. It proves no
 * directory, knows no protected path and writes no log. Tests of scans, of
 * recovery and of the scheduler, and tests of what a scan makes of an
 * application's files, have Core scan (core-scans.js, or the application's own
 * routes and `app.locals.scheduledScans`).
 */
import fs from 'node:fs';
import path from 'node:path';
import { createAppMetaRepository } from '../../src/data/app-meta-repository.js';
import { createAssetCategoryRepository } from '../../src/data/asset-category-repository.js';
import { mimeFromExtension } from '../../src/services/asset-metadata.js';
import { classifyAssetPath } from '../../src/services/asset-path-classification.js';
import { createPreviewCategorySettingsService } from '../../src/services/preview-category-settings-service.js';
import { classifyPreviewable } from '../../src/services/preview-service.js';
import { PRIMARY_IMAGE_PROVENANCE } from '../../src/services/project-primary-image-service.js';
import { inspectSourceAnimation } from '../../src/services/source-animation.js';
import { resolveProjectDir } from '../../src/storage/project-storage.js';
import { storedPrimaryImages } from './project-primary-images.js';
import { createAssetRepository } from './stored-assets.js';

const UNINDEXED_NAMES = new Set(['project.json', '.DS_Store', 'Thumbs.db', 'desktop.ini']);
const UNINDEXED_EXTENSIONS = new Set(['zip', '7z']);

// The files below `directory`, without links, by their paths in the project.
function filesOf(directory, prefix = '') {
  return fs.readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const file = path.join(directory, entry.name);
    if (entry.isDirectory()) return entry.name.startsWith('.') ? [] : filesOf(file, `${prefix}${entry.name}/`);
    const extension = path.extname(entry.name).toLowerCase().slice(1);
    if (!entry.isFile() || UNINDEXED_NAMES.has(entry.name) || UNINDEXED_EXTENSIONS.has(extension)
      || (prefix === '' && entry.name.startsWith('.'))) return [];
    const stats = fs.statSync(file);
    return [{
      relativePath: `${prefix}${entry.name}`,
      filename: entry.name,
      extension,
      mimeType: mimeFromExtension(extension),
      sizeBytes: stats.size,
      modifiedAt: stats.mtime.toISOString(),
      sourceAnimated: inspectSourceAnimation(file, extension),
    }];
  });
}

const differs = (row, file) => !row || row.is_present !== 1
  || row.category_id !== file.categoryId || row.nested_path !== file.nestedPath
  || row.filename !== file.filename || row.extension !== file.extension || row.mime_type !== file.mimeType
  || row.size_bytes !== file.sizeBytes || row.modified_at !== file.modifiedAt
  || row.source_animated !== (file.sourceAnimated == null ? null : Number(file.sourceAnimated));

/** The indexer over the graph `app` that `opts` composed for `db`. */
export function assetScannerOf(app, { db, projectsRoot }, opts) {
  const repository = createAssetRepository(db);
  const categories = createAssetCategoryRepository(db);
  const primaryImages = storedPrimaryImages(db);
  const previewCategory = opts.previewCategorySettingsService
    ?? createPreviewCategorySettingsService({ settings: createAppMetaRepository(db) });

  // The project image an automatic selection gives a project without a chosen one.
  function selectPrimaryImage(projectId, projectCategories) {
    const slug = previewCategory.getPreviewCategory();
    const current = primaryImages.findByProjectId(projectId);
    if (current && current.provenance !== PRIMARY_IMAGE_PROVENANCE.AUTOMATIC) return;
    const enabled = db.prepare('SELECT 1 FROM asset_category_defaults WHERE directory_slug = ? AND enabled = 1').get(slug);
    const category = enabled && projectCategories.find((entry) => entry.directory_slug === slug && entry.enabled === 1);
    if (!category) return;
    const image = repository.findProjectAssetsByCategoryInBrowserOrder(projectId, category.id).find((asset) => {
      const { supported, kind } = classifyPreviewable(asset);
      return asset.is_present === 1 && supported && kind === 'image';
    });
    if (image && current?.asset_id !== image.id) {
      primaryImages.setPrimaryImage(projectId, image.id, PRIMARY_IMAGE_PROVENANCE.AUTOMATIC);
    }
  }

  return {
    repository,

    listProjectAssets: (projectId, options) => repository.findByProjectId(projectId, options),

    /** Makes the assets of the project the files it has now. */
    scanProjectAssets(projectId) {
      const project = app.locals.projectService.findById(projectId);
      const projectCategories = categories.listProjectCategories(projectId);
      const files = filesOf(resolveProjectDir(projectsRoot, project.project_dir))
        .map((file) => ({ ...file, ...classifyAssetPath(file.relativePath, projectCategories) }));
      const rows = new Map(repository.findByProjectId(projectId).map((row) => [row.relative_path, row]));
      const changed = files.filter((file) => differs(rows.get(file.relativePath), file));
      for (const file of changed) repository.upsert(projectId, file.relativePath, file);
      const removed = repository.markMissingByProjectIdAndPathNotIn(projectId, files.map((file) => file.relativePath));
      selectPrimaryImage(projectId, projectCategories);
      const added = changed.filter((file) => !rows.has(file.relativePath)).length;
      return { added, updated: changed.length - added, removed, total: rows.size + added };
    },
  };
}
