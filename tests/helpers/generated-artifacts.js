/** The generated artifacts a test's database has, by path or all of a project. */
const COLUMNS = `id, project_id, relative_path, kind, generated_by, generated_mode, generated_watermark_id, sha256, size_bytes,
  output_provenance, created_at, updated_at`;

export function createGeneratedArtifactRepository(db) {
  return {
    findByProjectIdAndPath: (projectId, relativePath) => db.prepare(
      `SELECT ${COLUMNS} FROM generated_artifacts WHERE project_id = ? AND relative_path = ?`,
    ).get(projectId, relativePath),
    listByProjectId: (projectId) => db.prepare(
      `SELECT ${COLUMNS} FROM generated_artifacts WHERE project_id = ? ORDER BY relative_path COLLATE NOCASE ASC, id ASC`,
    ).all(projectId),
  };
}
