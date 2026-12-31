/**
 * The forms of a creation operation's identity and the generation of the
 * database it belongs to (migrations/049_add_creation_operations.sql). The
 * ledger itself is CreatorCrate Core's
 * (native/creatorcrate-native/src/persistence/creation.rs, issuance.rs and
 * category/ledger.rs).
 */

export const CREATION_GENERATION_META_KEY = 'creation_operation_generation';

const HEX_128 = /^[0-9a-f]{32}$/;
const HEX_256 = /^[0-9a-f]{64}$/;
const OPERATION_TYPE = /^[a-z][a-z0-9._-]{0,63}$/;
const TARGET_SCOPE = /^[a-z0-9][a-z0-9:._/-]{0,199}$/;

/** The generation record violates its stored contract. */
export class CreationOperationIntegrityError extends Error {
  constructor(message) {
    super(message);
    this.name = 'CreationOperationIntegrityError';
  }
}

export function isCreationGeneration(value) {
  return typeof value === 'string' && HEX_128.test(value);
}

export function isCreationOwnerKey(value) {
  return typeof value === 'string' && HEX_256.test(value);
}

export function isCreationOperationType(value) {
  return typeof value === 'string' && OPERATION_TYPE.test(value);
}

export function isCreationTargetScope(value) {
  return typeof value === 'string' && TARGET_SCOPE.test(value);
}

/**
 * Read the database generation. Throws CreationOperationIntegrityError when
 * the record is absent or malformed (a migrated database always has one). It
 * is never kept: a Restore gives the database another.
 */
export function readCreationGeneration(db) {
  const value = db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(CREATION_GENERATION_META_KEY);
  if (!isCreationGeneration(value)) {
    throw new CreationOperationIntegrityError('The database creation generation is missing or invalid.');
  }
  return value;
}
