/**
 * The primary images of a test's projects, for a test that looks at one or
 * chooses one without a request: the application's own service asks Core only
 * under a request's authority. A Krita document is selected with the projects
 * in `projectsRoot`.
 */
import { createProjectPrimaryImageService } from '../../src/services/project-primary-image-service.js';
import { catalogueChangesOf, kritaSelectionsOf } from './catalogue-changes-core.js';
import { catalogueReadsOf } from './catalogue-core.js';

export const primaryImagesOf = (db, { projectsRoot = null, ...options } = {}) => createProjectPrimaryImageService({
  reads: catalogueReadsOf(db).projects, changes: catalogueChangesOf(db), documents: kritaSelectionsOf(db, projectsRoot), ...options,
});

/** The selections as they are stored, for a fixture or an assertion. */
export function storedPrimaryImages(db) {
  const columns = 'project_id, asset_id, provenance';
  return {
    findByProjectId: (projectId) => db.prepare(`SELECT ${columns} FROM project_primary_images WHERE project_id = ?`).get(projectId),
    setPrimaryImage: (projectId, assetId, provenance = 'manual') => db.prepare(`INSERT INTO project_primary_images (${columns}) VALUES (?, ?, ?)
      ON CONFLICT(project_id) DO UPDATE SET asset_id = excluded.asset_id, provenance = excluded.provenance RETURNING ${columns}`)
      .get(projectId, assetId, provenance),
  };
}
