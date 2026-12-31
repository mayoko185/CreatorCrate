/**
 * What CreatorCrate Core does with the delivery of a keyed creation, for the
 * disposable fixture types of tests, which Core does not know: an admission and
 * a completion, each one transaction of the ledger
 * (native/creatorcrate-native/src/persistence/creation.rs), and its outcome as
 * `orchestrator.completeNatively` expects it. Never evidence of Core's own
 * behavior, which its own tests establish; what is tested over it is the web
 * layer's verification, presentation and recovery.
 */
import { createCreationOperationRepository } from './creation-ledger.js';
import { entityOf } from './native-creation-ledger-double.js';

/** A definitive refusal of a fixture's `create`. */
export class FixtureRefusal extends Error {
  constructor(code, fields = null) {
    super(code);
    this.code = code;
    this.fields = fields;
  }
}

/**
 * `create({ db, intent, scope, operationId })` makes the entity in the
 * completion's transaction and returns its result references. It throws a
 * `FixtureRefusal`, or any other error, which leaves the operation retryable.
 */
export function createCreationCoreDouble({ database, now = () => Date.now(), create }) {
  const receipt = (db, row, disposition = row.state) => ({
    disposition, replayed: true, state: row.state, outcomeCode: row.outcomeCode, fields: null, result: entityOf(db, row),
  });

  // What settles a delivery without its execution, or null for one that is
  // bound to its payload and may execute.
  function admission(db, { claims, fingerprint }) {
    const ledger = createCreationOperationRepository(db);
    const at = now();
    const row = ledger.findOwnedOperation(claims);
    if (claims.generation !== ledger.getCurrentGeneration()) {
      return row ? receipt(db, row, 'historical') : { disposition: 'replaced-timeline' };
    }
    if (!row) return { disposition: at >= claims.admissionDeadline ? 'expired' : 'missing' };
    const payload = { fingerprintVersion: fingerprint.version, payloadFingerprint: fingerprint.digest };
    if (row.state === 'issued') {
      if (at >= row.admissionDeadline) return { disposition: 'expired' };
      if (claims.capability !== 'deliver') return { disposition: 'unverified' };
      ledger.bindPayload({ ...claims, ...payload, now: at });
      return null;
    }
    const matches = row.payloadFingerprint === payload.payloadFingerprint && row.fingerprintVersion === payload.fingerprintVersion;
    if (!matches && !(row.state === 'closed' && row.payloadFingerprint === null)) return { disposition: 'payload-mismatch' };
    return row.state === 'accepted' ? null : receipt(db, row);
  }

  function completion(db, { claims, fingerprint, intent }) {
    const ledger = createCreationOperationRepository(db);
    const bound = { ...claims, fingerprintVersion: fingerprint.version, payloadFingerprint: fingerprint.digest, now: now() };
    const row = ledger.findOwnedOperation(claims);
    if (row.state !== 'accepted') return receipt(db, row);
    let resultRefs;
    try {
      resultRefs = db.transaction(() => create({ db, intent, scope: claims.targetScope, operationId: claims.operationId }))();
    } catch (error) {
      if (!(error instanceof FixtureRefusal)) throw error;
      const { operation } = ledger.recordRejected({ ...bound, outcomeCode: error.code });
      return { ...receipt(db, operation), replayed: false, fields: error.fields };
    }
    const { operation } = ledger.recordCommitted({ ...bound, resultVersion: 1, resultRefs });
    return { ...receipt(db, operation), replayed: false };
  }

  const busyOr = (error, disposition) => ({ disposition: /^SQLITE_(BUSY|LOCKED)/.test(error?.code ?? '') ? 'busy' : disposition });

  const core = {
    /** The admission alone: what settled the delivery, or null once it is admitted. */
    admit(delivered) {
      const db = database();
      return db.transaction(() => admission(db, delivered)).immediate();
    },
    /** The whole delivery. */
    async deliver(delivered) {
      const db = database();
      try {
        const settled = core.admit(delivered);
        if (settled) return settled;
      } catch (error) {
        return busyOr(error, 'outcome-unknown');
      }
      try {
        return db.transaction(() => completion(db, delivered)).immediate();
      } catch (error) {
        return busyOr(error, 'execution-failed');
      }
    },
  };
  return Object.freeze(core);
}
