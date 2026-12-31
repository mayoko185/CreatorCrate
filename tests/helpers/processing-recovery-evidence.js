import { createProcessingRecoveryEvidenceRepository } from '../../src/data/processing-recovery-evidence-repository.js';
import { createProcessingRecoveryEvidenceRecorder } from '../../src/services/processing-recovery-evidence-recorder.js';

// The recovery evidence dependencies the app wires into the processing service: the recorder
// and the repository it writes through, both on the test's shared connection. `repository`
// lets a test inject a failing or recording wrapper around the real repository.
export function processingRecoveryEvidenceDependencies(db, { repository } = {}) {
  const processingRecoveryEvidenceRepository = repository ?? createProcessingRecoveryEvidenceRepository(db);
  return {
    processingRecoveryEvidenceRepository,
    processingRecoveryEvidenceRecorder: createProcessingRecoveryEvidenceRecorder({
      db, repository: processingRecoveryEvidenceRepository,
    }),
  };
}

/** Gates a project's processing until recovery, as a job that never finished leaves it. */
export function requireRecovery(db, projectId) {
  db.prepare('INSERT OR REPLACE INTO app_meta (key, value) VALUES (?, ?)').run(
    `processing.recovery_required.v1.project.${projectId}`, JSON.stringify({ version: 1, since: new Date().toISOString() }),
  );
}

const idsOf = (db, table, column, projectId) => db.prepare(
  `SELECT ${column} FROM ${table} WHERE project_id = ? ORDER BY created_at, ${column}`,
).pluck().all(projectId);

// Everything the writers left of one project, oldest first, as the repository
// reads each row. The application itself reads only what one group holds.
export function mutationGroups(db, projectId) {
  const repository = createProcessingRecoveryEvidenceRepository(db);
  return idsOf(db, 'processing_recovery_mutation_groups', 'group_id', projectId)
    .map((id) => repository.findMutationGroup(projectId, id));
}

export function unresolvedEvidence(db, projectId) {
  const repository = createProcessingRecoveryEvidenceRepository(db);
  return idsOf(db, 'processing_recovery_evidence', 'evidence_id', projectId)
    .map((id) => repository.findEvidence(projectId, id));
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
