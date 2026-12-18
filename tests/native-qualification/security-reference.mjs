// Node.js reference for the native security derivations' differential
// qualification (NAA-WP5-A, native/creatorcrate-native/src/authentication/
// security.rs). From the repository root, in the outgoing runtime:
//
//   node tests/native-qualification/security-reference.mjs generate <dir>
//
// writes <dir>/reference.json from the outgoing implementation's own modules,
// called through their exported interfaces: src/middleware/csrf.js
// (deriveCsrfToken, verifyCsrfToken, deriveDisabledModeCsrfToken and the
// disabled-mode requireCsrf middleware), src/auth/session-token.js
// (hashSessionToken), src/services/note-service.js (Page deletion Undo owner
// keys, tokens re-derived by issueNoteDeletionUndoAction and verified by
// restoreDeletedNote, over stub repositories that hold no data) and
// src/services/creation-operation-service.js (installationId, deriveOwnerKey,
// reconstructTicket, recoveryTicket, verifyTicket, encodeFingerprintFields,
// computeFingerprint, fingerprintMatches). Every outcome is recorded as the
// module produced it, a thrown error as "throws". Strings are recorded as
// arrays of UTF-16 code units. The native test (`--ignored differential`)
// reads it through CREATORCRATE_SECURITY_REFERENCE. Output stays within
// <dir>; the printed summary is bounded.
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const load = (p) => import(pathToFileURL(path.join(root, p)).href);
const { deriveCsrfToken, verifyCsrfToken, deriveDisabledModeCsrfToken, createDisabledModeCsrfMiddleware } = await load('src/middleware/csrf.js');
const { hashSessionToken } = await load('src/auth/session-token.js');
const { createNoteService } = await load('src/services/note-service.js');
const { createCreationOperationService, encodeFingerprintFields } = await load('src/services/creation-operation-service.js');

const [, , mode, outArg] = process.argv;
if (mode !== 'generate' || !outArg) {
  console.error('usage: security-reference.mjs generate <dir>');
  process.exit(2);
}
const out = path.resolve(outArg);
const units = (s) => Array.from({ length: s.length }, (_, i) => s.charCodeAt(i));
const outcome = (f) => {
  try {
    return f();
  } catch {
    return 'throws';
  }
};

// The fixture pepper of the native service and conversion tests, and others.
const PEPPERS = [
  '0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0',
  'ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100',
  crypto.createHash('sha256').update('creatorcrate wp5-a third pepper').digest('hex'),
];
const NOW = 1_800_000_000_000;
const GENERATION = '0123456789abcdef0123456789abcdef';
const OTHER_GENERATION = 'fedcba9876543210fedcba9876543210';

// Identities: generated forms, the conversion fixture's, and text that
// exercises UTF-8, UTF-16 lengths and every JSON.stringify escape.
const identities = [
  'operator.one', 'new.operator', 'a', 'kYv3Qm0_pX-2eL9tB7wN4rC1sD6fG8hJ0kL2mN4pQ5s',
  'quote"back\\slash', 'controls\u0001\u0008\t\n\u000b\f\r\u001f\u007f', 'line sep ', 'Ünïcødé ✓ 😀 ðþ',
  'x'.repeat(512), 'é'.repeat(512), '😀'.repeat(256), 'x'.repeat(513), '😀'.repeat(257), '',
];

function generate() {
  if (fs.existsSync(out)) throw new Error(`${out} exists`);
  fs.mkdirSync(out, { recursive: true });
  const ref = { node: process.version, peppers: PEPPERS, now: NOW, generation: GENERATION };

  // Pepper-independent CSRF (pre-login and per-session) and session ids.
  const secrets = ['kYv3Qm0_pX-2eL9tB7wN4rC1sD6fG8hJ0kL2mN4pQ5s', 'a', 'ü', 'operator.one'];
  ref.csrf = secrets.map((secret) => ({ secret: units(secret), token: deriveCsrfToken(secret) }));
  const good = deriveCsrfToken(secrets[0]);
  const submissions = [
    good, good.toUpperCase(), good.slice(0, 63), `${good}0`, '', `${good.slice(0, 63)}é`, `${good.slice(0, 62)}😀`,
    deriveCsrfToken(secrets[1]), ' '.repeat(64),
  ];
  ref.csrfVerify = [];
  for (const secret of [secrets[0], '']) {
    for (const submitted of submissions) {
      ref.csrfVerify.push({ secret: units(secret), submitted: units(submitted), result: outcome(() => verifyCsrfToken(submitted, secret)) });
    }
  }
  const sessionSecret = 'a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90';
  ref.sessionIds = secrets.map((token) => ({ token: units(token), secret: sessionSecret, id: hashSessionToken(token, sessionSecret) }));

  ref.installation = {};
  ref.disabled = [];
  ref.disabledVerify = [];
  ref.undoOwners = [];
  ref.undoTokens = [];
  ref.undoVerify = [];
  ref.creationOwners = [];
  ref.tickets = [];
  ref.ticketVerify = [];
  ref.fingerprints = [];
  ref.fingerprintMatches = [];
  for (const pepper of PEPPERS) {
    const creation = createCreationOperationService({
      installationSecret: pepper,
      repository: { getCurrentGeneration: () => GENERATION },
      now: () => NOW,
    });
    ref.installation[pepper] = creation.installationId;

    // Disabled-mode visitor CSRF, through the middleware itself.
    const { requireCsrf } = createDisabledModeCsrfMiddleware({ cookieSecure: false, csrfPepper: pepper });
    for (const visitor of identities.filter((v) => v.length > 0 && v.length <= 64)) {
      const token = deriveDisabledModeCsrfToken(pepper, visitor);
      ref.disabled.push({ pepper, visitor: units(visitor), token });
      for (const submitted of [token, token.toUpperCase(), token.slice(1), `${token.slice(0, 63)}é`, '']) {
        const req = { method: 'POST', headers: { cookie: `cc_csrf_anon=${encodeURIComponent(visitor)}` }, body: { _csrf: submitted } };
        const res = { status(code) { this.code = code; return this; }, json() { return this; } };
        let passed = false;
        const result = outcome(() => {
          requireCsrf(req, res, () => { passed = true; });
          return passed ? 'next' : String(res.code);
        });
        ref.disabledVerify.push({ pepper, visitor: units(visitor), submitted: units(submitted), result });
      }
    }

    // Page deletion Undo, through the note service over stub repositories.
    let receipt = null;
    let reached = false;
    const tx = (fn) => Object.assign((...a) => fn(...a), { immediate: (...a) => fn(...a) });
    const notes = createNoteService({
      db: { transaction: tx },
      noteRepository: {}, projectRepository: {}, assetRepository: {}, chapterRepository: {},
      bookRepository: {}, bookContentRepository: {}, bookPagePreviewSettingsRepository: {},
      noteDeletionSnapshotRepository: {
        findReceipt: () => receipt,
        // Reached only once the owner and (when restoring) the token were
        // accepted; the empty snapshot then fails restoration harmlessly.
        findSnapshotJson: () => { reached = true; return '{}'; },
        clearExpiredSnapshots: () => {},
        deleteReceiptsExpiredBy: () => {},
      },
      noteDeletionUndoSecret: pepper,
      now: () => NOW,
    });
    for (const kind of ['session', 'browser', 'operator']) {
      for (const identity of identities) {
        const key = outcome(() => notes.deriveNoteDeletionOwnerKey({ kind, identity }));
        ref.undoOwners.push({ pepper, kind, identity: units(identity), key });
      }
    }
    const owner = notes.deriveNoteDeletionOwnerKey({ kind: 'session', identity: identities[3] });
    const other = notes.deriveNoteDeletionOwnerKey({ kind: 'browser', identity: identities[3] });
    const ids = [crypto.createHash('sha256').update(pepper).digest('hex'), 'ab'.repeat(32)];
    for (const id of ids) {
      for (const [noteId, expiresAt] of [[1, NOW + 600000], [9007199254740991, 9007199254740991], [42, NOW + 1]]) {
        receipt = { id, owner_key: owner, note_id: noteId, book_id: 1, chapter_id: null, created_at: 1, expires_at: expiresAt, restored_at: null, snapshot_version: 1 };
        const token = notes.issueNoteDeletionUndoAction(id, { ownerKey: owner }).undoToken;
        ref.undoTokens.push({ pepper, deletionId: id, ownerKey: owner, noteId, expiresAt, token });
        const attempts = [
          [owner, token], [owner, token.toUpperCase()], [owner, `${token.slice(0, 63)}0`], [owner, token.slice(1)],
          [owner, ''], [other, token],
        ];
        for (const [ownerKey, submitted] of attempts) {
          reached = false;
          let result;
          try {
            notes.restoreDeletedNote(id, { ownerKey, undoToken: submitted });
            result = 'restored';
          } catch (error) {
            result = reached ? 'accepted' : (error.code ?? 'throws');
          }
          ref.undoVerify.push({ pepper, deletionId: id, receiptOwner: owner, noteId, expiresAt, ownerKey, submitted, result });
        }
      }
    }

    // Creation-operation owners, tickets and fingerprints.
    for (const kind of ['operator', 'browser', 'session']) {
      for (const identity of identities) {
        const key = outcome(() => creation.deriveOwnerKey({ kind, identity }));
        ref.creationOwners.push({ pepper, kind, identity: units(identity), key });
      }
    }
    const operator = creation.deriveOwnerKey({ kind: 'operator', identity: 'operator.one' });
    const visitor = creation.deriveOwnerKey({ kind: 'browser', identity: identities[3] });
    const rows = [
      { generation: GENERATION, operationId: '00112233445566778899aabbccddeeff', operationType: 'notes.page.create', targetScope: 'book:12/chapter:3', admissionDeadline: NOW + 1 },
      { generation: OTHER_GENERATION, operationId: 'ffeeddccbbaa99887766554433221100', operationType: 'projects.asset-category.disabled.create', targetScope: 'project:7', admissionDeadline: NOW },
      { generation: GENERATION, operationId: 'abcdefabcdefabcdefabcdefabcdefab', operationType: `a${'z'.repeat(63)}`, targetScope: `0${'/:._-a'.repeat(33)}b`, admissionDeadline: 9007199254740991 },
    ];
    for (const row of rows) {
      for (const ownerKey of [operator, visitor]) {
        const original = creation.reconstructTicket({ ...row, ownerKey });
        const recovery = creation.recoveryTicket({ ...row, ownerKey });
        ref.tickets.push({ pepper, ownerKey, row, original, recovery });
      }
    }
    const foreign = createCreationOperationService({ installationSecret: PEPPERS[(PEPPERS.indexOf(pepper) + 1) % PEPPERS.length] });
    const verifyCases = [];
    const add = (ticket, ownerKey, operationType, targetScope) => verifyCases.push({ ticket, ownerKey, operationType, targetScope });
    for (const row of rows) {
      const original = creation.reconstructTicket({ ...row, ownerKey: operator });
      const recovery = creation.recoveryTicket({ ...row, ownerKey: operator });
      for (const ticket of [original, recovery]) {
        add(ticket, operator, row.operationType, row.targetScope);
        add(ticket, visitor, row.operationType, row.targetScope);
        add(ticket, operator, 'other.type', row.targetScope);
        add(ticket, operator, row.operationType, 'other-scope');
      }
      add(foreign.reconstructTicket({ ...row, ownerKey: operator }), operator, row.operationType, row.targetScope);
    }
    const [prefix, payload, mac] = creation.reconstructTicket({ ...rows[0], ownerKey: operator }).split('.');
    const b64 = (text) => Buffer.from(text, 'utf8').toString('base64url');
    const zeroMac = Buffer.alloc(32).toString('base64url');
    const claimsText = (v, rest = '') => `[${v},"${creation.installationId}","${GENERATION}","00112233445566778899aabbccddeeff","notes.page.create","book:12/chapter:3",${NOW + 1}${rest}]`;
    const payloads = [
      claimsText(1), claimsText(2), claimsText('1.0'), claimsText(' 1'), claimsText('"1"'), claimsText('true'), claimsText('null'),
      claimsText('{"b":1,"a":2}'), claimsText('{"a":1,"a":2}'), claimsText('{"1":0,"0":1}'), claimsText('{"0":1,"1":0,"x":2}'),
      claimsText('{"x":1,"0":2}'), claimsText('{"4294967294":1,"4294967295":2}'), claimsText('{"4294967295":1,"4294967294":2}'),
      claimsText('{"01":1,"1":2}'), claimsText('{"__proto__":1}'), claimsText('[]'), claimsText('[1,[2,{}]]'), claimsText('[1 ]'),
      claimsText('"\\u001f"'), claimsText('"\\u001F"'), claimsText('"\\ud800"'), claimsText('"\\udc00x"'), claimsText('"\\ud83d\\ude00"'),
      claimsText('"\\ud800\\ud800"'), claimsText('"\\/"'), claimsText('"\\u0041"'), claimsText('"\\b"'), claimsText('"\\u0008"'),
      claimsText('"\\u2028"'), claimsText('" "'), claimsText('"\u007f"'), claimsText('"é"'),
      claimsText('1e21'), claimsText('1e+21'), claimsText('0.000001'), claimsText('1e-7'), claimsText('-0'), claimsText('100'),
      claimsText('1E+21'), claimsText('123456789012345680000'), claimsText('5e-324'), claimsText('1.7976931348623157e+308'),
      claimsText('1e400'), claimsText('0.1'), claimsText('-1.5'), claimsText('1.5e-7'), claimsText('01'),
      `[1,"${creation.installationId}","${GENERATION}","00112233445566778899aabbccddeeff","notes.page.create","book:12/chapter:3"]`,
      claimsText(1, ',8'), '{}', '[]', '', 'null',
      claimsText(1).replace(creation.installationId, creation.installationId.toUpperCase()),
      claimsText(1).replace(`,${NOW + 1}]`, ',0]'), claimsText(1).replace(`,${NOW + 1}]`, ',9007199254740992]'),
      claimsText(1).replace(`,${NOW + 1}]`, ',1.5]'), claimsText(1).replace('notes.page.create', 'Notes'),
      claimsText(1).replace(creation.installationId, '0'.repeat(32)),
    ];
    for (const text of payloads) add(`cco1.${b64(text)}.${zeroMac}`, operator, 'notes.page.create', 'book:12/chapter:3');
    add(`cco1.${Buffer.from([0x5b, 0xff, 0x5d]).toString('base64url')}.${zeroMac}`, operator, 'notes.page.create', 'book:12/chapter:3');
    add(`cco1.${b64(`﻿${claimsText(1)}`)}.${zeroMac}`, operator, 'notes.page.create', 'book:12/chapter:3');
    const flip = (text) => text.slice(0, -1) + (text.at(-1) === 'A' ? 'B' : 'A');
    for (const ticket of [
      `${prefix}.${payload}.${flip(mac)}`, `${prefix}.${payload}.${mac.slice(0, -1)}`, `${prefix}.${payload}.${mac}=`,
      `${prefix}.${payload}=.${mac}`, `${prefix}.${flip(payload)}.${mac}`, `${prefix}..${mac}`, `${prefix}.${payload}`,
      `${prefix}.${payload}.${mac}.x`, '', 'x'.repeat(769), `cco1.${payload}.${mac}${'A'.repeat(768)}`,
      `cco2.${payload}.${mac}`, `ccr12.${payload}.${mac}`, `cco.${payload}.${mac}`, `CCO1.${payload}.${mac}`,
      `cco1x.${payload}.${mac}`, `ccq1.${payload}.${mac}`, `cco١.${payload}.${mac}`, `ccr1.${payload}.${mac}`,
      `${prefix}.${payload}.${Buffer.alloc(31).toString('base64url')}`, `${prefix}.${payload}+.${mac}`,
      `é${'x'.repeat(767)}`, `cco1.${'é'.repeat(300)}.${mac}`,
    ]) {
      add(ticket, operator, 'notes.page.create', 'book:12/chapter:3');
    }
    for (const c of verifyCases) {
      for (const purpose of ['recover', 'admit']) {
        const result = outcome(() => creation.verifyTicket(c.ticket, { ownerKey: c.ownerKey, operationType: c.operationType, targetScope: c.targetScope, purpose }));
        ref.ticketVerify.push({ pepper, ...c, ticket: units(c.ticket), purpose, result });
      }
    }

    const fieldSets = [
      [],
      [['title', 'A Page'], ['body', '# Heading\n\nText with "quotes" ✓ 😀'], ['chapter', null], ['order', 3], ['pinned', true]],
      [['ids', { list: ['3', '1', '2'] }], ['tags', { set: ['b', 'a', 'é', 'Z', ''] }], ['when', { sentinel: 'now' }], ['file', { sha256: 'ab'.repeat(32) }]],
      [['empty', ''], ['zero', 0], ['negative', -9007199254740991], ['max', 9007199254740991], ['no', false], ['emptyList', { list: [] }], ['emptySet', { set: [] }]],
      [['a.b_C9', 'x'], [`a${'b'.repeat(63)}`, 'y'], ['big', 'w'.repeat(70000)]],
      [['Upper', 'x']], [['1st', 'x']], [['dup', 'x'], ['dup', 'y']], [[`a${'b'.repeat(64)}`, 'x']],
      [['unsafe', 9007199254740992]], [['set', { set: ['a', 'a'] }]], [['s', { sentinel: 'Now' }]], [['h', { sha256: 'AB'.repeat(32) }]],
      [['h', { sha256: 'ab' }]], [['s', { sentinel: `a${'b'.repeat(64)}` }]],
    ];
    for (const fields of fieldSets) {
      for (const operationType of ['notes.page.create', 'projects.asset-category.disabled.create', 'Bad', '']) {
        const canonical = outcome(() => encodeFingerprintFields(fields).toString('hex'));
        const fingerprint = outcome(() => creation.computeFingerprint(operationType, encodeFingerprintFields(fields)).payloadFingerprint);
        ref.fingerprints.push({ pepper, operationType, fields, canonical, fingerprint });
        if (fingerprint !== 'throws') {
          for (const [version, stored] of [[1, fingerprint], [1, fingerprint.toUpperCase()], [1, `${fingerprint.slice(0, 63)}0`], [2, fingerprint], [2, 'x'], [0, fingerprint]]) {
            const result = outcome(() => creation.fingerprintMatches({ fingerprintVersion: version, payloadFingerprint: stored }, operationType, encodeFingerprintFields(fields)));
            ref.fingerprintMatches.push({ pepper, operationType, fields, version, stored, result });
          }
        }
      }
    }
  }
  fs.writeFileSync(path.join(out, 'reference.json'), `${JSON.stringify(ref)}\n`, { flag: 'wx', mode: 0o644 });
  const counts = Object.fromEntries(Object.entries(ref).filter(([, v]) => Array.isArray(v)).map(([k, v]) => [k, v.length]));
  console.log(JSON.stringify({ node: ref.node, counts, installation: ref.installation }));
}

generate();
