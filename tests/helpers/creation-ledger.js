/**
 * The creation-operation repository of a test's database, with the issuance
 * of an operation, which in the application only CreatorCrate Core writes
 * (native/creatorcrate-native/src/persistence/issuance.rs).
 */
import {
  createCreationOperationRepository as createApplicationLedger,
} from '../../src/data/creation-operation-repository.js';

export function createCreationOperationRepository(db, ...options) {
  const repository = createApplicationLedger(db, ...options);
  let insert = null;
  return {
    ...repository,
    /** Issues one operation of the current generation: `{ status, operation }`. */
    insertIssued(row) {
      insert ??= db.prepare(`
        INSERT INTO creation_operations
          (operation_id, generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline, updated_at)
        SELECT @operationId, @generation, @ownerKey, @operationType, @targetScope, 'issued', @issuedAt, @admissionDeadline, @issuedAt
        WHERE (SELECT value FROM app_meta WHERE key = 'creation_operation_generation') = @generation
      `);
      const { operationId, generation, ownerKey, operationType, targetScope, issuedAt, admissionDeadline } = row;
      const { changes } = insert.run({ operationId, generation, ownerKey, operationType, targetScope, issuedAt, admissionDeadline });
      return changes === 0
        ? { status: 'generation-fenced', operation: null }
        : { status: 'issued', operation: repository.findOwnedOperation(row) };
    },
  };
}
