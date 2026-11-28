// ID-01 — creation-operation tickets, owner identity, payload fingerprints
// and generation-aware evidence classification.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import {
  createCreationOperationRepository,
  rotateCreationGenerationForRestore,
} from '../src/data/creation-operation-repository.js';
import {
  createCreationOperationService,
  creationOwnerSubject,
  encodeFingerprintFields,
  CreationOperationConfigurationError,
  CreationOperationInputError,
  MAX_CREATION_TICKET_LENGTH,
} from '../src/services/creation-operation-service.js';
import { createAuthService } from '../src/services/auth-service.js';
import { createAuthMiddleware } from '../src/middleware/auth.js';
import { createDisabledModeCsrfMiddleware, readDisabledModeVisitorSecret } from '../src/middleware/csrf.js';
import { hashPassword } from '../src/auth/password-hash.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const PEPPER = '7'.repeat(64);
const FOREIGN_PEPPER = '8'.repeat(64);
const T0 = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;
const TYPE = 'note.create';
const SCOPE = 'chapter:7';

function seededRandom(seed) {
  let counter = 0;
  return (size) => {
    counter += 1;
    return crypto.createHash('sha256').update(`${seed}:${counter}`).digest().subarray(0, size);
  };
}

function tamper(text, index) {
  const chars = text.split('');
  chars[index] = chars[index] === 'A' ? 'B' : 'A';
  return chars.join('');
}

describe('creation-operation service', () => {
  let tmpDir;
  let db;
  let repository;
  let clock;
  let service;
  let ownerA;
  let ownerB;

  function makeService(overrides = {}) {
    return createCreationOperationService({
      installationSecret: PEPPER, repository, now: () => clock, randomBytes: seededRandom('ops'), ...overrides,
    });
  }

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-creation-svc-'));
    db = openDatabase(path.join(tmpDir, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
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

  it('A: issues a persisted operation and verifies its ticket', () => {
    const issued = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    expect(issued.ticket.startsWith('cco1.')).toBe(true);
    expect(issued.operationId).toMatch(/^[0-9a-f]{32}$/);
    expect(issued.admissionDeadline).toBe(T0 + 7 * DAY);
    const verified = service.verifyTicket(issued.ticket, expectFor(ownerA));
    expect(verified.ok).toBe(true);
    expect(verified.claims).toMatchObject({
      version: 1, installationId: service.installationId, generation: repository.getCurrentGeneration(),
      operationId: issued.operationId, operationType: TYPE, targetScope: SCOPE, admissionDeadline: T0 + 7 * DAY,
    });
    expect(service.assess(verified.claims)).toMatchObject({ status: 'issued', executable: true });
  });

  it('uses 128 bits of fresh randomness per operation id', () => {
    const real = makeService({ randomBytes: crypto.randomBytes });
    const ids = new Set(Array.from({ length: 200 }, () => real.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE }).operationId));
    expect(ids.size).toBe(200);
  });

  it('B: rejects any signature or payload tampering', () => {
    const { ticket } = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const [prefix, payload, mac] = ticket.split('.');
    expect(service.verifyTicket(`${prefix}.${payload}.${tamper(mac, 3)}`, expectFor(ownerA))).toEqual({ ok: false, code: 'TICKET_INVALID' });
    // Rewrite the claims (a later deadline) and keep the old MAC.
    const claims = JSON.parse(Buffer.from(payload, 'base64url').toString('utf8'));
    claims[6] += DAY;
    const forged = Buffer.from(JSON.stringify(claims)).toString('base64url');
    expect(service.verifyTicket(`${prefix}.${forged}.${mac}`, expectFor(ownerA))).toEqual({ ok: false, code: 'TICKET_INVALID' });
  });

  it('C: rejects malformed, non-canonical and oversized tickets', () => {
    const { ticket } = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const [prefix, payload, mac] = ticket.split('.');
    const nonCanonicalJson = Buffer.from(` ${Buffer.from(payload, 'base64url').toString('utf8')}`).toString('base64url');
    for (const bad of [
      undefined, null, 42, '', 'cco1', 'cco1..', `${ticket}.x`, `${prefix}.${payload}`, `${prefix}.${payload}.${mac}=`,
      `${prefix}.${payload}!.${mac}`, `${prefix}.${payload}.${mac.slice(0, -2)}`, `${prefix}.${nonCanonicalJson}.${mac}`,
      `${prefix}.${Buffer.from('{"v":1}').toString('base64url')}.${mac}`, 'x'.repeat(MAX_CREATION_TICKET_LENGTH + 1),
      `${prefix}.${'A'.repeat(MAX_CREATION_TICKET_LENGTH)}.${mac}`,
    ]) {
      expect(service.verifyTicket(bad, expectFor(ownerA)).code, String(bad).slice(0, 40)).toBe('TICKET_MALFORMED');
    }
  });

  it('D: rejects unsupported ticket versions', () => {
    const { ticket } = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const [, payload, mac] = ticket.split('.');
    expect(service.verifyTicket(`cco2.${payload}.${mac}`, expectFor(ownerA)).code).toBe('TICKET_UNSUPPORTED_VERSION');
    const claims = JSON.parse(Buffer.from(payload, 'base64url').toString('utf8'));
    claims[0] = 2;
    const v2 = Buffer.from(JSON.stringify(claims)).toString('base64url');
    expect(service.verifyTicket(`cco1.${v2}.${mac}`, expectFor(ownerA)).code).toBe('TICKET_UNSUPPORTED_VERSION');
  });

  it('E/P: rejects a ticket from another installation, even for the same database', () => {
    const foreign = makeService({ installationSecret: FOREIGN_PEPPER });
    expect(foreign.installationId).not.toBe(service.installationId);
    const foreignOwner = foreign.deriveOwnerKey({ kind: 'operator', identity: 'admin' });
    expect(foreignOwner).not.toBe(ownerA);
    const { ticket } = foreign.issue({ ownerKey: foreignOwner, operationType: TYPE, targetScope: SCOPE });
    expect(service.verifyTicket(ticket, expectFor(ownerA))).toEqual({ ok: false, code: 'TICKET_FOREIGN_INSTALLATION' });
    expect(service.verifyTicket(ticket, expectFor(ownerA, 'recover')).code).toBe('TICKET_FOREIGN_INSTALLATION');
    // Relabelling it with this installation's id does not make its MAC valid here.
    const [prefix, payload, mac] = ticket.split('.');
    const claims = JSON.parse(Buffer.from(payload, 'base64url').toString('utf8'));
    claims[1] = service.installationId;
    const relabelled = Buffer.from(JSON.stringify(claims)).toString('base64url');
    expect(service.verifyTicket(`${prefix}.${relabelled}.${mac}`, expectFor(ownerA)).code).toBe('TICKET_INVALID');
    expect(service.verifyTicket(`${prefix}.${relabelled}.${mac}`, expectFor(foreignOwner)).code).toBe('TICKET_INVALID');
  });

  it('F: rejects a copied ticket presented by a different owner', () => {
    const { ticket, operationId, generation } = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    expect(service.verifyTicket(ticket, expectFor(ownerB))).toEqual({ ok: false, code: 'TICKET_INVALID' });
    expect(service.verifyTicket(ticket, expectFor(ownerB, 'recover'))).toEqual({ ok: false, code: 'TICKET_INVALID' });
    // Recovery through the ledger is owner-scoped as well.
    expect(repository.findOwnedOperation({ operationId, generation, ownerKey: ownerB })).toBeNull();
    expect(repository.listOwnerScopeOperations({ ownerKey: ownerB, operationType: TYPE, targetScope: SCOPE })).toEqual([]);
  });

  it('G/H: rejects a ticket repurposed for another operation type or target scope', () => {
    const { ticket } = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    expect(service.verifyTicket(ticket, { ...expectFor(ownerA), operationType: 'book.create' }).code).toBe('TICKET_TYPE_MISMATCH');
    expect(service.verifyTicket(ticket, { ...expectFor(ownerA), targetScope: 'chapter:8' }).code).toBe('TICKET_SCOPE_MISMATCH');
  });

  it('I: keeps the same owner across sessions of the same operator (real session middleware)', () => {
    const authService = createAuthService({
      db, username: 'Admin', passwordHash: hashPassword('correct horse battery'), sessionSecret: 'c'.repeat(64), sessionTtlHours: 1,
    });
    const cookieOptions = { name: 'cc_session', path: '/', secure: false, maxAgeMs: 3600_000 };
    const { resolveSession } = createAuthMiddleware({ authService, cookieOptions });
    const resolve = (token) => {
      const res = { locals: {}, clearCookie() {} };
      resolveSession({ headers: { cookie: `cc_session=${token}` } }, res, () => {});
      return res.locals.auth;
    };
    const first = resolve(authService.login('Admin', 'correct horse battery').token);
    const second = resolve(authService.login('admin', 'correct horse battery').token);
    expect(first.csrfSecret).not.toBe(second.csrfSecret);
    const keyFirst = service.deriveOwnerKey(creationOwnerSubject({ auth: first }));
    const keySecond = service.deriveOwnerKey(creationOwnerSubject({ auth: second }));
    expect(keySecond).toBe(keyFirst);
    const { ticket } = service.issue({ ownerKey: keyFirst, operationType: TYPE, targetScope: SCOPE });
    db.prepare('DELETE FROM sessions').run(); // every session gone, as after a restore or sign-out
    const third = resolve(authService.login('admin', 'correct horse battery').token);
    const verified = service.verifyTicket(ticket, expectFor(service.deriveOwnerKey(creationOwnerSubject({ auth: third })), 'recover'));
    expect(verified.ok).toBe(true);
    // Unauthenticated or missing identity: no owner, never a fallback.
    expect(creationOwnerSubject({ auth: { enabled: true, authenticated: false } })).toBeNull();
    expect(creationOwnerSubject({ auth: { enabled: true, authenticated: true, csrfSecret: 'x' } })).toBeNull();
    expect(creationOwnerSubject({ auth: { enabled: true, authenticated: false }, visitorSecret: 'v' })).toBeNull();
  });

  it('J: isolates anonymous visitors, and a lost visitor cookie never inherits old operations', () => {
    const csrf = createDisabledModeCsrfMiddleware({ cookieSecure: false, csrfPepper: PEPPER });
    const visit = (cookieHeader) => {
      const issuedCookies = [];
      const req = { headers: cookieHeader ? { cookie: cookieHeader } : {} };
      const res = { locals: {}, cookie(name, value) { issuedCookies.push(`${name}=${value}`); } };
      csrf.exposeCsrfToken(req, res, () => {});
      const cookie = cookieHeader || issuedCookies[0];
      return readDisabledModeVisitorSecret({ headers: { cookie } });
    };
    const visitorOne = visit(null);
    const visitorTwo = visit(null);
    expect(visitorOne).not.toBe(visitorTwo);
    const disabledAuth = { enabled: false };
    const keyOne = service.deriveOwnerKey(creationOwnerSubject({ auth: disabledAuth, visitorSecret: visitorOne }));
    const keyTwo = service.deriveOwnerKey(creationOwnerSubject({ auth: disabledAuth, visitorSecret: visitorTwo }));
    expect(keyOne).not.toBe(keyTwo);
    // Same cookie later: same owner.
    expect(service.deriveOwnerKey(creationOwnerSubject({ auth: disabledAuth, visitorSecret: visit(`cc_csrf_anon=${visitorOne}`) }))).toBe(keyOne);
    const { ticket } = service.issue({ ownerKey: keyOne, operationType: TYPE, targetScope: SCOPE });
    expect(service.verifyTicket(ticket, expectFor(keyTwo, 'recover')).code).toBe('TICKET_INVALID');
    // An expired/missing cookie yields no owner, and a reissued cookie is a new owner.
    expect(creationOwnerSubject({ auth: disabledAuth, visitorSecret: null })).toBeNull();
    const reissued = visit(null);
    const keyReissued = service.deriveOwnerKey(creationOwnerSubject({ auth: disabledAuth, visitorSecret: reissued }));
    expect(service.verifyTicket(ticket, expectFor(keyReissued, 'recover')).code).toBe('TICKET_INVALID');
    // Operator and browser owners are separate even for an identical identity string.
    expect(service.deriveOwnerKey({ kind: 'browser', identity: 'admin' }))
      .not.toBe(service.deriveOwnerKey({ kind: 'operator', identity: 'admin' }));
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
    runMigrations(db, MIGRATIONS_DIR);
    repository = createCreationOperationRepository(db);
    service = makeService();
    expect(repository.getCurrentGeneration()).toBe(generationBefore);
    expect(service.assess(service.verifyTicket(committed.ticket, expectFor(ownerA, 'recover')).claims).status).toBe('committed');
    expect(service.verifyTicket(pending.ticket, expectFor(ownerA)).ok).toBe(true);

    // A new timeline (as a managed restore does).
    rotateCreationGenerationForRestore(db, { randomBytes: crypto.randomBytes });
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

  it('R: separates ticket signing, owner keys, fingerprints and the pepper’s existing uses', () => {
    const canonical = encodeFingerprintFields([['title', 'same']]);
    const fp = service.computeFingerprint(TYPE, canonical);
    expect(fp).toEqual({ fingerprintVersion: 1, payloadFingerprint: expect.stringMatching(/^[0-9a-f]{64}$/) });
    const { ticket } = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const mac = Buffer.from(ticket.split('.')[2], 'base64url').toString('hex');
    const naive = crypto.createHmac('sha256', PEPPER).update(canonical).digest('hex');
    const disabledCsrf = crypto.createHmac('sha256', PEPPER).update('admin').digest('hex');
    const all = [fp.payloadFingerprint, mac, ownerA, naive, disabledCsrf, service.installationId];
    expect(new Set(all).size).toBe(all.length);
    // The fingerprint depends on the operation type and version, and is stable.
    expect(service.computeFingerprint('book.create', canonical).payloadFingerprint).not.toBe(fp.payloadFingerprint);
    expect(service.computeFingerprint(TYPE, encodeFingerprintFields([['title', 'same']]))).toEqual(fp);
    expect(service.fingerprintMatches(fp, TYPE, canonical)).toBe(true);
    expect(service.fingerprintMatches(fp, TYPE, encodeFingerprintFields([['title', 'same ']]))).toBe(false);
    expect(() => service.fingerprintMatches({ fingerprintVersion: 9, payloadFingerprint: fp.payloadFingerprint }, TYPE, canonical))
      .toThrow(CreationOperationInputError);
    expect(service.fingerprintMatches({ fingerprintVersion: 1, payloadFingerprint: 'short' }, TYPE, canonical)).toBe(false);
    expect(() => service.computeFingerprint(TYPE, { title: 'x' })).toThrow(CreationOperationInputError);
    expect(makeService({ installationSecret: FOREIGN_PEPPER }).computeFingerprint(TYPE, canonical).payloadFingerprint)
      .not.toBe(fp.payloadFingerprint);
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

  it('S: never exposes secrets, keys or payloads in tickets, errors or serialized state', () => {
    const markdown = '# Secret draft body that must not leak';
    const canonical = encodeFingerprintFields([['content', markdown]]);
    const fp = service.computeFingerprint(TYPE, canonical);
    const issued = service.issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE });
    const { claims } = service.verifyTicket(issued.ticket, expectFor(ownerA));
    repository.bindPayload({ ...claims, ...fp, now: T0 + 1 });
    const decodedTicket = Buffer.from(issued.ticket.split('.')[1], 'base64url').toString('utf8');
    const diagnostics = [
      issued.ticket, decodedTicket, JSON.stringify(service), JSON.stringify(service.assess(claims)),
      JSON.stringify(db.prepare('SELECT * FROM creation_operations').all()),
      JSON.stringify(service.verifyTicket('cco1.x.y', expectFor(ownerA))),
      JSON.stringify(service.verifyTicket(tamper(issued.ticket, issued.ticket.length - 3), expectFor(ownerB))),
    ];
    const errors = [];
    for (const attempt of [
      () => service.deriveOwnerKey({ kind: 'root', identity: 'x' }),
      () => service.verifyTicket(issued.ticket, { ...expectFor(ownerA), purpose: 'execute' }),
      () => makeService({ installationSecret: undefined }).issue({ ownerKey: ownerA, operationType: TYPE, targetScope: SCOPE }),
      () => service.computeFingerprint(TYPE, markdown),
    ]) {
      try { attempt(); } catch (error) { errors.push(`${error.name}: ${error.message} ${error.stack}`); }
    }
    expect(errors).toHaveLength(4);
    const haystack = [...diagnostics, ...errors].join('\n');
    expect(haystack).not.toContain(PEPPER);
    expect(haystack).not.toContain('Secret draft body');
    expect(haystack).not.toContain('admin');
    expect(decodedTicket).not.toContain(ownerA);
    expect(issued.ticket).not.toContain(ownerA);
  });

  it('reports an unconfigured service without inventing an insecure fallback', () => {
    for (const secret of [undefined, null, '', 'short', 'Z'.repeat(64)]) {
      const unconfigured = makeService({ installationSecret: secret });
      expect(unconfigured.isConfigured()).toBe(false);
      expect(() => unconfigured.deriveOwnerKey({ kind: 'operator', identity: 'admin' })).toThrow(CreationOperationConfigurationError);
      expect(() => unconfigured.installationId).toThrow(CreationOperationConfigurationError);
    }
  });
});
