/**
 * The Node.js side of native registration: one existing domain transaction
 * and its unique receipt, committed atomically in the application database.
 *
 * The native worker decides which recorded physical effects may be registered
 * and fixes them as one numbered round with a permit token before it issues a
 * request (native/creatorcrate-native/src/persistence/registration.rs). The
 * request carries only that authority. Inside one IMMEDIATE transaction this
 * module verifies it against the current database generation and the native
 * records, reads the round's members and their opaque registration context,
 * runs the caller's synchronous domain registration, and writes the receipt.
 * Both commit or neither does. The native worker settles the round from the
 * receipt, never from the reply, so a lost reply costs nothing.
 *
 * An exact repeat of a committed request returns the recorded reply without
 * registering again, whatever phase the operation has reached since. This
 * module never writes native operation or item records and never interprets
 * physical outcomes: membership of the round is the native worker's decision.
 *
 * A round the native worker closed (a removal round whose registration
 * definitively did not commit, `Write::close_registration`) holds the closed
 * permit and is never `registering` again, so every request for it is refused
 * here: a delayed or repeated request can never commit it.
 */
import { readCreationGeneration } from '../data/creation-operation-repository.js';

/** The receipt column's limit (native/creatorcrate-native/schema/effects.sql). */
export const MAX_REGISTRATION_REPLY_BYTES = 65536;

const HEX_128 = /^[0-9a-f]{32}$/;
/** The permit a closed round holds (native `registration::CLOSED_PERMIT`); no request carries it. */
export const CLOSED_PERMIT = '0'.repeat(32);
// Contention and storage failures leave nothing committed and say nothing
// about the request itself, so the same round may be requested again.
const TRANSIENT_SQLITE = /^SQLITE_(BUSY|LOCKED|IOERR|FULL|INTERRUPT)/;

/**
 * Attempts the registration round a native job waits for at its gate (a job
 * reply's `gate` in state `registration`) and returns how the attempt ended,
 * as `job_registration` reports it: `committed` when the transaction
 * returned, committed now or replayed; `refused` for a definite refusal of
 * the round; `failed` for anything that leaves the round as it was and may
 * be requested again, a missing domain registration included. The worker
 * settles the round from the receipt alone, so this report never establishes
 * what the attempt did.
 *
 * Synchronous, and it takes no coordination of its own: no IPC can
 * interleave with its transaction, which alone decides the round. Most callers
 * hold the project coordination for the job; a native category deletion's
 * caller holds none, and needs none.
 *
 * @param {{ registerOnce: Function }} receipts - `createRegistrationReceipts(db)`
 * @param {{ operation_id: string, generation: string, round: number, permit_token: string }} gate
 * @param {Function} register - the domain registration, as for `registerOnce`
 * @returns {'committed' | 'refused' | 'failed'}
 */
export function attemptRegistration(receipts, gate, register) {
  const request = {
    operationId: gate?.operation_id, generation: gate?.generation, round: gate?.round, permitToken: gate?.permit_token,
  };
  try {
    receipts.registerOnce(request, register);
    return 'committed';
  } catch (err) {
    return err instanceof RegistrationError && !err.retryable ? 'refused' : 'failed';
  }
}

export class RegistrationError extends Error {
  /**
   * @param {string} code - STALE_GENERATION, UNKNOWN_OPERATION, UNKNOWN_ROUND,
   *   PERMIT_MISMATCH, NOT_REGISTERING, INVALID_REQUEST, REGISTRATION_REFUSED
   *   or REGISTRATION_FAILED
   * @param {{ retryable?: boolean, domainCode?: string, cause?: unknown }} [options]
   */
  constructor(code, message, { retryable = false, domainCode, cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'RegistrationError';
    this.code = code;
    // True only when the transaction failed for a reason unrelated to the
    // request, so repeating the same round under the same permit is safe.
    this.retryable = retryable;
    if (domainCode !== undefined) this.domainCode = domainCode;
  }
}

function refuse(code, message) {
  throw new RegistrationError(code, message);
}

function requireRequest(request) {
  const { operationId, generation, round, permitToken } = request ?? {};
  if (!HEX_128.test(operationId ?? '') || !HEX_128.test(generation ?? '')
    || !HEX_128.test(permitToken ?? '') || !Number.isSafeInteger(round) || round < 1) {
    refuse('INVALID_REQUEST', 'Registration request requires an operation, generation, round and permit token.');
  }
  if (permitToken === CLOSED_PERMIT) {
    refuse('INVALID_REQUEST', 'The closed permit authorizes no registration.');
  }
  return { operationId, generation, round, permitToken };
}

/**
 * @param {import('better-sqlite3').Database} db - the application connection
 */
export function createRegistrationReceipts(db) {
  const operationStmt = db.prepare(`
    SELECT operation_id, generation, label, project_id, phase, registration_round, permit_token,
           registration_context
    FROM native_operations WHERE operation_id = ?
  `);
  const receiptStmt = db.prepare(`
    SELECT permit_token, reply, committed_at FROM native_registration_receipts
    WHERE operation_id = ? AND registration_round = ?
  `);
  const membersStmt = db.prepare(`
    SELECT ordinal, effect, path, source_path, state, registration_context
    FROM native_operation_items WHERE operation_id = ? AND registered_round = ?
    ORDER BY ordinal
  `);
  const insertReceiptStmt = db.prepare(`
    INSERT INTO native_registration_receipts
      (operation_id, registration_round, permit_token, reply, committed_at)
    VALUES (?, ?, ?, ?, ?)
  `);

  const registerTx = db.transaction((request, register) => {
    const current = readCreationGeneration(db);
    if (request.generation !== current) {
      refuse('STALE_GENERATION', 'The registration request belongs to another database generation.');
    }
    const operation = operationStmt.get(request.operationId);
    if (!operation) refuse('UNKNOWN_OPERATION', 'The registration request names no native operation.');
    if (operation.generation !== current) {
      refuse('STALE_GENERATION', 'The native operation belongs to another database generation.');
    }

    const receipt = receiptStmt.get(request.operationId, request.round);
    if (receipt) {
      // Only the exact request that committed may read its reply back.
      if (receipt.permit_token !== request.permitToken) {
        refuse('PERMIT_MISMATCH', 'The permit does not match the committed registration round.');
      }
      return { replayed: true, reply: JSON.parse(receipt.reply), committedAt: receipt.committed_at };
    }
    if (operation.registration_round !== request.round) {
      refuse('UNKNOWN_ROUND', 'The registration round is not the operation\'s current round.');
    }
    if (operation.permit_token !== request.permitToken) {
      refuse('PERMIT_MISMATCH', 'The permit does not match the registration round.');
    }
    if (operation.phase !== 'registering') {
      refuse('NOT_REGISTERING', 'The native operation is no longer waiting for this registration round.');
    }
    const items = membersStmt.all(request.operationId, request.round).map((item) => ({
      ordinal: item.ordinal,
      effect: item.effect,
      path: item.path,
      sourcePath: item.source_path,
      // The member's recorded physical outcome: `applied`, or `not_applied`
      // for a removal whose entry was established absent.
      state: item.state,
      context: item.registration_context,
    }));
    if (items.length === 0) {
      refuse('UNKNOWN_ROUND', 'The registration round has no members.');
    }

    const reply = register({
      operation: {
        operationId: operation.operation_id,
        projectId: operation.project_id,
        label: operation.label,
        context: operation.registration_context,
      },
      round: request.round,
      items,
    });
    if (reply !== null && typeof reply?.then === 'function') {
      // A transaction must never wait on I/O; the domain registration is
      // synchronous by contract.
      throw new TypeError('Domain registration must be synchronous.');
    }
    const serialized = JSON.stringify(reply ?? null);
    if (Buffer.byteLength(serialized, 'utf8') > MAX_REGISTRATION_REPLY_BYTES) {
      throw new RangeError('Domain registration reply exceeds the receipt limit.');
    }
    const committedAt = Date.now();
    insertReceiptStmt.run(request.operationId, request.round, request.permitToken, serialized, committedAt);
    return { replayed: false, reply: JSON.parse(serialized), committedAt };
  });

  return {
    /**
     * Registers one authorized round exactly once.
     *
     * `register({ operation, round, items })` is the caller's existing domain
     * transaction. It runs inside this transaction, must be synchronous, and
     * returns a JSON-serializable reply of at most
     * MAX_REGISTRATION_REPLY_BYTES; a throw rolls everything back.
     *
     * @returns {{ replayed: boolean, reply: unknown, committedAt: number }}
     * @throws {RegistrationError} with nothing committed
     */
    registerOnce(request, register) {
      const authority = requireRequest(request);
      if (typeof register !== 'function') throw new TypeError('registerOnce requires a domain registration function.');
      try {
        return registerTx.immediate(authority, register);
      } catch (err) {
        if (err instanceof RegistrationError) throw err;
        if (typeof err?.code === 'string' && TRANSIENT_SQLITE.test(err.code)) {
          throw new RegistrationError('REGISTRATION_FAILED', 'The registration transaction did not commit.', {
            retryable: true, cause: err,
          });
        }
        throw new RegistrationError('REGISTRATION_REFUSED', 'The domain registration refused the round.', {
          domainCode: typeof err?.code === 'string' ? err.code : undefined, cause: err,
        });
      }
    },
  };
}
