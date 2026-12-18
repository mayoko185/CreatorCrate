// Node.js reference for the native authentication conversion's focused
// verification (NAA-WP4, native/creatorcrate-native/src/authentication/
// conversion). It runs the outgoing implementation's own modules; it never
// changes them. From the repository root (or the application root of the
// outgoing runtime image):
//
//   node tests/native-qualification/conversion-reference.mjs generate <appDataRoot> <databasePath> <enabled|disabled|large> <reference.json>
//   node tests/native-qualification/conversion-reference.mjs hold <databasePath>
//   node tests/native-qualification/conversion-reference.mjs verify <reference.json> <authority.sqlite3>
//
// `generate` creates an outgoing installation exactly as the outgoing code
// paths create it: the application database opened and migrated
// (src/db.js), the managed authentication state (src/auth/auth-state.js), the
// managed credential (src/auth/credential-provider.js, src/auth/
// password-hash.js) and sessions issued by the outgoing authentication
// service (src/services/auth-service.js), plus historical rows in other
// representations written directly. It records what the conversion must
// preserve: tokens, CSRF secrets and tokens, Date.parse instants, owner keys
// derived by src/services/creation-operation-service.js, and disabled-mode
// CSRF and ownership derivations, and Date.parse of a timestamp vector list.
// `hold` opens the application database as the outgoing server does and
// keeps it open until standard input closes. `verify` reads the converted
// native authentication database read-only and checks the preserved material
// with the outgoing modules. Printed output stays bounded.
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const load = (p) => import(pathToFileURL(path.join(root, p)).href);
const { openDatabase, runMigrations, closeDatabase } = await load('src/db.js');
const { ensureAuthEnablement, enableAuthState, disableAuthState, generateSessionSecret } = await load('src/auth/auth-state.js');
const { writeManagedCredential } = await load('src/auth/credential-provider.js');
const { hashPassword, verifyPassword } = await load('src/auth/password-hash.js');
const { hashSessionToken } = await load('src/auth/session-token.js');
const { createAuthService } = await load('src/services/auth-service.js');
const { deriveCsrfToken, deriveDisabledModeCsrfToken, generateCsrfSecret } = await load('src/middleware/csrf.js');
const { createCreationOperationService } = await load('src/services/creation-operation-service.js');

const USERNAME = 'operator.one';
const PASSWORD = 'correct horse battery staple';
const MAX_MEM = 64 * 1024 * 1024;
const DAY = 86_400_000;

function ownerKey(pepper, kind, identity) {
  return createCreationOperationService({ installationSecret: pepper }).deriveOwnerKey({ kind, identity });
}

// Timestamp representations: what the outgoing lookup (`new Date(text)`)
// makes of each.
const TIMESTAMPS = [
  '2027-01-02T03:04:05.678Z', '2027-01-02T03:04:05.678+00:00', '2027-01-02T04:04:05.678+01:00',
  '2027-01-01T22:34:05.678-04:30', '2027-01-02T03:04:05.6789Z', '2027-01-02T03:04:05.6Z', '2027-01-02T03:04:05.67Z',
  '+002027-01-02T03:04:05.678Z', '-000001-01-01T00:00:00.000Z', '2027-01-02T03:04:05Z', '2027-01-02T03:04Z',
  '2027-01-02', '2027-01', '2027', '2027-01-01T24:00:00.000Z', '2027-01-01T24:00Z', 'Sat, 02 Jan 2027 03:04:05 GMT',
  'Mon, 02 Jan 2027 03:04:05 GMT', '+275760-09-13T00:00:00.000Z', '+275760-09-13T00:00:00.001Z',
  '2027-01-02t03:04:05.678z', '2027-02-30T00:00:00.000Z', '2027-04-31T00:00:00.000Z', '2027-02-29T12:00:00+05:30',
  'Sat Jan 02 2027 03:04:05 GMT+0000 (Coordinated Universal Time)', 'Sat Jan 02 2027 08:34:05 GMT+0530 (India Standard Time)',
  'Sat Jan 02 2027 03:04:05 GMT+0000',
  // Forms outside the accepted grammar (local time, legacy-parser forms,
  // out of range): recorded for the differential. Generated under a zone
  // other than UTC, so a local reading differs from a UTC one.
  '2027-01-02T03:04:05.678', '2027-01-02T03:04:05', '2027-02-30', '2027-13-01T00:00:00.000Z', '2027-01-32T00:00:00.000Z',
  '2027-01-01T24:00:00.001Z', 'January 2, 2027', '2027/01/02', 'Sat Jan 02 2027 03:04:05', 'never', '',
  ' 2027-01-02T03:04:05.678Z', '2027-01-02T03:04:05.678Z ', '-000000-01-01T00:00:00.000Z',
  'Sat, 30 Feb 2027 03:04:05 GMT', 'Sat, 02 Jan 2027 03:04:05 UTC',
];

function generate(appDataRoot, databasePath, variant, out) {
  if (fs.existsSync(out)) throw new Error(`${out} exists`);
  const db = openDatabase(databasePath);
  runMigrations(db, path.join(root, 'migrations'));
  const initial = ensureAuthEnablement(appDataRoot);
  const pepper = initial.csrfPepper;
  const ref = { node: process.version, variant, username: USERNAME, password: PASSWORD, pepper, sessions: [] };
  let passwordHash;
  if (variant === 'large') {
    // A historical credential with a long salt (Node accepts any salt
    // length), larger than the 16 KiB inspection.
    const salt = crypto.randomBytes(20 * 1024);
    const key = crypto.scryptSync(PASSWORD, salt, 64, { N: 16384, r: 8, p: 1, maxmem: MAX_MEM });
    passwordHash = ['scrypt', 16384, 8, 1, salt.toString('base64'), key.toString('base64')].join('$');
  } else {
    passwordHash = hashPassword(PASSWORD);
  }
  if (!verifyPassword(PASSWORD, passwordHash)) throw new Error('reference credential does not verify');
  writeManagedCredential(appDataRoot, { username: USERNAME, passwordHash });
  const sessionSecret = generateSessionSecret();
  enableAuthState(appDataRoot, { sessionSecret, csrfPepper: pepper });
  ref.passwordHash = passwordHash;
  ref.secret = sessionSecret;
  const service = createAuthService({ db, username: USERNAME, passwordHash, sessionSecret, sessionTtlHours: 24 });
  const now = Date.now();
  const find = db.prepare('SELECT csrf_secret AS csrf, expires_at AS expiresAt FROM sessions WHERE id = ?');
  const record = (token, eligible) => {
    const row = find.get(hashSessionToken(token, sessionSecret));
    ref.sessions.push({
      token, eligible, csrfSecret: row.csrf, expiresAt: row.expiresAt, expiresMs: Date.parse(row.expiresAt),
      csrfToken: deriveCsrfToken(row.csrf), ownerKey: ownerKey(pepper, 'operator', USERNAME),
      legacyValid: !(new Date(row.expiresAt).getTime() <= now),
    });
  };
  for (let i = 0; i < 3; i += 1) record(service.createSession().token, true);
  const insert = db.prepare('INSERT INTO sessions (id, username, csrf_secret, created_at, expires_at) VALUES (?, ?, ?, ?, ?)');
  const historical = (token, username, csrf, created, expires, eligible) => {
    insert.run(hashSessionToken(token, sessionSecret), username, csrf, created, expires);
    record(token, eligible);
  };
  const later = new Date(now + DAY);
  historical('offset-form', USERNAME, generateCsrfSecret(), new Date(now).toISOString(), later.toISOString().replace('Z', '+00:00'), true);
  historical('utc-string', USERNAME, generateCsrfSecret(), new Date(now).toUTCString(), later.toUTCString(), true);
  historical('expired', USERNAME, generateCsrfSecret(), new Date(now - 2 * DAY).toISOString(), new Date(now - DAY).toISOString(), false);
  historical('unparsable', USERNAME, generateCsrfSecret(), new Date(now).toISOString(), 'never', false);
  historical('no-csrf', USERNAME, '', new Date(now).toISOString(), later.toISOString(), false);
  historical('other-user', 'someone.else', generateCsrfSecret(), new Date(now).toISOString(), later.toISOString(), false);
  if (variant === 'disabled') {
    // The outgoing disablement: sessions invalidated, then the state
    // disabled with its pepper; the credential stays inert.
    service.invalidateAllSessions();
    historical('after-disable', USERNAME, generateCsrfSecret(), new Date(now).toISOString(), later.toISOString(), false);
    disableAuthState(appDataRoot, { csrfPepper: pepper });
    for (const session of ref.sessions) session.eligible = false;
    const visitor = crypto.randomBytes(32).toString('base64url');
    ref.visitor = { secret: visitor, csrfToken: deriveDisabledModeCsrfToken(pepper, visitor), ownerKey: ownerKey(pepper, 'browser', visitor) };
  }
  ref.enabled = variant !== 'disabled';
  ref.timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  ref.timestamps = TIMESTAMPS.map((text) => ({ text, ms: Number.isNaN(Date.parse(text)) ? null : Date.parse(text) }));
  closeDatabase(db);
  fs.writeFileSync(out, `${JSON.stringify(ref)}\n`, { mode: 0o600 });
  console.log(`generated ${variant}: ${ref.sessions.length} sessions, credential ${passwordHash.length} chars`);
}

async function hold(databasePath) {
  const db = openDatabase(databasePath);
  db.prepare('SELECT count(*) AS n FROM sessions').get();
  process.stdout.write(`ready ${process.pid}\n`);
  await new Promise((resolve) => {
    process.stdin.on('data', () => {});
    process.stdin.on('end', resolve);
    process.stdin.on('close', resolve);
  });
  closeDatabase(db);
}

async function verify(refPath, authorityPath) {
  const ref = JSON.parse(fs.readFileSync(refPath, 'utf8'));
  const { default: Database } = await import('better-sqlite3');
  const db = new Database(authorityPath, { readonly: true, fileMustExist: true });
  const failures = [];
  const check = (ok, what) => { if (!ok) failures.push(what); };
  const authority = db.prepare('SELECT * FROM authority WHERE id = 1').get();
  check(authority.csrf_pepper === ref.pepper, 'pepper preserved');
  check(Boolean(authority.enabled) === ref.enabled, 'enabled standing preserved');
  if (ref.enabled) {
    check(authority.operator_username === ref.username, 'operator preserved');
    check(authority.password_hash === ref.passwordHash, 'credential preserved exactly');
    check(authority.session_secret === ref.secret, 'session signing authority preserved');
    check(verifyPassword(ref.password, authority.password_hash), 'outgoing verifyPassword accepts the kept credential');
    check(!verifyPassword(`${ref.password}x`, authority.password_hash), 'and refuses another password');
  } else {
    check(authority.operator_username === null && authority.password_hash === null && authority.session_secret === null,
      'disabled: the inert credential is not activated');
  }
  const find = db.prepare('SELECT * FROM sessions WHERE id = ?');
  let preserved = 0;
  for (const session of ref.sessions) {
    const secret = ref.enabled ? authority.session_secret : ref.secret;
    const row = find.get(hashSessionToken(session.token, secret));
    if (!session.eligible) {
      check(row === undefined, `excluded: ${session.token}`);
      continue;
    }
    preserved += 1;
    check(row !== undefined, `continues: ${session.token}`);
    if (!row) continue;
    check(row.csrf_secret === session.csrfSecret, `csrf secret: ${session.token}`);
    check(deriveCsrfToken(row.csrf_secret) === session.csrfToken, `csrf token: ${session.token}`);
    check(Date.parse(row.expires_at) === session.expiresMs, `absolute expiration: ${session.token}`);
    check(row.operator_username === ref.username, `bound to the operator: ${session.token}`);
    check(ownerKey(authority.csrf_pepper, 'operator', row.operator_username) === session.ownerKey, `operator ownership: ${session.token}`);
  }
  const stored = db.prepare('SELECT count(*) AS n FROM sessions').get().n;
  check(stored === preserved, `exactly the eligible sessions (${stored} stored, ${preserved} eligible)`);
  if (ref.visitor) {
    check(deriveDisabledModeCsrfToken(authority.csrf_pepper, ref.visitor.secret) === ref.visitor.csrfToken, 'disabled-mode CSRF');
    check(ownerKey(authority.csrf_pepper, 'browser', ref.visitor.secret) === ref.visitor.ownerKey, 'disabled-mode ownership');
  }
  db.close();
  console.log(JSON.stringify({ preserved, stored, failures }).slice(0, 2000));
  process.exit(failures.length === 0 ? 0 : 1);
}

const [, , mode, ...args] = process.argv;
if (mode === 'generate') generate(...args);
else if (mode === 'hold') await hold(...args);
else if (mode === 'verify') await verify(...args);
else {
  console.error('usage: conversion-reference.mjs generate|hold|verify ...');
  process.exit(2);
}
