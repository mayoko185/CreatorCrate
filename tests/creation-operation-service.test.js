// The creation-operation service of one request: what it admits of the ticket
// verifications, owner keys and fingerprints that Core established. Core's own
// derivation, signing and refusal of tickets, and what it admits, completes and
// tells of an operation, is tested with it (authentication/security/tests.rs,
// authentication/admission/tests/service.rs, persistence/issuance/tests.rs,
// persistence/creation/tests.rs, category/management/tests.rs).
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase } from '../src/db.js';
import { createCreationOperationRepository } from './helpers/creation-ledger.js';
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

  const expectFor = (ownerKey) => ({ ownerKey, operationType: TYPE, targetScope: SCOPE });

  it('admits the claims Core verified for this request, and only its own owner', () => {
    const issued = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const verified = service.verifyTicket(issued.ticket, expectFor(ownerA));
    expect(verified).toMatchObject({ ok: true, claims: { operationId: issued.operationId, ownerKey: ownerA, capability: 'deliver' } });

    const own = createNativeRequestCreationService({ ownerKey: ownerA, verifications: new Map([[issued.ticket, verified]]) });
    expect(own.verifyTicket(issued.ticket, expectFor(ownerA)).ok).toBe(true);
    // Another owner's claim to the same verified ticket reads as a forgery.
    expect(own.verifyTicket(issued.ticket, expectFor(ownerB))).toEqual({ ok: false, code: 'TICKET_INVALID' });
  });

  it('reports a refusal of Core unchanged and refuses a malformed ticket itself', () => {
    const refusing = createNativeRequestCreationService({
      ownerKey: ownerA, verifications: new Map([['cco1.x.y', { ok: false, code: 'TICKET_FOREIGN_INSTALLATION' }]]),
    });
    expect(refusing.verifyTicket('cco1.x.y', expectFor(ownerA))).toEqual({ ok: false, code: 'TICKET_FOREIGN_INSTALLATION' });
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

  it('R: takes a fingerprint only of canonical bytes', () => {
    const [same, other] = ['same', 'same '].map((title) => service.computeFingerprint(TYPE, encodeFingerprintFields([['title', title]])));
    expect(same).toEqual(service.computeFingerprint(TYPE, encodeFingerprintFields([['title', 'same']])));
    expect(other.payloadFingerprint).not.toBe(same.payloadFingerprint);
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
      JSON.stringify(service),
      JSON.stringify(db.prepare('SELECT * FROM creation_operations').all()),
    ];
    const errors = [];
    for (const attempt of [
      () => service.deriveOwnerKey({ kind: 'root', identity: 'x' }),
      () => service.verifyTicket(issued.ticket, { ...expectFor(ownerA), ownerKey: 'nobody' }),
      () => createNativeRequestCreationService({ ownerKey: ownerA }).verifyTicket(issued.ticket, expectFor(ownerA)),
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
    const bare = createNativeRequestCreationService({});
    expect(() => bare.deriveOwnerKey({ kind: 'operator', identity: 'admin' })).toThrow(CreationOperationInputError);
    expect(() => bare.verifyTicket(ticket, expectFor(ownerA))).toThrow(CreationOperationConfigurationError);
    expect(() => bare.computeFingerprint(TYPE, encodeFingerprintFields([['title', 'x']]))).toThrow(CreationOperationConfigurationError);
  });
});
