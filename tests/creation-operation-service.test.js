// The creation-operation service of one request: what it admits and how it
// classifies this database's evidence, over ticket verifications, owner keys
// and fingerprints that Core established. Core's own derivation, signing and
// refusal of tickets is tested with it (authentication/security/tests.rs,
// authentication/admission/tests/service.rs, persistence/issuance/tests.rs).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase, openDatabase } from '../src/db.js';
import {
  createCreationOperationRepository,
} from '../src/data/creation-operation-repository.js';
import { rotateRestoredGeneration } from './helpers/native-restore-double.js';
import {
  createNativeRequestCreationService,
  creationOwnerSubject,
  encodeFingerprintFields,
  CreationOperationConfigurationError,
  CreationOperationInputError,
  MAX_CREATION_TICKET_LENGTH,
} from '../src/services/creation-operation-service.js';
import { createCreationServiceDouble } from './helpers/native-authentication-double.js';
import { openTestDatabase } from './helpers/database.js';

const PEPPER = '7'.repeat(64);
const T0 = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;
const TYPE = 'note.create';
const SCOPE = 'chapter:7';

describe('creation-operation service', () => {
  let tmpDir;
  let db;
  let repository;
  let clock;
  let service;
  let ownerA;
  let ownerB;

  function makeService() {
    return createCreationServiceDouble({ installation: PEPPER, repository, now: () => clock });
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-svc-'));
    db = openTestDatabase(path.join(tmpDir, 'creatorcrate.db'));
    repository = createCreationOperationRepository(db);
    clock = T0;
    service = makeService();
    ownerA = service.deriveOwnerKey({ kind: 'operator', identity: 'admin' });
    ownerB = service.deriveOwnerKey({ kind: 'browser', identity: 'visitor-secret-b' });
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const expectFor = (ownerKey, purpose = 'admit') => ({ ownerKey, operationType: TYPE, targetScope: SCOPE, purpose });

  it('admits the claims Core verified for this request, and only its own owner', () => {
    const issued = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const verified = service.verifyTicket(issued.ticket, expectFor(ownerA));
    expect(verified).toMatchObject({ ok: true, claims: { operationId: issued.operationId, ownerKey: ownerA, capability: 'deliver' } });
    expect(service.assess(verified.claims)).toMatchObject({ status: 'issued', executable: true });

    const own = createNativeRequestCreationService({
      repository, ownerKey: ownerA, now: () => clock, verifications: new Map([[issued.ticket, verified]]),
    });
    expect(own.verifyTicket(issued.ticket, expectFor(ownerA)).ok).toBe(true);
    // Another owner's claim to the same verified ticket reads as a forgery.
    expect(own.verifyTicket(issued.ticket, expectFor(ownerB))).toEqual({ ok: false, code: 'TICKET_INVALID' });
  });

  it('reports a refusal of Core unchanged and refuses a malformed ticket itself', () => {
    const refusing = createNativeRequestCreationService({
      repository, ownerKey: ownerA, verifications: new Map([['cco1.x.y', { ok: false, code: 'TICKET_FOREIGN_INSTALLATION' }]]),
    });
    expect(refusing.verifyTicket('cco1.x.y', expectFor(ownerA, 'recover'))).toEqual({ ok: false, code: 'TICKET_FOREIGN_INSTALLATION' });
    for (const bad of [undefined, null, 42, '', 'x'.repeat(MAX_CREATION_TICKET_LENGTH + 1)]) {
      expect(refusing.verifyTicket(bad, expectFor(ownerA)).code, String(bad).slice(0, 40)).toBe('TICKET_MALFORMED');
    }
  });

  it('G/H: rejects a ticket repurposed for another operation type or target scope', () => {
    const { ticket } = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    expect(service.verifyTicket(ticket, { ...expectFor(ownerA), operationType: 'book.create' }).code).toBe('TICKET_TYPE_MISMATCH');
    expect(service.verifyTicket(ticket, { ...expectFor(ownerA), targetScope: 'chapter:8' }).code).toBe('TICKET_SCOPE_MISMATCH');
  });

  it('I/J: names an owner only for the identity of the mode in force, never a fallback', () => {
    expect(creationOwnerSubject({ auth: { enabled: true, authenticated: true, username: 'admin' } })).toEqual({ kind: 'operator', identity: 'admin' });
    expect(creationOwnerSubject({ auth: { enabled: true, authenticated: false } })).toBeNull();
    expect(creationOwnerSubject({ auth: { enabled: true, authenticated: true, csrfToken: 'x' } })).toBeNull();
    expect(creationOwnerSubject({ auth: { enabled: true, authenticated: false }, visitorSecret: 'v' })).toBeNull();
    expect(creationOwnerSubject({ auth: { enabled: false }, visitorSecret: 'v' })).toEqual({ kind: 'browser', identity: 'v' });
    expect(creationOwnerSubject({ auth: { enabled: false }, visitorSecret: null })).toBeNull();
  });

  it('K: refuses first admission at or after the admission deadline', () => {
    const issued = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    clock = issued.admissionDeadline - 1;
    expect(service.verifyTicket(issued.ticket, expectFor(ownerA)).ok).toBe(true);
    clock = issued.admissionDeadline;
    expect(service.verifyTicket(issued.ticket, expectFor(ownerA)).code).toBe('TICKET_ADMISSION_EXPIRED');
    const recovered = service.verifyTicket(issued.ticket, expectFor(ownerA, 'recover'));
    expect(service.assess(recovered.claims)).toMatchObject({ status: 'expired', executable: false });
    // After cleanup removes the unused row, the ticket still cannot become a fresh operation.
    expect(repository.deleteExpiredUnadmitted({ now: clock, limit: 10 })).toBe(1);
    expect(service.assess(recovered.claims)).toMatchObject({ status: 'expired', executable: false, operation: null });
    const bind = repository.bindPayload({ ...recovered.claims, fingerprintVersion: 1, payloadFingerprint: '1'.repeat(64), now: clock - 2 });
    expect(bind.status).toBe('missing');
  });

  it('L: recovers an admitted operation after the original admission deadline', () => {
    const issued = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const { claims } = service.verifyTicket(issued.ticket, expectFor(ownerA));
    const fingerprint = service.computeFingerprint(TYPE, encodeFingerprintFields([['title', 'Page']]));
    expect(repository.bindPayload({ ...claims, ...fingerprint, now: T0 + 1 }).bound).toBe(true);
    clock = T0 + 30 * DAY;
    expect(service.verifyTicket(issued.ticket, expectFor(ownerA)).code).toBe('TICKET_ADMISSION_EXPIRED');
    const recovered = service.verifyTicket(issued.ticket, expectFor(ownerA, 'recover'));
    expect(service.assess(recovered.claims)).toMatchObject({ status: 'accepted', executable: true });
    repository.recordCommitted({ ...claims, ...fingerprint, resultVersion: 1, resultRefs: [{ kind: 'note', id: 5 }], now: clock });
    expect(service.assess(recovered.claims)).toMatchObject({ status: 'committed', executable: false });
  });

  it('M/N/O/Q: fences old generations, recognizes historical receipts, keeps generation across restart', () => {
    const generationBefore = repository.getCurrentGeneration();
    const committed = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const pending = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const c = service.verifyTicket(committed.ticket, expectFor(ownerA)).claims;
    const fp = service.computeFingerprint(TYPE, encodeFingerprintFields([['title', 'x']]));
    repository.bindPayload({ ...c, ...fp, now: T0 + 1 });
    repository.recordCommitted({ ...c, ...fp, resultVersion: 1, resultRefs: [{ kind: 'note', id: 9 }], now: T0 + 2 });

    // Q: restart keeps the generation and the receipts.
    const dbPath = db.name;
    closeDatabase(db);
    db = openDatabase(dbPath);
    repository = createCreationOperationRepository(db);
    service = makeService();
    expect(repository.getCurrentGeneration()).toBe(generationBefore);
    expect(service.assess(service.verifyTicket(committed.ticket, expectFor(ownerA, 'recover')).claims).status).toBe('committed');
    expect(service.verifyTicket(pending.ticket, expectFor(ownerA)).ok).toBe(true);

    // A new timeline (as a managed restore does).
    rotateRestoredGeneration(db);
    expect(repository.getCurrentGeneration()).not.toBe(generationBefore);
    // M: old-generation tickets cannot be admitted, and the ledger refuses writes.
    expect(service.verifyTicket(pending.ticket, expectFor(ownerA)).code).toBe('TICKET_GENERATION_FENCED');
    const p = service.verifyTicket(pending.ticket, expectFor(ownerA, 'recover')).claims;
    expect(repository.bindPayload({ ...p, ...fp, now: T0 + 3 }).status).toBe('generation-fenced');
    expect(service.assess(p)).toMatchObject({ status: 'historical', executable: false });
    // N: the committed receipt from the earlier timeline is evidence only.
    const n = service.assess(service.verifyTicket(committed.ticket, expectFor(ownerA, 'recover')).claims);
    expect(n).toMatchObject({ status: 'historical', executable: false });
    expect(n.operation).toMatchObject({ state: 'committed', resultRefs: [{ kind: 'note', id: 9 }] });
    // Still owner-scoped.
    expect(service.verifyTicket(committed.ticket, expectFor(ownerB, 'recover')).ok).toBe(false);
    // O: an old-generation ticket with no receipt in this database.
    db.exec('DROP TRIGGER creation_operations_delete_unadmitted_only');
    db.prepare('DELETE FROM creation_operations').run();
    expect(service.assess(service.verifyTicket(committed.ticket, expectFor(ownerA, 'recover')).claims))
      .toEqual({ status: 'replaced-timeline', executable: false, operation: null });
  });

  it('refuses an unexpired current-generation ticket whose row is absent (never fresh)', () => {
    const issued = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    db.prepare('DELETE FROM creation_operations').run();
    const { claims } = service.verifyTicket(issued.ticket, expectFor(ownerA));
    expect(service.assess(claims)).toEqual({ status: 'missing', executable: false, operation: null });
  });

  it('R: compares a stored fingerprint only in its own version and form', () => {
    const canonical = encodeFingerprintFields([['title', 'same']]);
    const fp = service.computeFingerprint(TYPE, canonical);
    expect(service.fingerprintMatches(fp, TYPE, canonical)).toBe(true);
    expect(service.fingerprintMatches(fp, TYPE, encodeFingerprintFields([['title', 'same ']]))).toBe(false);
    expect(() => service.fingerprintMatches({ fingerprintVersion: 9, payloadFingerprint: fp.payloadFingerprint }, TYPE, canonical))
      .toThrow(CreationOperationInputError);
    expect(service.fingerprintMatches({ fingerprintVersion: 1, payloadFingerprint: 'short' }, TYPE, canonical)).toBe(false);
    expect(() => service.computeFingerprint(TYPE, { title: 'x' })).toThrow(CreationOperationInputError);
  });

  it('encodes canonical intent fields without conflating distinct forms', () => {
    const enc = (value) => encodeFingerprintFields([['v', value]]).toString('hex');
    const distinct = [
      null, '', ' ', 'a\r\nb', 'a\nb', 0, false, { list: [] }, { set: [] }, { list: ['a', 'b'] }, { list: ['b', 'a'] },
      { sentinel: 'default-category' }, { sha256: 'a'.repeat(64) }, { list: ['ab'] }, { list: ['a', 'b', ''] },
    ].map(enc);
    expect(new Set(distinct).size).toBe(distinct.length);
    expect(enc({ set: ['b', 'a'] })).toBe(enc({ set: ['a', 'b'] }));
    expect(encodeFingerprintFields([['a', 'x'], ['b', 'y']]).equals(encodeFingerprintFields([['b', 'y'], ['a', 'x']]))).toBe(false);
    for (const bad of [{ set: ['a', 'a'] }, { list: [1] }, 1.5, {}, { sha256: 'xyz' }, { sentinel: 'Bad Name' }, [], undefined]) {
      expect(() => enc(bad), JSON.stringify(bad)).toThrow(CreationOperationInputError);
    }
    expect(() => encodeFingerprintFields([['v', 'a'], ['v', 'b']])).toThrow(CreationOperationInputError);
  });

  it('S: never exposes identities, tickets or payloads in errors or serialized state', () => {
    const markdown = '# Secret draft body that must not leak';
    const canonical = encodeFingerprintFields([['content', markdown]]);
    const fp = service.computeFingerprint(TYPE, canonical);
    const issued = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const { claims } = service.verifyTicket(issued.ticket, expectFor(ownerA));
    repository.bindPayload({ ...claims, ...fp, now: T0 + 1 });
    const diagnostics = [
      JSON.stringify(service), JSON.stringify(service.assess(claims)),
      JSON.stringify(db.prepare('SELECT * FROM creation_operations').all()),
    ];
    const errors = [];
    for (const attempt of [
      () => service.deriveOwnerKey({ kind: 'root', identity: 'x' }),
      () => service.verifyTicket(issued.ticket, { ...expectFor(ownerA), purpose: 'execute' }),
      () => createNativeRequestCreationService({ repository, ownerKey: ownerA }).verifyTicket(issued.ticket, expectFor(ownerA)),
      () => service.computeFingerprint(TYPE, markdown),
    ]) {
      try { attempt(); } catch (error) { errors.push(`${error.name}: ${error.message} ${error.stack}`); }
    }
    expect(errors).toHaveLength(4);
    const haystack = [...diagnostics, ...errors].join('\n');
    expect(haystack).not.toContain('Secret draft body');
    expect(haystack).not.toContain('admin');
    expect(errors.join('\n')).not.toContain(issued.ticket);
  });

  it('refuses anything Core did not establish for this request, without a fallback', () => {
    const { ticket } = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const bare = createNativeRequestCreationService({ repository });
    expect(() => bare.deriveOwnerKey({ kind: 'operator', identity: 'admin' })).toThrow(CreationOperationInputError);
    expect(() => bare.verifyTicket(ticket, expectFor(ownerA))).toThrow(CreationOperationConfigurationError);
    expect(() => bare.computeFingerprint(TYPE, encodeFingerprintFields([['title', 'x']]))).toThrow(CreationOperationConfigurationError);
  });
});
