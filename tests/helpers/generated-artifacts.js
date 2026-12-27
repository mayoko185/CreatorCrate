/** The generated-artifact repository of a test's database, with every artifact of a project at once, by path. */
import { createGeneratedArtifactRepository as createApplicationArtifactRepository } from '../../src/data/generated-artifact-repository.js';

export function createGeneratedArtifactRepository(db) {
  const repository = createApplicationArtifactRepository(db);
  return {
    ...repository,
    listByProjectId: (projectId) => db.prepare(
      'SELECT relative_path FROM generated_artifacts WHERE project_id = ? ORDER BY relative_path COLLATE NOCASE ASC, id ASC',
    ).pluck().all(projectId).map((relativePath) => repository.findByProjectIdAndPath(projectId, relativePath)),
  };
}
