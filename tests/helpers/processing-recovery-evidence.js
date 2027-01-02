/**
 * What the application's former processing writers left in a database, as a test
 * writes it there: nothing of the application writes or reads it any more, and
 * CreatorCrate Core alone takes it over.
 */

/** Gates a project's processing until recovery, as a job that never finished leaves it. */
export function requireRecovery(db, projectId) {
  db.prepare('INSERT OR REPLACE INTO app_meta (key, value) VALUES (?, ?)').run(
    `processing.recovery_required.v1.project.${projectId}`, JSON.stringify({ version: 1, since: new Date().toISOString() }),
  );
}

/** Evidence of a processing run that ended before it settled, naming these paths; `dispensable()` tells it resolved. */
export function activeEvidence(db, projectId, { artifactPath, sourcePath = null, destinationPath = null }) {
  const id = `evidence-${projectId}-${db.prepare('SELECT COUNT(*) FROM processing_recovery_evidence').pluck().get()}`;
  const now = new Date().toISOString();
  db.prepare(`INSERT INTO processing_recovery_mutation_groups (group_id, project_id, operation, run_id, checkpoint, checkpoint_at, created_at, updated_at)
    VALUES (?, ?, 'convert', 'ended', 'public-create', ?, ?, ?)`).run(id, projectId, now, now, now);
  db.prepare(`INSERT INTO processing_recovery_evidence (evidence_id, project_id, mutation_group_id, artifact_role, retention_reason,
      artifact_path, source_path, destination_path, lifecycle, created_at, updated_at)
    VALUES (?, ?, ?, 'originals-copy', 'conversion-pending', ?, ?, ?, 'recovery-critical', ?, ?)`)
    .run(id, projectId, id, artifactPath, sourcePath, destinationPath, now, now);
  return { dispensable: () => db.prepare("UPDATE processing_recovery_evidence SET lifecycle = 'dispensable' WHERE evidence_id = ?").run(id) };
}
